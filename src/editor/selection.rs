//! Editor-level selection spanning multiple rendered blocks.

use std::collections::HashMap;
use std::ops::Range;
use std::time::Instant;

use gpui::*;

use super::{
    CrossBlockDrag, CrossBlockSelection, CrossBlockSelectionEndpoint, Editor, SourceTargetMapping,
    UndoSelectionSnapshot, ViewMode,
};
use super::events::PageLanding;
use crate::components::{
    Block, BlockKind, CaretWrapAffinity, Copy, Cut, Delete, DeleteBack, TableCellPosition,
    UndoCaptureKind, serialize_table_markdown_lines,
};

/// Cross-block selection with endpoints ordered by visible block position.
#[derive(Clone, Copy)]
struct NormalizedCrossBlockSelection {
    /// Earlier endpoint in visible document order.
    start: CrossBlockSelectionEndpoint,
    /// Later endpoint in visible document order.
    end: CrossBlockSelectionEndpoint,
    /// Visible index of `start`.
    start_index: usize,
    /// Visible index of `end`.
    end_index: usize,
    /// Whether focus precedes anchor in document order.
    reversed: bool,
    /// Whether start and end sit at different positions (a different block, or
    /// a different table cell), not merely at different offsets in one block.
    spans_multiple_positions: bool,
}

/// The table cells covered by an editor-wide selection, expressed as inclusive
/// linear ordinals over the table's cells: header cells are ordinals
/// `0..columns`, body rows follow in row-major order, and a cell in visual row
/// `row` and column `column` has ordinal `row * columns + column` with row 0
/// being the header. The ordinals match `cross_block_endpoint_order_key`'s
/// cell ranks (one ordinal above the rank), so span membership and endpoint
/// ordering never disagree.
#[derive(Clone, Copy, Debug)]
pub(super) struct TableCellLinearSpan {
    /// Linear ordinal of the first covered cell.
    pub(super) start: usize,
    /// Linear ordinal of the last covered cell (inclusive).
    pub(super) end: usize,
}

impl Editor {
    /// Clears per-block selection highlights and reports whether any changed.
    fn clear_cross_block_selection_visuals(&mut self, cx: &mut Context<Self>) -> bool {
        let mut changed = false;
        for visible in self.document.visible_blocks().to_vec() {
            visible.entity.update(cx, |block, cx| {
                // The editor no longer owns any highlight, so no block may keep
                // claiming cross-block selection ownership.
                block.set_cross_block_selection_active(false);
                if block.editor_selection_range.take().is_some() {
                    changed = true;
                    cx.notify();
                }
            });
        }
        // A rendered table container paints no text, so clearing the
        // cross-block selection must also reset every table cell highlight.
        self.sync_table_axis_visuals(cx);
        // Cells own their projected range too, so clearing the selection must
        // reset every cell's range and handoff flag.
        self.sync_table_cell_selection_visuals(cx);
        changed
    }

    /// Clears the editor-wide selection, drag state, and block highlights.
    pub(super) fn clear_cross_block_selection(&mut self, cx: &mut Context<Self>) {
        let had_selection = self.cross_block_selection.take().is_some();
        self.cross_block_drag = None;
        let changed_visuals = self.clear_cross_block_selection_visuals(cx);
        let changed = had_selection || changed_visuals;
        if changed {
            cx.notify();
        }
    }

    /// Extends the editor-wide selection vertically from a block that reached
    /// its in-block selection boundary, hopping focus into the adjacent visible
    /// block so the highlight spans both. Collapses back to a plain block-local
    /// selection when the hop lands on the anchor's own block.
    pub(super) fn extend_cross_block_selection_vertically(
        &mut self,
        block_entity_id: EntityId,
        direction: i32,
        preferred_x: f32,
        anchor: usize,
        cx: &mut Context<Self>,
    ) {
        // The head of an existing selection owns the origin of the next hop, not
        // the block that emitted the event. A rendered table container paints no
        // text and has no focus handle, so it never re-emits; re-deriving the
        // start from the emitter would recompute the same doomed hop and freeze
        // the head on the container. Fall back to the emitter silently when the
        // head no longer resolves.
        let head_id = self.cross_block_selection.map(|selection| selection.focus.entity_id);
        let Some(index) = head_id
            .and_then(|id| self.document.visible_index_for_entity_id(id))
            .or_else(|| self.document.visible_index_for_entity_id(block_entity_id))
        else {
            return;
        };
        let Some(emitting) = self.document.block_entity_by_id(block_entity_id) else {
            return;
        };
        if emitting.read(cx).is_table_cell() {
            return;
        }

        // Step the head one visual row inside its own block before any hop: a
        // multi-line paragraph or code block must advance one painted row per
        // press, and only its first/last row hands off to the neighbour. The
        // head block resolves from the selection (falling back to the emitter),
        // so the press always advances the endpoint the highlight paints. A
        // table head, or a target equal to the current head offset, declines
        // the step instead of stalling: the handoff below runs unchanged.
        let head_block = head_id
            .and_then(|id| self.document.block_entity_by_id(id))
            .unwrap_or_else(|| emitting.clone());
        if !head_block.read(cx).is_table_cell() {
            let preferred = px(preferred_x);
            // The head offset is the head block's own focus end: after a hop it
            // equals the selection endpoint, and with no selection yet the event
            // anchor may be the range start rather than the caret. Comparing
            // against the caret declines a no-progress step so the handoff runs.
            let head_offset = head_block
                .read(cx)
                .cursor_offset()
                .min(head_block.read(cx).visible_len());
            let stepped = head_block.update(cx, |head_block, cx| {
                let Some((target, affinity)) = head_block.vertical_target(direction, preferred)
                else {
                    return None;
                };
                let target = target.min(head_block.visible_len());
                if target == head_offset {
                    return None;
                }
                head_block.move_to_with_preferred_x(target, Some(preferred), cx);
                head_block.caret_wrap_affinity = affinity;
                Some(target)
            });
            if let Some(target) = stepped {
                if let Some(selection) = &mut self.cross_block_selection {
                    selection.focus.offset = target;
                }
                self.sync_cross_block_selection_visuals(cx);
                cx.notify();
                return;
            }
        }

        // Resolve the candidate block before mutating any state: stepping past
        // the first or last visible block must be a no-op (or a clamp) rather
        // than a half-established selection. Table-cell blocks are skipped so
        // the highlight never lands inside a cell from vertical motion.
        let visible = self.document.visible_blocks();
        let mut candidate_index = index as i32 + direction;
        let mut candidate = None;
        while candidate_index >= 0 && (candidate_index as usize) < visible.len() {
            let candidate_block = visible[candidate_index as usize].entity.clone();
            if !candidate_block.read(cx).is_table_cell() {
                candidate = Some(candidate_block);
                break;
            }
            candidate_index += direction;
        }
        let Some(candidate) = candidate else {
            // Nothing left to hop into, so clamp the head onto the edge row of
            // the block the motion came from instead of dropping the press.
            // A table head declines to participate, and a clamp that lands on
            // the head's current offset is an inert no-op: repeated presses at
            // the document edge must not mutate state, notify, or repaint.
            if head_block.read(cx).is_table_cell() {
                return;
            }
            let preferred = px(preferred_x);
            let visible_len = head_block.read(cx).visible_len();
            let clamp_target = if direction < 0 { 0 } else { visible_len };
            let head_offset = head_block.read(cx).cursor_offset().min(visible_len);
            if clamp_target == head_offset {
                return;
            }
            match self.cross_block_selection {
                // No editor-wide selection yet: hand the span back as a plain
                // block-local selection anchored at the event's anchor offset.
                None => {
                    let anchor_offset = anchor.min(visible_len);
                    self.clear_cross_block_selection_visuals(cx);
                    head_block.update(cx, |block, cx| {
                        block.selected_range = anchor_offset.min(clamp_target)
                            ..anchor_offset.max(clamp_target);
                        block.selection_reversed = anchor_offset > clamp_target;
                        block.marked_range = None;
                        block.set_cross_block_selection_active(false);
                        block.cursor_blink_epoch = Instant::now();
                        cx.notify();
                    });
                }
                // An editor-wide selection exists: move only the focus endpoint
                // and its caret, leaving the anchor entity and offset untouched.
                Some(_) => {
                    head_block.update(cx, |block, cx| {
                        block.move_to_with_preferred_x(clamp_target, Some(preferred), cx);
                    });
                    if let Some(selection) = &mut self.cross_block_selection {
                        selection.focus.offset = clamp_target;
                    }
                    self.sync_cross_block_selection_visuals(cx);
                    cx.notify();
                }
            }
            return;
        };

        // A rendered table container paints no text and owns no focus handle, so
        // entering a table the selection does not cover yet always resolves the head
        // to a single real cell via `table_vertical_entry_cell`: the first header
        // cell when moving down, the last body row's first cell when moving up (the
        // header when there are no body rows). That keeps vertical entry row-by-row
        // instead of selecting the whole table at once, whether the selection is
        // fresh or already anchored in a block above or below the table.
        //
        // Pulling an existing selection's head back over a table it already covers
        // stays container-granular: the head lands on the container so the whole
        // table leaves the selection on one press instead of unselecting it a row at
        // a time.
        let table_already_covered = self
            .cross_block_selection
            .and_then(|selection| {
                self.cross_block_endpoint_visible_index(
                    selection.anchor.entity_id,
                    selection.anchor.offset,
                    cx,
                )
            })
            .is_some_and(|anchor_index| {
                let anchor_index = anchor_index as i32;
                anchor_index != candidate_index
                    && (anchor_index < candidate_index) == (candidate_index < index as i32)
            });
        let candidate = if direction != 0
            && !table_already_covered
            && candidate.read(cx).kind() == BlockKind::Table
        {
            self.table_vertical_entry_cell(&candidate, direction > 0, cx)
                .unwrap_or(candidate)
        } else {
            candidate
        };

        // Reuse the existing anchor once a selection exists; otherwise establish
        // it from the event, clearing stale per-block highlights and collapsing
        // the emitting block's local selection so the two never double up.
        let anchor_endpoint = match self.cross_block_selection {
            Some(existing) => existing.anchor,
            None => {
                let anchor_offset = anchor.min(emitting.read(cx).visible_len());
                self.clear_cross_block_selection_visuals(cx);
                emitting.update(cx, |block, cx| {
                    block.selected_range = anchor_offset..anchor_offset;
                    block.selection_reversed = false;
                    block.marked_range = None;
                    block.vertical_motion_x = None;
                    block.cursor_blink_epoch = Instant::now();
                    cx.notify();
                });
                CrossBlockSelectionEndpoint {
                    entity_id: block_entity_id,
                    offset: anchor_offset,
                }
            }
        };

        // Move focus into the candidate block with the caret on the edge the
        // motion came from, carrying the preferred x across block heights. A
        // rendered table container owns no focus handle (its native grid
        // registers no track_focus), so steering window focus onto it would
        // strand the next vertical keystroke on a block that cannot re-emit;
        // leave focus on the emitting block and let the selection head ride the
        // container instead.
        if candidate.read(cx).kind() != BlockKind::Table {
            self.focus_block(candidate.entity_id());
        }
        let preferred = px(preferred_x);
        let focus_offset = candidate.update(cx, |candidate, cx| {
            let offset = candidate
                .entry_offset_for_vertical_focus(direction < 0, Some(preferred))
                .min(candidate.visible_len());
            candidate.move_to_with_preferred_x(offset, Some(preferred), cx);
            offset
        });

        // When the hop lands back on the anchor's block the selection is
        // single-block again: hand it back as a plain block-local selection
        // instead of keeping the editor-wide one alive.
        if candidate.entity_id() == anchor_endpoint.entity_id {
            self.clear_cross_block_selection(cx);
            candidate.update(cx, |block, cx| {
                let start = anchor_endpoint.offset.min(focus_offset);
                let end = anchor_endpoint.offset.max(focus_offset);
                block.selected_range = start..end;
                block.selection_reversed = anchor_endpoint.offset > focus_offset;
                block.marked_range = None;
                block.set_cross_block_selection_active(false);
                block.cursor_blink_epoch = Instant::now();
                cx.notify();
            });
            return;
        }

        let selection = CrossBlockSelection {
            anchor: anchor_endpoint,
            focus: CrossBlockSelectionEndpoint {
                entity_id: candidate.entity_id(),
                offset: focus_offset,
            },
        };
        if self.cross_block_selection_is_empty(selection, cx) {
            self.cross_block_selection = None;
        } else {
            self.cross_block_selection = Some(selection);
        }
        self.sync_cross_block_selection_visuals(cx);
        cx.notify();
    }

    /// Resolves the cell a vertical motion from outside a table lands in: the
    /// first header cell entering from above, or the last body row's first cell
    /// entering from below (the header when there are no body rows). Mirrors
    /// `focus_table_entry_cell` in `events.rs` while also handing back the cell
    /// so a selection head can target it.
    fn table_vertical_entry_cell(
        &self,
        table_block: &Entity<Block>,
        from_top: bool,
        cx: &App,
    ) -> Option<Entity<Block>> {
        let runtime = table_block.read(cx).table_runtime.clone()?;
        if from_top {
            runtime.header.first().cloned()
        } else {
            runtime
                .rows
                .last()
                .and_then(|row| row.first())
                .cloned()
                .or_else(|| runtime.header.first().cloned())
        }
    }

    /// Resolves the cell a horizontal motion from outside a table lands in: the
    /// first header cell entering from the left, or the last body row's last
    /// cell entering from the right (the header's last cell when there are no
    /// body rows). Horizontal counterpart of `table_vertical_entry_cell`.
    fn table_horizontal_entry_cell(
        &self,
        table_block: &Entity<Block>,
        from_left: bool,
        cx: &App,
    ) -> Option<Entity<Block>> {
        let runtime = table_block.read(cx).table_runtime.clone()?;
        if from_left {
            runtime.header.first().cloned()
        } else {
            runtime
                .rows
                .last()
                .and_then(|row| row.last())
                .cloned()
                .or_else(|| runtime.header.last().cloned())
        }
    }

    /// Extends the editor-wide selection vertically from a caret inside a
    /// rendered table cell: row to row inside the table, and at the table's top
    /// or bottom edge the selection head hops into the adjacent visible block
    /// instead of the span collapsing.
    pub(super) fn extend_cell_selection_vertically(
        &mut self,
        table_block: &Entity<super::Block>,
        position: TableCellPosition,
        delta: i32,
        cx: &mut Context<Self>,
    ) {
        if delta == 0 {
            return;
        }
        let Some(runtime) = table_block.read(cx).table_runtime.clone() else {
            return;
        };
        let columns = runtime.header.len();
        if columns == 0 {
            return;
        }
        let max_row = runtime.rows.len();
        let Some(origin) = runtime.cell(position) else {
            return;
        };
        let origin_id = origin.entity_id();
        let head_offset = origin.read(cx).cursor_offset().min(origin.read(cx).visible_len());

        // Reuse the live anchor when a cross-block selection already exists;
        // otherwise start a fresh span at the origin caret.
        let anchor = self
            .cross_block_selection
            .map(|selection| selection.anchor)
            .unwrap_or(CrossBlockSelectionEndpoint {
                entity_id: origin_id,
                offset: head_offset,
            });

        // Inside the table: step row to row and keep the span growing.
        let next_row = position.row as i64 + delta as i64;
        if next_row >= 0 && next_row <= max_row as i64 {
            let target = TableCellPosition {
                row: next_row as usize,
                column: position.column.min(columns - 1),
            };
            if let Some(dest) = runtime.cell(target) {
                let offset = head_offset.min(dest.read(cx).visible_len());
                self.focus_block(dest.entity_id());
                dest.update(cx, move |block, cx| {
                    block.move_to(offset, cx);
                    block.cursor_blink_epoch = Instant::now();
                    cx.notify();
                });
                let selection = CrossBlockSelection {
                    anchor,
                    focus: CrossBlockSelectionEndpoint {
                        entity_id: dest.entity_id(),
                        offset,
                    },
                };
                if self.cross_block_selection_is_empty(selection, cx) {
                    self.cross_block_selection = None;
                } else {
                    self.cross_block_selection = Some(selection);
                }
                self.sync_cross_block_selection_visuals(cx);
                cx.notify();
            }
            return;
        }

        // Leaving the table at its top or bottom edge: walk past the table's
        // own cell blocks to the first adjacent visible block that is not a
        // cell, so the hop never lands inside a neighboring table.
        let visible = self.document.visible_blocks();
        let Some(index) = visible
            .iter()
            .position(|visible| visible.entity.entity_id() == table_block.entity_id())
        else {
            return;
        };
        let mut step = index as i64 + delta as i64;
        let mut candidate = None;
        while step >= 0 && (step as usize) < visible.len() {
            let candidate_block = visible[step as usize].entity.clone();
            if !candidate_block.read(cx).is_table_cell() {
                candidate = Some(candidate_block);
                break;
            }
            step += delta as i64;
        }
        let Some(candidate) = candidate else {
            return;
        };

        // A grid table candidate paints no text and owns no focus handle, so
        // land the head in its entry cell instead of on the container.
        let head = if candidate.read(cx).kind() == BlockKind::Table {
            let Some(cell) = self.table_vertical_entry_cell(&candidate, delta > 0, cx) else {
                return;
            };
            let offset = head_offset.min(cell.read(cx).visible_len());
            self.focus_block(cell.entity_id());
            cell.update(cx, move |block, cx| {
                block.move_to(offset, cx);
                block.cursor_blink_epoch = Instant::now();
                cx.notify();
            });
            (cell.entity_id(), offset)
        } else {
            self.focus_block(candidate.entity_id());
            let offset = candidate.read(cx).entry_offset_for_vertical_focus(delta < 0, None);
            candidate.update(cx, move |block, cx| {
                block.move_to_with_preferred_x(offset, None, cx);
            });
            (candidate.entity_id(), offset)
        };

        let selection = CrossBlockSelection {
            anchor,
            focus: CrossBlockSelectionEndpoint {
                entity_id: head.0,
                offset: head.1,
            },
        };
        if self.cross_block_selection_is_empty(selection, cx) {
            self.cross_block_selection = None;
        } else {
            self.cross_block_selection = Some(selection);
        }
        self.sync_cross_block_selection_visuals(cx);
        cx.notify();
    }

