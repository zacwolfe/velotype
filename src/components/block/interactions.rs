//! Action handlers dispatched by GPUI's action system when bound keys are
//! pressed on a focused block.  Each handler maps to a named action declared
//! in [`crate::components::actions`] and delegates structural changes to the
//! parent editor via `BlockEvent` emissions.

use std::time::Duration;

use gpui::*;

use super::{CaretWrapAffinity, CollapsedCaretAffinity};
use super::{
    Block, BlockEvent, BlockKind, InlineFormat, InlineTextTree, PastedImageSource, UndoCaptureKind,
};
use crate::components::markdown::paste::should_split_plain_multiline_paste;
use crate::components::{
    BlockDown, BlockUp, BoldSelection, CodeSelection, Copy, Cut, Delete, DeleteBack,
    DeleteToLineEnd, DeleteToLineStart, DismissTransientUi, End, ExitCodeBlock, FocusNext,
    FocusPrev, Home, IndentBlock, ItalicSelection, MoveLeft, MoveRight, Newline, OutdentBlock,
    Paste, SelectAll, SelectBlockDown, SelectBlockUp, SelectDown, SelectEnd, SelectHome,
    SelectLeft, SelectRight, SelectUp, UnderlineSelection, WordDeleteBack, WordDeleteForward,
    WordMoveLeft, WordMoveRight, WordSelectLeft, WordSelectRight,
};

