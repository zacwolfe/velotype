//! Viewport anchoring across rendered/source view-mode switches.
//!
//! The two view modes lay the document out completely differently: rendered
//! mode has one block per semantic element, source mode is a single raw block.
//! A raw pixel scroll offset therefore means nothing after a switch. Instead we
//! anchor on the SOURCE byte offset of the text at the top of the viewport, a
//! coordinate both modes share, and restore the viewport to that offset once the
//! new layout has been measured.

use std::ops::Range;

use gpui::*;

use super::{Editor, HashMap, SourceTargetMapping, ViewMode};
use crate::components::Block;

/// A viewport position expressed in the coordinates both view modes share: the
/// canonical Markdown line at the top of the viewport, plus how many pixels of
/// that line's top were scrolled above the viewport.
///
/// The clip matters because rendered mode parks an outline-jumped heading
/// `ScrollAlign::Top`'s padding below the viewport top. The line that actually
/// crosses the viewport top is then the tail of the previous paragraph, and
/// anchoring only its start would shift the whole document down by the clipped
/// amount on every switch. Carrying the clip keeps that line where it was and
/// leaves the heading at the same height.
#[derive(Clone, Copy, Debug)]
pub(super) struct ViewportAnchor {
    pub(super) source_offset: usize,
    pub(super) clip: Pixels,
}

impl ViewportAnchor {
    fn new(source_offset: usize, clip: Pixels) -> Self {
        Self {
            source_offset,
            clip: clip.max(px(0.0)),
        }
    }
}

/// Byte ranges of each hard-line (`\n`-separated) segment of `text`.
///
/// Mirrors `components::block::element::hard_line_ranges`. The editor cannot
/// reach that module (it is private to the block component), and a `WrappedLine`
/// is produced per hard line, so index `i` here corresponds to line `i`.
/// Shared with the editor tests so regression tests can compute caret rows
/// with the exact same arithmetic `outgoing_view_frames_caret` uses.
pub(super) fn hard_line_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0;
    for (idx, _) in text.match_indices('\n') {
        ranges.push(start..idx);
        start = idx + 1;
    }
    ranges.push(start..text.len());
    ranges
}

/// Index of the hard line containing `offset`.
pub(super) fn line_index_for_offset(ranges: &[Range<usize>], offset: usize) -> usize {
    let clamped = offset.min(ranges.last().map(|range| range.end).unwrap_or(0));
    for (index, range) in ranges.iter().enumerate() {
        if clamped <= range.end {
            return index;
        }
    }
    ranges.len().saturating_sub(1)
}

/// Index of the soft-wrapped visual row inside `line` that owns `offset`,
/// with upstream affinity (matching how the caret is painted): the first row
/// whose end offset is at or past `offset`. Never panics on short/empty
/// offset vectors.
pub(super) fn wrapped_row_index_for_offset(line: &WrappedLine, offset: usize) -> usize {
    let mut offsets: Vec<usize> = vec![0];
    for boundary in line.wrap_boundaries() {
        if let Some(glyph) = line
            .unwrapped_layout
            .runs
            .get(boundary.run_ix)
            .and_then(|run| run.glyphs.get(boundary.glyph_ix))
        {
            offsets.push(glyph.index);
        }
    }
    offsets.push(line.len());
    offsets.dedup();

    let clamped = offset.min(line.len());
    for row_idx in 0..offsets.len().saturating_sub(1) {
        if clamped <= offsets[row_idx + 1] {
            return row_idx;
        }
    }
    offsets.len().saturating_sub(2)
}

/// Height of the lines above `line_idx`.
pub(super) fn wrapped_line_top(lines: &[WrappedLine], line_height: Pixels, line_idx: usize) -> Pixels {
    lines.iter().take(line_idx).fold(px(0.0), |height, line| {
        height + line.size(line_height).height
    })
}

/// Index of the wrapped line covering `relative_y` within a block's layout.
fn wrapped_line_index_for_y(
    lines: &[WrappedLine],
    line_height: Pixels,
    relative_y: Pixels,
) -> Option<usize> {
    if lines.is_empty() {
        return None;
    }

    let mut top = px(0.0);
    for (index, line) in lines.iter().enumerate() {
        let height = line.size(line_height).height;
        if relative_y < top + height || index + 1 == lines.len() {
            return Some(index);
        }
        top += height;
    }

    Some(lines.len() - 1)
}

