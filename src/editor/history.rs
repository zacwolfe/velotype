//! Undo history and selection snapshot restoration.

use super::*;

impl Editor {
    /// Returns a collapsed selection at the start of the source document.
    pub(super) fn empty_selection_snapshot() -> UndoSelectionSnapshot {
        UndoSelectionSnapshot {
            range: 0..0,
            reversed: false,
        }
    }

    /// Refreshes the cached selection snapshot only when its inputs changed.
    ///
    /// `render` used to recompute this every frame, and in rendered mode the
    /// computation serializes the whole document (via
    /// `build_source_target_mappings`) just to find the one mapping belonging to
    /// the focused block. With the caret blink repainting ~30x/second that was a
    /// full document serialize per frame while sitting idle.
    pub(super) fn refresh_selection_snapshot_if_stale(&mut self, cx: &App) {
        let key = self.selection_snapshot_key(cx);
        if self.last_selection_snapshot_key.as_ref() == Some(&key) {
            return;
        }
        self.last_selection_snapshot = self.capture_source_selection_snapshot(cx);
        self.last_selection_snapshot_key = Some(key);
    }

    fn selection_snapshot_key(&mut self, cx: &App) -> SelectionSnapshotKey {
        let target = self.current_edit_target_from_state(cx).map(|entity| {
            let block = entity.read(cx);
            (
                entity.entity_id(),
                block.selected_range.clone(),
                block.selection_reversed,
            )
        });
        SelectionSnapshotKey {
            content_fingerprint: self.content_fingerprint_cached(cx),
            target,
            view_mode: self.view_mode,
            cross_block_selection: self.cross_block_selection,
        }
    }

    /// Captures the current selection as source offsets, including its direction.
    pub(super) fn capture_source_selection_snapshot(&self, cx: &App) -> UndoSelectionSnapshot {
        if let Some(snapshot) = self.cross_block_source_selection_snapshot(cx) {
            return snapshot;
        }

        if self.view_mode == ViewMode::Source {
            return self
                .document
                .first_root()
                .map(|block| {
                    let block_ref = block.read(cx);
                    UndoSelectionSnapshot {
                        range: block_ref.selected_range.clone(),
                        reversed: block_ref.selection_reversed,
                    }
                })
                .unwrap_or_else(Self::empty_selection_snapshot);
        }

        // Resolve the target lazily: prefer the current edit target, fall back
        // to the first focusable entity so a focused table cell is still resolved.
        let target = self
            .current_edit_target_from_state(cx)
            .or_else(|| {
                self.first_focusable_entity_id(cx)
                    .and_then(|id| self.focusable_entity_by_id(id))
            });
        let Some(target) = target else {
            return Self::empty_selection_snapshot();
        };

        let (mappings, block_ranges) =
            self.build_source_target_mappings_with_block_ranges(cx);

        // Try exact mapping match first.
        if let Some(mapping) = mappings
            .iter()
            .find(|m| m.entity.entity_id() == target.entity_id())
        {
            let selected_range = target.read(cx).selected_range.clone();
            let content_range = target
                .read(cx)
                .current_range_to_markdown_range(selected_range);
            let max_offset = mapping.content_to_source.len().saturating_sub(1);
            let start = mapping.full_source_range.start
                + mapping.content_to_source[content_range.start.min(max_offset)] as usize;
            let end = mapping.full_source_range.start
                + mapping.content_to_source[content_range.end.min(max_offset)] as usize;

            return UndoSelectionSnapshot {
                range: start..end,
                reversed: target.read(cx).selection_reversed,
            };
        }

        // No exact mapping — resolve via the target's source span from block_ranges.
        let target_id = target.entity_id();
        let selected_range = target.read(cx).selected_range.clone();
        let content_range = target
            .read(cx)
            .current_range_to_markdown_range(selected_range);

        // Table cells are atomic blocks whose content offsets are cell-relative.
        // A partial in-cell selection must translate through the cell's own
        // source span (the same mapping path multi-cell / cross-block
        // selections use), never by clamping to the containing table's span.
        if target.read(cx).is_table_cell() {
            if let Some(mapping) =
                mappings.iter().find(|m| m.entity.entity_id() == target_id)
            {
                let max_offset = mapping.content_to_source.len().saturating_sub(1);
                let start = mapping.full_source_range.start
                    + mapping.content_to_source[content_range.start.min(max_offset)] as usize;
                let end = mapping.full_source_range.start
                    + mapping.content_to_source[content_range.end.min(max_offset)] as usize;

                return UndoSelectionSnapshot {
                    range: start..end,
                    reversed: target.read(cx).selection_reversed,
                };
            }
        }

        if let Some(span) = block_ranges.get(&target_id) {
            // Clamp the mapped content range to the block's source span.
            let start = span.start.saturating_add(content_range.start);
            let end = span.start.saturating_add(content_range.end);
            let start = start.min(span.end);
            let end = end.min(span.end);

            return UndoSelectionSnapshot {
                range: start..end,
                reversed: target.read(cx).selection_reversed,
            };
        }

        // No block span and no exact mapping — try to find a non-empty mapping
        // whose full_source_range strictly contains the target's span start.
        // Since we have no block_ranges entry, use the content_range.start as a
        // proxy anchor (though it is block-relative, not document-relative).
        // This path is unlikely to find a match, but the structure is here.
        // Table cells are atomic blocks with cell-relative content offsets: a
        // cell without its own mapping must not be anchored through a
        // block-relative proxy (which would fabricate a span outside the
        // cell's own source range), so give up instead of clamping to the
        // containing table's bounds.
        if target.read(cx).is_table_cell() {
            return Self::empty_selection_snapshot();
        }
        let target_anchor = content_range.start;
        let best = mappings
            .iter()
            .filter(|m| !m.full_source_range.is_empty())
            .filter(|m| m.full_source_range.start < target_anchor && target_anchor < m.full_source_range.end)
            .min_by_key(|m| m.full_source_range.len());

        if let Some(mapping) = best {
            let max_offset = mapping.content_to_source.len().saturating_sub(1);
            let start = mapping.full_source_range.start
                + mapping.content_to_source[content_range.start.min(max_offset)] as usize;
            let end = mapping.full_source_range.start
                + mapping.content_to_source[content_range.end.min(max_offset)] as usize;

            return UndoSelectionSnapshot {
                range: start..end,
                reversed: target.read(cx).selection_reversed,
            };
        }

        Self::empty_selection_snapshot()
    }