    /// Extends the editor-wide selection horizontally from a caret inside a
    /// rendered table cell as whole-cell runs: the first press selects the
    /// origin cell plus its neighbour in the direction of travel, and every
    /// repeat press moves the focus end one whole cell further while the
    /// anchor cell stays put. Pressing back shrinks the run one whole cell at
    /// a time until only the anchor cell remains, still selected whole; it
    /// never collapses to a caret. A horizontal step never reduces the rows a
    /// multi-row run covers, except the step that lands exactly on the anchor
    /// cell, which collapses the run to that cell. At the table's first or
    /// last cell the selection head hops out to the adjacent visible block
    /// (entering a neighbouring grid table through its entry cell) instead of
    /// collapsing.
    pub(super) fn extend_cell_selection_horizontally(
        &mut self,
        table_block: &Entity<super::Block>,
        position: TableCellPosition,
        direction: i32,
        anchor: usize,
        row_target: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        if direction == 0 {
            return;
        }
        let Some(runtime) = table_block.read(cx).table_runtime.clone() else {
            return;
        };
        let columns = runtime.header.len();
        if columns == 0 {
            return;
        }

        // Shift+Home/End supplies an explicit visual row target; keep the
        // caret-granular path for those so repeated presses stay on the row.
        if row_target.is_some() {
            self.extend_cell_selection_horizontally_at_row_edge(
                table_block,
                position,
                direction,
                anchor,
                row_target,
                cx,
            );
            return;
        }

        // Whole-cell runs: the focused cell's header-inclusive ordinal indexes
        // the row-major cell order (header row first, then body rows).
        let ordinal = position.row * columns + position.column;
        let total = columns * (runtime.rows.len() + 1);
        let Some(origin) = runtime.cell(position) else {
            return;
        };
        let visible_len = origin.read(cx).visible_len();

        // A live selection whose head is in the emitting cell but whose anchor
        // sits OUTSIDE this table cannot be represented as a whole-cell run
        // between two cell ordinals. Step it whole-cell in the anchor's frame
        // of reference instead: character-level selection inside a cell is
        // forbidden, so the head snaps to cell edges and hops out at the table
        // boundary, and the external anchor is preserved rather than replaced
        // by a fresh run at the focused cell.
        let external_anchor_with_head_here = self.cross_block_selection.as_ref().and_then(
            |selection| {
                let anchor_outside_table = self
                    .table_cell_ordinal(table_block, &selection.anchor, columns)
                    .is_none();
                (selection.focus.entity_id == origin.entity_id() && anchor_outside_table)
                    .then_some((selection.anchor, selection.focus.offset))
            },
        );
        if let Some((ext, head_offset)) = external_anchor_with_head_here {
            // Order the endpoints in visible layout: the anchor sits before or
            // after the table, which fixes which cell edge faces it.
            let anchor_key = self.cross_block_endpoint_order_key(ext.entity_id, cx);
            let table_key = self.cross_block_endpoint_order_key(table_block.entity_id(), cx);
            let Some((anchor_key, table_key)) = anchor_key.zip(table_key) else {
                // Without visible positions the frame is undecidable; fall back
                // to the row-edge extension so the press still moves the head.
                self.extend_cell_selection_horizontally_at_row_edge(
                    table_block,
                    position,
                    direction,
                    anchor,
                    row_target,
                    cx,
                );
                return;
            };
            let anchor_before = anchor_key < table_key;
            // The edge facing the anchor and the edge away from it.
            let (near_edge, far_edge) = if anchor_before {
                (0, visible_len)
            } else {
                (visible_len, 0)
            };
            // Traveling away from the anchor first selects the origin cell
            // whole; traveling back toward it shrinks the selection one edge
            // at a time.
            let expanding = if anchor_before { direction > 0 } else { direction < 0 };
            let head_offset = head_offset.min(visible_len);
            let (new_cell, new_offset) = if expanding {
                if head_offset != far_edge {
                    (origin.clone(), far_edge)
                } else {
                    let next = ordinal as i32 + direction;
                    if next < 0 || next >= total as i32 {
                        self.hop_out_of_table_edge(table_block, direction, ext, cx);
                        return;
                    }
                    let Some(cell) = runtime.cell(TableCellPosition {
                        row: next as usize / columns,
                        column: next as usize % columns,
                    }) else {
                        return;
                    };
                    let offset = if anchor_before {
                        cell.read(cx).visible_len()
                    } else {
                        0
                    };
                    (cell, offset)
                }
            } else if head_offset != near_edge {
                (origin.clone(), near_edge)
            } else {
                let next = ordinal as i32 + direction;
                if next < 0 || next >= total as i32 {
                    self.hop_out_of_table_edge(table_block, direction, ext, cx);
                    return;
                }
                let Some(cell) = runtime.cell(TableCellPosition {
                    row: next as usize / columns,
                    column: next as usize % columns,
                }) else {
                    return;
                };
                (cell, near_edge)
            };
            // A head already resting on the resolved edge of the origin cell
            // leaves the selection unchanged.
            if new_cell.entity_id() == origin.entity_id() && new_offset == head_offset {
                return;
            }
            // Commit the stepped focus while keeping the external anchor: the
            // selection stays editor-wide and never restarts inside the table.
            self.clear_cross_block_selection_visuals(cx);
            self.focus_block(new_cell.entity_id());
            self.land_cell_caret(&new_cell, new_offset, cx);
            let selection = CrossBlockSelection {
                anchor: ext,
                focus: CrossBlockSelectionEndpoint {
                    entity_id: new_cell.entity_id(),
                    offset: new_offset,
                },
            };
            if self.cross_block_selection_is_empty(selection, cx) {
                self.cross_block_selection = None;
            } else {
                self.cross_block_selection = Some(selection);
            }
            self.sync_cross_block_selection_visuals(cx);
            cx.notify();
            return;
        }

        // Reuse the live run while the focused cell is one of its endpoints.
        // The anchor endpoint is the fixed end of the run and the focus
        // endpoint the moving end, so repeat presses keep extending from the
        // same anchor cell instead of collapsing around the moving focus.
        // Any other selection starts a fresh run at the focused cell.
        let (anchor_ord, focus_ord, live_anchor) = self
            .cross_block_selection
            .and_then(|selection| {
                let anchor_ord =
                    self.table_cell_ordinal(table_block, &selection.anchor, columns)?;
                let focus_ord =
                    self.table_cell_ordinal(table_block, &selection.focus, columns)?;
                (anchor_ord < total && focus_ord < total)
                    .then_some((anchor_ord, focus_ord, Some(selection.anchor)))
            })
            .filter(|(anchor_ord, focus_ord, _)| {
                *anchor_ord == ordinal || *focus_ord == ordinal
            })
            .unwrap_or((ordinal, ordinal, None));

        // Step the moving focus endpoint one whole cell toward the direction of
        // travel, keeping a multi-row run's row coverage intact. A row-
        // crossing step that would reduce the number of rows the run covers
        // clamps the head to its own row's near edge instead of reshaping the
        // run; the sole exception is the final shrink step that lands exactly
        // on the anchor cell, which is allowed to collapse the run.
        let stepped_focus = focus_ord as i32 + direction;
        if stepped_focus < 0 || stepped_focus >= total as i32 {
            let anchor_endpoint = live_anchor.unwrap_or(CrossBlockSelectionEndpoint {
                entity_id: origin.entity_id(),
                offset: anchor.min(visible_len),
            });
            self.hop_out_of_table_edge(table_block, direction, anchor_endpoint, cx);
            return;
        }
        let stepped_ord = stepped_focus as usize;
        let anchor_row = anchor_ord / columns;
        let focus_row = focus_ord / columns;
        let stepped_row = stepped_ord / columns;
        let run_rows = focus_row.max(anchor_row) - focus_row.min(anchor_row) + 1;
        let stepped_rows = stepped_row.max(anchor_row) - stepped_row.min(anchor_row) + 1;
        let focus_ord = if run_rows > 1
            && stepped_row != focus_row
            && stepped_rows < run_rows
            && stepped_ord != anchor_ord
        {
            if direction > 0 {
                focus_row * columns + columns - 1
            } else {
                focus_row * columns
            }
        } else {
            stepped_ord
        };

        // The run spans every whole cell between the fixed anchor cell and the
        // stepped focus cell. Offset 0 marks the low end of the table and the
        // cell's full visible length its high end, so the anchor endpoint
        // always sits at the run's stationary end. A run shrunk to a single
        // cell keeps that cell selected whole instead of collapsing to a caret.
        let (low_ord, high_ord) = if focus_ord < anchor_ord {
            (focus_ord, anchor_ord)
        } else {
            (anchor_ord, focus_ord)
        };
        let Some(low_cell) = runtime.cell(TableCellPosition {
            row: low_ord / columns,
            column: low_ord % columns,
        }) else {
            return;
        };
        let Some(high_cell) = runtime.cell(TableCellPosition {
            row: high_ord / columns,
            column: high_ord % columns,
        }) else {
            return;
        };
        let (anchor_cell, anchor_offset, focus_cell, focus_offset) = if focus_ord
            >= anchor_ord
        {
            (&low_cell, 0, &high_cell, high_cell.read(cx).visible_len())
        } else {
            (
                &high_cell,
                high_cell.read(cx).visible_len(),
                &low_cell,
                0,
            )
        };

        self.clear_cross_block_selection_visuals(cx);
        self.focus_block(anchor_cell.entity_id());
        self.land_cell_caret(anchor_cell, anchor_offset, cx);
        self.focus_block(focus_cell.entity_id());
        self.land_cell_caret(focus_cell, focus_offset, cx);
        let selection = CrossBlockSelection {
            anchor: CrossBlockSelectionEndpoint {
                entity_id: anchor_cell.entity_id(),
                offset: anchor_offset,
            },
            focus: CrossBlockSelectionEndpoint {
                entity_id: focus_cell.entity_id(),
                offset: focus_offset,
            },
        };
        if self.cross_block_selection_is_empty(selection, cx) {
            self.cross_block_selection = None;
        } else {
            self.cross_block_selection = Some(selection);
        }
        self.sync_cross_block_selection_visuals(cx);
        cx.notify();
    }

    /// Header-inclusive row-major ordinal of the cell an endpoint sits in, or
    /// `None` when the endpoint is not a cell of a table with `columns` columns.
    fn table_cell_ordinal(
        &self,
        table_block: &Entity<super::Block>,
        endpoint: &CrossBlockSelectionEndpoint,
        columns: usize,
    ) -> Option<usize> {
        let binding = self.table_cell_binding(endpoint.entity_id)?;
        if binding.table_block.entity_id() != table_block.entity_id() {
            return None;
        }
        if columns == 0 {
            return None;
        }
        Some(binding.position.row * columns + binding.position.column)
    }

    /// Parks the caret at `offset` inside `cell` without altering any selection.
    fn land_cell_caret(
        &self,
        cell: &Entity<super::Block>,
        offset: usize,
        cx: &mut Context<Self>,
    ) {
        cell.update(cx, |block, cx| {
            block.move_to(offset, cx);
            block.caret_wrap_affinity = block.caret_wrap_affinity_for_offset(offset);
            block.cursor_blink_epoch = Instant::now();
            cx.notify();
        });
    }

    /// Hops the selection out of a grid table at its edge, landing the
    /// caret in the adjacent visible block (or the entry cell of a
    /// neighbouring grid table). Collapses back to a plain block-local
    /// selection when the hop lands on the anchor's own entity.
    fn hop_out_of_table_edge(
        &mut self,
        table_block: &Entity<super::Block>,
        direction: i32,
        anchor_endpoint: CrossBlockSelectionEndpoint,
        cx: &mut Context<Self>,
    ) {
        // Edge of the table: hop out to the adjacent visible block, skipping
        // entries whose block is a table cell (harmless safety; cells are not
        // visible blocks).
        let visible = self.document.visible_blocks();
        let Some(index) = visible
            .iter()
            .position(|visible| visible.entity.entity_id() == table_block.entity_id())
        else {
            return;
        };
        let mut candidate_index = index as i32 + direction;
        let mut candidate = None;
        while candidate_index >= 0 && (candidate_index as usize) < visible.len() {
            let candidate_block = visible[candidate_index as usize].entity.clone();
            if !candidate_block.read(cx).is_table_cell() {
                candidate = Some(candidate_block);
                break;
            }
            candidate_index += direction;
        }
        let Some(candidate) = candidate else {
            return;
        };

        // A grid table candidate paints no text and owns no focus handle, so
        // land the head in its entry cell: the first header cell entering from
        // the left, the last body row's last cell entering from the right.
        let (head_entity_id, focus_offset) = if candidate.read(cx).kind() == BlockKind::Table {
            let Some(cell) = self.table_horizontal_entry_cell(&candidate, direction > 0, cx)
            else {
                return;
            };
            let offset = if direction > 0 {
                0
            } else {
                cell.read(cx).visible_len()
            };
            self.focus_block(cell.entity_id());
            cell.update(cx, move |block, cx| {
                block.move_to(offset, cx);
                block.caret_wrap_affinity = if direction > 0 {
                    CaretWrapAffinity::Downstream
                } else {
                    CaretWrapAffinity::Upstream
                };
                block.cursor_blink_epoch = Instant::now();
                cx.notify();
            });
            (cell.entity_id(), offset)
        } else {
            self.focus_block(candidate.entity_id());
            let offset = if direction > 0 {
                0
            } else {
                candidate.read(cx).visible_len()
            };
            candidate.update(cx, move |block, cx| {
                block.move_to(offset, cx);
                block.caret_wrap_affinity = if direction > 0 {
                    CaretWrapAffinity::Downstream
                } else {
                    CaretWrapAffinity::Upstream
                };
                block.cursor_blink_epoch = Instant::now();
                cx.notify();
            });
            (candidate.entity_id(), offset)
        };

        // When the hop lands back on the anchor's entity the selection is
        // single-block again: hand it back as a plain block-local selection
        // instead of keeping the editor-wide one alive.
        if head_entity_id == anchor_endpoint.entity_id {
            self.clear_cross_block_selection(cx);
            let Some(target_block) = self.document.block_entity_by_id(head_entity_id) else {
                return;
            };
            target_block.update(cx, |block, cx| {
                let start = anchor_endpoint.offset.min(focus_offset);
                let end = anchor_endpoint.offset.max(focus_offset);
                block.selected_range = start..end;
                block.selection_reversed = anchor_endpoint.offset > focus_offset;
                block.marked_range = None;
                block.set_cross_block_selection_active(false);
                block.cursor_blink_epoch = Instant::now();
                cx.notify();
            });
            return;
        }

        let selection = CrossBlockSelection {
            anchor: anchor_endpoint,
            focus: CrossBlockSelectionEndpoint {
                entity_id: head_entity_id,
                offset: focus_offset,
            },
        };
        if self.cross_block_selection_is_empty(selection, cx) {
            self.cross_block_selection = None;
        } else {
            self.cross_block_selection = Some(selection);
        }
        self.sync_cross_block_selection_visuals(cx);
        cx.notify();
    }

    /// Caret-granular table-cell extension used for explicit row targets and as
    /// the fallback when a whole-cell run cannot be formed.
    fn extend_cell_selection_horizontally_at_row_edge(
        &mut self,
        table_block: &Entity<super::Block>,
        position: TableCellPosition,
        direction: i32,
        anchor: usize,
        row_target: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        if direction == 0 {
            return;
        }
        let Some(runtime) = table_block.read(cx).table_runtime.clone() else {
            return;
        };
        let columns = runtime.header.len();
        if columns == 0 {
            return;
        }
        let Some(origin) = runtime.cell(position) else {
            return;
        };
        let origin_id = origin.entity_id();
        let visible_len = origin.read(cx).visible_len();

        // Reuse the live anchor when a cross-block selection already exists;
        // otherwise start a fresh span at the origin caret, collapsing its local
        // selection to a caret so the two never double up (same handoff as the
        // non-cell path).
        let anchor_endpoint = match self.cross_block_selection {
            Some(existing) => existing.anchor,
            None => {
                let anchor_offset = anchor.min(visible_len);
                self.clear_cross_block_selection_visuals(cx);
                origin.update(cx, |block, cx| {
                    block.selected_range = anchor_offset..anchor_offset;
                    block.selection_reversed = false;
                    block.marked_range = None;
                    block.vertical_motion_x = None;
                    block.cursor_blink_epoch = Instant::now();
                    cx.notify();
                });
                CrossBlockSelectionEndpoint {
                    entity_id: origin_id,
                    offset: anchor_offset,
                }
            }
        };

        // The head is the focus endpoint while the selection lives on this
        // cell; otherwise the anchor offset is the best available head.
        let head_offset = match self.cross_block_selection {
            Some(existing) if existing.focus.entity_id == origin_id => {
                existing.focus.offset.min(visible_len)
            }
            _ => anchor_endpoint.offset,
        };

        // In-cell target exactly like the non-cell path: a row edge when the
        // event supplied one, otherwise one grapheme in the direction of travel.
        let target = {
            let block = origin.read(cx);
            match row_target {
                Some(target) => target.min(block.visible_len()),
                None if direction > 0 => block
                    .projected_move_right_target(head_offset)
                    .map_or_else(|| block.next_boundary(head_offset), |(target, _)| target),
                None => block
                    .projected_move_left_target(head_offset)
                    .map_or_else(|| block.previous_boundary(head_offset), |(target, _)| target),
            }
        };

        if target != head_offset {
            // In-cell head movement: move the caret inside the cell only; the
            // editor-wide highlight follows from the focus endpoint below.
            origin.update(cx, |block, cx| {
                block.move_to(target, cx);
                block.caret_wrap_affinity = block.caret_wrap_affinity_for_offset(target);
                block.cursor_blink_epoch = Instant::now();
                cx.notify();
            });
            // The in-cell branch must create the editor-wide selection on the
            // first press exactly like the hop branch does; otherwise the
            // widened gate would turn shift+arrow inside a cell into a bare
            // caret move with no highlight.
            let mut selection = self
                .cross_block_selection
                .take()
                .unwrap_or_else(|| CrossBlockSelection {
                    anchor: anchor_endpoint,
                    focus: CrossBlockSelectionEndpoint {
                        entity_id: origin_id,
                        offset: head_offset,
                    },
                });
            selection.focus = CrossBlockSelectionEndpoint {
                entity_id: origin_id,
                offset: target,
            };
            self.cross_block_selection = Some(selection);
            if self
                .cross_block_selection
                .is_some_and(|selection| self.cross_block_selection_is_empty(selection, cx))
            {
                self.cross_block_selection = None;
                self.clear_cross_block_selection_visuals(cx);
            } else {
                self.sync_cross_block_selection_visuals(cx);
            }
            cx.notify();
            return;
        }

        // The head already sits on the requested offset. Only the cell edge in
        // the direction of travel may hop; a mid-cell no-op must not jump cells.
        let at_edge = if direction > 0 {
            head_offset >= visible_len
        } else {
            head_offset == 0
        };
        if !at_edge {
            return;
        }

        // Cell-to-cell hop in row-major order: header cells are ordinals
        // 0..columns and body rows follow, matching
        // cross_block_endpoint_order_key's cell ranks so ordering and span
        // logic never disagree.
        let ordinal = position.row.saturating_mul(columns) + position.column;
        let total = columns * (runtime.rows.len() + 1);
        let next = ordinal as i64 + direction as i64;
        if next >= 0 && next < total as i64 {
            let next = next as usize;
            let neighbour = if next < columns {
                runtime.cell(TableCellPosition { row: 0, column: next })
            } else {
                runtime.cell(TableCellPosition {
                    row: next / columns,
                    column: next % columns,
                })
            };
            let Some(neighbour) = neighbour else {
                return;
            };
            let focus_offset = if direction > 0 {
                0
            } else {
                neighbour.read(cx).visible_len()
            };
            self.focus_block(neighbour.entity_id());
            neighbour.update(cx, move |block, cx| {
                block.move_to(focus_offset, cx);
                block.caret_wrap_affinity = if direction > 0 {
                    CaretWrapAffinity::Downstream
                } else {
                    CaretWrapAffinity::Upstream
                };
                block.cursor_blink_epoch = Instant::now();
                cx.notify();
            });
            let selection = CrossBlockSelection {
                anchor: anchor_endpoint,
                focus: CrossBlockSelectionEndpoint {
                    entity_id: neighbour.entity_id(),
                    offset: focus_offset,
                },
            };
            if self.cross_block_selection_is_empty(selection, cx) {
                self.cross_block_selection = None;
            } else {
                self.cross_block_selection = Some(selection);
            }
            self.sync_cross_block_selection_visuals(cx);
            cx.notify();
            return;
        }

        self.hop_out_of_table_edge(table_block, direction, anchor_endpoint, cx);
        return;
    }