impl Editor {
    /// Whether the outgoing view is framing the caret, computed BEFORE a
    /// view-mode toggle swaps the roots (the outgoing tree is the only place
    /// the caret's outgoing geometry exists). True when ANY of:
    /// 1. the caret's outgoing focus row *intersects* the outgoing viewport
    ///    (any positive vertical overlap; a row clipped at an edge still
    ///    frames, only a row entirely above or below the viewport does not),
    /// 2. a strict ancestor container of the caret (a table, callout, list
    ///    item, or quote that transitively owns it) intersects the viewport —
    ///    the latter keeps a caret parked far down a tall table whose top the
    ///    viewport frames eligible for the post-toggle reveal, or
    /// 3. the outgoing edit target is a table cell (see
    ///    `outgoing_edit_target_is_table_cell`).
    /// A culled or never-painted caret block contributes no row geometry, and
    /// a caret parked entirely outside the outgoing view in an unrelated block
    /// leaves the preserved viewport anchor untouched. The result feeds
    /// `pending_caret_visibility_force` so the deferred pass only scrolls
    /// when the outgoing view actually framed the caret.
    pub(super) fn outgoing_view_frames_caret(&self, cx: &App) -> bool {
        let Some(caret_entity_id) = self.current_edit_target_entity_id_from_state(cx) else {
            return false;
        };
        let Some(caret_entity) = self.focusable_entity_by_id(caret_entity_id) else {
            return false;
        };
        let viewport = self.scroll_handle.bounds();

        // Disjunct 1: the caret's focus row intersects the outgoing viewport.
        // Compute the row exactly the way `apply_caret_visibility_check` does:
        // `last_bounds` + `last_layout` + hard-line ranges + wrapped-row index,
        // using the head offset implied by the block's selection. A culled or
        // never-painted block carries no `last_bounds`/`last_layout`, so this
        // disjunct is false.
        {
            let block = caret_entity.read(cx);
            if let (Some(bounds), Some(lines)) = (block.last_bounds, block.last_layout.as_ref()) {
                let text = block.display_text();
                let ranges = hard_line_ranges(&text);
                let selected = block.selected_range.clone();
                let head = if block.selection_reversed {
                    selected.start
                } else {
                    selected.end
                };
                let line_index = line_index_for_offset(&ranges, head);
                if let Some(line) = lines.get(line_index) {
                    let line_height = block.last_line_height;
                    let line_top = wrapped_line_top(lines, line_height, line_index);
                    let line_start = ranges.get(line_index).map(|range| range.start).unwrap_or(0);
                    let offset_in_line = head.saturating_sub(line_start).min(line.len());
                    let row_index = wrapped_row_index_for_offset(line, offset_in_line);
                    let row_top = bounds.top() + line_top + line_height * row_index as f32;
                    let row_bottom = row_top + line_height;
                    // Any positive vertical overlap frames the row: a row
                    // clipped at the viewport's top or bottom edge still
                    // frames the caret, so the post-toggle reveal stays armed.
                    // Only a row entirely above or below the viewport does not.
                    if row_bottom > viewport.top() && row_top < viewport.bottom() {
                        return true;
                    }
                }
            }
        }

        // Disjunct 2: a strict ancestor container of the caret intersects the
        // viewport. Walk the same chain `caret_container_source_spans` uses
        // (children plus table-runtime header/rows), excluding the caret entity
        // itself, and test each owning container's painted bounds.
        fn any_painted_descendant_in_view(
            block: &Block,
            caret_entity_id: EntityId,
            cx: &App,
            viewport: &Bounds<Pixels>,
        ) -> bool {
            if let Some(bounds) = block.last_bounds {
                if bounds.intersects(viewport) {
                    return true;
                }
            }
            for child in &block.children.clone() {
                if child.entity_id() != caret_entity_id
                    && any_painted_descendant_in_view(&child.read(cx), caret_entity_id, cx, viewport)
                {
                    return true;
                }
            }
            if let Some(runtime) = block.table_runtime.clone() {
                for cell in runtime.header.iter().chain(runtime.rows.iter().flatten()) {
                    if cell.entity_id() != caret_entity_id
                        && any_painted_descendant_in_view(
                            &cell.read(cx),
                            caret_entity_id,
                            cx,
                            viewport,
                        )
                    {
                        return true;
                    }
                }
            }
            false
        }
        fn walk(
            block: &Entity<Block>,
            caret_entity_id: EntityId,
            cx: &App,
            framed: &mut bool,
            viewport: Bounds<Pixels>,
        ) -> bool {
            let block_id = block.entity_id();
            let mut owns_caret = block_id == caret_entity_id;
            for child in &block.read(cx).children.clone() {
                if walk(child, caret_entity_id, cx, framed, viewport) {
                    owns_caret = true;
                }
            }
            if let Some(runtime) = block.read(cx).table_runtime.clone() {
                for cell in &runtime.header {
                    if cell.entity_id() != block_id
                        && walk(cell, caret_entity_id, cx, framed, viewport)
                    {
                        owns_caret = true;
                    }
                }
                for row in &runtime.rows {
                    for cell in row {
                        if cell.entity_id() != block_id
                            && walk(cell, caret_entity_id, cx, framed, viewport)
                        {
                            owns_caret = true;
                        }
                    }
                }
            }
            if owns_caret && block_id != caret_entity_id {
                let block = block.read(cx);
                match block.last_bounds {
                    Some(bounds) => {
                        if bounds.intersects(&viewport) {
                            *framed = true;
                        }
                    }
                    // A container that never paints its own bounds (a table
                    // root, whose cells do the painting) is framed when any of
                    // its other painted descendants is: the caret's own region
                    // is then what the viewport shows.
                    None => {
                        if any_painted_descendant_in_view(&block, caret_entity_id, cx, &viewport)
                        {
                            *framed = true;
                        }
                    }
                }
            }
            owns_caret
        }
        let mut framed = false;
        for root in self.document.root_blocks() {
            walk(root, caret_entity_id, cx, &mut framed, viewport);
        }
        framed
    }