    /// Captures document source and selection at the current instant.
    pub(super) fn capture_history_entry(&self, kind: UndoCaptureKind, cx: &App) -> HistoryEntry {
        HistoryEntry {
            source_text: self.current_document_source(cx),
            selection: self.capture_source_selection_snapshot(cx),
            timestamp: Instant::now(),
            kind,
        }
    }

    /// Captures the last stable source and selection before an edit changes them.
    pub(super) fn capture_stable_history_entry(&self, kind: UndoCaptureKind) -> HistoryEntry {
        HistoryEntry {
            source_text: self.last_stable_source_text.clone(),
            selection: self.last_selection_snapshot.clone(),
            timestamp: Instant::now(),
            kind,
        }
    }

    /// Stages the current document for undo unless a capture or restore is underway.
    pub(super) fn prepare_undo_capture(&mut self, kind: UndoCaptureKind, cx: &mut Context<Self>) {
        if self.history_restore_in_progress || self.pending_undo_capture.is_some() {
            return;
        }
        self.pending_undo_capture = Some(PendingUndoCapture {
            snapshot: self.capture_history_entry(kind, cx),
        });
    }

    /// Stages the last stable document for edits already applied to live blocks.
    pub(super) fn prepare_undo_capture_from_stable_snapshot(&mut self, kind: UndoCaptureKind) {
        if self.history_restore_in_progress || self.pending_undo_capture.is_some() {
            return;
        }
        self.pending_undo_capture = Some(PendingUndoCapture {
            snapshot: self.capture_stable_history_entry(kind),
        });
    }

    /// Refreshes the source and selection used by later stable-snapshot captures.
    pub(super) fn refresh_stable_document_snapshot(&mut self, cx: &App) {
        self.bump_document_revision();
        self.last_selection_snapshot = self.capture_source_selection_snapshot(cx);
        self.last_selection_snapshot_key = None;
        self.last_stable_source_text = self.current_document_source(cx);
    }