impl Block {
    /// Extracts a complete image batch without mixing duplicate clipboard formats.
    fn pasted_image_sources_from_clipboard(item: &ClipboardItem) -> Option<Vec<PastedImageSource>> {
        let images = item
            .entries()
            .iter()
            .filter_map(|entry| match entry {
                ClipboardEntry::Image(image) => {
                    Some(PastedImageSource::ClipboardImage(image.clone()))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        if !images.is_empty() {
            return Some(images);
        }
        item.entries().iter().find_map(|entry| match entry {
            ClipboardEntry::ExternalPaths(paths)
                if !paths.paths().is_empty()
                    && paths
                        .paths()
                        .iter()
                        .all(|path| Self::is_supported_local_image_path(path)) =>
            {
                Some(
                    paths
                        .paths()
                        .iter()
                        .cloned()
                        .map(PastedImageSource::LocalPath)
                        .collect(),
                )
            }
            _ => None,
        })
    }

    /// Accepts a single-line clipboard string naming an existing local image.
    fn pasted_image_source_from_text(text: &str) -> Option<PastedImageSource> {
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed.contains('\n') || trimmed.contains('\r') {
            return None;
        }

        Self::pasted_image_path_from_text_item(trimmed).map(PastedImageSource::LocalPath)
    }

    /// Parses a single clipboard text item as a local image path.
    ///
    /// Windows file-copy paste reaches GPUI as a plain drive-letter path; that
    /// must be tested as a path before URL parsing, because `url::Url` treats
    /// the drive letter as a URL scheme.
    fn pasted_image_path_from_text_item(text: &str) -> Option<std::path::PathBuf> {
        let unquoted = text
            .strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
            .unwrap_or(text);
        let direct_path = std::path::PathBuf::from(unquoted);
        let path = if Self::is_supported_local_image_path(&direct_path) {
            direct_path
        } else if let Ok(url) = url::Url::parse(unquoted) {
            if url.scheme() == "file" {
                url.to_file_path().ok()?
            } else {
                return None;
            }
        } else {
            return None;
        };
        if !Self::is_supported_local_image_path(&path) {
            return None;
        }
        Some(path)
    }

    /// Checks that a path is an existing file with a supported image extension.
    fn is_supported_local_image_path(path: &std::path::Path) -> bool {
        if !path.is_file() {
            return false;
        }
        let Some(ext) = path.extension().and_then(|ext| ext.to_str()) else {
            return false;
        };
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "tif" | "tiff"
        )
    }

    /// Splits the title around the clean selection for image insertion.
    pub(crate) fn paste_image_split(&self) -> (InlineTextTree, InlineTextTree) {
        let clean_selected = self.selection_clean_range();
        let (leading, tail) = self.record.title.split_at(clean_selected.start);
        let (_, trailing) = tail.split_at(clean_selected.end.saturating_sub(clean_selected.start));
        (leading, trailing)
    }

    /// Returns whether a quote has no children or embedded newline.
    fn is_leaf_quote(&self) -> bool {
        self.kind() == BlockKind::Quote
            && self.children.is_empty()
            && !self.display_text().contains('\n')
    }

    /// Returns whether a callout has no child blocks.
    fn is_leaf_callout(&self) -> bool {
        matches!(self.kind(), BlockKind::Callout(_)) && self.children.is_empty()
    }

    /// Returns whether an unselected leaf quote has no visible text.
    fn is_empty_leaf_quote(&self) -> bool {
        self.is_leaf_quote() && self.selected_range.is_empty() && self.is_empty()
    }

    /// Converts a leaf callout at its start into a quote containing its header.
    fn downgrade_leaf_callout_to_quote_at_start(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.is_leaf_callout() || !self.selected_range.is_empty() || self.cursor_offset() != 0 {
            return false;
        }

        let BlockKind::Callout(variant) = self.kind() else {
            return false;
        };
        let header_markdown = variant.header_markdown(&self.record.title.serialize_markdown());
        self.record.kind = BlockKind::Quote;
        self.record
            .set_title(InlineTextTree::from_markdown(&header_markdown));
        self.sync_edit_mode_from_kind();
        self.sync_render_cache();
        self.assign_collapsed_selection_offset(0, CollapsedCaretAffinity::Default, None);
        self.marked_range = None;
        self.cursor_blink_epoch = std::time::Instant::now();
        cx.emit(BlockEvent::Changed);
        cx.notify();
        true
    }

    /// Converts an empty leaf quote to a paragraph when eligible.
    fn downgrade_empty_leaf_quote_to_paragraph(&mut self, cx: &mut Context<Self>) -> bool {
        if self.is_empty_leaf_quote() {
            self.convert_to_paragraph(cx);
            return true;
        }
        false
    }

    /// Keeps the column append control visible across its edge, zone, or button.
    fn table_append_column_should_stay_visible(&self) -> bool {
        self.table_append_column_edge_hovered
            || self.table_append_column_zone_hovered
            || self.table_append_column_button_hovered
    }

    /// Keeps the row append control visible across its edge, zone, or button.
    fn table_append_row_should_stay_visible(&self) -> bool {
        self.table_append_row_edge_hovered
            || self.table_append_row_zone_hovered
            || self.table_append_row_button_hovered
    }

    /// Hides the column append control after a short hover-exit delay.
    fn schedule_table_append_column_close(&mut self, cx: &mut Context<Self>) {
        if !self.table_append_column_hovered {
            return;
        }

        self.table_append_column_close_task = Some(cx.spawn(
            async |this: WeakEntity<Block>, cx: &mut AsyncApp| {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                let _ = this.update(cx, |block, cx| {
                    block.table_append_column_close_task = None;
                    if !block.table_append_column_should_stay_visible() {
                        block.table_append_column_hovered = false;
                        cx.notify();
                    }
                });
            },
        ));
    }

    /// Hides the row append control after a short hover-exit delay.
    fn schedule_table_append_row_close(&mut self, cx: &mut Context<Self>) {
        if !self.table_append_row_hovered {
            return;
        }

        self.table_append_row_close_task = Some(cx.spawn(
            async |this: WeakEntity<Block>, cx: &mut AsyncApp| {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                let _ = this.update(cx, |block, cx| {
                    block.table_append_row_close_task = None;
                    if !block.table_append_row_should_stay_visible() {
                        block.table_append_row_hovered = false;
                        cx.notify();
                    }
                });
            },
        ));
    }

    /// Updates one or more column append hover parts and the delayed close.
    fn set_table_append_column_hover_part(
        &mut self,
        edge_hovered: Option<bool>,
        zone_hovered: Option<bool>,
        button_hovered: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        if let Some(edge_hovered) = edge_hovered
            && self.table_append_column_edge_hovered != edge_hovered
        {
            self.table_append_column_edge_hovered = edge_hovered;
            changed = true;
        }
        if let Some(zone_hovered) = zone_hovered
            && self.table_append_column_zone_hovered != zone_hovered
        {
            self.table_append_column_zone_hovered = zone_hovered;
            changed = true;
        }
        if let Some(button_hovered) = button_hovered
            && self.table_append_column_button_hovered != button_hovered
        {
            self.table_append_column_button_hovered = button_hovered;
            changed = true;
        }

        if self.table_append_column_should_stay_visible() {
            self.table_append_column_close_task = None;
            if !self.table_append_column_hovered {
                self.table_append_column_hovered = true;
                changed = true;
            }
        } else if self.table_append_column_hovered && self.table_append_column_close_task.is_none()
        {
            self.schedule_table_append_column_close(cx);
        }

        if changed {
            cx.notify();
        }
    }

    /// Updates one or more row append hover parts and the delayed close.
    fn set_table_append_row_hover_part(
        &mut self,
        edge_hovered: Option<bool>,
        zone_hovered: Option<bool>,
        button_hovered: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        if let Some(edge_hovered) = edge_hovered
            && self.table_append_row_edge_hovered != edge_hovered
        {
            self.table_append_row_edge_hovered = edge_hovered;
            changed = true;
        }
        if let Some(zone_hovered) = zone_hovered
            && self.table_append_row_zone_hovered != zone_hovered
        {
            self.table_append_row_zone_hovered = zone_hovered;
            changed = true;
        }
        if let Some(button_hovered) = button_hovered
            && self.table_append_row_button_hovered != button_hovered
        {
            self.table_append_row_button_hovered = button_hovered;
            changed = true;
        }

        if self.table_append_row_should_stay_visible() {
            self.table_append_row_close_task = None;
            if !self.table_append_row_hovered {
                self.table_append_row_hovered = true;
                changed = true;
            }
        } else if self.table_append_row_hovered && self.table_append_row_close_task.is_none() {
            self.schedule_table_append_row_close(cx);
        }

        if changed {
            cx.notify();
        }
    }

    /// If the code block's last line is a bare fence (three or more backticks
    /// or tildes, no info string), returns the byte offset to cut from so the
    /// whole line is removed; otherwise `None`.
    fn trailing_code_fence_line_start(&self) -> Option<usize> {
        let text = self.display_text();
        let line_start = text.rfind('\n').map(|idx| idx + 1).unwrap_or(0);
        let is_bare_fence = BlockKind::parse_code_fence_opening(&text[line_start..])
            .is_some_and(|fence| fence.language.is_none());
        // Cut from the preceding newline too, unless the fence is the only line.
        is_bare_fence.then(|| line_start.saturating_sub(1))
    }

    /// Handles Enter using table, source, structural, and rich-text semantics.
    pub(crate) fn on_newline(&mut self, _: &Newline, window: &mut Window, cx: &mut Context<Self>) {
        // Enter is ordered from special editors to rich-text splitting:
        // table/source/code/quote-like blocks keep local newline semantics,
        // while normal rendered blocks emit an editor-level split request.
        if self.is_table_cell() {
            cx.emit(BlockEvent::RequestTableCellMoveVertical {
                delta: 1,
                extend: false,
            });
            return;
        }

        if self.editor_selection_range.is_some() {
            cx.emit(BlockEvent::RequestReplaceCrossBlockSelection {
                text: "\n".to_string(),
                selected_range_relative: None,
                mark_inserted_text: false,
                undo_kind: UndoCaptureKind::NonCoalescible,
            });
            return;
        }

        if self.is_source_raw_mode() {
            if !self.selected_range.is_empty() {
                self.replace_text_in_range(None, "", window, cx);
            }
            self.replace_text_in_range(None, "\n", window, cx);
            return;
        }

        if self.kind() == BlockKind::Paragraph
            && self.selected_range.is_empty()
            && self.cursor_offset() == self.visible_len()
            && BlockKind::parse_separator_line(self.display_text())
            // A dash run is also a setext underline; defer it to the editor so a
            // preceding paragraph can become a heading (the editor falls back to
            // a separator when there is no heading target).
            && BlockKind::parse_setext_underline(self.display_text()).is_none()
        {
            self.convert_to_separator(cx);
            cx.emit(BlockEvent::RequestNewline {
                trailing: InlineTextTree::plain(String::new()),
                source_already_mutated: true,
            });
            return;
        }

        // `$$` then Enter opens a display-math block. Keying off the caret sitting
        // right after a leading `$$` (rather than the line being exactly `$$`)
        // means it also fires after pressing Home on an existing line and typing
        // the fence in front of a formula: the rest of the line becomes the math
        // body instead of being split off into a new paragraph.
        if self.kind() == BlockKind::Paragraph
            && self.selected_range.is_empty()
            && self.cursor_offset() == "$$".len()
            && self.display_text().starts_with("$$")
        {
            let body = self.display_text()["$$".len()..].to_string();
            self.enter_math_block(&body, cx);
            return;
        }

        if self.kind() == BlockKind::Paragraph
            && self.selected_range.is_empty()
            && self.cursor_offset() == self.visible_len()
            && let Some(fence) = BlockKind::parse_code_fence_opening(self.display_text())
        {
            self.enter_code_block(fence.language, cx);
            return;
        }

        if self.kind().is_separator() {
            cx.emit(BlockEvent::RequestNewline {
                trailing: InlineTextTree::plain(String::new()),
                source_already_mutated: false,
            });
            return;
        }

        if self.kind().is_list_item() && self.selected_range.is_empty() && self.is_empty() {
            cx.emit(BlockEvent::RequestOutdent);
            return;
        }

        if self.kind() == BlockKind::Quote {
            if !self.selected_range.is_empty() {
                self.replace_text_in_range(None, "", window, cx);
            }
            self.prepare_undo_capture(UndoCaptureKind::NonCoalescible, cx);
            self.replace_text_in_range(None, "\n", window, cx);
            return;
        }

        if matches!(self.kind(), BlockKind::Callout(_)) {
            cx.emit(BlockEvent::RequestEnterCalloutBody);
            return;
        }

        // In a code block, Enter inserts a newline into the block content
        // rather than splitting the block.  Pressing Enter on an empty
        // code block exits back to a paragraph.
        if self.kind().is_code_block() {
            if self.selected_range.is_empty() && self.is_empty() {
                self.convert_to_paragraph(cx);
                return;
            }
            // Typing a bare closing fence on the last line and pressing Enter
            // leaves the block, matching source mode.
            if self.selected_range.is_empty()
                && self.cursor_offset() == self.visible_len()
                && let Some(fence_start) = self.trailing_code_fence_line_start()
            {
                let fence_end = self.visible_len();
                self.prepare_undo_capture(UndoCaptureKind::NonCoalescible, cx);
                self.replace_text_in_visible_range(fence_start..fence_end, "", None, false, cx);
                cx.emit(BlockEvent::RequestNewline {
                    trailing: InlineTextTree::plain(String::new()),
                    source_already_mutated: true,
                });
                return;
            }
            if !self.selected_range.is_empty() {
                self.replace_text_in_range(None, "", window, cx);
            }
            self.prepare_undo_capture(UndoCaptureKind::NonCoalescible, cx);
            self.replace_text_in_range(None, "\n", window, cx);
            return;
        }

        if self.collapsed_caret_inherits_inline_code_style() {
            self.prepare_undo_capture(UndoCaptureKind::NonCoalescible, cx);
            self.replace_text_in_range(None, "\n", window, cx);
            return;
        }

        if !self.selected_range.is_empty() {
            self.replace_text_in_range(None, "", window, cx);
        }

        let cursor = self.cursor_offset();
        let (leading, trailing) = self.split_title(cursor);
        self.prepare_undo_capture(UndoCaptureKind::NonCoalescible, cx);
        self.record.set_title(leading);
        self.mark_changed(cx);
        let cursor = self.visible_len();
        self.assign_collapsed_selection_offset(cursor, CollapsedCaretAffinity::Default, None);
        self.marked_range = None;
        cx.emit(BlockEvent::RequestNewline {
            trailing,
            source_already_mutated: true,
        });
    }

    /// Deletes backward or requests an editor-level structural change at start.
    pub(crate) fn on_delete_back(
        &mut self,
        _: &DeleteBack,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_table_cell() {
            if self.selected_range.is_empty() {
                let previous = self.previous_boundary(self.cursor_offset());
                if previous == self.cursor_offset() {
                    return;
                }
                self.select_to(previous, cx);
            }
            self.replace_text_in_range(None, "", window, cx);
            return;
        }

        if self.is_source_raw_mode() {
            if self.selected_range.is_empty() {
                self.select_to(self.previous_boundary(self.cursor_offset()), cx);
            }
            self.replace_text_in_range(None, "", window, cx);
            return;
        }

        if self.selected_range.is_empty() && self.cursor_offset() == 0 {
            if self.kind() == BlockKind::Paragraph && self.is_direct_list_child() && self.is_empty()
            {
                cx.emit(BlockEvent::RequestOutdent);
                return;
            }
            if self.is_nested_list_item() {
                cx.emit(BlockEvent::RequestDowngradeNestedListItemToChildParagraph);
                return;
            }
            match self.kind() {
                BlockKind::BulletedListItem
                | BlockKind::TaskListItem { .. }
                | BlockKind::NumberedListItem => {
                    cx.emit(BlockEvent::RequestOutdent);
                    return;
                }
                BlockKind::Heading { .. } => {
                    self.convert_to_paragraph(cx);
                    return;
                }
                BlockKind::Quote => {
                    if self.is_leaf_quote() {
                        self.convert_to_paragraph(cx);
                    }
                    return;
                }
                BlockKind::Callout(_) => {
                    if self.downgrade_leaf_callout_to_quote_at_start(cx) {
                        return;
                    }
                    return;
                }
                BlockKind::Separator => {
                    self.convert_to_paragraph(cx);
                    return;
                }
                BlockKind::CodeBlock { .. } => {
                    self.convert_to_paragraph(cx);
                    return;
                }
                _ => {}
            }
        }

        if self.downgrade_leaf_callout_to_quote_at_start(cx)
            || self.downgrade_empty_leaf_quote_to_paragraph(cx)
        {
            return;
        }

        if self.selected_range.is_empty() && self.display_text().is_empty() {
            cx.emit(BlockEvent::RequestDelete);
            return;
        }

        if self.selected_range.is_empty() && self.cursor_offset() == 0 {
            cx.emit(BlockEvent::RequestMergeIntoPrev {
                content: self.record.title.clone(),
            });
            return;
        }

        if self.selected_range.is_empty() {
            self.select_to(self.previous_boundary(self.cursor_offset()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    /// Deletes forward, with kind-specific conversion in rendered mode.
    pub(crate) fn on_delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_table_cell() {
            if self.selected_range.is_empty() {
                let next = self.next_boundary(self.cursor_offset());
                if next == self.cursor_offset() {
                    return;
                }
                self.select_to(next, cx);
            }
            self.replace_text_in_range(None, "", window, cx);
            return;
        }

        if self.is_source_raw_mode() {
            if self.selected_range.is_empty() {
                self.select_to(self.next_boundary(self.cursor_offset()), cx);
            }
            self.replace_text_in_range(None, "", window, cx);
            return;
        }

        if self.downgrade_leaf_callout_to_quote_at_start(cx)
            || self.downgrade_empty_leaf_quote_to_paragraph(cx)
        {
            return;
        }

        if self.kind().is_separator() {
            self.convert_to_paragraph(cx);
            return;
        }

        if self.selected_range.is_empty() && self.cursor_offset() == self.visible_len() {
            // Nothing left to delete in this block; ask the editor to merge
            // the next block's content in. The editor guards the no-next and
            // atomic-structural cases because a block cannot inspect its
            // neighbours.
            cx.emit(BlockEvent::RequestMergeIntoNext);
            return;
        }

        if self.selected_range.is_empty() {
            self.select_to(self.next_boundary(self.cursor_offset()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    /// Deletes to the previous word boundary, deferring start-of-block cases.
    pub(crate) fn on_word_delete_back(
        &mut self,
        _: &WordDeleteBack,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_range.is_empty() {
            if self.cursor_offset() == 0 {
                // Nothing to the left in this block; defer to grapheme
                // backspace, which handles block merge and downgrades.
                self.on_delete_back(&DeleteBack, window, cx);
                return;
            }
            self.select_to(self.previous_word_start(self.cursor_offset()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    /// Deletes to the next word boundary, deferring end-of-block cases.
    pub(crate) fn on_word_delete_forward(
        &mut self,
        _: &WordDeleteForward,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_range.is_empty() {
            if self.cursor_offset() == self.visible_len() {
                // Nothing to the right in this block; defer to grapheme
                // delete, which handles block merge and separator removal.
                self.on_delete(&Delete, window, cx);
                return;
            }
            self.select_to(self.next_word_start(self.cursor_offset()), cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    /// Deletes from the caret back to the start of the current visual line,
    /// deferring start-of-line cases to grapheme backspace.
    pub(crate) fn on_delete_to_line_start(
        &mut self,
        _: &DeleteToLineStart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_range.is_empty() {
            let row_start = self
                .current_visual_row_range()
                .map(|range| range.start)
                .unwrap_or(0);
            if row_start == self.cursor_offset() {
                // Nothing to the left on this row; defer to grapheme
                // backspace, which handles block merge and downgrades.
                self.on_delete_back(&DeleteBack, window, cx);
                return;
            }
            self.select_to(row_start, cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    /// Deletes from the caret forward to the end of the current visual line,
    /// deferring end-of-line cases to grapheme delete.
    pub(crate) fn on_delete_to_line_end(
        &mut self,
        _: &DeleteToLineEnd,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_range.is_empty() {
            let row_end = self
                .current_visual_row_range()
                .map(|range| range.end)
                .unwrap_or_else(|| self.visible_len());
            if row_end == self.cursor_offset() {
                // Nothing to the right on this row. An interior soft-wrap
                // boundary is a true no-op: the following visual row still
                // holds text. Only the final visual row of a hard line
                // defers to grapheme delete, which merges with the next
                // block when at end of line.
                if self.caret_on_last_visual_row() {
                    self.on_delete(&Delete, window, cx);
                }
                return;
            }
            self.select_to(row_end, cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    /// Indents a list, inserts spaces, or advances to the next table cell.
    pub(crate) fn on_indent_block(
        &mut self,
        _: &IndentBlock,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_table_cell() {
            cx.emit(BlockEvent::RequestTableCellMoveHorizontal { delta: 1 });
            return;
        }
        if self.can_adjust_list_nesting() {
            cx.emit(BlockEvent::RequestIndent);
            return;
        }
        if self.kind() == BlockKind::Paragraph || self.kind().is_code_block() {
            self.replace_text_in_range(None, "    ", window, cx);
        }
    }

    /// Outdents a list or moves to the previous table cell.
    pub(crate) fn on_outdent_block(
        &mut self,
        _: &OutdentBlock,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_table_cell() {
            cx.emit(BlockEvent::RequestTableCellMoveHorizontal { delta: -1 });
            return;
        }
        if self.can_outdent_list_nesting() {
            cx.emit(BlockEvent::RequestOutdent);
        }
    }

    /// Routes an unmodified Tab or Shift-Tab to indent/outdent handling.
    pub(crate) fn on_block_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.key != "tab" {
            return;
        }

        let modifiers = event.keystroke.modifiers;
        if modifiers.control || modifiers.platform || modifiers.alt || modifiers.function {
            return;
        }

        if self.code_language_focus_handle.is_focused(window) {
            return;
        }

        if modifiers.shift {
            self.on_outdent_block(&OutdentBlock, window, cx);
        } else {
            self.on_indent_block(&IndentBlock, window, cx);
        }
        cx.stop_propagation();
    }

    /// Moves up a visual row or asks the editor to focus the previous block.
    pub(crate) fn on_focus_prev(
        &mut self,
        _: &FocusPrev,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.relinquish_cross_block_selection(cx);
        let preferred_x = self.vertical_anchor_x();
        if !self.move_cursor_vertically(-1, preferred_x, cx) {
            if self.is_table_cell() {
                cx.emit(BlockEvent::RequestTableCellMoveVertical {
                    delta: -1,
                    extend: false,
                });
                return;
            }
            cx.emit(BlockEvent::RequestFocusPrev {
                preferred_x: Some(f32::from(preferred_x)),
            });
        }
    }

    /// Moves down a visual row, code-language field, table cell, or block.
    pub(crate) fn on_focus_next(
        &mut self,
        _: &FocusNext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.relinquish_cross_block_selection(cx);
        let preferred_x = self.vertical_anchor_x();
        if !self.move_cursor_vertically(1, preferred_x, cx) {
            if self.is_table_cell() {
                cx.emit(BlockEvent::RequestTableCellMoveVertical {
                    delta: 1,
                    extend: false,
                });
                return;
            }
            // In a code block, Down from the last content line steps into the
            // language field rather than leaving the block, so the language is
            // reachable by keyboard. A further Down there exits the block.
            if self.kind().is_code_block() && !self.code_language_focus_handle.is_focused(window) {
                self.code_language_focus_handle.focus(window, cx);
                cx.notify();
                return;
            }
            cx.emit(BlockEvent::RequestFocusNext {
                preferred_x: Some(f32::from(preferred_x)),
            });
        }
    }

    /// Extends the selection upward one visual line via `SelectUp`.
    pub(crate) fn on_select_up(&mut self, _: &SelectUp, _window: &mut Window, cx: &mut Context<Self>) {
        self.on_select_vertical(-1, cx);
    }

    /// Extends the selection downward one visual line via `SelectDown`.
    pub(crate) fn on_select_down(&mut self, _: &SelectDown, _window: &mut Window, cx: &mut Context<Self>) {
        self.on_select_vertical(1, cx);
    }

    /// Extends the selection to the start of the paragraph (this block).
    /// With a collapsed caret at the block start, asks the editor to select
    /// the whole previous paragraph instead; at the document start the
    /// request finds no neighbour and is a no-op.
    pub(crate) fn on_select_block_up(
        &mut self,
        _: &SelectBlockUp,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_range.is_empty() && self.selected_range.start == 0 {
            cx.emit(BlockEvent::RequestSelectBlockUp);
            return;
        }
        let end = self.selected_range.end.max(self.cursor_offset());
        self.selected_range = 0..end;
        self.selection_reversed = true;
        self.marked_range = None;
        self.vertical_motion_x = None;
        self.cursor_blink_epoch = std::time::Instant::now();
        cx.notify();
    }

    /// Extends the selection to the end of the paragraph (this block).
    /// With a collapsed caret at the block end, asks the editor to select
    /// the whole next paragraph instead; at the document end the request
    /// finds no neighbour and is a no-op.
    pub(crate) fn on_select_block_down(
        &mut self,
        _: &SelectBlockDown,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_range.is_empty() && self.cursor_offset() == self.visible_len() {
            cx.emit(BlockEvent::RequestSelectBlockDown);
            return;
        }
        let start = self.selected_range.start.min(self.cursor_offset());
        self.selected_range = start..self.visible_len();
        self.selection_reversed = false;
        self.marked_range = None;
        self.vertical_motion_x = None;
        self.cursor_blink_epoch = std::time::Instant::now();
        cx.notify();
    }

    /// Extends the selection one visual line vertically, handing off to the
    /// editor at a block boundary.
    fn on_select_vertical(&mut self, direction: i32, cx: &mut Context<Self>) {
        if self.is_table_cell() {
            cx.emit(BlockEvent::RequestTableCellMoveVertical {
                delta: direction,
                extend: true,
            });
            return;
        }
        let preferred_x = self.vertical_anchor_x();
        if !self.cross_block_selection_active
            && self.extend_selection_vertically(direction, preferred_x, cx)
        {
            return;
        }
        let (anchor, _) = if self.selected_range.is_empty() {
            (self.cursor_offset(), self.cursor_offset())
        } else if self.selection_reversed {
            (self.selected_range.end, self.selected_range.start)
        } else {
            (self.selected_range.start, self.selected_range.end)
        };
        cx.emit(BlockEvent::RequestSelectVertical {
            direction,
            preferred_x: f32::from(preferred_x),
            anchor,
        });
    }

    /// Drops this block's editor-owned selection state before a local caret
    /// or selection mutation, so stale cross-block highlights can never
    /// outlive the mutation, and asks the editor to dissolve its side in the
    /// same dispatch. The block-local state then becomes the single source of
    /// truth. `Block` has no editor handle, so the editor-side clear travels
    /// as a `BlockEvent`.
    fn relinquish_cross_block_selection(&mut self, cx: &mut Context<Self>) {
        if self.editor_selection_range.is_some() || self.cross_block_selection_active {
            self.editor_selection_range = None;
            self.set_cross_block_selection_active(false);
            cx.emit(BlockEvent::RequestClearCrossBlockSelection);
        }
    }

    /// Whether this block currently owns editor-wide selection state that a
    /// caret motion must hand back to the editor instead of resetting.
    fn owns_cross_block_selection(&self) -> bool {
        !self.is_table_cell() && self.owns_cross_block_selection_state()
    }

    /// Whether cross-block (editor-wide) selection state is active, ignoring
    /// whether the block is a table cell. Table cells are not visible blocks,
    /// so the visibility guard in [`Self::owns_cross_block_selection`] does
    /// not apply, but the state check itself is identical.
    fn owns_cross_block_selection_state(&self) -> bool {
        self.editor_selection_range.is_some() || self.cross_block_selection_active
    }

    /// Anchor offset used when handing an active cross-block selection to the
    /// editor: the caret when the local range is empty, otherwise the
    /// focus-side end of the local range (the block-local head).
    fn cross_block_handoff_anchor(&self) -> usize {
        if self.selected_range.is_empty() {
            self.cursor_offset()
        } else if self.selection_reversed {
            self.selected_range.end
        } else {
            self.selected_range.start
        }
    }

    /// Hands a horizontal selection extension to the editor when this block is a
    /// rendered table cell or owns the cross-block selection state; returns false
    /// when the block must keep the motion local.
    ///
    /// Rendered table cells hand off so shift+arrow walks cell by cell through
    /// the editor's table-granular extension path. Blocks that already own the
    /// cross-block selection state hand off so an in-progress selection keeps
    /// extending across block edges. Alt+shift word motion is deliberately not
    /// wired here because `extend_cross_block_selection_horizontally` has no
    /// word-granular mode.
    pub(crate) fn handoff_horizontal_extension(
        &mut self,
        direction: i32,
        cx: &mut Context<Self>,
    ) -> bool {
        if !(self.is_table_cell() || self.owns_cross_block_selection_state()) {
            return false;
        }
        cx.emit(BlockEvent::RequestSelectHorizontal {
            direction,
            anchor: self.cross_block_handoff_anchor(),
            row_target: None,
        });
        true
    }

    /// Moves left through projected syntax or grapheme boundaries.
    pub(crate) fn on_move_left(
        &mut self,
        _: &MoveLeft,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.relinquish_cross_block_selection(cx);
        if self.selected_range.is_empty() {
            if let Some((target, affinity)) = self.projected_move_left_target(self.cursor_offset())
            {
                self.assign_collapsed_selection_offset(target, affinity, None);
                self.caret_wrap_affinity = self.caret_wrap_affinity_for_offset(target);
                self.cursor_blink_epoch = std::time::Instant::now();
                cx.notify();
            } else {
                let previous = self.previous_boundary(self.cursor_offset());
                // At the start of a table cell, step into the previous cell
                // rather than stalling at the edge (same path as Shift+Tab).
                if previous == self.cursor_offset() && self.is_table_cell() {
                    cx.emit(BlockEvent::RequestTableCellMoveHorizontal { delta: -1 });
                    return;
                }
                self.move_to(previous, cx);
                self.caret_wrap_affinity = self.caret_wrap_affinity_for_offset(previous);
            }
        } else {
            let anchor = self.selected_range.start;
            self.move_to(anchor, cx);
            self.caret_wrap_affinity = self.caret_wrap_affinity_for_offset(anchor);
        }
    }

    /// Moves right through projected syntax or grapheme boundaries.
    pub(crate) fn on_move_right(
        &mut self,
        _: &MoveRight,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.relinquish_cross_block_selection(cx);
        if self.selected_range.is_empty() {
            if let Some((target, affinity)) =
                self.projected_move_right_target(self.selected_range.end)
            {
                self.assign_collapsed_selection_offset(target, affinity, None);
                self.caret_wrap_affinity = self.caret_wrap_affinity_for_offset(target);
                self.cursor_blink_epoch = std::time::Instant::now();
                cx.notify();
            } else {
                let next = self.next_boundary(self.selected_range.end);
                // At the end of a table cell, step into the next cell rather
                // than stalling at the edge (same path as Tab).
                if next == self.selected_range.end && self.is_table_cell() {
                    cx.emit(BlockEvent::RequestTableCellMoveHorizontal { delta: 1 });
                    return;
                }
                self.move_to(next, cx);
                self.caret_wrap_affinity = self.caret_wrap_affinity_for_offset(next);
            }
        } else {
            let anchor = self.selected_range.end;
            self.move_to(anchor, cx);
            self.caret_wrap_affinity = self.caret_wrap_affinity_for_offset(anchor);
        }
    }

    /// Moves the caret to the start of the visual line.
    pub(crate) fn on_home(&mut self, _: &Home, _window: &mut Window, cx: &mut Context<Self>) {
        self.relinquish_cross_block_selection(cx);
        let target = self.home_line_target();
        self.move_to(target, cx);
        // A caret that lands on an interior wrap boundary by retreating to a
        // row start paints at the start of the FOLLOWING row, so the next
        // Home stays on that row instead of crossing the boundary again.
        self.caret_wrap_affinity = CaretWrapAffinity::Downstream;
    }

    /// Moves the caret to the end of the visual line.
    pub(crate) fn on_end(&mut self, _: &End, _window: &mut Window, cx: &mut Context<Self>) {
        self.relinquish_cross_block_selection(cx);
        let target = self.end_line_target();
        self.move_to(target, cx);
        // End always leaves the caret on the row it visually ended, so a
        // subsequent Home retreats to that row's start.
        self.caret_wrap_affinity = CaretWrapAffinity::Upstream;
    }

    /// Line-start target for Home/SelectHome.
    ///
    /// Targets the current soft-wrapped visual row, falling back to the hard
    /// line when no current shaped layout exists. Source mode wraps its raw
    /// text like Rendered mode, so the visual-row target applies there too;
    /// the fallback still guarantees a hard-line answer for unshaped or
    /// stale-layout blocks.
    fn home_line_target(&self) -> usize {
        self.current_visual_row_range()
            .map(|range| range.start)
            .unwrap_or_else(|| self.current_hard_line_range().start)
    }

    /// Line-end target for End/SelectEnd, mirroring [`Self::home_line_target`].
    fn end_line_target(&self) -> usize {
        self.visual_line_end_target()
    }

    /// Extends selection left through projection or grapheme boundaries.
    pub(crate) fn on_select_left(
        &mut self,
        _: &SelectLeft,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.handoff_horizontal_extension(-1, cx) {
            return;
        }
        if self.owns_cross_block_selection_state() {
            cx.emit(BlockEvent::RequestSelectHorizontal {
                direction: -1,
                anchor: self.cross_block_handoff_anchor(),
                row_target: None,
            });
            return;
        }
        self.relinquish_cross_block_selection(cx);
        let target = if let Some((target, _)) = self.projected_move_left_target(self.cursor_offset())
        {
            target
        } else {
            self.previous_boundary(self.cursor_offset())
        };
        self.select_to(target, cx);
        self.caret_wrap_affinity = self.caret_wrap_affinity_for_offset(target);
    }

    /// Extends selection right through projection or grapheme boundaries.
    pub(crate) fn on_select_right(
        &mut self,
        _: &SelectRight,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.handoff_horizontal_extension(1, cx) {
            return;
        }
        if self.owns_cross_block_selection_state() {
            cx.emit(BlockEvent::RequestSelectHorizontal {
                direction: 1,
                anchor: self.cross_block_handoff_anchor(),
                row_target: None,
            });
            return;
        }
        self.relinquish_cross_block_selection(cx);
        let target = if let Some((target, _)) = self.projected_move_right_target(self.cursor_offset())
        {
            target
        } else {
            self.next_boundary(self.cursor_offset())
        };
        self.select_to(target, cx);
        self.caret_wrap_affinity = self.caret_wrap_affinity_for_offset(target);
    }

    /// Moves the caret to the preceding word start.
    pub(crate) fn on_word_move_left(
        &mut self,
        _: &WordMoveLeft,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.relinquish_cross_block_selection(cx);
        let target = self.previous_word_start(self.cursor_offset());
        self.move_to(target, cx);
        self.caret_wrap_affinity = self.caret_wrap_affinity_for_offset(target);
    }

    /// Moves the caret to the next word start.
    pub(crate) fn on_word_move_right(
        &mut self,
        _: &WordMoveRight,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.relinquish_cross_block_selection(cx);
        let target = self.next_word_start(self.cursor_offset());
        self.move_to(target, cx);
        self.caret_wrap_affinity = self.caret_wrap_affinity_for_offset(target);
    }

    /// Extends selection to the preceding word start.
    pub(crate) fn on_word_select_left(
        &mut self,
        _: &WordSelectLeft,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.relinquish_cross_block_selection(cx);
        let target = self.previous_word_start(self.cursor_offset());
        self.select_to(target, cx);
        self.caret_wrap_affinity = self.caret_wrap_affinity_for_offset(target);
    }

    /// Extends selection to the next word start.
    pub(crate) fn on_word_select_right(
        &mut self,
        _: &WordSelectRight,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.relinquish_cross_block_selection(cx);
        let target = self.next_word_start(self.cursor_offset());
        self.select_to(target, cx);
        self.caret_wrap_affinity = self.caret_wrap_affinity_for_offset(target);
    }

    /// Moves the caret to the start of the current paragraph; when already
    /// there, requests focus at the start of the previous visible block.
    pub(crate) fn on_block_up(
        &mut self,
        _: &BlockUp,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.relinquish_cross_block_selection(cx);
        if self.cursor_offset() > 0 {
            self.move_to(0, cx);
            self.caret_wrap_affinity = self.caret_wrap_affinity_for_offset(0);
            return;
        }
        cx.emit(BlockEvent::RequestBlockUp);
    }

    /// Moves the caret to the end of the current paragraph; when already
    /// there, requests focus at the start of the next visible block.
    pub(crate) fn on_block_down(
        &mut self,
        _: &BlockDown,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.relinquish_cross_block_selection(cx);
        if self.cursor_offset() < self.visible_len() {
            let target = self.visible_len();
            self.move_to(target, cx);
            self.caret_wrap_affinity = self.caret_wrap_affinity_for_offset(target);
            return;
        }
        cx.emit(BlockEvent::RequestBlockDown);
    }

    /// Selects all visible text within this block.
    fn select_all_text(&mut self, cx: &mut Context<Self>) {
        self.move_to(0, cx);
        self.select_to(self.visible_len(), cx);
    }

    /// Selects local source text or delegates rendered select-all to the editor.
    pub(crate) fn on_select_all(
        &mut self,
        _: &SelectAll,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.show_source_line_numbers() {
            self.select_all_text(cx);
        } else {
            cx.emit(BlockEvent::RequestRenderedSelectAll);
        }
    }

    /// Extends selection to the start of the visual line.
    pub(crate) fn on_select_home(
        &mut self,
        _: &SelectHome,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.owns_cross_block_selection() {
            cx.emit(BlockEvent::RequestSelectHorizontal {
                direction: -1,
                anchor: self.cross_block_handoff_anchor(),
                row_target: Some(self.home_line_target()),
            });
            return;
        }
        self.relinquish_cross_block_selection(cx);
        let target = self.home_line_target();
        self.select_to(target, cx);
        // The selection focus lands on a row start, so it paints at the
        // start of the FOLLOWING row; a repeated SelectHome stays on that
        // row instead of crossing the boundary again.
        self.caret_wrap_affinity = CaretWrapAffinity::Downstream;
    }

    /// Extends selection to the end of the visual line.
    pub(crate) fn on_select_end(
        &mut self,
        _: &SelectEnd,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.owns_cross_block_selection() {
            cx.emit(BlockEvent::RequestSelectHorizontal {
                direction: 1,
                anchor: self.cross_block_handoff_anchor(),
                row_target: Some(self.end_line_target()),
            });
            return;
        }
        self.relinquish_cross_block_selection(cx);
        let target = self.end_line_target();
        self.select_to(target, cx);
        // The selection focus lands on the row it visually ended, so a
        // subsequent SelectHome retreats to that row's start.
        self.caret_wrap_affinity = CaretWrapAffinity::Upstream;
    }

    /// Copies the selected visible text to the clipboard.
    pub(crate) fn on_copy(&mut self, _: &Copy, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.display_text()[self.selected_range.clone()].to_string(),
            ));
        }
    }

    /// Copies and removes selected visible text as a discrete edit.
    pub(crate) fn on_cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            self.prepare_undo_capture(UndoCaptureKind::NonCoalescible, cx);
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.display_text()[self.selected_range.clone()].to_string(),
            ));
            self.replace_text_in_range(None, "", window, cx);
        }
    }

    /// Routes clipboard images, multiline text, or local text replacement.
    pub(crate) fn on_paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if self.kind().is_separator() && !self.uses_raw_text_editing() {
            return;
        }

        if let Some(item) = cx.read_from_clipboard() {
            if let Some(sources) = Self::pasted_image_sources_from_clipboard(&item) {
                let (leading, trailing) = self.paste_image_split();
                cx.emit(BlockEvent::RequestPasteImage {
                    leading,
                    sources,
                    trailing,
                });
                return;
            }

            let Some(text) = item.text() else {
                return;
            };
            if let Some(source) = Self::pasted_image_source_from_text(&text) {
                let (leading, trailing) = self.paste_image_split();
                cx.emit(BlockEvent::RequestPasteImage {
                    leading,
                    sources: vec![source],
                    trailing,
                });
                return;
            }

            // Only rendered rich-text blocks apply paste correction. Raw/code
            // contexts preserve bytes, and table cells flatten newlines so the
            // surrounding table structure is not accidentally split.
            if self.editor_selection_range.is_some() {
                cx.emit(BlockEvent::RequestReplaceCrossBlockSelection {
                    text,
                    selected_range_relative: None,
                    mark_inserted_text: false,
                    undo_kind: UndoCaptureKind::NonCoalescible,
                });
                return;
            }

            if self.is_table_cell() {
                let flattened = text.replace("\r\n", " ").replace(['\r', '\n'], " ");
                self.prepare_undo_capture(UndoCaptureKind::NonCoalescible, cx);
                self.replace_text_in_range(None, &flattened, window, cx);
                return;
            }

            if self.uses_raw_text_editing() {
                self.prepare_undo_capture(UndoCaptureKind::NonCoalescible, cx);
                self.replace_text_in_range(None, &text, window, cx);
                return;
            }

            if text.contains('\n') || text.contains('\r') {
                let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
                if self.quote_depth > 0 {
                    self.prepare_undo_capture(UndoCaptureKind::NonCoalescible, cx);
                    self.replace_text_in_range(None, &normalized, window, cx);
                    return;
                }
                let clean_selected = self.selection_clean_range();
                let (leading, tail) = self.record.title.split_at(clean_selected.start);
                let (_, trailing) =
                    tail.split_at(clean_selected.end.saturating_sub(clean_selected.start));
                let lines = normalized
                    .split('\n')
                    .map(ToOwned::to_owned)
                    .collect::<Vec<_>>();
                let split_physical_lines = should_split_plain_multiline_paste(&lines);
                cx.emit(BlockEvent::RequestPasteMultiline {
                    leading,
                    lines,
                    trailing,
                    split_physical_lines,
                });
                return;
            }

            self.prepare_undo_capture(UndoCaptureKind::NonCoalescible, cx);
            self.replace_text_in_range(None, &text, window, cx);
        }
    }

    /// Returns focus from the code-language field to code content on Enter.
    pub(crate) fn on_code_language_newline(
        &mut self,
        _: &Newline,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.code_language_focus_handle.is_focused(window) {
            return;
        }
        cx.stop_propagation();
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    /// Returns focus from the code-language field to code content on dismiss.
    pub(crate) fn on_code_language_dismiss(
        &mut self,
        _: &DismissTransientUi,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.code_language_focus_handle.is_focused(window) {
            return;
        }
        cx.stop_propagation();
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    /// Deletes a selected range or previous grapheme in the language field.
    pub(crate) fn on_code_language_delete_back(
        &mut self,
        _: &DeleteBack,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.code_language_focus_handle.is_focused(window) {
            return;
        }
        cx.stop_propagation();
        if self.code_language_selected_range.is_empty() {
            let previous = self.previous_code_language_boundary(self.code_language_cursor_offset());
            self.select_code_language_to(previous, cx);
        }
        self.replace_code_language_text_in_range(
            self.code_language_selected_range.clone(),
            "",
            None,
            false,
            cx,
        );
    }

    /// Deletes a selected range or next grapheme in the language field.
    pub(crate) fn on_code_language_delete(
        &mut self,
        _: &Delete,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.code_language_focus_handle.is_focused(window) {
            return;
        }
        cx.stop_propagation();
        if self.code_language_selected_range.is_empty() {
            let next = self.next_code_language_boundary(self.code_language_cursor_offset());
            self.select_code_language_to(next, cx);
        }
        self.replace_code_language_text_in_range(
            self.code_language_selected_range.clone(),
            "",
            None,
            false,
            cx,
        );
    }

    /// Moves the language-field caret left or collapses its selection.
    pub(crate) fn on_code_language_move_left(
        &mut self,
        _: &MoveLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.code_language_focus_handle.is_focused(window) {
            return;
        }
        cx.stop_propagation();
        if self.code_language_selected_range.is_empty() {
            self.move_code_language_to(
                self.previous_code_language_boundary(self.code_language_cursor_offset()),
                cx,
            );
        } else {
            self.move_code_language_to(self.code_language_selected_range.start, cx);
        }
    }

    /// Moves the language-field caret right or collapses its selection.
    pub(crate) fn on_code_language_move_right(
        &mut self,
        _: &MoveRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.code_language_focus_handle.is_focused(window) {
            return;
        }
        cx.stop_propagation();
        if self.code_language_selected_range.is_empty() {
            self.move_code_language_to(
                self.next_code_language_boundary(self.code_language_cursor_offset()),
                cx,
            );
        } else {
            self.move_code_language_to(self.code_language_selected_range.end, cx);
        }
    }

    /// Moves the language-field caret to its start.
    pub(crate) fn on_code_language_home(
        &mut self,
        _: &Home,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.code_language_focus_handle.is_focused(window) {
            return;
        }
        cx.stop_propagation();
        self.move_code_language_to(0, cx);
    }

    /// Moves the language-field caret to its end.
    pub(crate) fn on_code_language_end(
        &mut self,
        _: &End,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.code_language_focus_handle.is_focused(window) {
            return;
        }
        cx.stop_propagation();
        self.move_code_language_to(self.code_language_text().len(), cx);
    }

    /// Extends language-field selection one grapheme left.
    pub(crate) fn on_code_language_select_left(
        &mut self,
        _: &SelectLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.code_language_focus_handle.is_focused(window) {
            return;
        }
        cx.stop_propagation();
        self.select_code_language_to(
            self.previous_code_language_boundary(self.code_language_cursor_offset()),
            cx,
        );
    }

    /// Extends language-field selection one grapheme right.
    pub(crate) fn on_code_language_select_right(
        &mut self,
        _: &SelectRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.code_language_focus_handle.is_focused(window) {
            return;
        }
        cx.stop_propagation();
        self.select_code_language_to(
            self.next_code_language_boundary(self.code_language_cursor_offset()),
            cx,
        );
    }

    /// Selects the entire code-language field.
    pub(crate) fn on_code_language_select_all(
        &mut self,
        _: &SelectAll,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.code_language_focus_handle.is_focused(window) {
            return;
        }
        cx.stop_propagation();
        self.move_code_language_to(0, cx);
        self.select_code_language_to(self.code_language_text().len(), cx);
    }

    /// Copies the selected code-language text.
    pub(crate) fn on_code_language_copy(
        &mut self,
        _: &Copy,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.code_language_focus_handle.is_focused(window) {
            return;
        }
        cx.stop_propagation();
        if !self.code_language_selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.code_language_text()[self.code_language_selected_range.clone()].to_string(),
            ));
        }
    }

    /// Copies the full fenced code content (no backtick fence markers) to the
    /// clipboard via the hover-revealed copy button on a rendered code block,
    /// then flashes a short "copied!" toast next to the button.
    pub(crate) fn on_copy_code_block(
        &mut self,
        _: &ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.write_to_clipboard(ClipboardItem::new_string(
            self.display_text().to_string(),
        ));
        self.code_block_copied = true;
        self.schedule_code_copy_flash(cx);
    }

    /// Shows the "copied!" toast for ~1.5s, then hides it. Re-copying replaces
    /// the pending task, which restarts the timer (the dropped task is
    /// cancelled).
    fn schedule_code_copy_flash(&mut self, cx: &mut Context<Self>) {
        self.code_block_copy_flash_task = Some(cx.spawn(
            async |this: WeakEntity<Block>, cx: &mut AsyncApp| {
                cx.background_executor()
                    .timer(Duration::from_millis(1500))
                    .await;
                let _ = this.update(cx, |block, cx| {
                    block.code_block_copy_flash_task = None;
                    block.code_block_copied = false;
                    cx.notify();
                });
            },
        ));
    }

    /// Tracks pointer hover over a rendered code block so the copy button can
    /// be revealed on hover. Only re-renders when the hover state actually
    /// changes.
    pub(crate) fn on_code_block_hover(
        &mut self,
        hovered: &bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.code_block_hovered != *hovered {
            self.code_block_hovered = *hovered;
            cx.notify();
        }
    }

    /// Tracks pointer hover over the copy-code button itself. The button sits
    /// on top of the block and (via `block_mouse_except_scroll`) blocks the
    /// container's hover hitbox, so hovering it would otherwise drop
    /// `code_block_hovered` and unmount the button. Keeping a separate flag
    /// that is OR-ed into the button's visibility keeps it steady under the
    /// pointer. Only re-renders when the hover state actually changes.
    pub(crate) fn on_code_block_button_hover(
        &mut self,
        hovered: &bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.code_block_button_hovered != *hovered {
            self.code_block_button_hovered = *hovered;
            cx.notify();
        }
    }

    /// Copies and removes the selected code-language text.
    pub(crate) fn on_code_language_cut(
        &mut self,
        _: &Cut,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.code_language_focus_handle.is_focused(window) {
            return;
        }
        cx.stop_propagation();
        if !self.code_language_selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.code_language_text()[self.code_language_selected_range.clone()].to_string(),
            ));
            self.replace_code_language_text_in_range(
                self.code_language_selected_range.clone(),
                "",
                None,
                false,
                cx,
            );
        }
    }

    /// Replaces language-field selection with clipboard text.
    pub(crate) fn on_code_language_paste(
        &mut self,
        _: &Paste,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.code_language_focus_handle.is_focused(window) {
            return;
        }
        cx.stop_propagation();
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.replace_code_language_text_in_range(
                self.code_language_selected_range.clone(),
                &text,
                None,
                false,
                cx,
            );
        }
    }

    /// Moves focus upward from the language field to code content.
    pub(crate) fn on_code_language_focus_content(
        &mut self,
        _: &FocusPrev,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.code_language_focus_handle.is_focused(window) {
            return;
        }
        cx.stop_propagation();
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    /// Requests the next block when moving down from the language field.
    pub(crate) fn on_code_language_focus_next(
        &mut self,
        _: &FocusNext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.code_language_focus_handle.is_focused(window) {
            return;
        }
        cx.stop_propagation();
        // Down from the language field leaves the code block: the editor focuses
        // the block below, creating a trailing paragraph first when the code
        // block is the last block. Enter does not exit (see on_code_language_newline).
        cx.emit(BlockEvent::RequestFocusNext { preferred_x: None });
    }

    /// Consumes indent while the language field is focused.
    pub(crate) fn on_code_language_indent(
        &mut self,
        _: &IndentBlock,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.code_language_focus_handle.is_focused(window) {
            cx.stop_propagation();
        }
    }

    /// Consumes outdent while the language field is focused.
    pub(crate) fn on_code_language_outdent(
        &mut self,
        _: &OutdentBlock,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.code_language_focus_handle.is_focused(window) {
            cx.stop_propagation();
        }
    }

    /// Focuses the language field and starts or extends a pointer selection.
    pub(crate) fn on_code_language_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        self.code_language_is_selecting = true;
        self.code_language_focus_handle.focus(window, cx);
        let offset = self.code_language_index_for_mouse_position(event.position);
        if event.modifiers.shift {
            self.select_code_language_to(offset, cx);
        } else {
            self.move_code_language_to(offset, cx);
        }
    }

    /// Ends language-field pointer selection and consumes the release.
    pub(crate) fn on_code_language_mouse_up(
        &mut self,
        _: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        self.code_language_is_selecting = false;
    }

    /// Clears language-field drag state after a release outside its bounds.
    pub(crate) fn on_code_language_mouse_up_out(
        &mut self,
        _: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // GPUI dispatches mouse_up_out during capture; do not stop propagation
        // here, or controls under the pointer cannot synthesize on_click.
        if self.code_language_is_selecting {
            self.code_language_is_selecting = false;
            cx.notify();
        }
    }

    /// Extends language-field selection only during an active drag.
    pub(crate) fn on_code_language_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.code_language_is_selecting {
            // A stale selecting flag can survive a missed mouse-up. Only extend
            // the selection while the platform still reports an active drag.
            if !event.dragging() {
                self.code_language_is_selecting = false;
                cx.notify();
                return;
            }
            cx.stop_propagation();
            self.select_code_language_to(
                self.code_language_index_for_mouse_position(event.position),
                cx,
            );
        }
    }

    /// Handles block focus, caret placement, word selection, or image expansion.
    pub(crate) fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.showing_rendered_image() {
            self.is_selecting = false;
            // Clicking a rendered image asks the editor to show it enlarged to
            // fill the application frame. Source reveal on click keeps priority
            // when the user opted into it.
            if let Some(runtime) = self.image_runtime().cloned()
                && !crate::config::EditorSettings::reveal_image_source_on_click(cx)
            {
                cx.emit(BlockEvent::RequestExpandImage { runtime });
            }
            if crate::config::EditorSettings::reveal_image_source_on_click(cx) {
                self.request_image_edit_expansion();
            }
            if self.focus_handle.is_focused(window) {
                if self.sync_image_focus_state(true) {
                    cx.notify();
                }
            } else {
                cx.emit(BlockEvent::RequestFocus);
            }
            cx.stop_propagation();
            return;
        }

        if event.click_count == 1
            && matches!(self.kind(), BlockKind::MermaidBlock)
            && !crate::config::EditorSettings::reveal_diagram_source_on_double_click(cx)
            && !self.reveals_raw_source_when_focused(self.focus_handle.is_focused(window), cx)
        {
            self.is_selecting = false;
            let raw = self
                .record
                .raw_fallback
                .clone()
                .unwrap_or_else(|| self.display_text().to_string());
            cx.emit(BlockEvent::RequestExpandDiagram { source: raw });
            if !self.focus_handle.is_focused(window) {
                cx.emit(BlockEvent::RequestFocus);
            }
            cx.stop_propagation();
            return;
        }

        // A title carrying inline images (e.g. an icon heading) renders through
        // the mixed-visual widget row while unexpanded, which cannot host a
        // caret. Any click inside it — not just on the image — requests the
        // same click-to-edit expansion a standalone image block uses above. A
        // modifier-click on a link stops propagation before it reaches here
        // (see `on_rendered_link_mouse_down`), so link-following is unaffected.
        if self.record.title.has_inline_images() && !self.image_edit_expanded() {
            self.is_selecting = false;
            if crate::config::EditorSettings::reveal_image_source_on_click(cx) {
                self.request_image_edit_expansion();
            }
            if self.focus_handle.is_focused(window) {
                if self.sync_image_focus_state(true) {
                    cx.notify();
                }
            } else {
                cx.emit(BlockEvent::RequestFocus);
            }
            cx.stop_propagation();
            return;
        }

        let offset = self.index_for_mouse_position(event.position);
        let was_focused = self.focus_handle.is_focused(window);

        // Cmd/Ctrl+click follows a rendered link instead of editing it, so the
        // block is neither focused nor selected; the link opens on mouse-up.
        if event.modifiers.secondary() && self.pointer_link_hit(event.position).is_some() {
            self.is_selecting = false;
            cx.stop_propagation();
            return;
        }

        // Double-clicking a rendered math/mermaid diagram toggles its raw
        // Markdown source when the user opted into
        // `reveal_diagram_source_on_double_click` (default off). Claimed
        // before word selection so the gesture reveals instead of selecting.
        if event.click_count >= 2
            && matches!(self.kind(), BlockKind::MathBlock | BlockKind::MermaidBlock)
            && crate::config::EditorSettings::reveal_diagram_source_on_double_click(cx)
        {
            self.diagram_source_revealed = !self.diagram_source_revealed;
            self.is_selecting = false;
            if !was_focused {
                cx.emit(BlockEvent::RequestFocus);
            }
            cx.notify();
            cx.stop_propagation();
            return;
        }

        // Double-click selects the word under the pointer, the standard
        // text-editor gesture. Links and footnote references keep their existing
        // double-click meaning (open / jump to definition), so no word is
        // selected under them.
        if event.click_count >= 2
            && self.pointer_link_hit(event.position).is_none()
            && self.pointer_footnote_hit(event.position).is_none()
            && self.select_word_at(offset, cx)
        {
            // A live `is_selecting` would let the next mouse-move collapse the
            // fresh word selection back to a caret.
            self.is_selecting = false;
            if !was_focused {
                cx.emit(BlockEvent::RequestFocus);
            }
            return;
        }

        if was_focused {
            self.is_selecting = true;
            if event.modifiers.shift {
                self.select_to(offset, cx);
            } else {
                self.move_to(offset, cx);
            }
        } else {
            self.is_selecting = false;
            self.move_to(offset, cx);
            cx.emit(BlockEvent::RequestFocus);
        }
    }

    /// Resolve the inline link under a pointer position against the most recent
    /// rendered text layout, if any. Returns `None` while the block shows raw
    /// source or when the pointer is not over a link.
    pub(crate) fn pointer_link_hit(&self, position: Point<Pixels>) -> Option<super::InlineLinkHit> {
        self.last_layout
            .as_ref()
            .zip(self.last_bounds)
            .and_then(|(lines, bounds)| {
                super::element::link_at_position(
                    self,
                    lines,
                    bounds,
                    self.last_line_height,
                    position,
                )
            })
            .cloned()
    }

    /// Resolve the footnote reference under a pointer position against the
    /// most recent rendered text layout, if any.
    pub(crate) fn pointer_footnote_hit(
        &self,
        position: Point<Pixels>,
    ) -> Option<super::InlineFootnoteHit> {
        self.last_layout
            .as_ref()
            .zip(self.last_bounds)
            .and_then(|(lines, bounds)| {
                super::element::footnote_at_position(
                    self,
                    lines,
                    bounds,
                    self.last_line_height,
                    position,
                )
            })
            .cloned()
    }

    /// Handle mouse-down on a rendered inline link (in a mixed inline-visual
    /// block). A Cmd/Ctrl+click is claimed here so it follows the link instead
    /// of focusing the block; the destination opens on the matching mouse-up.
    pub(crate) fn on_rendered_link_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Only Cmd/Ctrl+click follows the link; a plain click falls through so
        // the block focuses for editing like any other inline text.
        if event.modifiers.secondary() {
            cx.stop_propagation();
        }
    }

    /// Open a rendered inline link's destination through the editor prompt.
    pub(crate) fn open_rendered_link(
        &mut self,
        link: &super::InlineLinkHit,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        cx.emit(BlockEvent::RequestOpenLink {
            prompt_target: link.prompt_target.clone(),
            open_target: link.open_target.clone(),
        });
    }

    /// Ends selection and follows modified-click links or double-click targets.
    pub(crate) fn on_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.is_selecting = false;

        // Cmd/Ctrl+click follows a rendered link, using the same open-link
        // prompt as the double-click gesture below.
        if event.modifiers.secondary()
            && let Some(link) = self.pointer_link_hit(event.position)
        {
            self.open_rendered_link(&link, cx);
            return;
        }

        if event.click_count >= 2 {
            let footnote = self.pointer_footnote_hit(event.position);
            if let Some(footnote) = footnote {
                cx.stop_propagation();
                cx.emit(BlockEvent::RequestJumpToFootnoteDefinition { id: footnote.id });
                return;
            }

            if let Some(link) = self.pointer_link_hit(event.position) {
                self.open_rendered_link(&link, cx);
            }
        }
    }

    /// Focuses the block before activating its footnote back-reference.
    pub(crate) fn on_footnote_backref_mouse_down(
        &mut self,
        _: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        if !self.focus_handle.is_focused(window) {
            cx.emit(BlockEvent::RequestFocus);
        }
    }

    /// Requests navigation to the first reference of this footnote.
    pub(crate) fn on_footnote_backref_mouse_up(
        &mut self,
        _: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.footnote_definition_id() else {
            return;
        };
        cx.stop_propagation();
        cx.emit(BlockEvent::RequestJumpToFootnoteBackref { id });
    }

    /// Extends block text selection while an active drag continues.
    pub(crate) fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_selecting {
            // A stale selecting flag can survive a missed mouse-up. Only extend
            // the selection while the platform still reports an active drag.
            if !event.dragging() {
                self.is_selecting = false;
                cx.notify();
                return;
            }
            self.select_to(self.index_for_mouse_position(event.position), cx);
        }
    }

    /// Focuses the block before activating its task checkbox.
    pub(crate) fn on_task_checkbox_mouse_down(
        &mut self,
        _: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        if !self.focus_handle.is_focused(window) {
            cx.emit(BlockEvent::RequestFocus);
        }
    }

    /// Requests a task checked-state toggle in rendered mode.
    pub(crate) fn on_task_checkbox_mouse_up(
        &mut self,
        _: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.kind().is_task_list_item() || self.is_source_raw_mode() {
            return;
        }

        cx.stop_propagation();
        cx.emit(BlockEvent::ToggleTaskChecked);
    }

    /// Tracks hover over the column append zone.
    pub(crate) fn on_table_append_column_zone_hover(
        &mut self,
        hovered: &bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_table_append_column_hover_part(None, Some(*hovered), None, cx);
    }

    /// Tracks hover over the column append button.
    pub(crate) fn on_table_append_column_button_hover(
        &mut self,
        hovered: &bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_table_append_column_hover_part(None, None, Some(*hovered), cx);
    }

    /// Tracks hover over the row append zone.
    pub(crate) fn on_table_append_row_zone_hover(
        &mut self,
        hovered: &bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_table_append_row_hover_part(None, Some(*hovered), None, cx);
    }

    /// Tracks hover over the row append button.
    pub(crate) fn on_table_append_row_button_hover(
        &mut self,
        hovered: &bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_table_append_row_hover_part(None, None, Some(*hovered), cx);
    }

    /// Tracks hover over the table's column append edge.
    pub(crate) fn on_table_append_column_edge_hover(
        &mut self,
        hovered: &bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_table_append_column_hover_part(Some(*hovered), None, None, cx);
    }

    /// Tracks hover over the table's row append edge.
    pub(crate) fn on_table_append_row_edge_hover(
        &mut self,
        hovered: &bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_table_append_row_hover_part(Some(*hovered), None, None, cx);
    }

    /// Requests another column from the editor for a native table.
    pub(crate) fn on_append_table_column(
        &mut self,
        _: &ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.kind() == BlockKind::Table {
            cx.emit(BlockEvent::RequestAppendTableColumn);
        }
    }

    /// Requests another body row from the editor for a native table.

    /// Toggles this table between the centered column width and wide mode,
    /// where it stretches to the full editor content width. View-only state:
    /// nothing is written back to the document.
    pub(crate) fn on_toggle_table_wide_mode(
        &mut self,
        _: &ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.kind() == BlockKind::Table {
            self.table_wide_mode = !self.table_wide_mode;
            cx.notify();
        }
    }

    /// Requests another body row from the editor for a native table.
    pub(crate) fn on_append_table_row(
        &mut self,
        _: &ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.kind() == BlockKind::Table {
            cx.emit(BlockEvent::RequestAppendTableRow);
        }
    }

    /// Toggles bold formatting on the current inline selection.
    pub(crate) fn on_bold_selection(
        &mut self,
        _: &BoldSelection,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_inline_format(InlineFormat::Bold, cx);
    }

    /// Toggles italic formatting on the current inline selection.
    pub(crate) fn on_italic_selection(
        &mut self,
        _: &ItalicSelection,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_inline_format(InlineFormat::Italic, cx);
    }

    /// Toggles underline formatting on the current inline selection.
    pub(crate) fn on_underline_selection(
        &mut self,
        _: &UnderlineSelection,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_inline_format(InlineFormat::Underline, cx);
    }

    /// Toggles inline-code formatting on the current selection.
    pub(crate) fn on_code_selection(
        &mut self,
        _: &CodeSelection,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_inline_format(InlineFormat::Code, cx);
    }

    /// Requests a following block or a quote/callout break when applicable.
    pub(crate) fn on_exit_code_block(
        &mut self,
        _: &ExitCodeBlock,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let exits_multiline_block = self.is_table_cell() || self.kind().is_multiline_text_block();

        if exits_multiline_block {
            cx.emit(BlockEvent::RequestNewline {
                trailing: InlineTextTree::plain(String::new()),
                source_already_mutated: false,
            });
        } else if self.callout_depth > 0 {
            cx.emit(BlockEvent::RequestCalloutBreak);
        } else if self.quote_depth > 0 {
            cx.emit(BlockEvent::RequestQuoteBreak);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Block;
    use crate::components::{BlockKind, BlockRecord, InlineTextTree, PastedImageSource};
    use crate::i18n::I18nManager;
    use crate::theme::ThemeManager;
    use gpui::{
        AppContext, ClickEvent, ClipboardEntry, ClipboardItem, ExternalPaths, Image, ImageFormat,
        Modifiers, TestAppContext, point, px,
    };
    use std::fs;
    use std::time::Duration;

    fn temp_image_path(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "velotype-paste-image-path-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&root).expect("temp image dir should exist");
        let path = root.join(name);
        fs::write(
            &path,
            b"not a real image; extension is enough for paste routing",
        )
        .expect("temp image should be written");
        path
    }

    fn remove_temp_image(path: &std::path::Path) {
        let _ = path.parent().map(|parent| fs::remove_dir_all(parent));
    }

    #[gpui::test]
    async fn append_column_button_stays_visible_while_crossing_hover_gap(cx: &mut TestAppContext) {
        let block = cx.new(|cx| Block::with_record(cx, BlockRecord::paragraph(String::new())));

        block.update(cx, |block, cx| {
            block.set_table_append_column_hover_part(Some(true), None, None, cx);
            assert!(block.table_append_column_hovered);

            block.set_table_append_column_hover_part(Some(false), None, Some(true), cx);
            assert!(block.table_append_column_hovered);
            assert!(!block.table_append_column_edge_hovered);
            assert!(!block.table_append_column_zone_hovered);
            assert!(block.table_append_column_button_hovered);
            assert!(block.table_append_column_close_task.is_none());
        });
    }

    #[gpui::test]
    async fn copy_button_stays_visible_while_hovering_button(cx: &mut TestAppContext) {
        cx.update(|cx| {
            I18nManager::init(cx);
            ThemeManager::init(cx);
        });
        let (block, cx) = cx.add_window_view(|_window, cx| {
            Block::with_record(
                cx,
                BlockRecord::with_plain_text(
                    BlockKind::CodeBlock { language: None },
                    "fn main() {}",
                ),
            )
        });

        cx.update(|window, cx| {
            block.update(cx, |block, cx| {
                // Hovering the code block reveals the copy button.
                block.on_code_block_hover(&true, window, cx);
                assert!(block.code_block_hovered);
                assert!(!block.code_block_button_hovered);
                assert!(block.code_block_hovered || block.code_block_button_hovered);

                // The pointer moves onto the button: the button blocks the
                // container's hover hitbox, so the container hover drops, but
                // the button's own hover keeps it visible (no flicker).
                block.on_code_block_hover(&false, window, cx);
                block.on_code_block_button_hover(&true, window, cx);
                assert!(!block.code_block_hovered);
                assert!(block.code_block_button_hovered);
                assert!(
                    block.code_block_hovered || block.code_block_button_hovered,
                    "copy button must stay visible while the pointer is on it"
                );

                // The pointer leaves the button: both hovers are gone, so the
                // button unmounts.
                block.on_code_block_button_hover(&false, window, cx);
                assert!(!block.code_block_hovered);
                assert!(!block.code_block_button_hovered);
                assert!(
                    !(block.code_block_hovered || block.code_block_button_hovered),
                    "copy button must unmount once the pointer leaves"
                );
            });
        });
    }

    #[gpui::test]
    async fn copy_button_hover_is_delivered_by_gpui_hit_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            I18nManager::init(cx);
            ThemeManager::init(cx);
        });
        let (block, cx) = cx.add_window_view(|_window, cx| {
            Block::with_record(
                cx,
                BlockRecord::with_plain_text(
                    BlockKind::CodeBlock { language: None },
                    "fn main() {}",
                ),
            )
        });

        // The copy button is docked at top:6 / right:6 with a 24x24 size inside
        // the code-block container. `last_bounds` is the source text region,
        // which is inset from the container edges by the theme's code-block
        // padding, so read that padding to map text bounds back to the
        // container edges the button is anchored to.
        let (pad_x, pad_y) = cx.read(|cx| {
            let theme = cx.global::<ThemeManager>().current_arc();
            (
                theme.dimensions.code_block_padding_x,
                theme.dimensions.code_block_padding_y,
            )
        });

        // First draw: the block renders with the button hidden (the block is
        // not hovered yet). This also populates `last_bounds` from the text
        // layout and registers the container's hover handler.
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();

        // Move the pointer onto the code text (on the container, away from the
        // top-right button corner). gpui's real hit-test hovers the container,
        // which reveals the copy button.
        let text_point = block.read_with(cx, |block, _cx| {
            let bounds = block.last_bounds.expect("code text should render");
            point(
                px(f32::from(bounds.origin.x) + 2.0),
                px(f32::from(bounds.origin.y) + f32::from(bounds.size.height) / 2.0),
            )
        });
        cx.simulate_mouse_move(text_point, None, Modifiers::default());
        cx.run_until_parked();

        block.read_with(cx, |block, _cx| {
            assert!(
                block.code_block_hovered,
                "gpui hit-test should hover the code container over the text"
            );
        });

        // Redraw so the now-visible button is in the element tree with a real
        // hitbox.
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();

        // The button spans [container.right()-30, container.right()-6] x
        // [container.top()+6, container.top()+30], so its center is
        // (container.right()-18, container.top()+18). Map that back through
        // the text bounds and the theme padding.
        let button_center = block.read_with(cx, |block, _cx| {
            let bounds = block.last_bounds.expect("code text should render");
            point(
                px(f32::from(bounds.right()) + pad_x - 18.0),
                px(f32::from(bounds.top()) - pad_y + 18.0),
            )
        });

        // Move the pointer onto the button. Its `block_mouse_except_scroll`
        // drops the container hover while the button's own `on_hover` fires.
        cx.simulate_mouse_move(button_center, None, Modifiers::default());
        cx.run_until_parked();

        block.read_with(cx, |block, _cx| {
            assert!(
                block.code_block_button_hovered,
                "gpui hit-test should deliver on_hover(true) to the button"
            );
            assert!(
                !block.code_block_hovered,
                "the button's block_mouse_except_scroll should drop the container hover"
            );
            assert!(
                block.code_block_hovered || block.code_block_button_hovered,
                "the button must stay visible (no flicker) while hovered"
            );
        });
    }

    #[gpui::test]
    async fn copied_toast_shows_on_copy_and_auto_hides(cx: &mut TestAppContext) {
        cx.update(|cx| {
            I18nManager::init(cx);
            ThemeManager::init(cx);
        });
        let (block, cx) = cx.add_window_view(|_window, cx| {
            Block::with_record(
                cx,
                BlockRecord::with_plain_text(
                    BlockKind::CodeBlock { language: None },
                    "fn main() {}",
                ),
            )
        });

        // Before any copy, the toast is hidden and no timer is pending.
        block.read_with(cx, |block, _cx| {
            assert!(!block.code_block_copied);
            assert!(block.code_block_copy_flash_task.is_none());
        });

        // Clicking the copy button copies the code and flashes the toast.
        cx.update(|window, cx| {
            block.update(cx, |block, cx| {
                block.on_copy_code_block(&ClickEvent::default(), window, cx);
            });
        });

        block.read_with(cx, |block, _cx| {
            assert!(
                block.code_block_copied,
                "copying should show the 'copied!' toast immediately"
            );
            assert!(
                block.code_block_copy_flash_task.is_some(),
                "copying should schedule the auto-hide timer"
            );
        });

        // After the ~1.5s flash duration the toast hides itself and the timer
        // is cleared.
        cx.background_executor
            .advance_clock(Duration::from_millis(1500));
        cx.run_until_parked();

        block.read_with(cx, |block, _cx| {
            assert!(
                !block.code_block_copied,
                "the 'copied!' toast should auto-hide after the flash duration"
            );
            assert!(
                block.code_block_copy_flash_task.is_none(),
                "the auto-hide timer should be cleared once it fires"
            );
        });
    }

    #[test]
    fn paste_image_text_accepts_plain_local_image_path() {
        let path = temp_image_path("copied.png");
        let text = path.to_string_lossy().to_string();
        #[cfg(target_os = "windows")]
        assert!(
            text.contains(':'),
            "test should exercise Windows drive-letter paths"
        );

        let source = Block::pasted_image_source_from_text(&text);

        assert_eq!(source, Some(PastedImageSource::LocalPath(path.clone())));
        remove_temp_image(&path);
    }

    #[test]
    fn paste_image_external_path_uses_existing_local_image_route() {
        let path = temp_image_path("copied.png");
        let item = ClipboardItem {
            entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(
                vec![path.clone()].into(),
            ))],
        };

        assert_eq!(
            Block::pasted_image_sources_from_clipboard(&item),
            Some(vec![PastedImageSource::LocalPath(path.clone())])
        );
        remove_temp_image(&path);
    }