    /// Whether the outgoing edit target is a native table cell, computed
    /// BEFORE a view-mode toggle swaps the roots (the outgoing tree is the
    /// only place the target's identity exists). A table cell is a small
    /// atomic framed region: its selection must stay visible across the
    /// toggle even when the cell (and its table) were scrolled completely
    /// out of the outgoing viewport, so this disjunct feeds
    /// `pending_caret_visibility_force` alongside the outgoing framing check.
    pub(super) fn outgoing_edit_target_is_table_cell(&self, cx: &App) -> bool {
        let Some(caret_entity_id) = self.current_edit_target_entity_id_from_state(cx) else {
            return false;
        };
        let Some(caret_entity) = self.focusable_entity_by_id(caret_entity_id) else {
            return false;
        };
        caret_entity.read(cx).is_table_cell()
    }

    /// Whether `entity_id`'s row (or block, when not windowed) painted in the
    /// previous frame, and so whether its cached `last_bounds` reflect the
    /// current scroll offset.
    fn painted_in_previous_frame(&self, entity_id: EntityId) -> bool {
        let Some(visible_index) = self
            .document
            .visible_index_for_entity_id(entity_id)
            .or_else(|| {
                self.table_cell_binding(entity_id).and_then(|binding| {
                    self.document
                        .visible_index_for_entity_id(binding.table_block.entity_id())
                })
            })
        else {
            // Not a windowed row (so never culled); its bounds are as fresh as
            // its last paint.
            return true;
        };
        self.prev_painted_visible
            .iter()
            .any(|&(start, end)| visible_index >= start && visible_index < end)
    }

    /// Hard line (index, character offset) at `relative_y` below the block's
    /// laid-out top.
    fn block_line_at_relative_y(block: &Block, relative_y: Pixels) -> Option<(usize, usize)> {
        let lines = block.last_layout.as_ref()?;
        let line_index = wrapped_line_index_for_y(lines, block.last_line_height, relative_y)?;
        let ranges = hard_line_ranges(block.display_text());
        ranges
            .get(line_index)
            .map(|range| (line_index, range.start))
    }