    /// Commits a changed capture, coalescing nearby text edits and invalidating redo.
    pub(super) fn finalize_pending_undo_capture(&mut self, cx: &mut Context<Self>) {
        // Replace All keeps one pending capture for the whole batch and
        // finalizes it once at the end, so per-block Changed events must not
        // close it early.
        if self.search_replace_batch_in_progress {
            return;
        }
        if self.history_restore_in_progress {
            self.pending_undo_capture = None;
            return;
        }

        // Refresh once up front and reuse the materialized value below;
        // `last_stable_source_text` is exactly the refreshed
        // `current_document_source`, so no second serialization is needed.
        self.refresh_stable_document_snapshot(cx);

        if let Some(pending) = self.pending_undo_capture.take() {
            if self.last_stable_source_text != pending.snapshot.source_text {
                // A fresh edit invalidates any forward history available for redo.
                self.redo_history.clear();

                let should_merge = matches!(
                    pending.snapshot.kind,
                    UndoCaptureKind::CoalescibleText
                ) && self.undo_history.last().is_some_and(|entry| {
                    matches!(entry.kind, UndoCaptureKind::CoalescibleText)
                        && pending
                            .snapshot
                            .timestamp
                            .saturating_duration_since(entry.timestamp)
                            <= Self::HISTORY_COALESCE_WINDOW
                });
                if !should_merge {
                    self.undo_history.push(pending.snapshot);
                    if self.undo_history.len() > Self::HISTORY_LIMIT {
                        let overflow = self.undo_history.len() - Self::HISTORY_LIMIT;
                        self.undo_history.drain(0..overflow);
                    }
                }
            }
        }

        // The dirty flag is derived from the refreshed snapshot, so the
        // baseline sync runs exactly once per finalize.
        self.sync_dirty_state_with_baseline(cx);
    }

    /// Derives `document_dirty` by comparing the refreshed
    /// `last_stable_source_text` against the canonical clean baseline. A
    /// `None` baseline (untitled or unknown) never demotes the dirty flag.
    pub(super) fn sync_dirty_state_with_baseline(&mut self, cx: &mut Context<Self>) {
        let Some(baseline) = self.clean_baseline_text.as_deref() else {
            return;
        };
        let dirty = self.last_stable_source_text != baseline;
        self.set_document_dirty(dirty, cx);
    }