    #[test]
    fn paste_multiple_local_images_is_one_batch() {
        let first = temp_image_path("first.png");
        let second = temp_image_path("second.jpg");
        let item = ClipboardItem {
            entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(
                vec![first.clone(), second.clone()].into(),
            ))],
        };
        assert_eq!(
            Block::pasted_image_sources_from_clipboard(&item),
            Some(vec![
                PastedImageSource::LocalPath(first.clone()),
                PastedImageSource::LocalPath(second.clone()),
            ])
        );
        remove_temp_image(&first);
        remove_temp_image(&second);
    }

    #[test]
    fn paste_multiple_clipboard_bitmaps_is_one_batch() {
        let images = (0..2)
            .map(|id| Image {
                format: ImageFormat::Png,
                bytes: vec![id as u8].into(),
                id,
            })
            .collect::<Vec<_>>();
        let item = ClipboardItem {
            entries: images.iter().cloned().map(ClipboardEntry::Image).collect(),
        };
        assert_eq!(
            Block::pasted_image_sources_from_clipboard(&item),
            Some(
                images
                    .into_iter()
                    .map(PastedImageSource::ClipboardImage)
                    .collect()
            )
        );
    }

    #[test]
    fn paste_image_text_accepts_quoted_local_image_path() {
        let path = temp_image_path("quoted image.png");
        let text = format!("\"{}\"", path.display());

        let source = Block::pasted_image_source_from_text(&text);

        assert_eq!(source, Some(PastedImageSource::LocalPath(path.clone())));
        remove_temp_image(&path);
    }

    #[test]
    fn paste_image_text_accepts_file_url() {
        let path = temp_image_path("url image.png");
        let url = url::Url::from_file_path(&path).expect("temp image path should form file URL");

        let source = Block::pasted_image_source_from_text(url.as_str());

        assert_eq!(source, Some(PastedImageSource::LocalPath(path.clone())));
        remove_temp_image(&path);
    }

    #[test]
    fn paste_image_text_rejects_non_image_path() {
        let path = temp_image_path("notes.txt");
        let text = path.to_string_lossy().to_string();

        let source = Block::pasted_image_source_from_text(&text);

        assert_eq!(source, None);
        remove_temp_image(&path);
    }

    #[gpui::test]
    async fn append_row_button_stays_visible_while_crossing_hover_gap(cx: &mut TestAppContext) {
        let block = cx.new(|cx| Block::with_record(cx, BlockRecord::paragraph(String::new())));

        block.update(cx, |block, cx| {
            block.set_table_append_row_hover_part(Some(true), None, None, cx);
            assert!(block.table_append_row_hovered);

            block.set_table_append_row_hover_part(Some(false), None, Some(true), cx);
            assert!(block.table_append_row_hovered);
            assert!(!block.table_append_row_edge_hovered);
            assert!(!block.table_append_row_zone_hovered);
            assert!(block.table_append_row_button_hovered);
            assert!(block.table_append_row_close_task.is_none());
        });
    }

    #[gpui::test]
    async fn column_edge_hover_reveals_only_column_append_control(cx: &mut TestAppContext) {
        let block = cx.new(|cx| Block::with_record(cx, BlockRecord::paragraph(String::new())));

        block.update(cx, |block, cx| {
            block.set_table_append_column_hover_part(Some(true), None, None, cx);
            assert!(block.table_append_column_edge_hovered);
            assert!(block.table_append_column_hovered);
            assert!(!block.table_append_row_hovered);
            assert!(block.table_append_column_close_task.is_none());
            assert!(block.table_append_row_close_task.is_none());
        });
    }

    #[gpui::test]
    async fn row_edge_hover_reveals_only_row_append_control(cx: &mut TestAppContext) {
        let block = cx.new(|cx| Block::with_record(cx, BlockRecord::paragraph(String::new())));

        block.update(cx, |block, cx| {
            block.set_table_append_row_hover_part(Some(true), None, None, cx);
            assert!(block.table_append_row_edge_hovered);
            assert!(block.table_append_row_hovered);
            assert!(!block.table_append_column_hovered);
            assert!(block.table_append_column_close_task.is_none());
            assert!(block.table_append_row_close_task.is_none());
        });
    }

    #[gpui::test]
    async fn multiline_quote_is_not_treated_as_leaf(cx: &mut TestAppContext) {
        let block = cx.new(|cx| Block::with_record(cx, BlockRecord::paragraph(String::new())));

        block.update(cx, |block, cx| {
            block.record.kind = BlockKind::Quote;
            block.record.set_title(InlineTextTree::plain("first\n"));
            block.sync_edit_mode_from_kind();
            block.sync_render_cache();
            cx.notify();

            assert!(!block.is_leaf_quote());
        });
    }
}