    /// Maps a visible-text character offset in `mapping`'s block to a canonical
    /// source byte offset.
    fn source_offset_for_mapping_char(
        mapping: &SourceTargetMapping,
        char_offset: usize,
        cx: &App,
    ) -> usize {
        let block = mapping.entity.read(cx);
        let visible_len = block.visible_len();
        if char_offset == 0 {
            return mapping.full_source_range.start;
        }
        if char_offset >= visible_len {
            return mapping.full_source_range.end;
        }
        let markdown_offset = block
            .current_range_to_markdown_range(char_offset..char_offset)
            .start;
        let max_content = mapping.content_to_source.len().saturating_sub(1);
        mapping.full_source_range.start
            + mapping.content_to_source[markdown_offset.min(max_content)] as usize
    }

    /// Canonical Markdown byte offset of the text currently at the top of the
    /// viewport, clamped to the document's source length.
    /// Test-only: its callers are editor unit tests, so the binary build elides it.
    #[cfg(test)]
    pub(super) fn top_of_viewport_source_offset(&self, cx: &App) -> usize {
        self.top_of_viewport_anchor(cx).source_offset
    }

    /// The line crossing the top of the viewport plus how much of it is above
    /// the viewport. This is the coordinate that survives a view-mode relayout.
    pub(super) fn top_of_viewport_anchor(&self, cx: &App) -> ViewportAnchor {
        let viewport_top = self.scroll_handle.bounds().top();

        match self.view_mode {
            ViewMode::Source => {
                let Some(block) = self.document.first_root() else {
                    return ViewportAnchor::new(0, px(0.0));
                };
                let block = block.read(cx);
                let Some(bounds) = block.last_bounds else {
                    return ViewportAnchor::new(0, px(0.0));
                };
                if viewport_top <= bounds.top() {
                    return ViewportAnchor::new(0, px(0.0));
                }
                let source_len = block.display_text().len();
                let relative_y = viewport_top - bounds.top();
                let Some((line_index, char_offset)) =
                    Self::block_line_at_relative_y(block, relative_y)
                else {
                    return ViewportAnchor::new(0, px(0.0));
                };
                let line_top = block
                    .last_layout
                    .as_ref()
                    .map(|lines| wrapped_line_top(lines, block.last_line_height, line_index))
                    .unwrap_or(px(0.0));
                let clip = viewport_top - (bounds.top() + line_top);
                ViewportAnchor::new(char_offset.min(source_len), clip)
            }
            ViewMode::Rendered => {
                let source_len = self.current_document_source(cx).len();
                // The block painted at the viewport top, or the first one whose
                // top sits below it (the viewport top is then in the gap above
                // that block, so its first line is the nearest content).
                let mut anchor: Option<(EntityId, usize, Pixels)> = None;
                for visible in self.document.visible_blocks() {
                    // A windowed row that was culled keeps the `last_bounds`
                    // it had when it last painted, which can be from a
                    // completely different scroll offset. Trusting those made
                    // the first block of the document "win" the search after
                    // an outline jump, because its stale bounds still straddled
                    // the viewport top. Only rows painted in the previous frame
                    // are on screen now, so only they can anchor the viewport.
                    if !self.painted_in_previous_frame(visible.entity.entity_id()) {
                        continue;
                    }
                    let block = visible.entity.read(cx);
                    let Some(bounds) = block.last_bounds else {
                        continue;
                    };
                    if viewport_top < bounds.top() {
                        // The viewport top is in the gap above this block:
                        // nothing of it is clipped.
                        anchor = Some((visible.entity.entity_id(), 0, px(0.0)));
                        break;
                    }
                    if viewport_top <= bounds.bottom() {
                        let relative_y = viewport_top - bounds.top();
                        let Some((line_index, char_offset)) =
                            Self::block_line_at_relative_y(block, relative_y)
                        else {
                            anchor = Some((visible.entity.entity_id(), 0, px(0.0)));
                            break;
                        };
                        let line_top = block
                            .last_layout
                            .as_ref()
                            .map(|lines| {
                                wrapped_line_top(lines, block.last_line_height, line_index)
                            })
                            .unwrap_or(px(0.0));
                        let clip = viewport_top - (bounds.top() + line_top);
                        anchor = Some((visible.entity.entity_id(), char_offset, clip));
                        break;
                    }
                }

                let Some((entity_id, char_offset, clip)) = anchor else {
                    return ViewportAnchor::new(0, px(0.0));
                };
                let (mappings, block_ranges) =
                    self.build_source_target_mappings_with_block_ranges(cx);
                let source_offset = if let Some(mapping) = mappings
                    .iter()
                    .find(|mapping| mapping.entity.entity_id() == entity_id)
                {
                    Self::source_offset_for_mapping_char(mapping, char_offset, cx).min(source_len)
                } else {
                    // Atomic blocks (tables, images) carry no text mapping; their
                    // whole source span starts here.
                    block_ranges
                        .get(&entity_id)
                        .map(|range| range.start)
                        .unwrap_or(0)
                        .min(source_len)
                };
                ViewportAnchor::new(source_offset, clip)
            }
        }
    }