    /// Extends the selection to a page-step landing: the anchor endpoint stays
    /// put while the head walks to the landing offset with the caret and its
    /// column anchor intact, exactly like a vertical hop but a whole page at a
    /// time. Collapses back to a plain block-local selection when the landing
    /// sits on the anchor's own block.
    pub(super) fn extend_selection_to_page_landing(
        &mut self,
        landing: &PageLanding,
        cx: &mut Context<Self>,
    ) {
        // Reuse the existing anchor once a selection exists; otherwise
        // establish it at the end of the current span opposite the head,
        // collapsing the head block to a caret so the two never double up. A
        // plain caret has an empty range, so its own offset becomes the anchor
        // either way.
        let anchor_endpoint = match self.cross_block_selection {
            Some(existing) => existing.anchor,
            None => {
                let Some(head) = self.focusable_entity_by_id(landing.head_id) else {
                    return;
                };
                let range = head.read(cx).selected_range.clone();
                let head_offset = head.read(cx).cursor_offset();
                let anchor_offset = if head_offset >= range.end {
                    range.start
                } else {
                    range.end
                };
                self.clear_cross_block_selection_visuals(cx);
                head.update(cx, |block, cx| {
                    block.selected_range = anchor_offset..anchor_offset;
                    block.selection_reversed = false;
                    block.marked_range = None;
                    block.vertical_motion_x = None;
                    block.cursor_blink_epoch = Instant::now();
                    cx.notify();
                });
                CrossBlockSelectionEndpoint {
                    entity_id: landing.head_id,
                    offset: anchor_offset,
                }
            }
        };

        // Move the head to the landing with the caret first, the same ordering
        // the plain page step uses: focusing queues a scroll-into-view pass
        // and the caller's explicit offset cancels it so the page step wins.
        self.focus_block(landing.target_id);
        let Some(target) = self.focusable_entity_by_id(landing.target_id) else {
            return;
        };
        let preferred_x = landing.preferred_x;
        let landing_offset = target.update(cx, |block, cx| {
            block.move_to_with_preferred_x(landing.target_offset, preferred_x, cx);
            // Keep the anchor alive for the next page step even when the
            // landing row was too short and the offset clamped to its end.
            block.vertical_motion_x = preferred_x;
            block.cursor_offset()
        });

        // When the landing sits back on the anchor's block the selection is
        // single-block again: hand it back as a plain block-local selection
        // instead of keeping the editor-wide one alive.
        if landing.target_id == anchor_endpoint.entity_id {
            self.clear_cross_block_selection(cx);
            target.update(cx, |block, cx| {
                let start = anchor_endpoint.offset.min(landing_offset);
                let end = anchor_endpoint.offset.max(landing_offset);
                block.selected_range = start..end;
                block.selection_reversed = anchor_endpoint.offset > landing_offset;
                block.marked_range = None;
                block.set_cross_block_selection_active(false);
                block.cursor_blink_epoch = Instant::now();
                cx.notify();
            });
            return;
        }

        let selection = CrossBlockSelection {
            anchor: anchor_endpoint,
            focus: CrossBlockSelectionEndpoint {
                entity_id: landing.target_id,
                offset: landing_offset,
            },
        };
        if self.cross_block_selection_is_empty(selection, cx) {
            self.cross_block_selection = None;
        } else {
            self.cross_block_selection = Some(selection);
        }
        self.sync_cross_block_selection_visuals(cx);
        cx.notify();
    }

    /// Moves the head of an editor-wide selection horizontally, either to the
    /// requested visual row edge or one grapheme in the direction of travel,
    /// hopping focus into the adjacent visible block when the head already
    /// sits at the emitting block's edge in that direction. The anchor never
    /// moves. Collapses back to a plain block-local selection when the hop
    /// lands on the anchor's own block.
    pub(super) fn extend_cross_block_selection_horizontally(
        &mut self,
        block_entity_id: EntityId,
        direction: i32,
        anchor: usize,
        row_target: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        // A native table cell is not a visible block: route the extension into
        // the cell-granular path before the visible-index lookup rejects it.
        if let Some(binding) = self.table_cell_binding(block_entity_id) {
            self.extend_cell_selection_horizontally(
                &binding.table_block,
                binding.position,
                direction,
                anchor,
                row_target,
                cx,
            );
            return;
        }
        let Some(index) = self.document.visible_index_for_entity_id(block_entity_id) else {
            return;
        };
        let Some(emitting) = self.document.block_entity_by_id(block_entity_id) else {
            return;
        };

        // Reuse the existing anchor once a selection exists; otherwise
        // establish it from the event, clearing stale per-block highlights and
        // collapsing the emitting block's local selection so the two never
        // double up (same handoff as the vertical path).
        let anchor_endpoint = match self.cross_block_selection {
            Some(existing) => existing.anchor,
            None => {
                let anchor_offset = anchor.min(emitting.read(cx).visible_len());
                self.clear_cross_block_selection_visuals(cx);
                emitting.update(cx, |block, cx| {
                    block.selected_range = anchor_offset..anchor_offset;
                    block.selection_reversed = false;
                    block.marked_range = None;
                    block.vertical_motion_x = None;
                    block.cursor_blink_epoch = Instant::now();
                    cx.notify();
                });
                CrossBlockSelectionEndpoint {
                    entity_id: block_entity_id,
                    offset: anchor_offset,
                }
            }
        };

        // The head is the focus endpoint while the selection lives on this
        // block; otherwise the event anchor is the best available head offset.
        let head_offset = match self.cross_block_selection {
            Some(existing) if existing.focus.entity_id == block_entity_id => {
                existing.focus.offset.min(emitting.read(cx).visible_len())
            }
            _ => anchor_endpoint.offset,
        };
        let visible_len = emitting.read(cx).visible_len();
        let target = {
            let block = emitting.read(cx);
            match row_target {
                Some(target) => target.min(block.visible_len()),
                None if direction > 0 => block
                    .projected_move_right_target(head_offset)
                    .map_or_else(|| block.next_boundary(head_offset), |(target, _)| target),
                None => block
                    .projected_move_left_target(head_offset)
                    .map_or_else(|| block.previous_boundary(head_offset), |(target, _)| target),
            }
        };

        if target != head_offset {
            // In-block head movement: move the caret within this block only;
            // the editor-wide highlight follows from the focus endpoint below.
            emitting.update(cx, |block, cx| {
                block.move_to(target, cx);
                block.caret_wrap_affinity = block.caret_wrap_affinity_for_offset(target);
                block.cursor_blink_epoch = Instant::now();
                cx.notify();
            });
            if let Some(selection) = self.cross_block_selection.as_mut() {
                selection.focus = CrossBlockSelectionEndpoint {
                    entity_id: block_entity_id,
                    offset: target,
                };
            }
            if self
                .cross_block_selection
                .is_some_and(|selection| self.cross_block_selection_is_empty(selection, cx))
            {
                self.cross_block_selection = None;
                self.clear_cross_block_selection_visuals(cx);
            } else {
                self.sync_cross_block_selection_visuals(cx);
            }
            cx.notify();
            return;
        }

        // The head already sits on the requested offset. Only a block edge in
        // the direction of travel may hop; a row edge reached mid-block is a
        // no-op so a repeated Shift+Home/End stays on the same row.
        let at_edge = if direction > 0 {
            head_offset >= visible_len
        } else {
            head_offset == 0
        };
        if !at_edge {
            return;
        }

        // Hop into the adjacent visible block, skipping table cells so the
        // caret never lands inside one.
        let visible = self.document.visible_blocks();
        let mut candidate_index = index as i32 + direction;
        let mut candidate = None;
        while candidate_index >= 0 && (candidate_index as usize) < visible.len() {
            let candidate_block = visible[candidate_index as usize].entity.clone();
            if !candidate_block.read(cx).is_table_cell() {
                candidate = Some(candidate_block);
                break;
            }
            candidate_index += direction;
        }
        let Some(candidate) = candidate else {
            return;
        };

        // Land on the edge the motion came from: entering from the left lands
        // at offset 0 (Downstream keeps the caret on the first row), entering
        // from the right lands at the block's visible end.
        self.focus_block(candidate.entity_id());
        let focus_offset = if direction > 0 { 0 } else {
            candidate.read(cx).visible_len()
        };
        candidate.update(cx, |block, cx| {
            block.move_to(focus_offset, cx);
            block.caret_wrap_affinity = if direction > 0 {
                CaretWrapAffinity::Downstream
            } else {
                CaretWrapAffinity::Upstream
            };
            block.cursor_blink_epoch = Instant::now();
            cx.notify();
        });

        // When the hop lands back on the anchor's block the selection is
        // single-block again: hand it back as a plain block-local selection
        // instead of keeping the editor-wide one alive.
        if candidate.entity_id() == anchor_endpoint.entity_id {
            self.clear_cross_block_selection(cx);
            candidate.update(cx, |block, cx| {
                let start = anchor_endpoint.offset.min(focus_offset);
                let end = anchor_endpoint.offset.max(focus_offset);
                block.selected_range = start..end;
                block.selection_reversed = anchor_endpoint.offset > focus_offset;
                block.marked_range = None;
                block.set_cross_block_selection_active(false);
                block.cursor_blink_epoch = Instant::now();
                cx.notify();
            });
            return;
        }

        let selection = CrossBlockSelection {
            anchor: anchor_endpoint,
            focus: CrossBlockSelectionEndpoint {
                entity_id: candidate.entity_id(),
                offset: focus_offset,
            },
        };
        if self.cross_block_selection_is_empty(selection, cx) {
            self.cross_block_selection = None;
        } else {
            self.cross_block_selection = Some(selection);
        }
        self.sync_cross_block_selection_visuals(cx);
        cx.notify();
    }

    /// Extends the editor-wide selection to a document boundary: the start
    /// (`to_start == true`) or the end of the visible document. Reuses an
    /// existing cross-block anchor when one is present; otherwise establishes
    /// the anchor at the caret in the active block.
    pub(super) fn extend_cross_block_selection_to_document_boundary(
        &mut self,
        to_start: bool,
        cx: &mut Context<Self>,
    ) {
        // Clone the boundary handles out of the visible list first so the
        // list borrow ends before any &mut self call below.
        let visible = self.document.visible_blocks();
        let boundary = if to_start {
            visible.first().map(|visible| visible.entity.clone())
        } else {
            visible.last().map(|visible| visible.entity.clone())
        };
        let Some(boundary) = boundary else {
            return;
        };
        let fallback = visible.first().map(|visible| visible.entity.clone());

        // Reuse the existing anchor once a selection exists; otherwise
        // establish it from the caret, clearing stale per-block highlights and
        // collapsing the anchor block's local selection so the two never
        // double up. An empty caret range makes start and end equal, so the
        // caret offset becomes the anchor either way.
        let anchor_endpoint = match self.cross_block_selection {
            Some(existing) => existing.anchor,
            None => {
                let anchor_id = self
                    .active_entity_id
                    .or_else(|| fallback.as_ref().map(|entity| entity.entity_id()));
                let Some(anchor_id) = anchor_id else {
                    return;
                };
                let Some(anchor_block) = self.document.block_entity_by_id(anchor_id) else {
                    return;
                };
                let anchor_offset = {
                    let range = anchor_block.read(cx).selected_range.clone();
                    if to_start {
                        range.end
                    } else {
                        range.start
                    }
                };
                self.clear_cross_block_selection_visuals(cx);
                anchor_block.update(cx, |block, cx| {
                    block.selected_range = anchor_offset..anchor_offset;
                    block.selection_reversed = false;
                    block.marked_range = None;
                    block.vertical_motion_x = None;
                    block.cursor_blink_epoch = Instant::now();
                    cx.notify();
                });
                CrossBlockSelectionEndpoint {
                    entity_id: anchor_id,
                    offset: anchor_offset,
                }
            }
        };

        // Focus lands on the boundary block with the caret on the boundary
        // offset: offset 0 at the document start, the visible end at the
        // document end.
        let focus_offset = if to_start {
            0
        } else {
            boundary.read(cx).visible_len()
        };
        self.focus_block(boundary.entity_id());
        Self::reset_block_cursor(&boundary, focus_offset, cx);

        let selection = CrossBlockSelection {
            anchor: anchor_endpoint,
            focus: CrossBlockSelectionEndpoint {
                entity_id: boundary.entity_id(),
                offset: focus_offset,
            },
        };
        if self.cross_block_selection_is_empty(selection, cx) {
            self.cross_block_selection = None;
        } else {
            self.cross_block_selection = Some(selection);
        }
        self.sync_cross_block_selection_visuals(cx);
        cx.notify();
    }

    /// Extends the editor-wide selection to the block adjacent to the
    /// caret's block: the previous one (`to_start == true`) or the next one.
    /// The anchor stays at the caret in the active block; focus lands on the
    /// far edge of the neighbour, so the whole neighbouring paragraph
    /// highlights once the span is normalized. At the document edges the
    /// request finds no neighbour and is a no-op.
    pub(super) fn extend_cross_block_selection_to_neighbor_block(
        &mut self,
        to_start: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(anchor_id) = self.active_entity_id else {
            return;
        };
        let Some(anchor_block) = self.document.block_entity_by_id(anchor_id) else {
            return;
        };
        // Clone the neighbor handles out of the visible list first so the
        // list borrow ends before any &mut self call below.
        let visible_ids: Vec<_> = self
            .document
            .visible_blocks()
            .iter()
            .map(|visible| visible.entity.entity_id())
            .collect();
        let Some(origin_index) = visible_ids.iter().position(|id| *id == anchor_id) else {
            return;
        };
        let neighbor_index = if to_start {
            origin_index.checked_sub(1)
        } else {
            origin_index.checked_add(1)
        };
        let Some(neighbor_index) = neighbor_index.filter(|index| *index < visible_ids.len())
        else {
            return;
        };
        let Some(neighbor) = self.document.block_entity_by_id(visible_ids[neighbor_index]) else {
            return;
        };

        // The anchor is where the caret sits in the active block. Reuse an
        // existing selection's anchor so repeated presses keep the original
        // origin; otherwise collapse the caret to the boundary offset.
        let anchor_endpoint = match self.cross_block_selection {
            Some(existing) => existing.anchor,
            None => {
                let anchor_offset = {
                    let range = anchor_block.read(cx).selected_range.clone();
                    if to_start {
                        range.start
                    } else {
                        range.end
                    }
                };
                self.clear_cross_block_selection_visuals(cx);
                anchor_block.update(cx, |block, cx| {
                    block.selected_range = anchor_offset..anchor_offset;
                    block.selection_reversed = false;
                    block.marked_range = None;
                    block.vertical_motion_x = None;
                    block.cursor_blink_epoch = Instant::now();
                    cx.notify();
                });
                CrossBlockSelectionEndpoint {
                    entity_id: anchor_id,
                    offset: anchor_offset,
                }
            }
        };

        let focus_offset = if to_start {
            0
        } else {
            neighbor.read(cx).visible_len()
        };
        self.focus_block(neighbor.entity_id());
        Self::reset_block_cursor(&neighbor, focus_offset, cx);

        let selection = CrossBlockSelection {
            anchor: anchor_endpoint,
            focus: CrossBlockSelectionEndpoint {
                entity_id: neighbor.entity_id(),
                offset: focus_offset,
            },
        };
        if self.cross_block_selection_is_empty(selection, cx) {
            self.cross_block_selection = None;
        } else {
            self.cross_block_selection = Some(selection);
        }
        self.sync_cross_block_selection_visuals(cx);
        cx.notify();
    }

    /// Starts a rendered drag selection from the block under a pointer position.
    fn begin_cross_block_drag_at_point(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let had_selection = self.cross_block_selection.take().is_some();
        let changed_visuals = self.clear_cross_block_selection_visuals(cx);
        let changed = had_selection || changed_visuals;
        self.cross_block_drag = self
            .cross_block_endpoint_for_point(position, cx)
            .map(|anchor| CrossBlockDrag { anchor });
        if changed {
            cx.notify();
        }
    }

    /// Captures a left-button rendered drag anchor before block handlers run.
    pub(super) fn on_editor_capture_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button != MouseButton::Left {
            cx.propagate();
            return;
        }

        if self.view_mode != ViewMode::Rendered {
            cx.propagate();
            return;
        }