    /// Restores a source-based selection in the active view mode.
    ///
    /// Rendered mode falls back to the nearest representable caret when no exact mapping exists.
    /// Source mode clips restored offsets to valid UTF-8 boundaries in the
    /// current source block.
    pub(super) fn apply_selection_snapshot_in_current_mode(
        &mut self,
        snapshot: &UndoSelectionSnapshot,
        cx: &mut Context<Self>,
    ) {
        match self.view_mode {
            ViewMode::Source => {
                let Some(block) = self.document.first_root().cloned() else {
                    return;
                };
                let selected_range = crate::text_offsets::normalize_utf8_range(
                    block.read(cx).display_text(),
                    snapshot.range.clone(),
                );
                block.update(cx, move |block, cx| {
                    block.selected_range = selected_range.clone();
                    block.selection_reversed = snapshot.reversed;
                    block.marked_range = None;
                    block.vertical_motion_x = None;
                    block.cursor_blink_epoch = Instant::now();
                    cx.notify();
                });
                self.pending_focus = Some(block.entity_id());
                self.active_entity_id = Some(block.entity_id());
            }
            ViewMode::Rendered => {
                if self.apply_cross_block_selection_snapshot_if_possible(snapshot, cx) {
                    return;
                }

                let mappings = self.build_source_target_mappings(cx);
                let exact_mapping = mappings.iter().find(|mapping| {
                    let contains_start = Self::source_range_contains(
                        &mapping.full_source_range,
                        snapshot.range.start,
                    );
                    let contains_end =
                        Self::source_range_contains(&mapping.full_source_range, snapshot.range.end);
                    if !contains_start || !contains_end {
                        return false;
                    }
                    let local_start = snapshot
                        .range
                        .start
                        .saturating_sub(mapping.full_source_range.start);
                    let local_end = snapshot
                        .range
                        .end
                        .saturating_sub(mapping.full_source_range.start);
                    let content_start = mapping.source_to_content
                        [local_start.min(mapping.source_to_content.len().saturating_sub(1))]
                        as usize;
                    let content_end = mapping.source_to_content
                        [local_end.min(mapping.source_to_content.len().saturating_sub(1))]
                        as usize;
                    let max_content = mapping.content_to_source.len().saturating_sub(1);
                    mapping.content_to_source[content_start.min(max_content)] as usize
                        == local_start
                        && mapping.content_to_source[content_end.min(max_content)] as usize
                            == local_end
                });

                if let Some(mapping) = exact_mapping {
                    let local_start = snapshot.range.start - mapping.full_source_range.start;
                    let local_end = snapshot.range.end - mapping.full_source_range.start;
                    let content_start = mapping.source_to_content[local_start] as usize;
                    let content_end = mapping.source_to_content[local_end] as usize;
                    let selected_range = mapping
                        .entity
                        .read(cx)
                        .markdown_range_to_current_range(content_start..content_end);
                    mapping.entity.update(cx, move |block, cx| {
                        block.selected_range = selected_range.clone();
                        block.selection_reversed = snapshot.reversed;
                        block.marked_range = None;
                        block.vertical_motion_x = None;
                        block.cursor_blink_epoch = Instant::now();
                        cx.notify();
                    });
                    self.pending_focus = Some(mapping.entity.entity_id());
                    self.active_entity_id = Some(mapping.entity.entity_id());
                    return;
                }

                let caret_offset = snapshot.range.end;
                let best = mappings
                    .iter()
                    .filter(|mapping| {
                        let range = &mapping.full_source_range;
                        range.end > range.start
                            && range.start <= caret_offset
                            && caret_offset <= range.end
                    })
                    .min_by_key(|mapping| mapping.full_source_range.len())
                    .or_else(|| {
                        mappings.iter().min_by_key(|mapping| {
                            Self::source_offset_distance(&mapping.full_source_range, caret_offset)
                        })
                    });
                let Some(mapping) = best else {
                    self.pending_focus = self.first_focusable_entity_id(cx);
                    self.active_entity_id = self.pending_focus;
                    return;
                };
                let local_start = if snapshot.range.start <= mapping.full_source_range.start {
                    0
                } else if snapshot.range.start >= mapping.full_source_range.end {
                    mapping.full_source_range.len()
                } else {
                    snapshot.range.start - mapping.full_source_range.start
                };
                let local_end = if caret_offset <= mapping.full_source_range.start {
                    0
                } else if caret_offset >= mapping.full_source_range.end {
                    mapping.full_source_range.len()
                } else {
                    caret_offset - mapping.full_source_range.start
                };
                let max_content = mapping.source_to_content.len().saturating_sub(1);
                let content_start =
                    mapping.source_to_content[local_start.min(max_content)] as usize;
                let content_end = mapping.source_to_content[local_end.min(max_content)] as usize;
                let current_range = mapping
                    .entity
                    .read(cx)
                    .markdown_range_to_current_range(content_start..content_end);
                if current_range.start < current_range.end {
                    mapping.entity.update(cx, move |block, cx| {
                        block.selected_range = current_range.clone();
                        block.selection_reversed = snapshot.reversed;
                        block.marked_range = None;
                        block.vertical_motion_x = None;
                        block.cursor_blink_epoch = Instant::now();
                        cx.notify();
                    });
                } else {
                    let current_offset = mapping
                        .entity
                        .read(cx)
                        .markdown_offset_to_current_offset(content_end);
                    mapping.entity.update(cx, move |block, cx| {
                        block.assign_collapsed_selection_offset(
                            current_offset,
                            crate::components::CollapsedCaretAffinity::Default,
                            None,
                        );
                        block.selection_reversed = snapshot.reversed;
                        block.marked_range = None;
                        block.cursor_blink_epoch = Instant::now();
                        cx.notify();
                    });
                }
                self.pending_focus = Some(mapping.entity.entity_id());
                self.active_entity_id = Some(mapping.entity.entity_id());
            }
        }
    }