    /// Queues a viewport restore that puts `anchor`'s line (with the same
    /// amount clipped above the top) back at the top of the viewport once the
    /// new layout has been measured.
    pub(super) fn restore_viewport_anchor(
        &mut self,
        anchor: ViewportAnchor,
        cx: &mut Context<Self>,
    ) {
        // A fresh restore gets a fresh convergence budget. Without this reset
        // the counter only ever grows, so after four switches every later
        // restore force-settles on its first pass and rendered-mode estimated
        // heights above the target leave the anchor short of where it was.
        self.pending_viewport_restore_passes = 0;
        self.pending_viewport_restore = Some(anchor);
        self.schedule_scroll_recheck(cx);
        cx.notify();
    }

    /// Applies a queued viewport restore once the new mode's blocks have been
    /// measured. Called from `render` after the caret-scroll pass so this pass
    /// has the final say on the offset.
    pub(super) fn apply_pending_viewport_restore(&mut self, cx: &mut Context<Self>) {
        // Drain a deferred caret-visibility pass armed by a converged restore.
        // Running it here (one frame after the restore settled) means it reads
        // post-restore, post-layout `last_bounds`.
        if let Some(anchor_offset) = self.pending_caret_visibility_anchor_offset.take() {
            let force = std::mem::take(&mut self.pending_caret_visibility_force);
            self.apply_caret_visibility_check(anchor_offset, force, cx);
        }

        let Some(anchor) = self.pending_viewport_restore else {
            return;
        };

        // A queued caret scroll runs first and may move the viewport. Let it
        // settle before anchoring, then take over.
        if self.pending_scroll_active_block_into_view || self.scrollbar_drag.is_some() {
            self.schedule_scroll_recheck(cx);
            return;
        }

        let Some(desired_y) = self.scroll_offset_for_anchor(anchor, cx) else {
            // The target block has not painted its layout yet.
            self.schedule_scroll_recheck(cx);
            return;
        };

        // Rendered-mode blocks above the target may still carry estimated
        // heights on the first pass; measuring them shifts the target after we
        // scroll. Keep the anchor queued until the computed offset stops
        // moving, so the heading lands exactly where it was rather than a few
        // hundred pixels off.
        let settled = (desired_y - self.scroll_handle.offset().y).abs() <= px(1.0)
            || self.pending_viewport_restore_passes >= 4;
        self.pending_viewport_restore_passes =
            self.pending_viewport_restore_passes.saturating_add(1);
        if settled {
            self.pending_viewport_restore = None;
        } else {
            self.schedule_scroll_recheck(cx);
        }
        self.set_vertical_scroll_offset(desired_y, cx);
        if settled {
            // The restore has converged and its offset is applied. Arm a
            // deferred caret-visibility pass: it runs on a later frame (so it
            // reads post-restore, post-layout bounds) and shares the existing
            // scroll-recheck budget for its bounded retries.
            self.pending_caret_visibility_anchor_offset = Some(anchor.source_offset);
            self.schedule_scroll_recheck(cx);
        }
    }