        self.rendered_select_all_cycle = None;
        self.begin_cross_block_drag_at_point(event.position, cx);
        cx.propagate();
    }

    /// Extends a rendered drag across visible blocks and updates highlights.
    pub(super) fn on_editor_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !event.dragging() {
            return;
        }
        let Some(drag) = self.cross_block_drag else {
            return;
        };
        let Some(focus) = self.cross_block_endpoint_for_point(event.position, cx) else {
            return;
        };

        if self.cross_block_selection.is_none() && drag.anchor.entity_id == focus.entity_id {
            return;
        }

        let selection = CrossBlockSelection {
            anchor: drag.anchor,
            focus,
        };
        if self.cross_block_selection_is_empty(selection, cx) {
            self.cross_block_selection = None;
        } else {
            self.cross_block_selection = Some(selection);
        }
        self.sync_cross_block_selection_visuals(cx);
        cx.notify();
    }

    /// Ends an editor drag and any block-local pointer selection sessions.
    pub(super) fn on_editor_mouse_up(
        &mut self,
        _event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cross_block_drag = None;
        self.end_block_pointer_selection_sessions(cx);
        // The drag just settled, so re-sync to reveal delimiters across the
        // selection. Nothing else re-syncs after a release.
        self.sync_cross_block_selection_visuals(cx);
    }

    /// Copies a cross-block Markdown selection or lets block copy handle the action.
    pub(super) fn on_copy_capture(
        &mut self,
        _: &Copy,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(markdown) = self.cross_block_selected_markdown(cx) else {
            cx.propagate();
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(markdown));
        cx.stop_propagation();
    }

    /// Copies and removes a cross-block selection or delegates to the focused block.
    pub(super) fn on_cut_capture(&mut self, _: &Cut, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(markdown) = self.cross_block_selected_markdown(cx) else {
            cx.propagate();
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(markdown));
        self.delete_cross_block_selection(cx);
        cx.stop_propagation();
    }

    /// Deletes a cross-block selection or delegates forward delete to the block.
    pub(super) fn on_delete_capture(
        &mut self,
        _: &Delete,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.delete_cross_block_selection(cx) {
            cx.propagate();
            return;
        }
        cx.stop_propagation();
    }

    /// Deletes a cross-block selection or delegates backward delete to the block.
    pub(super) fn on_delete_back_capture(
        &mut self,
        _: &DeleteBack,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.delete_cross_block_selection(cx) {
            cx.propagate();
            return;
        }
        cx.stop_propagation();
    }

    /// Checks for a forward selection spanning the first through last visible blocks.
    fn rendered_document_is_fully_selected(&self, cx: &App) -> bool {
        let visible = self.document.visible_blocks().to_vec();
        let Some(first) = visible.first() else {
            return false;
        };
        let Some(last) = visible.last() else {
            return false;
        };
        let Some(selection) = self.cross_block_selection else {
            return false;
        };
        let last_len = last.entity.read(cx).visible_len();
        selection.anchor
            == CrossBlockSelectionEndpoint {
                entity_id: first.entity.entity_id(),
                offset: 0,
            }
            && selection.focus
                == CrossBlockSelectionEndpoint {
                    entity_id: last.entity.entity_id(),
                    offset: last_len,
                }
    }

    /// Selects only the focused block's visible text for the first Select All press.
    fn select_focused_block_text_for_rendered_select_all(
        &mut self,
        block: Entity<Block>,
        cx: &mut Context<Self>,
    ) {
        self.clear_cross_block_selection(cx);
        self.end_block_pointer_selection_sessions(cx);
        self.clear_table_axis_preview(cx);
        self.clear_table_axis_selection(cx);
        block.update(cx, |block, cx| {
            let len = block.visible_len();
            block.selected_range = 0..len;
            block.selection_reversed = false;
            block.marked_range = None;
            block.vertical_motion_x = None;
            block.cursor_blink_epoch = std::time::Instant::now();
            cx.notify();
        });
        self.active_entity_id = Some(block.entity_id());
        cx.notify();
    }

    /// Selects the full visible rendered document as an editor-wide range.
    fn select_all_rendered_document(&mut self, cx: &mut Context<Self>) {
        if self.rendered_document_is_fully_selected(cx) {
            return;
        }

        let visible = self.document.visible_blocks().to_vec();
        let Some(first) = visible.first() else {
            return;
        };
        let Some(last) = visible.last() else {
            return;
        };
        let first_id = first.entity.entity_id();
        let last_id = last.entity.entity_id();
        let last_len = last.entity.read(cx).visible_len();

        self.end_block_pointer_selection_sessions(cx);
        self.dismiss_contextual_overlays(cx);
        self.clear_table_axis_preview(cx);
        self.clear_table_axis_selection(cx);
        for visible in &visible {
            visible.entity.update(cx, |block, cx| {
                let cursor = block.cursor_offset();
                let collapsed = cursor..cursor;
                if block.selected_range != collapsed {
                    block.selected_range = collapsed;
                    cx.notify();
                }
            });
        }

        self.cross_block_drag = None;
        self.cross_block_selection = Some(CrossBlockSelection {
            anchor: CrossBlockSelectionEndpoint {
                entity_id: first_id,
                offset: 0,
            },
            focus: CrossBlockSelectionEndpoint {
                entity_id: last_id,
                offset: last_len,
            },
        });
        self.sync_cross_block_selection_visuals(cx);
        cx.notify();
    }

    /// Cycles Select All from current block to full rendered document.
    pub(super) fn on_rendered_select_all_press(
        &mut self,
        block: Entity<Block>,
        cx: &mut Context<Self>,
    ) {
        if self.view_mode != ViewMode::Rendered {
            self.rendered_select_all_cycle = None;
            return;
        }

        let now = std::time::Instant::now();
        let block_id = block.entity_id();
        let count = match self.rendered_select_all_cycle {
            Some(cycle)
                if cycle.entity_id == block_id
                    && now.duration_since(cycle.last_pressed_at)
                        <= Self::RENDERED_SELECT_ALL_CYCLE_WINDOW =>
            {
                cycle.count.saturating_add(1)
            }
            _ => 1,
        }
        .min(3);

        self.rendered_select_all_cycle = Some(super::RenderedSelectAllCycle {
            entity_id: block_id,
            count,
            last_pressed_at: now,
        });

        if count == 1 {
            self.select_focused_block_text_for_rendered_select_all(block, cx);
        } else {
            self.select_all_rendered_document(cx);
        }
    }

    /// Captures an editor-wide selection as a directional source-byte range.
    pub(super) fn cross_block_source_selection_snapshot(
        &self,
        cx: &App,
    ) -> Option<UndoSelectionSnapshot> {
        let normalized = self.normalized_cross_block_selection(cx)?;
        let range = self.cross_block_source_range_for_normalized(normalized, cx)?;
        Some(UndoSelectionSnapshot {
            range,
            reversed: normalized.reversed,
        })
    }

    /// Restores a nonempty source snapshot spanning distinct visible blocks.
    /// Returns false when its endpoints cannot form a cross-block selection.
    pub(super) fn apply_cross_block_selection_snapshot_if_possible(
        &mut self,
        snapshot: &UndoSelectionSnapshot,
        cx: &mut Context<Self>,
    ) -> bool {
        if snapshot.range.is_empty() {
            return false;
        }

        let mappings = self.build_source_target_mappings(cx);
        let Some(start) = self.endpoint_for_source_offset(snapshot.range.start, &mappings, cx)
        else {
            return false;
        };
        let Some(end) = self.endpoint_for_source_offset(snapshot.range.end, &mappings, cx) else {
            return false;
        };
        let Some(start_index) =
            self.cross_block_endpoint_visible_index(start.entity_id, start.offset, cx)
        else {
            return false;
        };
        let Some(end_index) =
            self.cross_block_endpoint_visible_index(end.entity_id, end.offset, cx)
        else {
            return false;
        };
        if start_index == end_index && start.entity_id == end.entity_id {
            return false;
        }

        self.cross_block_selection = Some(if snapshot.reversed {
            CrossBlockSelection {
                anchor: end,
                focus: start,
            }
        } else {
            CrossBlockSelection {
                anchor: start,
                focus: end,
            }
        });
        self.cross_block_drag = None;
        self.sync_cross_block_selection_visuals(cx);
        let focus = if snapshot.reversed { start } else { end };
        self.focus_block(focus.entity_id);
        cx.notify();
        true
    }

    /// Resolves a pointer position to the nearest visible block text offset.
    fn cross_block_endpoint_for_point(
        &self,
        position: Point<Pixels>,
        cx: &App,
    ) -> Option<CrossBlockSelectionEndpoint> {
        let mut previous: Option<(Entity<Block>, Bounds<Pixels>)> = None;
        for visible in self.document.visible_blocks() {
            let entity = visible.entity.clone();
            let bounds = entity.read(cx).last_bounds;
            let Some(bounds) = bounds else {
                continue;
            };

            if position.y < bounds.top() {
                if let Some((previous, _)) = previous {
                    let offset = previous.read(cx).visible_len();
                    return Some(CrossBlockSelectionEndpoint {
                        entity_id: previous.entity_id(),
                        offset,
                    });
                }
                return Some(CrossBlockSelectionEndpoint {
                    entity_id: entity.entity_id(),
                    offset: 0,
                });
            }

            if position.y <= bounds.bottom() {
                let offset = entity.read(cx).index_for_mouse_position(position);
                return Some(CrossBlockSelectionEndpoint {
                    entity_id: entity.entity_id(),
                    offset,
                });
            }

            previous = Some((entity, bounds));
        }

        previous.map(|(entity, _)| CrossBlockSelectionEndpoint {
            entity_id: entity.entity_id(),
            offset: entity.read(cx).visible_len(),
        })
    }

    /// Status-bar caret position for a caret resting inside a rendered table
    /// cell.
    ///
    /// A cell-anchored endpoint has no document offset of its own, so the
    /// raw-source caret reports the table's own line no matter which row holds
    /// the focus. This maps the focused cell onto its visual row inside the
    /// table and returns the document line and column the user sees. Returns
    /// `None` for any focus that is not a native table cell.
    pub(super) fn rendered_status_caret_position(&self, cx: &App) -> Option<(usize, usize)> {
        let focus = self.cross_block_selection.map(|selection| selection.focus)?;
        let binding = self.table_cell_binding(focus.entity_id)?;
        let table = binding.table_block.clone();
        let rows = self.selection_rows(cx);
        let index = self.selection_row_index_of(&rows, focus.entity_id)?;
        let span = self.selection_row_outer_span(&rows, focus.entity_id)?;
        // The span starts at the focused row; walk back to the table's first row
        // so the offset is measured from the header, not from the focused cell.
        let mut start = index;
        while start > 0 && rows[start - 1].outer_index == rows[index].outer_index {
            start -= 1;
        }
        debug_assert!(start < span.end);
        let columns = table
            .read(cx)
            .table_runtime
            .as_ref()
            .map(|runtime| runtime.header.len().max(1))
            .unwrap_or(1);
        let row_in_table = index.saturating_sub(start);
        let body_row = row_in_table / columns;
        // GFM source order is header row, delimiter row, then one line per body
        // row, so body rows sit one line lower than their body index.
        let line_in_table = if body_row == 0 { 0 } else { body_row + 1 };
        let column_in_table = row_in_table % columns;
        let mappings = self.source_mapping_by_entity_id(cx);
        let anchor = rows
            .get(start)
            .and_then(|row| mappings.get(&row.entity.entity_id()))
            .map(|mapping| mapping.full_source_range.start)?;
        let text = self.current_document_source(cx);
        let clamped = anchor.min(text.len());
        let lines_before = text[..clamped].matches('\n').count();
        Some((
            lines_before + 1 + line_in_table,
            column_in_table + focus.offset + 1,
        ))
    }

    /// Ordering key for an endpoint: a native table cell is resolved through its
    /// binding first, so it ranks inside its container table (header row cells
    /// rank 1.., body rows follow) and never collides with an unrelated block
    /// index or reads as an empty span. Any other entity uses its own visible
    /// index and ranks 0.
    fn cross_block_endpoint_order_key(&self, entity: EntityId, cx: &App) -> Option<(usize, usize)> {
        if let Some(binding) = self.table_cell_binding(entity) {
            let index = self
                .document
                .visible_index_for_entity_id(binding.table_block.entity_id())?;
            let table = binding.table_block.read(cx);
            let runtime = table.table_runtime.as_ref()?;
            let columns = runtime.header.len().max(1);
            return Some((
                index,
                1 + binding.position.row.saturating_mul(columns) + binding.position.column,
            ));
        }
        if let Some(index) = self.document.visible_index_for_entity_id(entity) {
            return Some((index, 0));
        }
        None
    }

    /// Visible index of the owned visible block for an endpoint: the block's own
    /// index when the entity is a rendered block, or the owning table's index when
    /// it is a native table cell. Returns `None` when the entity resolves to
    /// neither.
    fn cross_block_endpoint_visible_index(
        &self,
        entity: EntityId,
        _offset: usize,
        cx: &App,
    ) -> Option<usize> {
        self.cross_block_endpoint_order_key(entity, cx).map(|key| key.0)
    }

    /// Treats missing blocks and coincident endpoints as empty selections.
    fn cross_block_selection_is_empty(
        &self,
        selection: CrossBlockSelection,
        cx: &App,
    ) -> bool {
        let Some(anchor_key) =
            self.cross_block_endpoint_order_key(selection.anchor.entity_id, cx)
        else {
            return true;
        };
        let Some(focus_key) = self.cross_block_endpoint_order_key(selection.focus.entity_id, cx)
        else {
            return true;
        };
        anchor_key == focus_key && selection.anchor.offset == selection.focus.offset
    }

    /// Clamps endpoints and orders them by visible position, retaining direction.
    fn normalized_cross_block_selection(&self, cx: &App) -> Option<NormalizedCrossBlockSelection> {
        let selection = self.cross_block_selection?;
        let anchor = self.clamp_cross_block_endpoint(selection.anchor, cx)?;
        let focus = self.clamp_cross_block_endpoint(selection.focus, cx)?;
        let anchor_index =
            self.cross_block_endpoint_visible_index(anchor.entity_id, anchor.offset, cx)?;
        let focus_index =
            self.cross_block_endpoint_visible_index(focus.entity_id, focus.offset, cx)?;
        let Some(anchor_key) = self.cross_block_endpoint_order_key(anchor.entity_id, cx) else {
            return None;
        };
        let Some(focus_key) = self.cross_block_endpoint_order_key(focus.entity_id, cx) else {
            return None;
        };
        let reversed = focus_key < anchor_key
            || (focus_key == anchor_key && focus.offset < anchor.offset);
        let (start, end, start_index, end_index) = if reversed {
            (focus, anchor, focus_index, anchor_index)
        } else {
            (anchor, focus, anchor_index, focus_index)
        };
        if anchor_key == focus_key && start.offset == end.offset {
            return None;
        }
        Some(NormalizedCrossBlockSelection {
            start,
            end,
            start_index,
            end_index,
            reversed,
            spans_multiple_positions: anchor_key != focus_key,
        })
    }

    /// Clamps an endpoint to its current block's visible byte length.
    fn clamp_cross_block_endpoint(
        &self,
        endpoint: CrossBlockSelectionEndpoint,
        cx: &App,
    ) -> Option<CrossBlockSelectionEndpoint> {
        let entity = match self.document.block_entity_by_id(endpoint.entity_id) {
            Some(entity) => entity,
            None => self
                .table_cell_binding(endpoint.entity_id)
                .map(|binding| binding.cell.clone())?,
        };
        let len = entity.read(cx).visible_len();
        Some(CrossBlockSelectionEndpoint {
            entity_id: endpoint.entity_id,
            offset: endpoint.offset.min(len),
        })
    }

    /// Projects the editor-wide selection into each visible block's highlight range.
    fn sync_cross_block_selection_visuals(&mut self, cx: &mut Context<Self>) {
        let normalized = self.normalized_cross_block_selection(cx);
        // Ownership of a vertical handoff is a property of the editor-wide
        // selection, not of a block's own highlight: a block's projected range
        // can legitimately be empty (e.g. a caret landing at offset 0) while
        // the selection still spans it. Every block whose visible index falls
        // inside the span owns the handoff, regardless of drag state.
        let span = normalized
            .as_ref()
            .map(|selection| (selection.start_index, selection.end_index));
        // Delimiters are revealed only once the drag is over. While it is in
        // flight the expansion would lengthen text under the moving pointer and
        // make the selection jump. Delimiter reveal on a settled selection is
        // also opt-in via `reveal_source_on_focus`, so no selection change (mouse
        // drag release, Shift+Arrow extension) can flip a block from rendered to
        // raw source while that preference is off.
        let settled = self.cross_block_drag.is_none()
            && crate::config::EditorSettings::reveal_source_on_focus(cx);
        let visible_blocks = self.document.visible_blocks().to_vec();
        for (index, visible) in visible_blocks.into_iter().enumerate() {
            let next_range = normalized.and_then(|selection| {
                if index < selection.start_index || index > selection.end_index {
                    return None;
                }
                let block = visible.entity.read(cx);
                let len = block.visible_len();
                let range = if selection.start_index == selection.end_index {
                    selection.start.offset.min(len)..selection.end.offset.min(len)
                } else if index == selection.start_index {
                    selection.start.offset.min(len)..len
                } else if index == selection.end_index {
                    0..selection.end.offset.min(len)
                } else {
                    0..len
                };
                // An empty projection stays None because a collapsed head
                // highlights nothing; continuity across a zero-text block is
                // carried by `cross_block_selection_active`, derived from the span alone.
                (!range.is_empty()).then_some(range)
            });

            let next_settled = settled && next_range.is_some();
            visible.entity.update(cx, |block, cx| {
                // The offsets above were measured against the block's CURRENT
                // text. Revealing delimiters lengthens it, so a range captured
                // before expansion has to be mapped into the expanded space or
                // the highlight would cover the wrong characters.
                let next_range = match (next_range.clone(), next_settled) {
                    (Some(range), true) if !block.editor_selection_settled => {
                        Some(block.clean_to_current_range(range))
                    }
                    (range, _) => range,
                };
                let next_active = span.map_or(false, |(start_index, end_index)| {
                    index >= start_index && index <= end_index
                });
                if block.editor_selection_range != next_range
                    || block.editor_selection_settled != next_settled
                    || block.cross_block_selection_active != next_active
                {
                    block.editor_selection_range = next_range;
                    block.editor_selection_settled = next_settled;
                    // A block owns a vertical handoff while the editor-wide
                    // selection spans it, even if its own range is empty.
                    block.set_cross_block_selection_active(next_active);
                    cx.notify();
                }
            });
        }
        // A rendered table container paints no text, so the cross-block
        // selection must re-derive every table cell highlight from the
        // container's `cross_block_selection_active` flag.
        self.sync_table_axis_visuals(cx);
        // Cells are not visible blocks, so the loop above never reaches them;
        // each covered cell owns a projected range of its own instead.
        self.sync_table_cell_selection_visuals(cx);
    }

    /// True when the editor-wide selection covers one rendered table cell
    /// whole, which is how a whole-cell run looks once shrinking has walked
    /// it back to its anchor cell.
    fn cross_block_selection_covers_table_cell_whole(
        &self,
        normalized: &NormalizedCrossBlockSelection,
        cx: &App,
    ) -> bool {
        if normalized.start.entity_id != normalized.end.entity_id || normalized.start.offset != 0 {
            return false;
        }
        let Some(binding) = self.table_cell_binding(normalized.start.entity_id) else {
            return false;
        };
        let visible_len = binding.cell.read(cx).visible_len();
        visible_len > 0 && visible_len == normalized.end.offset
    }

    /// Maps the editor-wide selection onto the cells of `table` it covers.
    /// Returns `None` when there is no cross-block selection, when it does not
    /// touch the table, or when the table has no cells. The span follows
    /// endpoint key order rather than anchor/focus direction: an endpoint that
    /// sorts before the table covers from its first cell, one that sorts after
    /// covers through its last cell, and an endpoint that lands on the
    /// container itself covers the whole table from that edge. A whole-cell run
    /// that has shrunk back to a single cell still projects that cell, because
    /// shrinking leaves the anchor cell selected whole rather than collapsing
    /// it to a caret.
    pub(super) fn cross_block_table_cell_span(
        &self,
        table: &Entity<Block>,
        cx: &App,
    ) -> Option<TableCellLinearSpan> {
        let normalized = self.normalized_cross_block_selection(cx)?;
        // A whole-cell run that shrank back to one cell keeps that cell
        // selected whole, so it still projects that single cell. Any other
        // selection confined to one position keeps the empty projection so a
        // collapsed head highlights nothing.
        if !normalized.spans_multiple_positions
            && !self.cross_block_selection_covers_table_cell_whole(&normalized, cx)
        {
            return None;
        }
        let table_index = self
            .document
            .visible_index_for_entity_id(table.entity_id())?;
        if normalized.start_index > table_index || normalized.end_index < table_index {
            return None;
        }
        let runtime = table.read(cx).table_runtime.as_ref()?;
        let columns = runtime.header.len().max(1);
        let total = columns.saturating_mul(runtime.rows.len() + 1);
        if total == 0 {
            return None;
        }
        // An endpoint that resolves into this table ranks inside it; one that
        // resolves elsewhere (or lands on the container itself) extends the
        // span to the matching table edge.
        let start = if normalized.start_index < table_index {
            0
        } else {
            let key = self
                .cross_block_endpoint_order_key(normalized.start.entity_id, cx)
                .filter(|key| key.0 == table_index)?;
            // A container endpoint ranks 0 and covers the whole table from
            // its first cell; a cell endpoint ranks 1.., one ordinal above
            // its linear index.
            if key.1 == 0 {
                0
            } else {
                (key.1 - 1).min(total - 1)
            }
        };
        let end = if normalized.end_index > table_index {
            total - 1
        } else {
            let key = self
                .cross_block_endpoint_order_key(normalized.end.entity_id, cx)
                .filter(|key| key.0 == table_index)?;
            // A container endpoint ranks 0 and covers the whole table through
            // its last cell; a cell endpoint ranks 1.., one ordinal above its
            // linear index.
            if key.1 == 0 {
                total - 1
            } else {
                (key.1 - 1).min(total - 1)
            }
        };
        if start > end {
            return None;
        }
        Some(TableCellLinearSpan { start, end })
    }

    /// Projects the editor-wide selection onto each table cell. Cells are not
    /// visible blocks, so the container's own projection cannot paint them;
    /// instead every covered cell owns a projected range of its own, with the
    /// endpoint cells painting partially and interior cells fully. The span
    /// comes from [`Self::cross_block_table_cell_span`], the same source of
    /// truth serialization uses, so paint never disagrees with copied text.
    /// Cells outside the span paint nothing. `editor_selection_settled` is
    /// left untouched: cells never settle a caret.
    fn sync_table_cell_selection_visuals(&mut self, cx: &mut Context<Self>) {
        let normalized = self.normalized_cross_block_selection(cx);
        let tables = self
            .document
            .visible_blocks()
            .to_vec()
            .into_iter()
            .map(|visible| visible.entity)
            .filter(|entity| {
                let block = entity.read(cx);
                block.kind() == BlockKind::Table && block.table_runtime.is_some()
            })
            .collect::<Vec<_>>();

        for table in &tables {
            let Some(runtime) = table.read(cx).table_runtime.clone() else {
                continue;
            };
            let table_index = self.document.visible_index_for_entity_id(table.entity_id());
            let span = self.cross_block_table_cell_span(table, cx);
            // Endpoint offsets that fall inside this table make the first and
            // last covered cells paint partially. An endpoint that resolves
            // elsewhere, or that lands on the container itself, leaves the
            // matching edge fully covered.
            let start_offset = normalized.as_ref().and_then(|normalized| {
                let table_index = table_index?;
                let key =
                    self.cross_block_endpoint_order_key(normalized.start.entity_id, cx)?;
                let covers_start = key.0 == table_index
                    && key.1 >= 1
                    && span.is_some_and(|span| key.1 - 1 == span.start);
                covers_start.then_some(normalized.start.offset)
            });
            let end_offset = normalized.as_ref().and_then(|normalized| {
                let table_index = table_index?;
                let key = self.cross_block_endpoint_order_key(normalized.end.entity_id, cx)?;
                let covers_end = key.0 == table_index
                    && key.1 >= 1
                    && span.is_some_and(|span| key.1 - 1 == span.end);
                covers_end.then_some(normalized.end.offset)
            });

            let mut cells = Vec::new();
            cells.extend(runtime.header.iter().cloned());
            for row in runtime.rows.iter() {
                cells.extend(row.iter().cloned());
            }

            for (ordinal, cell) in cells.iter().enumerate() {
                let next_range = span.and_then(|span| {
                    if ordinal < span.start || ordinal > span.end {
                        return None;
                    }
                    let len = cell.read(cx).visible_len();
                    // Empty projections stay `None` so a collapsed head
                    // highlights nothing, matching the container behavior.
                    let range = if ordinal == span.start && start_offset.is_some() {
                        start_offset.unwrap().min(len)..len
                    } else if ordinal == span.end && end_offset.is_some() {
                        0..end_offset.unwrap().min(len)
                    } else {
                        0..len
                    };
                    (!range.is_empty()).then_some(range)
                });
                let next_active =
                    span.is_some_and(|span| ordinal >= span.start && ordinal <= span.end);
                cell.update(cx, |block, cx| {
                    if block.editor_selection_range != next_range
                        || block.cross_block_selection_active != next_active
                    {
                        block.editor_selection_range = next_range;
                        block.set_cross_block_selection_active(next_active);
                        cx.notify();
                    }
                });
            }
        }
    }

    /// Indexes editable source mappings by block entity ID.
    fn source_mapping_by_entity_id(&self, cx: &App) -> HashMap<EntityId, SourceTargetMapping> {
        self.build_source_target_mappings(cx)
            .into_iter()
            .map(|mapping| (mapping.entity.entity_id(), mapping))
            .collect()
    }

    /// Converts a visible block endpoint to an absolute source-byte offset.
    fn endpoint_source_offset(
        &self,
        endpoint: CrossBlockSelectionEndpoint,
        mappings: &HashMap<EntityId, SourceTargetMapping>,
        cx: &App,
    ) -> Option<usize> {
        let mapping = mappings.get(&endpoint.entity_id)?;
        let block = mapping.entity.read(cx);
        let visible_len = block.visible_len();
        if endpoint.offset == 0 {
            return Some(mapping.full_source_range.start);
        }
        if endpoint.offset >= visible_len {
            return Some(mapping.full_source_range.end);
        }
        let markdown_offset = block
            .current_range_to_markdown_range(endpoint.offset..endpoint.offset)
            .start;
        let max_content = mapping.content_to_source.len().saturating_sub(1);
        Some(
            mapping.full_source_range.start
                + mapping.content_to_source[markdown_offset.min(max_content)] as usize,
        )
    }

    pub(super) fn endpoint_for_source_offset(
        &self,
        offset: usize,
        mappings: &[SourceTargetMapping],
        cx: &App,
    ) -> Option<CrossBlockSelectionEndpoint> {
        let mapping = mappings.iter().min_by_key(|mapping| {
            Self::source_offset_distance(&mapping.full_source_range, offset)
        })?;
        let local = if offset <= mapping.full_source_range.start {
            0
        } else if offset >= mapping.full_source_range.end {
            mapping.full_source_range.len()
        } else {
            offset - mapping.full_source_range.start
        };
        let content_offset = mapping.source_to_content
            [local.min(mapping.source_to_content.len().saturating_sub(1))]
            as usize;
        let block = mapping.entity.read(cx);
        Some(CrossBlockSelectionEndpoint {
            entity_id: mapping.entity.entity_id(),
            offset: block.markdown_offset_to_current_offset(content_offset),
        })
    }

    /// Finds the source span, expanding across any included atomic blocks.
    fn cross_block_source_range_for_normalized(
        &self,
        selection: NormalizedCrossBlockSelection,
        cx: &App,
    ) -> Option<Range<usize>> {
        let (mapping_list, block_ranges) = self.build_source_target_mappings_with_block_ranges(cx);
        let mappings: HashMap<EntityId, SourceTargetMapping> = mapping_list
            .into_iter()
            .map(|mapping| (mapping.entity.entity_id(), mapping))
            .collect();
        let visible = self.document.visible_blocks();

        // Resolve an endpoint to a source offset. Atomic blocks (tables, etc.)
        // carry no per-block text mapping, so endpoint_source_offset returns
        // None for them; fall back to the block's own source span, picking the
        // side that keeps the block inside the selection.
        let endpoint_offset =
            |endpoint: CrossBlockSelectionEndpoint, index: usize, at_end: bool| -> Option<usize> {
                if let Some(offset) = self.endpoint_source_offset(endpoint, &mappings, cx) {
                    return Some(offset);
                }
                let entity = visible.get(index)?.entity.clone();
                let range = block_ranges.get(&entity.entity_id())?;
                Some(if at_end { range.end } else { range.start })
            };

        let start = endpoint_offset(selection.start, selection.start_index, false)?;
        let end = endpoint_offset(selection.end, selection.end_index, true)?;
        let (mut lo, mut hi) = (start.min(end), start.max(end));

        // Endpoint offsets can never point *after* a zero-visible-len (atomic)
        // block, so a table at the trailing boundary of the selection would be
        // left behind. Union in the full source range of every atomic block
        // whose visible index falls inside the selection so it is removed whole.
        // Atomic blocks are container-granular: a selection living inside a
        // single visible block must not be widened to the container.
        if selection.start_index != selection.end_index {
            for index in selection.start_index..=selection.end_index {
                let entity = visible.get(index)?.entity.clone();
                if entity.read(cx).visible_len() == 0 {
                    if let Some(range) = block_ranges.get(&entity.entity_id()) {
                        lo = lo.min(range.start);
                        hi = hi.max(range.end);
                    }
                }
            }
        }
        Some(lo..hi)
    }

    /// Rebuilds the active document representation after a source-level edit.
    fn rebuild_after_cross_block_source_edit(&mut self, source: String, cx: &mut Context<Self>) {
        match self.view_mode {
            ViewMode::Rendered => {
                let mut roots = Self::build_root_blocks_from_markdown(cx, &source);
                if roots.is_empty() {
                    roots.push(Self::new_block(
                        cx,
                        crate::components::BlockRecord::paragraph(String::new()),
                    ));
                }
                self.document.replace_roots(roots, cx);
                self.rebuild_table_runtimes(cx);
                self.rebuild_image_runtimes(cx);
            }
            ViewMode::Source => {
                let block = Self::new_block(
                    cx,
                    crate::components::BlockRecord::paragraph(source.clone()),
                );
                block.update(cx, |block, _cx| block.set_source_document_mode());
                self.document.replace_roots(vec![block], cx);
                self.table_cells.clear();
            }
        }
        self.bump_document_revision();
    }

    /// Marks newly inserted text when both endpoints map to the same block.
    fn apply_marked_source_range(&mut self, source_range: Range<usize>, cx: &mut Context<Self>) {
        if source_range.is_empty() {
            return;
        }
        let mappings = self.build_source_target_mappings(cx);
        let Some(start) = self.endpoint_for_source_offset(source_range.start, &mappings, cx) else {
            return;
        };
        let Some(end) = self.endpoint_for_source_offset(source_range.end, &mappings, cx) else {
            return;
        };
        if start.entity_id != end.entity_id {
            return;
        }
        let Some(block) = self.focusable_entity_by_id(start.entity_id) else {
            return;
        };
        block.update(cx, |block, cx| {
            block.marked_range = Some(start.offset.min(end.offset)..start.offset.max(end.offset));
            cx.notify();
        });
    }

    /// Replaces a cross-block source span, restores selection, and captures undo.
    /// Returns false when no usable cross-block selection exists.
    pub(super) fn replace_cross_block_selection_with_text(
        &mut self,
        new_text: &str,
        selected_range_relative: Option<Range<usize>>,
        mark_inserted_text: bool,
        undo_kind: UndoCaptureKind,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(selection) = self.normalized_cross_block_selection(cx) else {
            return false;
        };
        let Some(source_range) = self.cross_block_source_range_for_normalized(selection, cx) else {
            return false;
        };

        self.prepare_undo_capture(undo_kind, cx);
        let mut source = self.current_document_source(cx);
        let start = source_range.start.min(source.len());
        let end = source_range.end.min(source.len());
        source.replace_range(start..end, new_text);
        self.cross_block_selection = None;
        self.cross_block_drag = None;

        let inserted_start = start;
        let inserted_end = inserted_start + new_text.len();
        let selected_source_range = selected_range_relative
            .map(|relative| {
                inserted_start + relative.start.min(new_text.len())
                    ..inserted_start + relative.end.min(new_text.len())
            })
            .unwrap_or(inserted_end..inserted_end);
        let marked_source_range =
            (mark_inserted_text && !new_text.is_empty()).then_some(inserted_start..inserted_end);

        self.rebuild_after_cross_block_source_edit(source, cx);
        self.apply_selection_snapshot_in_current_mode(
            &UndoSelectionSnapshot {
                range: selected_source_range,
                reversed: false,
            },
            cx,
        );
        if let Some(marked_source_range) = marked_source_range {
            self.apply_marked_source_range(marked_source_range, cx);
        }
        self.mark_dirty(cx);
        self.finalize_pending_undo_capture(cx);
        self.sync_table_axis_visuals(cx);
        self.dismiss_contextual_overlays(cx);
        self.sync_cross_block_selection_visuals(cx);
        self.request_active_block_scroll_into_view(cx);
        cx.notify();
        true
    }

    /// Serializes selected blocks with document spacing, including atomic blocks.
    pub(super) fn cross_block_selected_markdown(&self, cx: &App) -> Option<String> {
        let selection = self.normalized_cross_block_selection(cx)?;
        let source = self.current_document_source(cx);
        let (mapping_list, block_ranges) = self.build_source_target_mappings_with_block_ranges(cx);
        let mappings: HashMap<EntityId, SourceTargetMapping> = mapping_list
            .into_iter()
            .map(|mapping| (mapping.entity.entity_id(), mapping))
            .collect();
        let visible = self.document.visible_blocks();

        // Join blocks with the same spacing the document serializer uses
        // (collect_root_markdown_lines): a blank line between blocks, but tight
        // list items stay on consecutive lines. A flat single-newline join used
        // to silently fuse separate paragraphs on paste, and once setext pairs
        // are recognized it could even fabricate a heading from two paragraphs.
        let mut result = String::new();
        let mut wrote_chunk = false;
        let mut pending_empty = 0usize;
        let mut previous_was_list_item = false;

        for index in selection.start_index..=selection.end_index {
            let entity = visible.get(index)?.entity.clone();
            let block = entity.read(cx);
            let len = block.visible_len();
            let range = if selection.start_index == selection.end_index {
                selection.start.offset.min(len)..selection.end.offset.min(len)
            } else if index == selection.start_index {
                selection.start.offset.min(len)..len
            } else if index == selection.end_index {
                0..selection.end.offset.min(len)
            } else {
                0..len
            };
            let full_block = range.start == 0
                && range.end == len
                && (selection.spans_multiple_positions || len > 0);
            // Cut still deletes any atomic container covered by a
            // multi-block selection (see cross_block_source_range_for_normalized),
            // so the clipboard must serialize every covered atomic block, not
            // just interior ones, otherwise cut would drop a table from the
            // clipboard that it nonetheless removed from the document.
            //
            // A zero-length atomic block (a table has no inline text of its
            // own) serializes only when the selection actually covers it:
            // either it spans multiple positions, or it is a whole-cell drag
            // confined to a single table cell, which copies the containing
            // row clipped to that cell's column.
            let include_atomic = len == 0
                && (selection.spans_multiple_positions
                    || self.cross_block_selection_inside_single_table_cell(
                        entity.entity_id(),
                        &selection,
                        cx,
                    ));
            let atomic_chunk = if include_atomic {
                block_ranges.get(&entity.entity_id()).cloned().map(|full| {
                    if block.kind() == BlockKind::Table {
                        self.cross_block_atomic_table_chunk(
                            index,
                            entity.entity_id(),
                            full,
                            selection,
                            &source,
                            &mappings,
                            cx,
                        )
                    } else {
                        // Non-table atomic blocks (code, math, mermaid, html) have
                        // no header/separator structure, so keep byte-for-byte
                        // behavior via the original source-range trim.
                        let range = self.cross_block_atomic_source_range(
                            index, full, selection, &source, &mappings, cx,
                        );
                        source[Self::clamp_range_into_str(&source, range)].to_string()
                    }
                })
            } else {
                None
            };
            if range.is_empty() && !include_atomic {
                continue;
            }

            // Empty paragraphs are blank-line separators, not content: defer
            // them so the gap between real blocks is reproduced as a blank line
            // rather than collapsed. Atomic content (tables, separators, images)
            // is len 0 too but is not an empty paragraph, so it still serializes.
            if (full_block || include_atomic) && Editor::is_empty_root_paragraph(block) {
                pending_empty += 1;
                continue;
            }

            let current_is_list_item = block.kind().is_list_item();
            if wrote_chunk {
                let separator_lines = if previous_was_list_item && current_is_list_item {
                    pending_empty
                } else {
                    pending_empty + 1
                };
                result.push_str(&"\n".repeat(separator_lines + 1));
            }
            match atomic_chunk {
                Some(chunk) => {
                    result.push_str(&chunk);
                }
                None => {
                    result.push_str(&self.markdown_chunk_for_block(
                        &entity,
                        range,
                        full_block || include_atomic,
                        &source,
                        &mappings,
                        cx,
                    ));
                }
            }
            wrote_chunk = true;
            pending_empty = 0;
            previous_was_list_item = current_is_list_item;
        }

        Some(result)
    }

    /// Last-resort guard against source-mapping drift: clamps a byte range
    /// into a string, pulling each end back inward to a char boundary. This
    /// exists so a stale mapping can never panic the app; it is NOT a
    /// substitute for correct mappings.
    fn clamp_range_into_str(source: &str, range: Range<usize>) -> Range<usize> {
        let len = source.len();
        let mut start = range.start.min(len);
        let mut end = range.end.min(len);
        while start < end && !source.is_char_boundary(start) {
            start += 1;
        }
        while end > start && !source.is_char_boundary(end) {
            end -= 1;
        }
        start..end
    }

    /// Clipboard export for an atomic block at `index`. A markdown table
    /// emits its header and separator only when the selection reaches them
    /// (the anchor's first table line is above the body), and every emitted
    /// row is clipped to the inclusive column window spanning the endpoints'
    /// columns, so a selection that enters a table copies exactly the rows
    /// and columns it spans while a selection that only passes over an atomic
    /// block still copies it whole.
    fn cross_block_atomic_table_chunk(
        &self,
        index: usize,
        table_id: EntityId,
        full: Range<usize>,
        selection: NormalizedCrossBlockSelection,
        source: &str,
        mappings: &HashMap<EntityId, SourceTargetMapping>,
        cx: &App,
    ) -> String {
        // Interior (pass-over) atomic blocks are copied byte-for-byte.
        if selection.start_index < index && index < selection.end_index {
            let safe = Self::clamp_range_into_str(source, full);
            return source[safe].to_string();
        }
        let safe = Self::clamp_range_into_str(source, full.clone());
        let lines: Vec<&str> = source[safe.clone()].split('\n').collect();
        if lines.len() < 2 {
            // Not a well-formed table (no separator row); keep it whole.
            return source[safe].to_string();
        }
        let anchor_offset = if index == selection.start_index {
            self.endpoint_source_offset(selection.start, mappings, cx)
        } else {
            None
        };
        let head_offset = if index == selection.end_index {
            self.endpoint_source_offset(selection.end, mappings, cx)
        } else {
            None
        };
        // First line the selection touches inside the block; anchors above the
        // block clamp to the first row so the header region is always exported.
        let first_line = anchor_offset
            .map(|offset| Self::cross_block_table_line_index(offset, &full, source))
            .unwrap_or(0);
        // Last line the selection touches inside the block; a head below the
        // block clamps to the final row.
        let last_line = head_offset
            .map(|offset| Self::cross_block_table_line_index(offset, &full, source))
            .unwrap_or(lines.len() - 1)
            .min(lines.len() - 1);
        // The column window is the inclusive min..max of the endpoint cells'
        // columns, not the start-column..end-column order, so a drag that
        // crosses columns in either direction clips to the same span. An
        // endpoint that is not a cell of this table (the selection starts
        // above it or continues below it) contributes no column, so the
        // window widens to every column.
        let columns =
            Self::cross_block_table_row_cells(lines[0]).map_or(0usize, |cells| cells.len());
        let mut min_col = usize::MAX;
        let mut max_col = 0usize;
        let mut every_column = false;
        let mut start_row: Option<usize> = None;
        let mut end_row: Option<usize> = None;
        for (i, endpoint) in [selection.start, selection.end].into_iter().enumerate() {
            match self.table_cell_binding(endpoint.entity_id) {
                Some(binding) if binding.table_block.entity_id() == table_id => {
                    min_col = min_col.min(binding.position.column);
                    max_col = max_col.max(binding.position.column);
                    if i == 0 {
                        start_row = Some(binding.position.row);
                    } else {
                        end_row = Some(binding.position.row);
                    }
                }
                _ => every_column = true,
            }
        }
        // A span that touches more than one row covers cells across columns in
        // the painted projection, and a markdown table row must carry a uniform
        // column count, so the emitted rows widen to the full table width;
        // single-row spans keep the min..max column window.
        let spans_multiple_rows =
            matches!((start_row, end_row), (Some(start), Some(end)) if start != end);
        let (min_col, max_col) = if every_column || spans_multiple_rows {
            (0, columns.saturating_sub(1))
        } else {
            (min_col, max_col)
        };

        // The header and separator ship only when the selection reaches the
        // table's header region; body rows always clip to the column window.
        let mut chunk = String::new();
        let mut wrote_line = false;
        if first_line < 2 {
            let header = Self::cross_block_table_row_window(lines[0], min_col, max_col, columns)
                .unwrap_or_else(|| lines[0].to_string());
            let separator =
                Self::cross_block_table_row_window(lines[1], min_col, max_col, columns)
                    .unwrap_or_else(|| lines[1].to_string());
            chunk.push_str(&header);
            chunk.push('\n');
            chunk.push_str(&separator);
            wrote_line = true;
        }
        for line in first_line.max(2)..=last_line {
            if wrote_line {
                chunk.push('\n');
            }
            chunk.push_str(
                &Self::cross_block_table_row_window(lines[line], min_col, max_col, columns)
                    .unwrap_or_else(|| lines[line].to_string()),
            );
            wrote_line = true;
        }
        chunk
    }

    /// Splits a markdown table row into its raw cell texts on unescaped `|`
    /// separators. The leading and trailing pipes are structural, so they do
    /// not belong to any cell, and a `\|` sequence is an escaped pipe that
    /// never splits. Returns None when the trimmed row does not start with
    /// `|`, i.e. it is not a table row at all.
    fn cross_block_table_row_cells(line: &str) -> Option<Vec<&str>> {
        let trimmed = line.trim();
        if !trimmed.starts_with('|') {
            return None;
        }
        let bytes = trimmed.as_bytes();
        // Collect every unescaped pipe position. A backslash escapes the next
        // byte unconditionally, so a pipe behind one never splits.
        let mut pipes: Vec<usize> = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'\\' => i += 2,
                b'|' => {
                    pipes.push(i);
                    i += 1;
                }
                _ => i += 1,
            }
        }
        // Cells are the spans between consecutive pipes. A final pipe with
        // nothing after it is the row's closing structural pipe, not the open
        // edge of another cell; a row without a trailing pipe still ends with
        // an open final cell.
        let mut cells: Vec<&str> = pipes
            .windows(2)
            .map(|pair| &trimmed[pair[0] + 1..pair[1]])
            .collect();
        let ends_with_pipe = matches!(pipes.last(), Some(last) if *last == bytes.len() - 1);
        if !ends_with_pipe {
            let last_pipe = pipes.last().copied().unwrap_or(0);
            cells.push(&trimmed[last_pipe + 1..]);
        }
        Some(cells)
    }

    /// Clips one markdown table row to the inclusive column window
    /// `min_col..=max_col`. Returns None when the row cannot be aligned to
    /// the table's column count (it is not a pipe row or its cell count
    /// differs), so the caller can keep the raw line. Each kept cell keeps
    /// its raw inner text minus at most one leading and one trailing space,
    /// and the clipped row is rejoined with single-space padding so the
    /// fragment stays valid markdown.
    fn cross_block_table_row_window(
        line: &str,
        min_col: usize,
        max_col: usize,
        columns: usize,
    ) -> Option<String> {
        let cells = Self::cross_block_table_row_cells(line)?;
        if cells.len() != columns || min_col > max_col || max_col >= columns {
            return None;
        }
        let clipped: Vec<String> = cells[min_col..=max_col]
            .iter()
            .map(|cell| {
                let cell = cell.strip_prefix(' ').unwrap_or(cell);
                cell.strip_suffix(' ').unwrap_or(cell).to_string()
            })
            .collect();
        Some(format!("| {} |", clipped.join(" | ")))
    }

    /// True when the normalized selection is a whole-cell drag confined to a
    /// single cell of the table at `table_id`: both endpoints are the same
    /// cell entity, the start sits at offset 0, and the end sits at the
    /// cell's full visible length, which must be greater than zero since a
    /// partially selected empty cell keeps emitting nothing. Such a
    /// selection has no block text range of its own, so the copy path needs
    /// this gate to serialize its containing row clipped to that one column.
    fn cross_block_selection_inside_single_table_cell(
        &self,
        table_id: EntityId,
        selection: &NormalizedCrossBlockSelection,
        cx: &App,
    ) -> bool {
        if selection.start.entity_id != selection.end.entity_id {
            return false;
        }
        let Some(binding) = self.table_cell_binding(selection.start.entity_id) else {
            return false;
        };
        if binding.table_block.entity_id() != table_id {
            return false;
        }
        if selection.start.offset != 0 {
            return false;
        }
        let cell_len = binding.cell.read(cx).visible_len();
        cell_len > 0 && selection.end.offset == cell_len
    }

    /// Zero-based line index within an atomic block's source span for a document
    /// byte offset, clamped into the span so anchors above/below the block fall
    /// back to its first/last line.
    fn cross_block_table_line_index(offset: usize, full: &Range<usize>, source: &str) -> usize {
        let clipped = offset.clamp(full.start, full.end);
        source[full.start..clipped]
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count()
    }

    /// Source span of a non-table atomic block at `index` for the clipboard
    /// export. The leading edge always starts at `full.start`. When the
    /// selection's end stops inside the block, the span is trimmed to the end of
    /// the line containing that endpoint, snapped to a line boundary so a row and
    /// its trailing pipes are never cut. A selection that only passes over the
    /// block keeps it whole.
    fn cross_block_atomic_source_range(
        &self,
        index: usize,
        full: Range<usize>,
        selection: NormalizedCrossBlockSelection,
        source: &str,
        mappings: &HashMap<EntityId, SourceTargetMapping>,
        cx: &App,
    ) -> Range<usize> {
        if index != selection.end_index {
            return full;
        }
        let Some(offset) = self.endpoint_source_offset(selection.end, mappings, cx) else {
            return full;
        };
        let clipped = offset.clamp(full.start, full.end);
        let relative = source.get(clipped..).and_then(|tail| tail.find('\n'));
        let line_end = match relative {
            Some(relative) => clipped + relative,
            None => source.len(),
        };
        let end = line_end.min(full.end).max(clipped);
        full.start..end
    }

    /// Serializes a full block or the selected portion of its Markdown source.
    fn markdown_chunk_for_block(
        &self,
        entity: &Entity<Block>,
        range: Range<usize>,
        full_block: bool,
        source: &str,
        mappings: &HashMap<EntityId, SourceTargetMapping>,
        cx: &App,
    ) -> String {
        if let Some(mapping) = mappings.get(&entity.entity_id()) {
            if full_block {
                let safe = Self::clamp_range_into_str(source, mapping.full_source_range.clone());
                return source[safe].to_string();
            }

            let start = self
                .endpoint_source_offset(
                    CrossBlockSelectionEndpoint {
                        entity_id: entity.entity_id(),
                        offset: range.start,
                    },
                    mappings,
                    cx,
                )
                .unwrap_or(mapping.full_source_range.start);
            let end = self
                .endpoint_source_offset(
                    CrossBlockSelectionEndpoint {
                        entity_id: entity.entity_id(),
                        offset: range.end,
                    },
                    mappings,
                    cx,
                )
                .unwrap_or(mapping.full_source_range.end);
            let safe = Self::clamp_range_into_str(source, start.min(end)..start.max(end));
            return source[safe].to_string();
        }

        let block = entity.read(cx);
        if full_block {
            return match block.kind() {
                BlockKind::Table => block
                    .record
                    .table
                    .as_ref()
                    .map(serialize_table_markdown_lines)
                    .map(|lines| lines.join("\n"))
                    .unwrap_or_default(),
                _ => block
                    .record
                    .markdown_line(block.render_depth, block.list_ordinal),
            };
        }

        let markdown = block.record.title.serialize_markdown();
        let markdown_range = block.current_range_to_markdown_range(range);
        markdown
            .get(markdown_range)
            .map(ToOwned::to_owned)
            .unwrap_or_default()
    }

    /// Deletes a selected source span and restores a caret at its start.
    fn delete_cross_block_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(selection) = self.normalized_cross_block_selection(cx) else {
            return false;
        };
        let Some(source_range) = self.cross_block_source_range_for_normalized(selection, cx) else {
            return false;
        };
        if source_range.is_empty() {
            return false;
        }

        self.prepare_undo_capture(UndoCaptureKind::NonCoalescible, cx);
        let mut source = self.current_document_source(cx);
        let start = source_range.start.min(source.len());
        let end = source_range.end.min(source.len());
        source.replace_range(start..end, "");
        self.cross_block_selection = None;
        self.cross_block_drag = None;

        self.rebuild_after_cross_block_source_edit(source, cx);

        self.apply_selection_snapshot_in_current_mode(
            &UndoSelectionSnapshot {
                range: start..start,
                reversed: false,
            },
            cx,
        );
        self.mark_dirty(cx);
        self.finalize_pending_undo_capture(cx);
        self.sync_table_axis_visuals(cx);
        self.dismiss_contextual_overlays(cx);
        self.sync_cross_block_selection_visuals(cx);
        cx.notify();
        true
    }

    /// Returns the markdown text of the current selection, whether cross-block
    /// or within a single block. Returns `None` when nothing is selected.
    pub(super) fn selected_markdown_text(&self, cx: &App) -> Option<String> {
        // Prefer cross-block selection when present.
        if let Some(text) = self.cross_block_selected_markdown(cx) {
            if !text.is_empty() {
                return Some(text);
            }
        }

        // Fall back to a single block with a non-collapsed selection range.
        for visible in self.document.visible_blocks() {
            let block = visible.entity.read(cx);
            if block.selected_range.is_empty() {
                continue;
            }
            let markdown_range =
                block.current_range_to_markdown_range(block.selected_range.clone());
            let full_markdown = block.record.title.serialize_markdown();
            let start = markdown_range.start.min(full_markdown.len());
            let end = markdown_range.end.min(full_markdown.len());
            if start < end {
                return Some(full_markdown[start..end].to_owned());
            }
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext, Bounds, Context, TestAppContext, point, px, size};

    use super::{CrossBlockSelection, CrossBlockSelectionEndpoint, Editor};
    use crate::components::{Cut, Undo, UndoCaptureKind};
    use crate::i18n::I18nManager;
    use crate::theme::ThemeManager;

    fn init_editor_test_app(cx: &mut TestAppContext) {
        cx.update(|cx| {
            I18nManager::init(cx);
            ThemeManager::init(cx);
            crate::components::init(cx);
        });
    }

    fn redraw(cx: &mut gpui::VisualTestContext) {
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
    }

    fn set_selection(
        editor: &mut Editor,
        start_index: usize,
        start_offset: usize,
        end_index: usize,
        end_offset: usize,
        cx: &mut Context<Editor>,
    ) {
        let visible = editor.document.visible_blocks().to_vec();
        let start = visible[start_index].entity.entity_id();
        let end = visible[end_index].entity.entity_id();
        editor.cross_block_selection = Some(CrossBlockSelection {
            anchor: CrossBlockSelectionEndpoint {
                entity_id: start,
                offset: start_offset,
            },
            focus: CrossBlockSelectionEndpoint {
                entity_id: end,
                offset: end_offset,
            },
        });
        editor.sync_cross_block_selection_visuals(cx);
    }

    fn assign_visible_block_bounds(editor: &mut Editor, cx: &mut Context<Editor>) {
        for (index, visible) in editor
            .document
            .visible_blocks()
            .to_vec()
            .into_iter()
            .enumerate()
        {
            visible.entity.update(cx, move |block, _cx| {
                block.last_bounds = Some(Bounds::new(
                    point(px(0.0), px(index as f32 * 32.0)),
                    size(px(400.0), px(24.0)),
                ));
            });
        }
    }

    #[test]
    fn mouse_down_starts_cross_block_drag_after_clearing_old_selection() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        let editor =
            cx.new(|cx| Editor::from_markdown(cx, "alpha\n\nbeta\n\ngamma".to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            assign_visible_block_bounds(editor, cx);
            set_selection(editor, 0, 0, 2, 2, cx);
            assert!(editor.cross_block_selection.is_some());
            assert!(
                editor
                    .document
                    .visible_blocks()
                    .iter()
                    .any(|visible| visible.entity.read(cx).editor_selection_range.is_some())
            );

            editor.begin_cross_block_drag_at_point(point(px(8.0), px(4.0)), cx);

            assert!(editor.cross_block_selection.is_none());
            assert!(editor.cross_block_drag.is_some());
            assert!(
                editor
                    .document
                    .visible_blocks()
                    .iter()
                    .all(|visible| visible.entity.read(cx).editor_selection_range.is_none())
            );
        });
        cx.quit();
    }

    #[test]
    fn typing_replaces_cross_block_selection_with_plain_text() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        let editor =
            cx.new(|cx| Editor::from_markdown(cx, "alpha\n\nbeta\n\ngamma".to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            set_selection(editor, 0, 2, 2, 2, cx);
            assert!(editor.replace_cross_block_selection_with_text(
                "X",
                None,
                false,
                UndoCaptureKind::CoalescibleText,
                cx
            ));

            assert_eq!(editor.document.markdown_text(cx), "alXmma");
            assert!(editor.cross_block_selection.is_none());
            assert!(editor.cross_block_drag.is_none());
            let block = editor.document.visible_blocks()[0].entity.read(cx);
            assert_eq!(block.selected_range, 3..3);
            assert!(block.marked_range.is_none());
        });
        cx.quit();
    }

    #[test]
    fn ime_composition_replaces_cross_block_selection_and_marks_inserted_text() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        let editor =
            cx.new(|cx| Editor::from_markdown(cx, "alpha\n\nbeta\n\ngamma".to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            set_selection(editor, 0, 2, 2, 2, cx);
            assert!(editor.replace_cross_block_selection_with_text(
                "ni",
                Some(2..2),
                true,
                UndoCaptureKind::CoalescibleText,
                cx
            ));

            assert_eq!(editor.document.markdown_text(cx), "alnimma");
            let block = editor.document.visible_blocks()[0].entity.read(cx);
            assert_eq!(block.selected_range, 4..4);
            assert_eq!(block.marked_range, Some(2..4));
            assert!(block.editor_selection_range.is_none());
        });
        cx.quit();
    }

    #[test]
    fn cross_block_selection_marks_visual_ranges_and_copies_markdown() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        let editor = cx.new(|cx| {
            Editor::from_markdown(
                cx,
                "alpha **bold**\n\n- item\n\n![alt](image.png)".to_string(),
                None,
            )
        });

        editor.update(&mut cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            assert_eq!(visible.len(), 3);
            let end_len = visible[2].entity.read(cx).visible_len();
            set_selection(editor, 0, 0, 2, end_len, cx);

            assert_eq!(
                editor.cross_block_selected_markdown(cx).as_deref(),
                Some("alpha **bold**\n\n- item\n\n![alt](image.png)")
            );
            for visible in visible {
                let block = visible.entity.read(cx);
                assert_eq!(block.editor_selection_range, Some(0..block.visible_len()));
            }
        });
        cx.quit();
    }

    #[test]
    fn cross_block_cut_writes_markdown_deletes_range_and_undo_restores() {
        // Keep the root context under its own name. `add_window_view` hands back
        // a `&'static mut VisualTestContext` that gpui boxes and frees from an
        // `on_quit` callback, so calling `quit()` on *that* context drops the box
        // `self` lives in and then reads `self.app` from freed memory (SIGSEGV).
        // `#[gpui::test]` quits the root context, and so must this test.
        let mut app_cx = TestAppContext::single();
        init_editor_test_app(&mut app_cx);
        let original = "alpha\n\nbeta\n\ngamma";
        let (editor, cx) = app_cx.add_window_view({
            let original = original.to_string();
            move |_window, cx| Editor::from_markdown(cx, original.clone(), None)
        });
        redraw(cx);

        editor.update(cx, |editor, cx| {
            set_selection(editor, 0, 2, 2, 2, cx);
            assert_eq!(
                editor.cross_block_selected_markdown(cx).as_deref(),
                Some("pha\n\nbeta\n\nga")
            );
        });
        redraw(cx);

        cx.dispatch_action(Cut);
        redraw(cx);

        assert_eq!(
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some("pha\n\nbeta\n\nga")
        );
        assert_eq!(
            editor.read_with(cx, |editor, cx| editor.document.markdown_text(cx)),
            "almma"
        );

        cx.dispatch_action(Undo);
        redraw(cx);

        assert_eq!(
            editor.read_with(cx, |editor, cx| editor.document.markdown_text(cx)),
            original
        );
        editor.read_with(cx, |editor, cx| {
            assert_eq!(
                editor.cross_block_selected_markdown(cx).as_deref(),
                Some("pha\n\nbeta\n\nga")
            );
        });
        app_cx.quit();
    }

    const TABLE_DOC: &str = "alpha\n\n| a | b |\n| --- | --- |\n| 1 | 2 |\n\ngamma";

    /// Two-column table with three body rows. Header-inclusive row-major
    /// ordinals run 0..=7: (0, 0) = 0, (0, 1) = 1, (1, 0) = 2, (1, 1) = 3,
    /// (2, 0) = 4, (2, 1) = 5, (3, 0) = 6, (3, 1) = 7.
    const CELL_RUN_TABLE_DOC: &str = "alpha\n\n| a | b |\n| --- | --- |\n| 1 | 2 |\n| 3 | 4 |\n| 5 | 6 |\n\ngamma";

    // The settled-flag half of this passes; the delimiter reveal needs the
    // inline projection to accept `editor_selection_range` as its expansion
    // range, which is not wired yet. The reveal preference is enabled below
    // because delimiter reveal is opt-in via `reveal_source_on_focus`, and the
    // reveal still awaits expansion from `editor_selection_range`.
    #[ignore = "pending: projection must expand from editor_selection_range"]
    #[gpui::test]
    async fn settled_cross_block_selection_reveals_markdown_but_drag_does_not(
        cx: &mut TestAppContext,
    ) {
        init_editor_test_app(cx);
        cx.update(|cx| crate::config::EditorSettings::init(cx, true, false, true, false, false));
        let (editor, cx) = cx.add_window_view(|_window, cx| {
            Editor::from_markdown(cx, "alpha **bold** end\n\nsecond block".to_string(), None)
        });
        redraw(cx);

        // Span both blocks while the drag is still in flight.
        editor.update(cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            let end_len = visible[1].entity.read(cx).visible_len();
            set_selection(editor, 0, 0, 1, end_len, cx);
            // set_selection leaves no drag session; simulate one being active.
            editor.cross_block_drag = Some(super::super::CrossBlockDrag {
                anchor: CrossBlockSelectionEndpoint {
                    entity_id: visible[0].entity.entity_id(),
                    offset: 0,
                },
            });
            editor.sync_cross_block_selection_visuals(cx);
        });
        redraw(cx);

        editor.update(cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            for v in &visible {
                assert!(
                    !v.entity.read(cx).editor_selection_settled,
                    "no block may reveal delimiters while the drag is in flight"
                );
            }
        });

        // Release: the selection settles and delimiters reveal.
        editor.update_in(cx, |editor, window, cx| {
            editor.on_editor_mouse_up(
                &gpui::MouseUpEvent {
                    button: gpui::MouseButton::Left,
                    position: point(px(0.0), px(0.0)),
                    modifiers: gpui::Modifiers::default(),
                    click_count: 1,
                },
                window,
                cx,
            );
        });
        redraw(cx);

        editor.update(cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            assert!(
                visible.iter().all(|v| v.entity.read(cx).editor_selection_settled),
                "every selected block should reveal delimiters once settled"
            );
            assert!(
                visible[0].entity.read(cx).display_text().contains("**"),
                "the marked-up block should show raw markdown; showed {:?}",
                visible[0].entity.read(cx).display_text()
            );
        });
    }

    // Regression guard for the reported bug: with `reveal_source_on_focus`
    // disabled, extending a selection over a rich block must not flip it to raw
    // markdown. A settled editor-wide selection keeps the highlight painted but
    // every block stays rendered; enabling the preference lets it settle.
    #[gpui::test]
    async fn settled_cross_block_selection_stays_rendered_when_reveal_preference_is_off(
        cx: &mut TestAppContext,
    ) {
        init_editor_test_app(cx);
        let (editor, cx) = cx.add_window_view(|_window, cx| {
            Editor::from_markdown(cx, "alpha **bold** end\n\nsecond block".to_string(), None)
        });
        redraw(cx);

        // Span both blocks with no drag in flight, so the selection settles.
        editor.update(cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            let end_len = visible[1].entity.read(cx).visible_len();
            set_selection(editor, 0, 0, 1, end_len, cx);
        });
        redraw(cx);

        editor.update(cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            for v in &visible {
                let block = v.entity.read(cx);
                assert!(
                    !block.editor_selection_settled,
                    "no block may settle while the reveal preference is off"
                );
                assert!(
                    block.editor_selection_range.is_some(),
                    "the selection highlight must still be painted"
                );
                let text = block.display_text().to_string();
                assert!(
                    !text.contains("**"),
                    "marked-up block must stay rendered; showed {text:?}"
                );
            }
        });

        // Positive control: enabling the preference lets the same selection
        // settle. `init` runs inside the entity update because `cx` here is the
        // shadowed window context, not the `TestAppContext`; the entity closure's
        // `cx` derefs to `&mut App`, which `init` needs.
        editor.update(cx, |editor, cx| {
            crate::config::EditorSettings::init(cx, true, false, true, false, false);
            editor.sync_cross_block_selection_visuals(cx);
        });
        redraw(cx);

        editor.update(cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            assert!(
                visible.iter().all(|v| v.entity.read(cx).editor_selection_settled),
                "every selected block should settle once the reveal preference is on"
            );
        });
    }

    #[test]
    fn delete_selection_spanning_table_removes_table() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        let editor = cx.new(|cx| Editor::from_markdown(cx, TABLE_DOC.to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            assert_eq!(visible.len(), 3);
            let end_len = visible[2].entity.read(cx).visible_len();
            // The table sits in the interior of the selection.
            set_selection(editor, 0, 0, 2, end_len, cx);
            assert!(editor.delete_cross_block_selection(cx));

            let text = editor.document.markdown_text(cx);
            assert!(!text.contains('|'), "table should be gone: {text:?}");
            assert!(!text.contains("alpha"));
            assert!(!text.contains("gamma"));
        });
        cx.quit();
    }

    #[test]
    fn delete_selection_with_trailing_table_removes_table() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        let editor = cx.new(|cx| Editor::from_markdown(cx, TABLE_DOC.to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            assert_eq!(editor.document.visible_blocks().len(), 3);
            // Selection ends at the start of the table block: the previously
            // broken case where the trailing atomic block was left behind.
            set_selection(editor, 0, 0, 1, 0, cx);
            assert!(editor.delete_cross_block_selection(cx));

            // The table is removed in full; only `gamma` survives (deleting from
            // the document start leaves the table's trailing blank line, which
            // reparses to leading empty paragraphs, harmless and trimmable).
            let text = editor.document.markdown_text(cx);
            assert!(
                !text.contains('|'),
                "trailing table should be gone: {text:?}"
            );
            assert_eq!(text.trim(), "gamma");
        });
        cx.quit();
    }

    #[test]
    fn delete_selection_of_only_table_removes_just_the_table() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        let editor = cx.new(|cx| Editor::from_markdown(cx, TABLE_DOC.to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            assert_eq!(visible.len(), 3);
            let alpha_len = visible[0].entity.read(cx).visible_len();
            // Drag from the end of the paragraph above onto the table: only the
            // table is removed, and re-parse normalizes the spacing.
            set_selection(editor, 0, alpha_len, 1, 0, cx);
            assert!(editor.delete_cross_block_selection(cx));

            assert_eq!(editor.document.markdown_text(cx), "alpha\n\ngamma");
        });
        cx.quit();
    }

    #[test]
    fn cut_selection_including_table_serializes_and_deletes_it() {
        // Exercise cut's two halves directly (the clipboard markdown and the
        // deleted source range) rather than dispatching the action, keeping this
        // a focused unit test of the cut logic.
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        let editor = cx.new(|cx| Editor::from_markdown(cx, TABLE_DOC.to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            assert_eq!(visible.len(), 3);
            let end_len = visible[2].entity.read(cx).visible_len();
            set_selection(editor, 0, 0, 2, end_len, cx);

            // The clipboard markdown serializes the full table, matching what
            // delete removes; otherwise cut would drop it from the clipboard.
            let markdown = editor.cross_block_selected_markdown(cx).unwrap();
            assert!(markdown.contains("| a | b |"), "clipboard: {markdown:?}");
            assert!(markdown.contains("| 1 | 2 |"), "clipboard: {markdown:?}");
            assert!(markdown.contains("alpha") && markdown.contains("gamma"));

            assert!(editor.delete_cross_block_selection(cx));
            assert!(
                !editor.document.markdown_text(cx).contains('|'),
                "document should no longer contain the table"
            );
        });
        cx.quit();
    }

    #[test]
    fn delete_selection_spanning_code_block_removes_it() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        // Code blocks edit their raw text, so they are deletable as an ordinary
        // text range; this documents that visible_len-based behavior.
        let doc = "alpha\n\n```\ncode\n```\n\ngamma";
        let editor = cx.new(|cx| Editor::from_markdown(cx, doc.to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            assert_eq!(visible.len(), 3);
            let end_len = visible[2].entity.read(cx).visible_len();
            set_selection(editor, 0, 0, 2, end_len, cx);
            assert!(editor.delete_cross_block_selection(cx));

            let text = editor.document.markdown_text(cx);
            assert!(
                !text.contains("code"),
                "code block should be gone: {text:?}"
            );
        });
        cx.quit();
    }

    #[test]
    fn delete_selection_ending_on_trailing_empty_paragraph_removes_table() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        let doc = "alpha\n\n| a | b |\n| --- | --- |\n| 1 | 2 |";
        let editor = cx.new(|cx| Editor::from_markdown(cx, doc.to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            // Append a trailing empty paragraph, exactly as inserting a table at
            // the end of a document does. Ending the selection on it used to
            // abort deletion because empty roots had no source span.
            let empty =
                Editor::new_block(cx, crate::components::BlockRecord::paragraph(String::new()));
            let index = editor.document.root_count();
            editor
                .document
                .insert_blocks_at(None, index, vec![empty], cx);

            let visible = editor.document.visible_blocks().to_vec();
            assert_eq!(visible.len(), 3);
            let alpha_len = visible[0].entity.read(cx).visible_len();
            // From the end of `alpha` onto the trailing empty paragraph.
            set_selection(editor, 0, alpha_len, 2, 0, cx);
            assert!(editor.delete_cross_block_selection(cx));

            let text = editor.document.markdown_text(cx);
            assert!(!text.contains('|'), "table should be gone: {text:?}");
            assert_eq!(text.trim(), "alpha");
        });
        cx.quit();
    }

    #[test]
    fn delete_selection_starting_on_empty_paragraph_removes_table() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        let doc = "| a | b |\n| --- | --- |\n| 1 | 2 |\n\ngamma";
        let editor = cx.new(|cx| Editor::from_markdown(cx, doc.to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            // Prepend a leading empty paragraph; starting the highlight on it used
            // to abort deletion (the user's "drag up from the text below into an
            // empty block above the table" case).
            let empty =
                Editor::new_block(cx, crate::components::BlockRecord::paragraph(String::new()));
            editor.document.insert_blocks_at(None, 0, vec![empty], cx);

            let visible = editor.document.visible_blocks().to_vec();
            assert_eq!(visible.len(), 3);
            // From the empty paragraph (index 0) to the start of `gamma`.
            set_selection(editor, 0, 0, 2, 0, cx);
            assert!(editor.delete_cross_block_selection(cx));

            let text = editor.document.markdown_text(cx);
            assert!(!text.contains('|'), "table should be gone: {text:?}");
            assert_eq!(text.trim(), "gamma");
        });
        cx.quit();
    }

    /// Resolves a cell of the table at `visible[1]` through its runtime.
    fn table_cell_at(
        table: &gpui::Entity<super::Block>,
        row: usize,
        column: usize,
        cx: &mut Context<Editor>,
    ) -> gpui::Entity<super::Block> {
        table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime must exist")
            .cell(super::TableCellPosition { row, column })
            .expect("table cell must exist")
    }

    #[test]
    fn cell_horizontal_selection_selects_whole_cells_right() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        let editor = cx.new(|cx| Editor::from_markdown(cx, TABLE_DOC.to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            assert_eq!(visible.len(), 3);
            let table = visible[1].entity.clone();
            let cell_1_0 = table_cell_at(&table, 1, 0, cx);
            let cell_1_1 = table_cell_at(&table, 1, 1, cx);
            let gamma = visible[2].entity.clone();
            let anchor = CrossBlockSelectionEndpoint {
                entity_id: cell_1_0.entity_id(),
                offset: 0,
            };

            // Seed a collapsed selection at the starting caret so the first
            // dispatch anchors on cell(1, 0) at offset 0.
            editor.cross_block_selection = Some(CrossBlockSelection {
                anchor,
                focus: CrossBlockSelectionEndpoint {
                    entity_id: cell_1_0.entity_id(),
                    offset: 0,
                },
            });

            // Press 1: the whole-cell step selects the origin cell(1, 0) plus
            // its right neighbour cell(1, 1), with the focus parked at the
            // high end of the run.
            editor.extend_cross_block_selection_horizontally(cell_1_0.entity_id(), 1, 0, None, cx);
            assert_eq!(
                editor.cross_block_selection,
                Some(CrossBlockSelection {
                    anchor,
                    focus: CrossBlockSelectionEndpoint {
                        entity_id: cell_1_1.entity_id(),
                        offset: cell_1_1.read(cx).visible_len(),
                    },
                })
            );
            assert_eq!(cell_1_0.read(cx).selected_range, 0..0);
            assert_eq!(cell_1_1.read(cx).selected_range, 1..1);

            // Press 2: cell(1, 1) is the table's last cell, so stepping the
            // focus past it escapes the table: the focus lands at the start of
            // the trailing paragraph while the anchor cell stays put.
            let emitting = editor.cross_block_selection.unwrap().focus.entity_id;
            editor.extend_cross_block_selection_horizontally(emitting, 1, 1, None, cx);
            assert_eq!(
                editor.cross_block_selection,
                Some(CrossBlockSelection {
                    anchor,
                    focus: CrossBlockSelectionEndpoint {
                        entity_id: gamma.entity_id(),
                        offset: 0,
                    },
                })
            );
            assert_eq!(gamma.read(cx).selected_range, 0..0);

            // The editor-wide anchor never moves during the walk.
            assert_eq!(editor.cross_block_selection.unwrap().anchor, anchor);
        });
        cx.quit();
    }

    #[test]
    fn cell_horizontal_selection_selects_whole_cells_left() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        let editor = cx.new(|cx| Editor::from_markdown(cx, TABLE_DOC.to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            assert_eq!(visible.len(), 3);
            let table = visible[1].entity.clone();
            let cell_1_1 = table_cell_at(&table, 1, 1, cx);
            let cell_1_0 = table_cell_at(&table, 1, 0, cx);
            let cell_0_1 = table_cell_at(&table, 0, 1, cx);
            let cell_0_0 = table_cell_at(&table, 0, 0, cx);
            let alpha = visible[0].entity.clone();
            let anchor = CrossBlockSelectionEndpoint {
                entity_id: cell_1_1.entity_id(),
                offset: 1,
            };

            // Seed a collapsed selection at the starting caret cell(1, 1)@1.
            editor.cross_block_selection = Some(CrossBlockSelection {
                anchor,
                focus: CrossBlockSelectionEndpoint {
                    entity_id: cell_1_1.entity_id(),
                    offset: 1,
                },
            });

            // Press 1: the whole-cell step selects cell(1, 1) plus its left
            // neighbour cell(1, 0). The anchor cell stays put and the focus
            // parks at the low end of the run.
            editor.extend_cross_block_selection_horizontally(cell_1_1.entity_id(), -1, 1, None, cx);
            assert_eq!(
                editor.cross_block_selection,
                Some(CrossBlockSelection {
                    anchor,
                    focus: CrossBlockSelectionEndpoint {
                        entity_id: cell_1_0.entity_id(),
                        offset: 0,
                    },
                })
            );
            assert_eq!(cell_1_1.read(cx).selected_range, 1..1);
            assert_eq!(cell_1_0.read(cx).selected_range, 0..0);

            // Press 2: one whole cell further left, crossing the row boundary
            // from body cell(1, 0) into header cell(0, 1).
            let emitting = editor.cross_block_selection.unwrap().focus.entity_id;
            editor.extend_cross_block_selection_horizontally(emitting, -1, 0, None, cx);
            assert_eq!(
                editor.cross_block_selection,
                Some(CrossBlockSelection {
                    anchor,
                    focus: CrossBlockSelectionEndpoint {
                        entity_id: cell_0_1.entity_id(),
                        offset: 0,
                    },
                })
            );
            assert_eq!(cell_0_1.read(cx).selected_range, 0..0);

            // Press 3: one whole cell further left onto header cell(0, 0).
            let emitting = editor.cross_block_selection.unwrap().focus.entity_id;
            editor.extend_cross_block_selection_horizontally(emitting, -1, 0, None, cx);
            assert_eq!(
                editor.cross_block_selection,
                Some(CrossBlockSelection {
                    anchor,
                    focus: CrossBlockSelectionEndpoint {
                        entity_id: cell_0_0.entity_id(),
                        offset: 0,
                    },
                })
            );
            assert_eq!(cell_0_0.read(cx).selected_range, 0..0);

            // Press 4: cell(0, 0) is the table's first cell, so stepping the
            // focus past it escapes the table: the focus lands at the end of
            // the leading paragraph while the anchor cell stays put.
            let emitting = editor.cross_block_selection.unwrap().focus.entity_id;
            editor.extend_cross_block_selection_horizontally(emitting, -1, 0, None, cx);
            assert_eq!(
                editor.cross_block_selection,
                Some(CrossBlockSelection {
                    anchor,
                    focus: CrossBlockSelectionEndpoint {
                        entity_id: alpha.entity_id(),
                        offset: 5,
                    },
                })
            );
            assert_eq!(alpha.read(cx).selected_range, 5..5);

            // The editor-wide anchor never moves during the walk.
            assert_eq!(editor.cross_block_selection.unwrap().anchor, anchor);
        });
        cx.quit();
    }

    #[test]
    fn cell_horizontal_hop_enters_adjacent_table_whole_cell() {
        let doc = "| a | b |\n| --- | --- |\n| 1 | 2 |\n\n| c | d |\n| --- | --- |\n| 3 | 4 |";
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        let editor = cx.new(|cx| Editor::from_markdown(cx, doc.to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            // Two adjacent tables separated by a blank line stay two visible
            // table blocks; the blank line does not materialise a paragraph.
            let visible = editor.document.visible_blocks().to_vec();
            assert_eq!(visible.len(), 2);
            assert_eq!(visible[0].entity.read(cx).kind(), super::BlockKind::Table);
            assert_eq!(visible[1].entity.read(cx).kind(), super::BlockKind::Table);

            let table_1 = visible[0].entity.clone();
            let table_2 = visible[1].entity.clone();
            let last_cell_table_1 = table_cell_at(&table_1, 1, 1, cx);
            let first_cell_table_2 = table_cell_at(&table_2, 0, 0, cx);
            let anchor = CrossBlockSelectionEndpoint {
                entity_id: last_cell_table_1.entity_id(),
                offset: 1,
            };

            // Seed a collapsed selection at the end of the last body cell of
            // the first table so the next right press is a hop out.
            editor.cross_block_selection = Some(CrossBlockSelection {
                anchor,
                focus: CrossBlockSelectionEndpoint {
                    entity_id: last_cell_table_1.entity_id(),
                    offset: 1,
                },
            });

            // The hop-out picks the first non-cell visible block after table 1,
            // which is table 2, and enters through its first header cell.
            editor.extend_cross_block_selection_horizontally(
                last_cell_table_1.entity_id(),
                1,
                1,
                None,
                cx,
            );
            assert_eq!(
                editor.cross_block_selection,
                Some(CrossBlockSelection {
                    anchor,
                    focus: CrossBlockSelectionEndpoint {
                        entity_id: first_cell_table_2.entity_id(),
                        offset: 0,
                    },
                })
            );
            assert_eq!(first_cell_table_2.read(cx).selected_range, 0..0);
            assert_eq!(editor.cross_block_selection.unwrap().anchor, anchor);
        });
        cx.quit();
    }

    #[test]
    fn cell_horizontal_selection_extends_on_repeat_presses() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        let editor =
            cx.new(|cx| Editor::from_markdown(cx, CELL_RUN_TABLE_DOC.to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            assert_eq!(visible.len(), 3);
            let table = visible[1].entity.clone();
            let cell_1_1 = table_cell_at(&table, 1, 1, cx);
            let cell_2_0 = table_cell_at(&table, 2, 0, cx);
            let cell_2_1 = table_cell_at(&table, 2, 1, cx);
            let cell_3_0 = table_cell_at(&table, 3, 0, cx);
            let cell_1_0 = table_cell_at(&table, 1, 0, cx);
            let cell_0_1 = table_cell_at(&table, 0, 1, cx);

            // Rightward from body cell(1, 1): every repeat press moves the
            // focus end one whole cell further right while the anchor cell
            // stays put. The reported bug collapsed the run instead of
            // extending it on the second press.
            editor.cross_block_selection = Some(CrossBlockSelection {
                anchor: CrossBlockSelectionEndpoint {
                    entity_id: cell_1_1.entity_id(),
                    offset: 0,
                },
                focus: CrossBlockSelectionEndpoint {
                    entity_id: cell_1_1.entity_id(),
                    offset: 0,
                },
            });
            editor.extend_cross_block_selection_horizontally(cell_1_1.entity_id(), 1, 0, None, cx);
            assert_eq!(
                editor.cross_block_selection,
                Some(CrossBlockSelection {
                    anchor: CrossBlockSelectionEndpoint {
                        entity_id: cell_1_1.entity_id(),
                        offset: 0,
                    },
                    focus: CrossBlockSelectionEndpoint {
                        entity_id: cell_2_0.entity_id(),
                        offset: cell_2_0.read(cx).visible_len(),
                    },
                })
            );
            let emitting = editor.cross_block_selection.unwrap().focus.entity_id;
            editor.extend_cross_block_selection_horizontally(emitting, 1, 1, None, cx);
            assert_eq!(
                editor.cross_block_selection,
                Some(CrossBlockSelection {
                    anchor: CrossBlockSelectionEndpoint {
                        entity_id: cell_1_1.entity_id(),
                        offset: 0,
                    },
                    focus: CrossBlockSelectionEndpoint {
                        entity_id: cell_2_1.entity_id(),
                        offset: cell_2_1.read(cx).visible_len(),
                    },
                })
            );
            let emitting = editor.cross_block_selection.unwrap().focus.entity_id;
            editor.extend_cross_block_selection_horizontally(emitting, 1, 1, None, cx);
            assert_eq!(
                editor.cross_block_selection,
                Some(CrossBlockSelection {
                    anchor: CrossBlockSelectionEndpoint {
                        entity_id: cell_1_1.entity_id(),
                        offset: 0,
                    },
                    focus: CrossBlockSelectionEndpoint {
                        entity_id: cell_3_0.entity_id(),
                        offset: cell_3_0.read(cx).visible_len(),
                    },
                })
            );
            assert_eq!(
                editor.cross_block_selection.unwrap().anchor.entity_id,
                cell_1_1.entity_id()
            );

            // Leftward from body cell(2, 0): repeat presses walk one whole
            // cell left of the anchor each time, crossing the row boundary
            // into the header row, with the anchor cell fixed throughout.
            editor.cross_block_selection = Some(CrossBlockSelection {
                anchor: CrossBlockSelectionEndpoint {
                    entity_id: cell_2_0.entity_id(),
                    offset: 0,
                },
                focus: CrossBlockSelectionEndpoint {
                    entity_id: cell_2_0.entity_id(),
                    offset: 0,
                },
            });
            editor.extend_cross_block_selection_horizontally(cell_2_0.entity_id(), -1, 0, None, cx);
            assert_eq!(
                editor.cross_block_selection,
                Some(CrossBlockSelection {
                    anchor: CrossBlockSelectionEndpoint {
                        entity_id: cell_2_0.entity_id(),
                        offset: cell_2_0.read(cx).visible_len(),
                    },
                    focus: CrossBlockSelectionEndpoint {
                        entity_id: cell_1_1.entity_id(),
                        offset: 0,
                    },
                })
            );
            let emitting = editor.cross_block_selection.unwrap().focus.entity_id;
            editor.extend_cross_block_selection_horizontally(emitting, -1, 0, None, cx);
            assert_eq!(
                editor.cross_block_selection,
                Some(CrossBlockSelection {
                    anchor: CrossBlockSelectionEndpoint {
                        entity_id: cell_2_0.entity_id(),
                        offset: cell_2_0.read(cx).visible_len(),
                    },
                    focus: CrossBlockSelectionEndpoint {
                        entity_id: cell_1_0.entity_id(),
                        offset: 0,
                    },
                })
            );
            let emitting = editor.cross_block_selection.unwrap().focus.entity_id;
            editor.extend_cross_block_selection_horizontally(emitting, -1, 0, None, cx);
            assert_eq!(
                editor.cross_block_selection,
                Some(CrossBlockSelection {
                    anchor: CrossBlockSelectionEndpoint {
                        entity_id: cell_2_0.entity_id(),
                        offset: cell_2_0.read(cx).visible_len(),
                    },
                    focus: CrossBlockSelectionEndpoint {
                        entity_id: cell_0_1.entity_id(),
                        offset: 0,
                    },
                })
            );
            assert_eq!(
                editor.cross_block_selection.unwrap().anchor.entity_id,
                cell_2_0.entity_id()
            );
        });
        cx.quit();
    }

    #[test]
    fn cell_horizontal_selection_shrinks_to_whole_anchor_cell() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        let editor =
            cx.new(|cx| Editor::from_markdown(cx, CELL_RUN_TABLE_DOC.to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            assert_eq!(visible.len(), 3);
            let table = visible[1].entity.clone();
            let cell_1_1 = table_cell_at(&table, 1, 1, cx);
            let cell_2_0 = table_cell_at(&table, 2, 0, cx);
            let cell_2_1 = table_cell_at(&table, 2, 1, cx);

            // Grow right from cell(1, 1) twice, then shrink back one whole
            // cell at a time with left presses.
            editor.cross_block_selection = Some(CrossBlockSelection {
                anchor: CrossBlockSelectionEndpoint {
                    entity_id: cell_1_1.entity_id(),
                    offset: 0,
                },
                focus: CrossBlockSelectionEndpoint {
                    entity_id: cell_1_1.entity_id(),
                    offset: 0,
                },
            });
            editor.extend_cross_block_selection_horizontally(cell_1_1.entity_id(), 1, 0, None, cx);
            let emitting = editor.cross_block_selection.unwrap().focus.entity_id;
            editor.extend_cross_block_selection_horizontally(emitting, 1, 1, None, cx);
            assert_eq!(
                editor.cross_block_selection,
                Some(CrossBlockSelection {
                    anchor: CrossBlockSelectionEndpoint {
                        entity_id: cell_1_1.entity_id(),
                        offset: 0,
                    },
                    focus: CrossBlockSelectionEndpoint {
                        entity_id: cell_2_1.entity_id(),
                        offset: cell_2_1.read(cx).visible_len(),
                    },
                })
            );

            // Shrink press 1: the run loses its highest whole cell.
            let emitting = editor.cross_block_selection.unwrap().focus.entity_id;
            editor.extend_cross_block_selection_horizontally(emitting, -1, 1, None, cx);
            assert_eq!(
                editor.cross_block_selection,
                Some(CrossBlockSelection {
                    anchor: CrossBlockSelectionEndpoint {
                        entity_id: cell_1_1.entity_id(),
                        offset: 0,
                    },
                    focus: CrossBlockSelectionEndpoint {
                        entity_id: cell_2_0.entity_id(),
                        offset: cell_2_0.read(cx).visible_len(),
                    },
                })
            );

            // Shrink press 2: the run collapses back to the anchor cell,
            // which stays selected whole instead of collapsing to a caret.
            let emitting = editor.cross_block_selection.unwrap().focus.entity_id;
            editor.extend_cross_block_selection_horizontally(emitting, -1, 1, None, cx);
            assert_eq!(
                editor.cross_block_selection,
                Some(CrossBlockSelection {
                    anchor: CrossBlockSelectionEndpoint {
                        entity_id: cell_1_1.entity_id(),
                        offset: 0,
                    },
                    focus: CrossBlockSelectionEndpoint {
                        entity_id: cell_1_1.entity_id(),
                        offset: cell_1_1.read(cx).visible_len(),
                    },
                })
            );
            assert_eq!(cell_1_1.read(cx).selected_range, 1..1);
            assert!(editor.cross_block_selection.is_some());

            // Growing right again re-extends the run from the same anchor.
            let emitting = editor.cross_block_selection.unwrap().focus.entity_id;
            editor.extend_cross_block_selection_horizontally(emitting, 1, 1, None, cx);
            assert_eq!(
                editor.cross_block_selection,
                Some(CrossBlockSelection {
                    anchor: CrossBlockSelectionEndpoint {
                        entity_id: cell_1_1.entity_id(),
                        offset: 0,
                    },
                    focus: CrossBlockSelectionEndpoint {
                        entity_id: cell_2_0.entity_id(),
                        offset: cell_2_0.read(cx).visible_len(),
                    },
                })
            );
        });
        cx.quit();
    }

    #[test]
    fn shift_right_in_table_cell_extends_into_next_cell() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        let editor = cx.new(|cx| Editor::from_markdown(cx, TABLE_DOC.to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            assert_eq!(visible.len(), 3);
            let table = visible[1].entity.clone();
            let cell_1_0 = table_cell_at(&table, 1, 0, cx);
            let cell_1_1 = table_cell_at(&table, 1, 1, cx);
            assert_eq!(cell_1_0.read(cx).visible_len(), 1);
            assert!(editor.cross_block_selection.is_none());

            // The cell hands the horizontal extension to the editor because
            // it is a rendered table cell; the forward below is exactly what
            // the editor-side RequestSelectHorizontal handler does.
            let handed_off =
                cell_1_0.update(cx, |cell, cx| cell.handoff_horizontal_extension(1, cx));
            assert_eq!(handed_off, true);
            editor.extend_cross_block_selection_horizontally(cell_1_0.entity_id(), 1, 0, None, cx);
            assert_eq!(
                editor.cross_block_selection,
                Some(CrossBlockSelection {
                    anchor: CrossBlockSelectionEndpoint {
                        entity_id: cell_1_0.entity_id(),
                        offset: 0,
                    },
                    focus: CrossBlockSelectionEndpoint {
                        entity_id: cell_1_1.entity_id(),
                        offset: cell_1_1.read(cx).visible_len(),
                    },
                })
            );
            assert_eq!(cell_1_0.read(cx).selected_range, 0..0);
            assert_eq!(cell_1_1.read(cx).selected_range, 1..1);
        });
        cx.quit();
    }

    #[test]
    fn shift_left_in_table_cell_extends_into_previous_cell() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        let editor = cx.new(|cx| Editor::from_markdown(cx, TABLE_DOC.to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            assert_eq!(visible.len(), 3);
            let table = visible[1].entity.clone();
            let cell_1_0 = table_cell_at(&table, 1, 0, cx);
            let cell_1_1 = table_cell_at(&table, 1, 1, cx);
            assert!(editor.cross_block_selection.is_none());

            // Caret 0 in cell(1, 1): the whole-cell step selects cell(1, 1)
            // plus the previous cell(1, 0). The anchor cell stays put with
            // its full visible length as the run's stationary high end.
            let handed_off =
                cell_1_1.update(cx, |cell, cx| cell.handoff_horizontal_extension(-1, cx));
            assert_eq!(handed_off, true);
            editor.extend_cross_block_selection_horizontally(cell_1_1.entity_id(), -1, 0, None, cx);
            assert_eq!(
                editor.cross_block_selection,
                Some(CrossBlockSelection {
                    anchor: CrossBlockSelectionEndpoint {
                        entity_id: cell_1_1.entity_id(),
                        offset: cell_1_1.read(cx).visible_len(),
                    },
                    focus: CrossBlockSelectionEndpoint {
                        entity_id: cell_1_0.entity_id(),
                        offset: 0,
                    },
                })
            );
            assert_eq!(cell_1_0.read(cx).selected_range, 0..0);
            assert_eq!(cell_1_1.read(cx).selected_range, 1..1);
        });
        cx.quit();
    }

    #[test]
    fn shift_right_in_paragraph_stays_block_local() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        let editor = cx.new(|cx| Editor::from_markdown(cx, TABLE_DOC.to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            assert_eq!(visible.len(), 3);
            let paragraph = visible[0].entity.clone();
            assert!(editor.cross_block_selection.is_none());
            let range_before = paragraph.read(cx).selected_range.clone();

            // A plain paragraph is not a table cell and owns no cross-block
            // selection state, so the handoff must decline and leave the
            // motion block-local.
            let handed_off =
                paragraph.update(cx, |block, cx| block.handoff_horizontal_extension(1, cx));
            assert_eq!(handed_off, false);
            assert!(editor.cross_block_selection.is_none());
            assert_eq!(paragraph.read(cx).selected_range, range_before);
        });
        cx.quit();
    }

    #[test]
    fn cell_partial_selection_copies_selected_cells_only() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        let editor = cx.new(|cx| Editor::from_markdown(cx, TABLE_DOC.to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            assert_eq!(visible.len(), 3);
            let table = visible[1].entity.clone();
            let cell_1_0 = table_cell_at(&table, 1, 0, cx);
            let cell_1_1 = table_cell_at(&table, 1, 1, cx);
            let anchor = CrossBlockSelectionEndpoint {
                entity_id: cell_1_0.entity_id(),
                offset: 0,
            };

            // Seed a collapsed selection at cell(1, 0)@0 and take one right
            // press, which under whole-cell stepping already covers the body
            // row cells: anchor cell(1, 0)@0, focus cell(1, 1) at its
            // visible end.
            editor.cross_block_selection = Some(CrossBlockSelection {
                anchor,
                focus: CrossBlockSelectionEndpoint {
                    entity_id: cell_1_0.entity_id(),
                    offset: 0,
                },
            });
            editor.extend_cross_block_selection_horizontally(cell_1_0.entity_id(), 1, 0, None, cx);
            assert_eq!(
                editor.cross_block_selection,
                Some(CrossBlockSelection {
                    anchor,
                    focus: CrossBlockSelectionEndpoint {
                        entity_id: cell_1_1.entity_id(),
                        offset: cell_1_1.read(cx).visible_len(),
                    },
                })
            );

            // A partial selection inside table cells serialises only the
            // cells it spans, clipped to their column window, without the
            // header or separator the selection never reached.
            let markdown = editor.cross_block_selected_markdown(cx);
            assert_eq!(
                markdown,
                Some("| 1 | 2 |".to_string())
            );
            let markdown = markdown.expect("asserted above");
            assert!(!markdown.contains("alpha"), "unexpected: {markdown:?}");
            assert!(!markdown.contains("gamma"), "unexpected: {markdown:?}");
        });
        cx.quit();
    }

    #[test]
    fn partial_table_selection_copies_only_selected_body_rows() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        // A table with three body rows so a selection can cover a strict
        // subset of them.
        let doc =
            "alpha\n\n| a | b |\n| --- | --- |\n| 1 | 2 |\n| 3 | 4 |\n| 5 | 6 |\n\ngamma";
        let editor = cx.new(|cx| Editor::from_markdown(cx, doc.to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            assert_eq!(visible.len(), 3);
            let table = visible[1].entity.clone();
            // Anchor on the second body row, focus on the third, so the
            // selection spans body rows "| 3 | 4 |" and "| 5 | 6 |" only.
            let anchor_cell = table_cell_at(&table, 2, 0, cx);
            let focus_cell = table_cell_at(&table, 3, 1, cx);
            editor.cross_block_selection = Some(CrossBlockSelection {
                anchor: CrossBlockSelectionEndpoint {
                    entity_id: anchor_cell.entity_id(),
                    offset: 0,
                },
                focus: CrossBlockSelectionEndpoint {
                    entity_id: focus_cell.entity_id(),
                    offset: 1,
                },
            });

            // The clipboard copies only the selected body rows clipped to
            // their column window; the header and separator stay out because
            // the selection never reaches the header region.
            let markdown = editor.cross_block_selected_markdown(cx);
            assert_eq!(
                markdown,
                Some("| 3 | 4 |\n| 5 | 6 |".to_string())
            );
            let markdown = markdown.expect("asserted above");
            assert!(
                !markdown.contains("| 1 | 2 |"),
                "unexpected: {markdown:?}"
            );
            assert!(!markdown.contains("alpha"), "unexpected: {markdown:?}");
            assert!(!markdown.contains("gamma"), "unexpected: {markdown:?}");
        });
        cx.quit();
    }

    // A fenced code block is atomic-structural but editable text, so a
    // selection that starts inside it and continues below must still copy the
    // entire fenced block byte-for-byte. This guards the table row-clipping
    // dispatch: only `BlockKind::Table` is clipped to the selected rows, every
    // other atomic block copies its full source span unchanged.
    #[test]
    fn selection_starting_inside_code_block_copies_whole_block() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        let doc = "alpha\n\n```\nline one\nline two\nline three\nline four\n```\n\ngamma";
        let editor = cx.new(|cx| Editor::from_markdown(cx, doc.to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            assert_eq!(visible.len(), 3);
            let end_len = visible[2].entity.read(cx).visible_len();
            // Anchor inside the code block (block 1), focus at the end of gamma.
            set_selection(editor, 1, 0, 2, end_len, cx);

            let markdown = editor.cross_block_selected_markdown(cx).unwrap();
            let expected = "```\nline one\nline two\nline three\nline four\n```\n\ngamma";
            assert_eq!(markdown, expected, "unexpected: {markdown:?}");
        });
        cx.quit();
    }

    // When the selection starts inside the table body (not on the first row)
    // and continues past the table, the clipboard copies every body row from
    // the anchor row onward without the header (the selection never reaches
    // the header region), dropping the rows above the anchor rather than
    // copying the whole table.
    #[test]
    fn selection_starting_inside_table_copies_rows_from_anchor_to_end() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        // Three body rows so the anchor can skip the first one.
        let doc =
            "alpha\n\n| a | b |\n| --- | --- |\n| 1 | 2 |\n| 3 | 4 |\n| 5 | 6 |\n\ngamma";
        let editor = cx.new(|cx| Editor::from_markdown(cx, doc.to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            assert_eq!(visible.len(), 3);
            let table = visible[1].entity.clone();
            let gamma_len = visible[2].entity.read(cx).visible_len();
            // Anchor on the second body row, focus at the end of the paragraph
            // below, so the rows above the anchor are dropped and the table
            // connects to the paragraph.
            let anchor_cell = table_cell_at(&table, 2, 0, cx);
            editor.cross_block_selection = Some(CrossBlockSelection {
                anchor: CrossBlockSelectionEndpoint {
                    entity_id: anchor_cell.entity_id(),
                    offset: 0,
                },
                focus: CrossBlockSelectionEndpoint {
                    entity_id: visible[2].entity.entity_id(),
                    offset: gamma_len,
                },
            });

            let markdown = editor.cross_block_selected_markdown(cx).unwrap();
            let expected = "| 3 | 4 |\n| 5 | 6 |\n\ngamma".to_string();
            assert_eq!(markdown, expected, "unexpected: {markdown:?}");
            assert!(
                !markdown.contains("| 1 | 2 |"),
                "row above anchor should be dropped: {markdown:?}"
            );
            assert!(!markdown.contains("alpha"), "unexpected: {markdown:?}");
            assert!(markdown.contains("gamma"), "unexpected: {markdown:?}");
        });
        cx.quit();
    }

    // When the selection starts above the table and ends inside the table body
    // (not on the last row), the clipboard keeps the header and separator plus
    // every body row through the anchor row, dropping the rows below the focus.
    // This is the mirror of
    // `selection_starting_inside_table_copies_rows_from_anchor_to_end`.
    #[test]
    fn selection_starting_above_table_copies_rows_through_head() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        // Three body rows so the focus can stop before the last one.
        let doc =
            "alpha\n\n| a | b |\n| --- | --- |\n| 1 | 2 |\n| 3 | 4 |\n| 5 | 6 |\n\ngamma";
        let editor = cx.new(|cx| Editor::from_markdown(cx, doc.to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            assert_eq!(visible.len(), 3);
            let table = visible[1].entity.clone();
            // Anchor at the start of the paragraph above, focus on the second
            // body row, so the rows below the focus are dropped.
            let focus_cell = table_cell_at(&table, 2, 0, cx);
            editor.cross_block_selection = Some(CrossBlockSelection {
                anchor: CrossBlockSelectionEndpoint {
                    entity_id: visible[0].entity.entity_id(),
                    offset: 0,
                },
                focus: CrossBlockSelectionEndpoint {
                    entity_id: focus_cell.entity_id(),
                    offset: 0,
                },
            });

            let markdown = editor.cross_block_selected_markdown(cx).unwrap();
            let expected =
                "alpha\n\n| a | b |\n| --- | --- |\n| 1 | 2 |\n| 3 | 4 |".to_string();
            assert_eq!(markdown, expected, "unexpected: {markdown:?}");
            assert!(
                !markdown.contains("| 5 | 6 |"),
                "row below focus should be dropped: {markdown:?}"
            );
            assert!(!markdown.contains("gamma"), "unexpected: {markdown:?}");
        });
        cx.quit();
    }

    // A selection whose endpoints sit in different columns of the table body
    // clips every emitted row to the inclusive column window spanning the two
    // endpoint columns (min..max), not to the start-column..end-column order.
    #[test]
    fn partial_body_selection_spans_column_window_across_rows() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        let editor = cx.new(|cx| Editor::from_markdown(cx, CELL_RUN_TABLE_DOC.to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            let table = visible[1].entity.clone();
            // Anchor in column 1 of body row 1, focus in column 0 of body row
            // 2, so the window is column 0..=1 across both rows.
            let anchor_cell = table_cell_at(&table, 1, 1, cx);
            let focus_cell = table_cell_at(&table, 2, 0, cx);
            editor.cross_block_selection = Some(CrossBlockSelection {
                anchor: CrossBlockSelectionEndpoint {
                    entity_id: anchor_cell.entity_id(),
                    offset: 0,
                },
                focus: CrossBlockSelectionEndpoint {
                    entity_id: focus_cell.entity_id(),
                    offset: focus_cell.read(cx).visible_len(),
                },
            });

            let markdown = editor.cross_block_selected_markdown(cx);
            assert_eq!(
                markdown,
                Some("| 1 | 2 |\n| 3 | 4 |".to_string())
            );
        });
        cx.quit();
    }

    // A span across the header and a body row widens to every column while
    // still shipping the header and separator.
    #[test]
    fn selection_including_header_keeps_header_and_separator() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        let editor = cx.new(|cx| Editor::from_markdown(cx, TABLE_DOC.to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            let table = visible[1].entity.clone();
            // Anchor in column 1 of the header, focus in column 1 of the body;
            // the span touches two rows so every column is emitted.
            let anchor_cell = table_cell_at(&table, 0, 1, cx);
            let focus_cell = table_cell_at(&table, 1, 1, cx);
            editor.cross_block_selection = Some(CrossBlockSelection {
                anchor: CrossBlockSelectionEndpoint {
                    entity_id: anchor_cell.entity_id(),
                    offset: 0,
                },
                focus: CrossBlockSelectionEndpoint {
                    entity_id: focus_cell.entity_id(),
                    offset: focus_cell.read(cx).visible_len(),
                },
            });

            let markdown = editor.cross_block_selected_markdown(cx);
            assert_eq!(
                markdown,
                Some("| a | b |\n| --- | --- |\n| 1 | 2 |".to_string())
            );
        });
        cx.quit();
    }

    // A single-column drag down several body rows copies every column of the
    // covered rows, matching the painted projection and the uniform column
    // count a markdown table row must carry.
    #[test]
    fn multi_row_single_column_selection_copies_every_column() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        let doc = "alpha\n\n| a | b | c |\n| --- | --- | --- |\n| 1 | 2 | 3 |\n| 4 | 5 | 6 |\n| 7 | 8 | 9 |\n\ngamma";
        let editor = cx.new(|cx| Editor::from_markdown(cx, doc.to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            assert_eq!(visible.len(), 3);
            let table = visible[1].entity.clone();
            // Anchor in column 0 of the first body row, focus in column 0 of
            // the third body row: a single-column span across three rows.
            let anchor_cell = table_cell_at(&table, 1, 0, cx);
            let focus_cell = table_cell_at(&table, 3, 0, cx);
            editor.cross_block_selection = Some(CrossBlockSelection {
                anchor: CrossBlockSelectionEndpoint {
                    entity_id: anchor_cell.entity_id(),
                    offset: 0,
                },
                focus: CrossBlockSelectionEndpoint {
                    entity_id: focus_cell.entity_id(),
                    offset: focus_cell.read(cx).visible_len(),
                },
            });

            let markdown = editor.cross_block_selected_markdown(cx);
            assert_eq!(
                markdown,
                Some("| 1 | 2 | 3 |\n| 4 | 5 | 6 |\n| 7 | 8 | 9 |".to_string()),
                "unexpected: {markdown:?}"
            );
            let markdown = markdown.expect("asserted above");
            assert!(!markdown.contains("alpha"), "unexpected: {markdown:?}");
            assert!(!markdown.contains("gamma"), "unexpected: {markdown:?}");
            // The anchor sits below the header row, so the header must not ship.
            assert!(
                !markdown.contains("| a | b | c |"),
                "unexpected: {markdown:?}"
            );
        });
        cx.quit();
    }

    // A whole-cell selection confined to one cell copies the containing row
    // clipped to that single column, not the raw cell text and not the whole
    // row or table.
    #[test]
    fn single_cell_whole_selection_copies_only_that_cell() {
        let mut cx = TestAppContext::single();
        init_editor_test_app(&mut cx);
        let editor = cx.new(|cx| Editor::from_markdown(cx, TABLE_DOC.to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            let visible = editor.document.visible_blocks().to_vec();
            let table = visible[1].entity.clone();
            let cell_1_0 = table_cell_at(&table, 1, 0, cx);
            editor.cross_block_selection = Some(CrossBlockSelection {
                anchor: CrossBlockSelectionEndpoint {
                    entity_id: cell_1_0.entity_id(),
                    offset: 0,
                },
                focus: CrossBlockSelectionEndpoint {
                    entity_id: cell_1_0.entity_id(),
                    offset: cell_1_0.read(cx).visible_len(),
                },
            });

            let markdown = editor.cross_block_selected_markdown(cx);
            assert_eq!(markdown, Some("| 1 |".to_string()));
        });
        cx.quit();
    }
}