    /// Tests membership in a source range, including its end boundary.
    pub(super) fn source_range_contains(range: &std::ops::Range<usize>, offset: usize) -> bool {
        if range.start == range.end {
            offset == range.start
        } else {
            offset >= range.start && offset <= range.end
        }
    }

    /// Returns an offset's distance from an inclusive source range.
    pub(super) fn source_offset_distance(range: &std::ops::Range<usize>, offset: usize) -> usize {
        if Self::source_range_contains(range, offset) {
            0
        } else if offset < range.start {
            range.start - offset
        } else {
            offset.saturating_sub(range.end)
        }
    }

    /// Rebuilds the active view from an entry and restores its selection and scroll target.
    pub(super) fn restore_history_entry(&mut self, entry: &HistoryEntry, cx: &mut Context<Self>) {
        match self.view_mode {
            ViewMode::Rendered => {
                let mut roots = Self::build_root_blocks_from_markdown(cx, &entry.source_text);
                if roots.is_empty() {
                    roots.push(Self::new_block(cx, BlockRecord::paragraph(String::new())));
                }
                self.document.replace_roots(roots, cx);
                self.rebuild_table_runtimes(cx);
                self.rebuild_image_runtimes(cx);
            }
            ViewMode::Source => {
                let block = Self::new_block(cx, BlockRecord::paragraph(entry.source_text.clone()));
                block.update(cx, |block, _cx| block.set_source_document_mode());
                self.document.replace_roots(vec![block], cx);
                self.table_cells.clear();
            }
        }

        self.apply_selection_snapshot_in_current_mode(&entry.selection, cx);
        self.scroll_recheck_attempts = 0;
        self.pending_scroll_active_block_into_view = true;
        self.pending_scroll_recheck_after_layout = true;
        self.last_scroll_viewport_size = None;
        self.refresh_stable_document_snapshot(cx);
    }

    /// Reparses rendered quotes while preserving the source-based selection.
    pub(super) fn normalize_rendered_quote_structure(&mut self, cx: &mut Context<Self>) {
        if self.view_mode != ViewMode::Rendered {
            return;
        }

        let selection_snapshot = self.capture_source_selection_snapshot(cx);
        let source = self.document.markdown_text(cx);
        let mut roots = Self::build_root_blocks_from_markdown(cx, &source);
        if roots.is_empty() {
            roots.push(Self::new_block(cx, BlockRecord::paragraph(String::new())));
        }
        self.document.replace_roots(roots, cx);
        self.bump_document_revision();
        self.rebuild_table_runtimes(cx);
        self.rebuild_image_runtimes(cx);
        self.apply_selection_snapshot_in_current_mode(&selection_snapshot, cx);
        self.scroll_recheck_attempts = 0;
        self.pending_scroll_active_block_into_view = true;
        self.pending_scroll_recheck_after_layout = true;
        self.last_scroll_viewport_size = None;
    }

    /// Restores the preceding document state and pushes the current one onto redo.
    pub(super) fn undo_document(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.undo_history.pop() else {
            return;
        };

        // Snapshot the current document so redo can step forward to it.
        let current = self.capture_history_entry(UndoCaptureKind::NonCoalescible, cx);
        self.pending_undo_capture = None;
        self.history_restore_in_progress = true;
        self.clear_cross_block_selection(cx);
        self.restore_history_entry(&entry, cx);
        self.history_restore_in_progress = false;
        self.redo_history.push(current);
        self.sync_dirty_state_with_baseline(cx);
        self.sync_table_axis_visuals(cx);
        self.dismiss_contextual_overlays(cx);
        cx.notify();
    }

    /// Restores the next document state and pushes the current one onto undo.
    pub(super) fn redo_document(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.redo_history.pop() else {
            return;
        };

        // Snapshot the current document so undo can step back to it again.
        let current = self.capture_history_entry(UndoCaptureKind::NonCoalescible, cx);
        self.pending_undo_capture = None;
        self.history_restore_in_progress = true;
        self.clear_cross_block_selection(cx);
        self.restore_history_entry(&entry, cx);
        self.history_restore_in_progress = false;
        self.undo_history.push(current);
        self.sync_dirty_state_with_baseline(cx);
        self.sync_table_axis_visuals(cx);
        self.dismiss_contextual_overlays(cx);
        cx.notify();
    }

}