    /// Brings the restored caret row into view with a single minimal scroll
    /// after a viewport anchor restore has converged. Only acts when the
    /// settled anchor refers to the caret's own block (or a table cell inside
    /// the anchored table block); an anchor at an unrelated distant block
    /// leaves the viewport alone. Retries while the caret row has not painted
    /// yet are bounded by the shared scroll-recheck budget.
    fn apply_caret_visibility_check(
        &mut self,
        anchor_offset: usize,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(caret_entity_id) = self.current_edit_target_entity_id_from_state(cx) else {
            return;
        };
        let Some(caret_entity) = self.focusable_entity_by_id(caret_entity_id) else {
            return;
        };

        // Scope guard: only scroll when the settled anchor falls inside a
        // source span belonging to the caret's own cell/block or to one of its
        // enclosing containers (the table, callout, list item, or quote that
        // transitively owns the caret), or when the switch explicitly asked to
        // reveal the caret. Document-wide spans carry no locality information so
        // they must not widen the scope (source mode is a single block covering
        // the whole document).
        let source_len = self.current_document_source(cx).len();
        let (mappings, block_ranges) = self.build_source_target_mappings_with_block_ranges(cx);
        let local_spans: Vec<Range<usize>> = self
            .caret_container_source_spans(caret_entity_id, &mappings, &block_ranges, cx)
            .into_iter()
            // A span covering the whole document (the source-mode block) carries no
            // locality information, so it must not widen the scope.
            .filter(|span| !(span.start == 0 && span.end >= source_len))
            .collect();
        let scoped = force
            || caret_entity.read(cx).is_table_cell()
            || if local_spans.is_empty() {
                self.endpoint_for_source_offset(anchor_offset, &mappings, cx)
                    .is_some_and(|endpoint| {
                        let endpoint_span = block_ranges
                            .get(&endpoint.entity_id)
                            .cloned()
                            .or_else(|| {
                                mappings
                                    .iter()
                                    .find(|mapping| {
                                        mapping.entity.entity_id() == endpoint.entity_id
                                    })
                                    .map(|mapping| mapping.full_source_range.clone())
                            });
                        // A span covering the whole document carries no locality
                        // information (source mode is a single block), so it must
                        // not widen the scope even when the endpoint is the caret
                        // entity itself.
                        if endpoint_span
                            .as_ref()
                            .is_some_and(|span| span.start == 0 && span.end >= source_len)
                        {
                            return false;
                        }
                        // An anchor that resolves to the caret's own block is
                        // local by definition, even when the block has never
                        // painted and therefore contributes no span of its own.
                        // Exception: a caret entity whose own source span covers
                        // the whole document (the source-mode block) carries no
                        // locality, so resolving to it must not claim locality.
                        let caret_entity_is_document_wide = block_ranges
                            .get(&caret_entity_id)
                            .or_else(|| {
                                mappings
                                    .iter()
                                    .find(|mapping| {
                                        mapping.entity.entity_id() == caret_entity_id
                                    })
                                    .map(|mapping| &mapping.full_source_range)
                            })
                            .is_some_and(|span| span.start == 0 && span.end >= source_len);
                        (endpoint.entity_id == caret_entity_id && !caret_entity_is_document_wide)
                            || endpoint_span.is_some_and(|span| {
                                !(span.start == 0 && span.end >= source_len)
                            })
                    })
            } else {
                local_spans.iter().any(|span| {
                    span.start < span.end
                        && span.start <= anchor_offset
                        && anchor_offset <= span.end
                })
            };
        if !scoped {
            return;
        }

        if !self.painted_in_previous_frame(caret_entity_id) {
            // The caret's row did not paint last frame (or is a table cell
            // whose table row did not), so any cached bounds come from a stale
            // scroll offset. Retry once the next frame measures it, bounded by
            // the shared scroll-recheck budget.
            if self.consume_scroll_recheck_attempt() {
                self.pending_caret_visibility_anchor_offset = Some(anchor_offset);
                self.pending_caret_visibility_force = force;
                self.schedule_scroll_recheck(cx);
            }
            return;
        }

        // `row_geometry` yields `None` when `last_bounds`/`last_layout` are
        // missing, which falls into the bounded-retry path below.
        let row_geometry = {
            let block = caret_entity.read(cx);
            block.last_bounds.and_then(|bounds| {
                let lines = block.last_layout.as_ref()?;
                let text = block.display_text();
                let ranges = hard_line_ranges(&text);
                // Reveal the focus endpoint of the restored selection, matching
                // the selection direction: a reversed selection keeps the caret
                // at the range start, a forward one at the range end. A bare
                // (collapsed) caret has both endpoints equal, so this also
                // covers the collapsed case. The block's selection is the one
                // restored from the canonical source snapshot by the toggle.
                let selected = block.selected_range.clone();
                let head = if block.selection_reversed {
                    selected.start
                } else {
                    selected.end
                };
                let line_index = line_index_for_offset(&ranges, head);
                let line = lines.get(line_index)?;
                let line_height = block.last_line_height;
                let line_top = wrapped_line_top(lines, line_height, line_index);
                let line_start = ranges.get(line_index).map(|range| range.start).unwrap_or(0);
                let offset_in_line = head.saturating_sub(line_start).min(line.len());
                let row_index = wrapped_row_index_for_offset(line, offset_in_line);
                let row_top = bounds.top() + line_top + line_height * row_index as f32;
                let row_bottom = row_top + line_height;
                Some((row_top, row_bottom, line_height))
            })
        };
        let Some((row_top, row_bottom, line_height_total)) = row_geometry else {
            // The caret row has not painted yet. Retry once the next frame
            // measures it, bounded by the shared scroll-recheck budget; when the
            // budget is spent, give up rather than loop.
            if self.consume_scroll_recheck_attempt() {
                self.pending_caret_visibility_anchor_offset = Some(anchor_offset);
                self.pending_caret_visibility_force = force;
                self.schedule_scroll_recheck(cx);
            }
            return;
        };

        let viewport = self.scroll_handle.bounds();
        // Degenerate guard: a single visual line taller than the viewport
        // carries no useful row information to reveal.
        if line_height_total > viewport.size.height {
            return;
        }

        let current_y = self.scroll_handle.offset().y;
        if row_top >= viewport.top() && row_bottom <= viewport.bottom() {
            // Already visible: leave the restored anchor untouched.
            return;
        }
        let desired_y = if row_top < viewport.top() {
            current_y + (viewport.top() - row_top)
        } else {
            current_y - (row_bottom - viewport.bottom())
        };
        let max_offset_y = self.scroll_handle.max_offset().y.max(px(0.0));
        let clamped_y = desired_y.min(px(0.0)).max(-max_offset_y);
        if (f32::from(clamped_y) - f32::from(current_y)).abs() <= 0.5 {
            return;
        }
        self.set_vertical_scroll_offset(clamped_y, cx);
        // Re-arm so the next frame re-verifies against freshly painted bounds
        // at the new offset; once the caret row is inside the viewport the
        // already-visible branch returns without re-arming.
        if self.consume_scroll_recheck_attempt() {
            self.pending_caret_visibility_anchor_offset = Some(anchor_offset);
            self.pending_caret_visibility_force = force;
            self.schedule_scroll_recheck(cx);
        }
    }

