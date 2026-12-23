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

    /// Normalizes one line for alignment between raw source text and rebuilt
    /// canonical Markdown.
    ///
    /// Canonicalization is allowed to rewrite table row padding (`|a|b|` vs
    /// `| a | b |`) and to drop or preserve blank lines, but the visible
    /// content of a line survives. This key strips exactly those formatting
    /// differences: table rows compare cell-by-cell with padding removed, and
    /// every other line compares after trimming and collapsing interior
    /// whitespace runs.
    fn canonical_alignment_key(line: &str) -> String {
        if let Some(cells) = Self::table_row_cells(line) {
            cells
                .iter()
                .map(|cell| &line[cell.content_start..cell.content_end])
                .collect::<Vec<_>>()
                .join("|")
        } else {
            line.trim().split_whitespace().collect::<Vec<_>>().join(" ")
        }
    }

    /// Delegates to the shared span-accurate table row parser, which preserves
    /// empty and whitespace-only cells: `| |beta|`, `||beta|`, and
    /// `|  | beta |` each yield an empty cell followed by `beta`.
    /// The `>= 2` filter mirrors `table_row_column_count`.
    fn table_row_cells(
        line: &str,
    ) -> Option<Vec<crate::components::markdown::table::TableRowCell>> {
        let cells = crate::components::markdown::table::table_row_cells_with_spans(line)?;
        (cells.len() >= 2).then_some(cells)
    }

    /// Returns the byte offset at which each line of `text` starts (the first
    /// line always starts at 0).
    fn line_start_offsets(text: &str) -> Vec<usize> {
        let mut starts = vec![0];
        for (offset, byte) in text.bytes().enumerate() {
            if byte == b'\n' {
                starts.push(offset + 1);
            }
        }
        starts
    }

    /// Translates a selection snapshot from `original` text coordinates onto
    /// the coordinates of the rebuilt canonical `canonical` text.
    ///
    /// Source-mode selection snapshots are offsets into the source block's raw
    /// `display_text`, which keeps leading blank lines and noncanonical table
    /// formatting. The rendered tree rebuilt by `build_root_blocks_from_markdown`
    /// serializes canonical Markdown instead: leading blank-line runs may be
    /// dropped and table rows are re-padded. Resolving a raw-source snapshot
    /// against the canonical serialization therefore lands on the wrong bytes.
    ///
    /// This helper aligns the two texts line by line (see
    /// [`Self::canonical_alignment_key`]) and maps each endpoint through the
    /// aligned lines, so the result tracks the intended substring instead of
    /// assuming a constant shift. Endpoints are clamped to UTF-8 character
    /// boundaries. If a non-empty original range maps to an empty/degenerate
    /// canonical range (its bytes were canonicalized away), the range is widened
    /// to the enclosing canonical line so the selection survives instead of
    /// collapsing.
    ///
    /// The capture side (`capture_source_selection_snapshot`) needs no symmetric
    /// change: in Source mode it already reads the raw block offsets, and the
    /// Rendered->Source direction applies the snapshot to a single source block
    /// whose `display_text` is exactly the text the snapshot was measured
    /// against, so no translation is involved there.
    pub(super) fn translate_snapshot_to_canonical_coordinates(
        snapshot: &UndoSelectionSnapshot,
        original: &str,
        canonical: &str,
    ) -> UndoSelectionSnapshot {
        if original == canonical {
            return snapshot.clone();
        }
        let original_lines = Self::line_start_offsets(original);
        let canonical_lines = Self::line_start_offsets(canonical);

        // Greedy line alignment: walk both line lists, pairing lines whose
        // alignment keys match. Unmatched blank lines are skipped on whichever
        // side they appear (dropped leading/trailing blanks, inserted blanks);
        // any other unmatched line is skipped with a bounded lookahead so a
        // canonicalized row still finds its counterpart.
        let mut pairs: Vec<(usize, usize)> = Vec::new();
        let mut i = 0usize;
        let mut j = 0usize;
        while i < original_lines.len() && j < canonical_lines.len() {
            let original_line =
                &original[original_lines[i]..Self::line_end_exclusive(original, &original_lines, i)];
            let canonical_line = &canonical[canonical_lines[j]
                ..Self::line_end_exclusive(canonical, &canonical_lines, j)];
            if Self::canonical_alignment_key(original_line)
                == Self::canonical_alignment_key(canonical_line)
            {
                pairs.push((i, j));
                i += 1;
                j += 1;
                continue;
            }
            let original_blank = original_line.trim().is_empty();
            let canonical_blank = canonical_line.trim().is_empty();
            if original_blank {
                // Dropped blank line in the canonical text: skip it, mapping to
                // the current canonical position.
                i += 1;
                continue;
            }
            if canonical_blank {
                // Blank line inserted by canonicalization: skip it.
                j += 1;
                continue;
            }
            // Non-blank mismatch: look ahead a few canonical lines for this
            // original line's counterpart before giving up on it.
            let key = Self::canonical_alignment_key(original_line);
            let mut matched = false;
            for lookahead in 1..=8usize {
                if j + lookahead >= canonical_lines.len() {
                    break;
                }
                let candidate = &canonical[canonical_lines[j + lookahead]
                    ..Self::line_end_exclusive(canonical, &canonical_lines, j + lookahead)];
                if Self::canonical_alignment_key(candidate) == key {
                    j += lookahead;
                    pairs.push((i, j));
                    i += 1;
                    j += 1;
                    matched = true;
                    break;
                }
            }
            if !matched {
                // No counterpart found: treat the original line as canonicalized
                // away and map it to the current canonical position.
                i += 1;
            }
        }

        // Maps an offset in `text` onto a char boundary within its line.
        let map = |offset: usize, starts: &[usize], text: &str| -> usize {
            let line = match starts.binary_search(&offset) {
                Ok(line) => line,
                Err(line) => line.saturating_sub(1),
            };
            let line = line.min(starts.len().saturating_sub(1));
            let line_start = starts[line];
            let mut clamped = offset.min(text.len());
            while clamped > line_start && !text.is_char_boundary(clamped) {
                clamped -= 1;
            }
            clamped
        };

        let start = map(snapshot.range.start, &original_lines, original);
        let end = map(snapshot.range.end, &original_lines, original);

        // Maps an original offset onto the canonical text: find the aligned
        // pair for the line containing the offset, then scale the within-line
        // position when the canonical line has a different length (e.g. table
        // padding). Unaligned lines fall back to the canonical position of the
        // next aligned line, or the canonical end past the last pair.
        let map_endpoint = |offset: usize| -> usize {
            let line = match original_lines.binary_search(&offset) {
                Ok(line) => line,
                Err(line) => line.saturating_sub(1),
            };
            let line = line.min(original_lines.len().saturating_sub(1));
            if let Some(pair) = pairs.iter().find(|pair| pair.0 == line) {
                let original_line_start = original_lines[pair.0];
                let canonical_line_start = canonical_lines[pair.1];
                let original_line_len =
                    Self::line_end_exclusive(original, &original_lines, pair.0)
                        - original_line_start;
                let canonical_line_len =
                    Self::line_end_exclusive(canonical, &canonical_lines, pair.1)
                        - canonical_line_start;
                let local = offset.saturating_sub(original_line_start);
                let original_line =
                    &original[original_line_start..original_line_start + original_line_len];
                let canonical_line = &canonical
                    [canonical_line_start..canonical_line_start + canonical_line_len];
                // For matched table rows, map through cell content spans so
                // padding changes cannot shift the selection off its bytes;
                // otherwise fall back to proportional scaling.
                let mapped = Self::map_within_aligned_line(original_line, canonical_line, local);
                let scaled = mapped.unwrap_or_else(|| {
                    if original_line_len == 0 {
                        0
                    } else {
                        local * canonical_line_len / original_line_len
                    }
                });
                let mut candidate = canonical_line_start + scaled.min(canonical_line_len);
                while candidate > canonical_line_start && !canonical.is_char_boundary(candidate) {
                    candidate -= 1;
                }
                candidate
            } else {
                // Unaligned line: anchor at the next aligned canonical line,
                // or the canonical document end past the last pair.
                pairs
                    .iter()
                    .find(|pair| pair.0 > line)
                    .map(|pair| canonical_lines[pair.1])
                    .unwrap_or(canonical.len())
            }
        };

        let canonical_start = map_endpoint(start);
        let canonical_end = map_endpoint(end);

        let mut range = canonical_start.min(canonical_end)..canonical_start.max(canonical_end);
        if snapshot.range.len() > 0 && range.is_empty() {
            // The mapped bytes were canonicalized away: widen to the enclosing
            // canonical line so the selection is preserved, not collapsed.
            let line = match canonical_lines.binary_search(&range.start) {
                Ok(line) => line,
                Err(line) => line.saturating_sub(1),
            };
            let line = line.min(canonical_lines.len().saturating_sub(1));
            let line_start = canonical_lines[line];
            let line_end = Self::line_end_exclusive(canonical, &canonical_lines, line);
            range = line_start..line_end;
        }

        UndoSelectionSnapshot {
            range,
            reversed: snapshot.reversed,
        }
    }

    /// Maps a within-line offset from `original_line` onto `canonical_line`
    /// when both are the same table row (same detection as
    /// [`Self::canonical_alignment_key`]). Returns `None` when either line is
    /// not a table row or the paired cells' trimmed contents disagree (e.g.
    /// escaped-pipe ambiguity), so the caller can fall back to proportional
    /// scaling.
    ///
    /// Offsets inside a cell's trimmed content map to the same within-content
    /// offset of the canonical cell; offsets in padding or on a `|` delimiter
    /// snap to the nearest canonical cell content edge so a caret never lands
    /// on padding-only whitespace when the cell has content. Out-of-range cell
    /// indices clamp to the canonical line end. The result is clamped to a
    /// UTF-8 char boundary.
    fn map_within_aligned_line(
        original_line: &str,
        canonical_line: &str,
        local_offset: usize,
    ) -> Option<usize> {
        let Some(original_cells) = Self::table_row_cells(original_line) else {
            return None;
        };
        let Some(canonical_cells) = Self::table_row_cells(canonical_line) else {
            return None;
        };
        if original_cells.len() != canonical_cells.len() {
            return None;
        }
        // Guard: paired cells must agree on trimmed content (the alignment key
        // already implies this, but escaped pipes could still diverge).
        for (o, c) in original_cells.iter().zip(canonical_cells.iter()) {
            if &original_line[o.content_start..o.content_end]
                != &canonical_line[c.content_start..c.content_end]
            {
                return None;
            }
        }

        // Locate the cell containing the offset (delimiter bytes belong to the
        // cell that ends at them).
        let cell_index = original_cells
            .iter()
            .position(|cell| local_offset <= cell.end)
            .unwrap_or(original_cells.len());
        if cell_index >= canonical_cells.len() {
            // Out of range: clamp to the canonical line end.
            let mut candidate = canonical_line.len();
            while candidate > 0 && !canonical_line.is_char_boundary(candidate) {
                candidate -= 1;
            }
            return Some(candidate);
        }

        let cell = &original_cells[cell_index];
        let canonical_cell = &canonical_cells[cell_index];
        let mapped = if local_offset >= cell.content_start && local_offset <= cell.content_end {
            // Inside the trimmed content: keep the within-content offset.
            let candidate =
                canonical_cell.content_start + (local_offset - cell.content_start);
            candidate.min(canonical_cell.content_end)
        } else if local_offset < cell.content_start {
            // Leading padding or the opening delimiter: snap to the start of
            // this cell's content (or the next cell's content if empty).
            if canonical_cell.content_end > canonical_cell.content_start {
                canonical_cell.content_start
            } else if cell_index + 1 < canonical_cells.len() {
                canonical_cells[cell_index + 1].content_start
            } else {
                canonical_cell.content_start
            }
        } else {
            // Trailing padding or the closing delimiter: snap to the end of
            // this cell's content (or the preceding cell's content if empty).
            if canonical_cell.content_end > canonical_cell.content_start {
                canonical_cell.content_end
            } else if cell_index > 0 {
                canonical_cells[cell_index - 1].content_end
            } else {
                canonical_cell.content_end
            }
        };

        // Clamp to a UTF-8 char boundary at or before the candidate.
        let mut candidate = mapped;
        while candidate > 0 && !canonical_line.is_char_boundary(candidate) {
            candidate -= 1;
        }
        Some(candidate)
    }

    /// Returns the exclusive end (next line start or text length) of line
    /// `index` given its start offsets.
    fn line_end_exclusive(text: &str, starts: &[usize], index: usize) -> usize {
        if index + 1 < starts.len() {
            starts[index + 1].saturating_sub(1)
        } else {
            text.len()
        }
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

#[cfg(test)]
mod snapshot_translation_tests {
    use super::Editor;
    use crate::editor::UndoSelectionSnapshot;

    fn snapshot(range: std::ops::Range<usize>, reversed: bool) -> UndoSelectionSnapshot {
        UndoSelectionSnapshot { range, reversed }
    }

    /// Leading blank lines are dropped by the canonical rebuild; the snapshot
    /// must still land on the intended in-cell substring.
    #[test]
    fn translates_across_dropped_leading_blank_lines() {
        let original = "\n\n\n| Name | Value |\n| --- | --- |\n| alpha | beta |";
        let canonical = "| Name | Value |\n| --- | --- |\n| alpha | beta |";
        // "et" inside "beta" on the last raw line.
        let raw_start = original.find("beta").unwrap() + 1;
        let result = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(raw_start..raw_start + 2, false),
            original,
            canonical,
        );
        assert_eq!(&canonical[result.range.clone()], "et");
        assert!(!result.reversed);
    }

    /// Noncanonical table padding must translate onto the cell substring, not
    /// the table bounds.
    #[test]
    fn translates_noncanonical_table_padding() {
        let original = "|Name|Value|\n|---|---|\n|alpha|beta|";
        let canonical = "| Name | Value |\n| --- | --- |\n| alpha | beta |";
        let raw_start = original.find("beta").unwrap() + 1;
        let result = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(raw_start..raw_start + 2, true),
            original,
            canonical,
        );
        assert_eq!(&canonical[result.range.clone()], "et");
        assert!(result.reversed);
    }

    /// Tight-pipe rows with trailing padding inside the last cell translate
    /// onto the exact in-cell substring, in both directions, and a caret in
    /// padding snaps inside the canonical cell content.
    #[test]
    fn translates_tight_pipe_row_with_trailing_padding_to_same_cell_substring() {
        let original = "\n\n|Name|Value|\n|---|---|\n|alpha|beta  |";
        let canonical = "| Name | Value |\n| --- | --- |\n| alpha | beta |";
        // "et" inside "beta" on the last raw line (tight pipes + trailing pad).
        let raw_start = original.find("beta").unwrap() + 1;
        let raw_end = raw_start + 2;

        // Forward direction.
        let result = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(raw_start..raw_end, false),
            original,
            canonical,
        );
        assert_eq!(&canonical[result.range.clone()], "et");
        assert!(!result.reversed);

        // Reversed direction is preserved.
        let result_rev = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(raw_start..raw_end, true),
            original,
            canonical,
        );
        assert_eq!(&canonical[result_rev.range.clone()], "et");
        assert!(result_rev.reversed);

        // The translated range lies strictly inside the last cell's canonical
        // span (the "beta" cell), not on the delimiters or adjacent cells.
        let last_cell_start = canonical.rfind("beta").unwrap();
        let last_cell_end = last_cell_start + "beta".len();
        assert!(result.range.start >= last_cell_start);
        assert!(result.range.end <= last_cell_end);

        // A caret offset inside a cell's trailing padding snaps inside the
        // canonical cell content rather than past the line end.
        let pad_offset = original.find("beta  |").unwrap() + 4; // inside "beta  "
        let caret = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(pad_offset..pad_offset, false),
            original,
            canonical,
        );
        assert_eq!(caret.range, caret.range.start..caret.range.start);
        let canonical_pad_pos = caret.range.start;
        assert!(canonical_pad_pos <= canonical.len());
        // It must land on the "beta" cell content, not past the line end or on
        // the adjacent cell's text.
        let beta_canonical_start = canonical.rfind("beta").unwrap();
        let beta_canonical_end = beta_canonical_start + "beta".len();
        assert!(canonical_pad_pos >= beta_canonical_start);
        assert!(canonical_pad_pos <= beta_canonical_end);
    }

    /// A table row that omits the optional final pipe still aligns with its
    /// canonical counterpart and maps an in-cell substring onto the same
    /// substring, in both directions.
    #[test]
    fn translates_row_without_final_pipe_to_same_cell_substring() {
        let original = "\n| Name | Value |\n| --- | --- |\n| alpha | beta";
        let canonical = "| Name | Value |\n| --- | --- |\n| alpha | beta |";
        // "et" inside "beta" on the last raw line (no final pipe).
        let raw_start = original.find("beta").unwrap() + 1;
        let raw_end = raw_start + 2;

        // Forward direction.
        let result = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(raw_start..raw_end, false),
            original,
            canonical,
        );
        assert_eq!(&canonical[result.range.clone()], "et");
        assert!(!result.reversed);

        // Reversed direction is preserved.
        let result_rev = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(raw_start..raw_end, true),
            original,
            canonical,
        );
        assert_eq!(&canonical[result_rev.range.clone()], "et");
        assert!(result_rev.reversed);

        // The translated range lies strictly inside the last cell's canonical
        // span (the "beta" cell), not the whole row and not "bet".
        let last_cell_start = canonical.rfind("beta").unwrap();
        let last_cell_end = last_cell_start + "beta".len();
        assert!(result.range.start >= last_cell_start);
        assert!(result.range.end <= last_cell_end);

        // A caret at the end of the original row's trailing cell content maps
        // to the canonical cell content end, not past the line end.
        let caret_offset = original.find("beta").unwrap() + "beta".len();
        let caret = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(caret_offset..caret_offset, false),
            original,
            canonical,
        );
        assert_eq!(caret.range, caret.range.start..caret.range.start);
        assert_eq!(caret.range.start, last_cell_end);

        // A caret in the original cell's trailing padding (here the missing
        // pipe means the content itself ends at the line end; use a padded
        // variant to exercise the padding snap).
        let padded_original = "| Name | Value |\n| --- | --- |\n| alpha | beta  ";
        let pad_offset = padded_original.find("beta  ").unwrap() + 4; // inside the trailing spaces
        let pad_caret = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(pad_offset..pad_offset, false),
            padded_original,
            canonical,
        );
        assert_eq!(pad_caret.range, pad_caret.range.start..pad_caret.range.start);
        assert!(pad_caret.range.start >= last_cell_start);
        assert!(pad_caret.range.start <= last_cell_end);
    }

    /// Trailing spaces after a closing pipe do not create an extra cell, so
    /// an in-cell substring still translates onto the same substring in both
    /// directions.
    #[test]
    fn translates_row_with_trailing_spaces_after_closing_pipe_to_same_cell_substring() {
        let original = "\n\n| Name | Value |\n| --- | --- |\n| alpha | beta |  ";
        let canonical = "| Name | Value |\n| --- | --- |\n| alpha | beta |";
        // "et" inside "beta" on the last raw line.
        let raw_start = original.find("beta").unwrap() + 1;
        let raw_end = raw_start + 2;

        // Forward direction.
        let result = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(raw_start..raw_end, false),
            original,
            canonical,
        );
        assert_eq!(&canonical[result.range.clone()], "et");
        assert!(!result.reversed);

        // Reversed direction is preserved.
        let result_rev = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(raw_start..raw_end, true),
            original,
            canonical,
        );
        assert_eq!(&canonical[result_rev.range.clone()], "et");
        assert!(result_rev.reversed);

        // The translated range lies strictly inside the last cell's canonical
        // span (the "beta" cell), not on the delimiters or adjacent cells.
        let last_cell_start = canonical.rfind("beta").unwrap();
        let last_cell_end = last_cell_start + "beta".len();
        assert!(result.range.start >= last_cell_start);
        assert!(result.range.end <= last_cell_end);

        // A caret offset inside the raw line's trailing spaces after the
        // closing pipe maps to a position at or before the canonical line
        // end (never past it and never into adjacent cell text).
        let trailing_offset = original.find("beta |  ").unwrap() + 6; // inside the trailing spaces
        let caret = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(trailing_offset..trailing_offset, false),
            original,
            canonical,
        );
        assert_eq!(caret.range, caret.range.start..caret.range.start);
        let canonical_pad_pos = caret.range.start;
        assert!(canonical_pad_pos <= canonical.len());
        // It must not land inside adjacent cell text (the "beta" content).
        let beta_canonical_start = canonical.rfind("beta").unwrap();
        let beta_canonical_end = beta_canonical_start + "beta".len();
        assert!(canonical_pad_pos >= beta_canonical_end);
    }

    /// A row that omits the optional opening pipe still aligns with its
    /// canonical counterpart and maps an in-cell substring onto the same
    /// substring, in both directions.
    #[test]
    fn translates_row_without_opening_pipe_to_same_cell_substring() {
        let original = "\n| Name | Value |\n| --- | --- |\nalpha | beta |";
        let canonical = "| Name | Value |\n| --- | --- |\n| alpha | beta |";
        // "et" inside "beta" on the last raw line (opening pipe deleted).
        let raw_start = original.find("beta").unwrap() + 1;
        let raw_end = raw_start + 2;

        // Forward direction.
        let result = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(raw_start..raw_end, false),
            original,
            canonical,
        );
        assert_eq!(&canonical[result.range.clone()], "et");
        assert!(!result.reversed);

        // Reversed direction is preserved.
        let result_rev = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(raw_start..raw_end, true),
            original,
            canonical,
        );
        assert_eq!(&canonical[result_rev.range.clone()], "et");
        assert!(result_rev.reversed);

        // The translated range lies strictly inside the last cell's canonical
        // span (the "beta" cell), not the whole row.
        let last_cell_start = canonical.rfind("beta").unwrap();
        let last_cell_end = last_cell_start + "beta".len();
        assert!(result.range.start >= last_cell_start);
        assert!(result.range.end <= last_cell_end);

        // A caret in the original row's trailing padding (after "beta") snaps
        // inside the canonical cell content, never past the line end.
        let pad_offset = original.find("beta |").unwrap() + 4; // inside the space before "|"
        let caret = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(pad_offset..pad_offset, false),
            original,
            canonical,
        );
        assert_eq!(caret.range, caret.range.start..caret.range.start);
        assert!(caret.range.start >= last_cell_start);
        assert!(caret.range.start <= last_cell_end);
    }

    /// A row that omits both optional outer pipes still aligns with its
    /// canonical counterpart and maps an in-cell substring onto the same
    /// substring, in both directions.
    #[test]
    fn translates_row_without_outer_pipes_to_same_cell_substring() {
        let original = "\n| Name | Value |\n| --- | --- |\nalpha | beta";
        let canonical = "| Name | Value |\n| --- | --- |\n| alpha | beta |";
        // "et" inside "beta" on the last raw line (no outer pipes).
        let raw_start = original.find("beta").unwrap() + 1;
        let raw_end = raw_start + 2;

        // Forward direction.
        let result = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(raw_start..raw_end, false),
            original,
            canonical,
        );
        assert_eq!(&canonical[result.range.clone()], "et");
        assert!(!result.reversed);

        // Reversed direction is preserved.
        let result_rev = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(raw_start..raw_end, true),
            original,
            canonical,
        );
        assert_eq!(&canonical[result_rev.range.clone()], "et");
        assert!(result_rev.reversed);

        // The translated range lies strictly inside the last cell's canonical
        // span (the "beta" cell), not the whole row.
        let last_cell_start = canonical.rfind("beta").unwrap();
        let last_cell_end = last_cell_start + "beta".len();
        assert!(result.range.start >= last_cell_start);
        assert!(result.range.end <= last_cell_end);

        // A caret at the end of the original row's final cell content maps to
        // the canonical cell content end, not past the line end.
        let caret_offset = original.find("beta").unwrap() + "beta".len();
        let caret = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(caret_offset..caret_offset, false),
            original,
            canonical,
        );
        assert_eq!(caret.range, caret.range.start..caret.range.start);
        assert_eq!(caret.range.start, last_cell_end);
    }

    /// Empty-cell spellings must key identically so raw and canonical rows can
    /// still be paired.
    #[test]
    fn keys_padded_rows_with_empty_cells_identically() {
        assert_eq!(Editor::canonical_alignment_key("| |beta|"), "|beta");
        assert_eq!(Editor::canonical_alignment_key("||beta|"), "|beta");
        assert_eq!(Editor::canonical_alignment_key("|  | beta |"), "|beta");

        let key_a = Editor::canonical_alignment_key("| |beta|");
        let key_b = Editor::canonical_alignment_key("||beta|");
        let key_c = Editor::canonical_alignment_key("|  | beta |");
        assert_eq!(key_a, key_b);
        assert_eq!(key_b, key_c);
        assert_eq!(key_a, "|beta");
    }

    /// An empty interior cell still translates to the same in-cell substring
    /// in the canonical row, in both directions.
    #[test]
    fn translates_row_with_empty_interior_cell_to_same_cell_substring() {
        let original = "\n\n| Name | Value |\n| --- | --- |\n| |beta|";
        let canonical = "| Name | Value |\n| --- | --- |\n|  | beta |";
        let raw_start = original.find("beta").unwrap() + 1;
        let raw_end = raw_start + 2;

        let forward = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(raw_start..raw_end, false),
            original,
            canonical,
        );
        assert_eq!(&canonical[forward.range.clone()], "et");
        assert!(!forward.reversed);

        let reversed = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(raw_start..raw_end, true),
            original,
            canonical,
        );
        assert_eq!(&canonical[reversed.range.clone()], "et");
        assert!(reversed.reversed);

        let cell_start = canonical.rfind("beta").unwrap();
        let cell_end = cell_start + "beta".len();
        assert!(forward.range.start >= cell_start);
        assert!(forward.range.end <= cell_end);
        assert!(reversed.range.start >= cell_start);
        assert!(reversed.range.end <= cell_end);
    }

    /// Rows with an empty trailing cell (`|alpha||`, where the parser strips
    /// at most one optional closing pipe) must key identically to their
    /// padded canonical spellings, while a single-cell line keeps its own key.
    #[test]
    fn keys_rows_with_empty_trailing_cell_identically() {
        assert_eq!(Editor::canonical_alignment_key("|alpha||"), "alpha|");
        assert_eq!(
            Editor::canonical_alignment_key("|alpha||"),
            Editor::canonical_alignment_key("| alpha |  |")
        );
        assert_eq!(
            Editor::canonical_alignment_key("|alpha||"),
            Editor::canonical_alignment_key("| alpha ||")
        );

        // A single-cell line is NOT a table row for alignment purposes: the
        // cell-joined path requires at least two cells (mirroring
        // `table_row_column_count`), so `|alpha|` falls through to the generic
        // whitespace path and keeps its own key, distinct from the
        // trailing-empty-cell table key `"alpha|"`.
        assert_eq!(Editor::canonical_alignment_key("|alpha|"), "|alpha|");
        assert_ne!(
            Editor::canonical_alignment_key("|alpha|"),
            Editor::canonical_alignment_key("|alpha||")
        );
    }

    /// An empty trailing cell still translates to the same in-cell substring
    /// in the canonical row, in both directions, and an offset on the raw row's
    /// trailing double pipe never lands inside the cell content or past the
    /// canonical line end.
    #[test]
    fn translates_row_with_empty_trailing_cell_to_same_cell_substring() {
        let original = "\n\n| Name | Value |\n| --- | --- |\n| alpha ||";
        let canonical = "| Name | Value |\n| --- | --- |\n| alpha |  |";
        // "ph" inside "alpha" on the last raw line.
        let raw_start = original.find("alpha").unwrap() + 2;
        let raw_end = raw_start + 2;

        // Forward direction.
        let result = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(raw_start..raw_end, false),
            original,
            canonical,
        );
        assert_eq!(&canonical[result.range.clone()], "ph");
        assert!(!result.reversed);

        // Reversed direction is preserved.
        let result_rev = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(raw_start..raw_end, true),
            original,
            canonical,
        );
        assert_eq!(&canonical[result_rev.range.clone()], "ph");
        assert!(result_rev.reversed);

        // Both translated ranges lie strictly inside the canonical "alpha"
        // cell content.
        let cell_start = canonical.rfind("alpha").unwrap();
        let cell_end = cell_start + "alpha".len();
        assert!(result.range.start >= cell_start);
        assert!(result.range.end <= cell_end);
        assert!(result_rev.range.start >= cell_start);
        assert!(result_rev.range.end <= cell_end);

        // An offset on the raw row's trailing double pipe maps to a position
        // at or before the canonical line end, never into the "alpha" content
        // and never past the canonical line end.
        let canonical_line_end = canonical[cell_start..]
            .find('\n')
            .map(|offset| cell_start + offset)
            .unwrap_or(canonical.len());
        // Offsets on the raw row's trailing double pipe (the separator pipe,
        // the final pipe, and the line end).
        let alpha_end = original.find("alpha").unwrap() + "alpha".len();
        for raw_offset in [alpha_end + 1, original.len() - 1, original.len()] {
            let caret = Editor::translate_snapshot_to_canonical_coordinates(
                &snapshot(raw_offset..raw_offset, false),
                original,
                canonical,
            );
            assert!(caret.range.start <= canonical_line_end);
            assert!(caret.range.end <= canonical_line_end);
            // Never strictly inside the canonical "alpha" cell content.
            assert!(
                caret.range.start <= cell_start || caret.range.start >= cell_end,
                "offset {raw_offset} landed inside the alpha cell content"
            );
        }
    }

    /// A caret on a trailing newline / empty trailing line dropped by
    /// canonicalization maps to the canonical document end, not the start of
    /// the last canonical line.
    #[test]
    fn maps_trailing_newline_caret_to_canonical_end() {
        let original = "alpha\n\nbeta\n";
        let canonical = "alpha\n\nbeta";
        let result = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(original.len()..original.len(), false),
            original,
            canonical,
        );
        assert_eq!(result.range, canonical.len()..canonical.len());
        assert_ne!(result.range.start, 0);

        // Same for a table whose raw text ends with a trailing newline after
        // the last row.
        let table_original = "| a | b |\n| --- | --- |\n| x | y |\n";
        let table_canonical = "| a | b |\n| --- | --- |\n| x | y |";
        let table_result = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(table_original.len()..table_original.len(), false),
            table_original,
            table_canonical,
        );
        assert_eq!(
            table_result.range,
            table_canonical.len()..table_canonical.len()
        );
        assert_ne!(table_result.range.start, 0);
    }

    /// A non-empty range spanning from inside the last line's content through
    /// dropped trailing lines maps to the matching tail substring ending at
    /// the canonical end, with `reversed` preserved and endpoints never
    /// swapped.
    #[test]
    fn maps_tail_selection_through_dropped_trailing_lines_to_the_tail() {
        let original = "alpha\n\nbeta\n\n\n";
        let canonical = "alpha\n\nbeta";
        let raw_start = original.find("beta").unwrap() + 2; // inside "ta"
        let raw_end = original.len();

        let forward = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(raw_start..raw_end, false),
            original,
            canonical,
        );
        assert_eq!(&canonical[forward.range.clone()], "ta");
        assert_eq!(forward.range.end, canonical.len());
        assert!(!forward.reversed);

        let reversed = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(raw_start..raw_end, true),
            original,
            canonical,
        );
        assert_eq!(reversed.range, forward.range);
        assert!(reversed.reversed);

        // Multi-byte safety: the fallback offset is a valid UTF-8 boundary at
        // the canonical end even when the canonical text ends in a multi-byte
        // char.
        let original_mb = "alpha\n\nbéta\n\n\n";
        let canonical_mb = "alpha\n\nbéta";
        let mb_result = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(original_mb.len()..original_mb.len(), false),
            original_mb,
            canonical_mb,
        );
        assert_eq!(mb_result.range, canonical_mb.len()..canonical_mb.len());
        assert!(canonical_mb.is_char_boundary(canonical_mb.len()));
    }

    /// Identity when the texts already agree.
    #[test]
    fn identity_when_texts_match() {
        let text = "para\n\n| a | b |\n| - | - |\n| x | y |";
        let result = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(12..13, false),
            text,
            text,
        );
        assert_eq!(result.range, 12..13);
    }

    /// A range canonicalized away widens to the enclosing canonical line
    /// instead of collapsing.
    #[test]
    fn widens_degenerate_mapped_range_to_enclosing_line() {
        // The raw line vanishes entirely from the canonical text.
        let original = "| a | b |\n| --- | --- |\n| x | y |\nDROPPED LINE\n| c | d |";
        let canonical = "| a | b |\n| --- | --- |\n| x | y |\n| c | d |";
        let raw_start = original.find("DROPPED").unwrap();
        let result = Editor::translate_snapshot_to_canonical_coordinates(
            &snapshot(raw_start..raw_start + 12, false),
            original,
            canonical,
        );
        assert!(!result.range.is_empty());
        assert!(canonical.contains_str_at(result.range.clone()));
    }

    trait ContainsStrAt {
        fn contains_str_at(&self, range: std::ops::Range<usize>) -> bool;
    }

    impl ContainsStrAt for str {
        fn contains_str_at(&self, range: std::ops::Range<usize>) -> bool {
            range.start <= self.len() && range.end <= self.len() && range.start <= range.end
        }
    }
}