    /// Collects every source span that should count as "in scope" for the
    /// caret: the caret's own span plus the spans of every container that
    /// transitively owns it. Spans come from both the per-entity `block_ranges`
    /// entry and any `SourceTargetMapping` for the entity, so nested cells (whose
    /// own id may have no `block_ranges` entry) still contribute their cell span
    /// as soon as an enclosing container resolves.
    fn caret_container_source_spans(
        &self,
        caret_entity_id: EntityId,
        mappings: &[SourceTargetMapping],
        block_ranges: &HashMap<EntityId, Range<usize>>,
        cx: &App,
    ) -> Vec<Range<usize>> {
        let mut scope_ids: Vec<EntityId> = vec![caret_entity_id];

        // Ancestry walk: a container transitively owns the caret when its
        // descendant chain reaches the caret entity. Record each such container
        // on the way back up so the chain's parents are captured too.
        fn walk(
            block: &Entity<Block>,
            caret_entity_id: EntityId,
            cx: &App,
            ancestor_ids: &mut Vec<EntityId>,
        ) -> bool {
            let block_id = block.entity_id();
            let mut owns_caret = block_id == caret_entity_id;
            let children = block.read(cx).children.clone();
            for child in &children {
                if walk(child, caret_entity_id, cx, ancestor_ids) {
                    owns_caret = true;
                }
            }
            let table_runtime = block.read(cx).table_runtime.clone();
            if let Some(runtime) = table_runtime {
                for cell in &runtime.header {
                    if cell.entity_id() != block_id
                        && walk(cell, caret_entity_id, cx, ancestor_ids)
                    {
                        owns_caret = true;
                    }
                }
                for row in &runtime.rows {
                    for cell in row {
                        if cell.entity_id() != block_id
                            && walk(cell, caret_entity_id, cx, ancestor_ids)
                        {
                            owns_caret = true;
                        }
                    }
                }
            }
            if owns_caret && !ancestor_ids.contains(&block_id) {
                ancestor_ids.push(block_id);
            }
            owns_caret
        }

        for root in self.document.root_blocks() {
            walk(root, caret_entity_id, cx, &mut scope_ids);
        }

        let mut spans: Vec<Range<usize>> = Vec::new();
        for entity_id in &scope_ids {
            if let Some(range) = block_ranges.get(entity_id) {
                spans.push(range.clone());
            }
            for mapping in mappings
                .iter()
                .filter(|mapping| mapping.entity.entity_id() == *entity_id)
            {
                spans.push(mapping.full_source_range.clone());
            }
        }
        spans
    }

    /// Scroll offset (negative, as `ScrollHandle` expects) that puts `anchor`'s
    /// line back where it was: `anchor.clip` pixels of its top above the
    /// viewport top.
    fn scroll_offset_for_anchor(&self, anchor: ViewportAnchor, cx: &App) -> Option<Pixels> {
        let source_offset = anchor.source_offset;
        // At the document head there is nothing to anchor past the top padding.
        // Restoring to zero keeps a switch at the very top perfectly still.
        if source_offset == 0 {
            return Some(px(0.0));
        }

        match self.view_mode {
            ViewMode::Source => {
                let block = self.document.first_root()?.read(cx);
                let bounds = block.last_bounds?;
                let lines = block.last_layout.as_ref()?;
                let text = block.display_text();
                let ranges = hard_line_ranges(text);
                let line_index = line_index_for_offset(&ranges, source_offset.min(text.len()));
                let line_top = wrapped_line_top(lines, block.last_line_height, line_index);
                let viewport_top = self.scroll_handle.bounds().top();
                Some(
                    self.scroll_handle.offset().y
                        + (viewport_top - (bounds.top() + line_top))
                        // Subtract the clip: painted rows sit at
                        // `natural + offset.y`, so pushing the anchored line
                        // `clip` px ABOVE the viewport top needs a negative
                        // delta of `clip`, not a positive one.
                        - anchor.clip,
                )
            }
            ViewMode::Rendered => {
                let mappings = self.build_source_target_mappings(cx);
                let endpoint = self.endpoint_for_source_offset(source_offset, &mappings, cx)?;
                let visible = self.document.visible_blocks();
                let index = self
                    .document
                    .visible_index_for_entity_id(endpoint.entity_id)?;
                let viewport_top = self.scroll_handle.bounds().top();
                let current_y = self.scroll_handle.offset().y;

                // The mapped block may not be painted (virtualization), so fall
                // back to the nearest measured neighbour. Being one blank line
                // off is fine; losing the anchor entirely is not.
                let mut candidates = Vec::with_capacity(visible.len());
                candidates.push(index);
                for delta in 1..visible.len() {
                    if index + delta < visible.len() {
                        candidates.push(index + delta);
                    }
                    if let Some(previous) = index.checked_sub(delta) {
                        candidates.push(previous);
                    }
                }

                for candidate in candidates {
                    // A culled row's `last_bounds` are from an older scroll
                    // offset; scrolling relative to them would land somewhere
                    // unrelated.
                    if !self.painted_in_previous_frame(visible[candidate].entity.entity_id()) {
                        continue;
                    }
                    let block = visible[candidate].entity.read(cx);
                    let Some(bounds) = block.last_bounds else {
                        continue;
                    };
                    let char_offset = if candidate == index {
                        endpoint.offset
                    } else if candidate > index {
                        0
                    } else {
                        block.visible_len()
                    };
                    let line_top = block
                        .last_layout
                        .as_ref()
                        .and_then(|lines| {
                            let text = block.display_text();
                            let ranges = hard_line_ranges(text);
                            let line_index =
                                line_index_for_offset(&ranges, char_offset.min(text.len()));
                            Some(wrapped_line_top(lines, block.last_line_height, line_index))
                        })
                        .unwrap_or(px(0.0));
                    // The clip only describes the originally anchored line, so
                    // it applies to the exact block only. A neighbouring
                    // fallback block just aligns its own start.
                    let clip = if candidate == index {
                        anchor.clip
                    } else {
                        px(0.0)
                    };
                    // Subtract the clip: painted rows sit at `natural +
                    // offset.y`, so putting the anchored line `clip` px above
                    // the viewport top requires a negative delta of `clip`.
                    return Some(current_y + (viewport_top - (bounds.top() + line_top)) - clip);
                }
                None
            }
        }
    }
}
