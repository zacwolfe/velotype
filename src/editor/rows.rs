//! Selection-row projection of the visible document.
//!
//! [`Editor::selection_rows`] flattens the visible block tree into the units a
//! selection actually walks: one row per table cell, so a cell is a first-class
//! selection and paging landing target, and one row per non-table block.
//! Vertical motion and paging consume this projection so they can land inside
//! tables instead of stopping at the table container.

use gpui::*;
use std::ops::Range;

use super::Editor;
use crate::components::{Block, BlockKind};

/// One selectable row in the document's selection space.
///
/// `entity` is the block a selection lands on: a table cell for table rows, or
/// the block itself otherwise. `outer_index` is the index of the owning visible
/// block, so every cell of one table shares a single `outer_index`.
#[derive(Clone, Debug)]
pub(super) struct SelectionRow {
    /// The block a selection lands on: a cell for table rows, else the block.
    pub entity: Entity<Block>,
    /// Index of the owning visible block; cells of one table share it.
    pub outer_index: usize,
}

impl Editor {
    /// Projects the visible document into selection rows.
    ///
    /// A table contributes one row per cell in visual order: header cells in
    /// column order, then each body row's cells outer-then-inner. A table with
    /// zero cells (or no runtime yet) contributes its container as a single
    /// row. Every non-table block contributes itself. Nothing is cached; build
    /// the rows once and pass them along when a caller needs them repeatedly.
    pub(super) fn selection_rows(&self, cx: &App) -> Vec<SelectionRow> {
        let mut rows = Vec::new();
        for (outer_index, visible_block) in self.document.visible_blocks().iter().enumerate() {
            let entity = visible_block.entity.clone();
            // Read through short-lived guards only, so `entity` stays movable
            // for the zero-cell fallback push below.
            let is_table = entity.read(cx).kind() == BlockKind::Table;
            let mut cells: Vec<Entity<Block>> = Vec::new();
            if is_table {
                if let Some(runtime) = entity.read(cx).table_runtime.as_ref() {
                    cells.extend(runtime.header.iter().cloned());
                    for row in runtime.rows.iter() {
                        cells.extend(row.iter().cloned());
                    }
                }
            }
            if !is_table || cells.is_empty() {
                // Non-table block, or a table with no cells: the block itself.
                rows.push(SelectionRow {
                    entity,
                    outer_index,
                });
            } else {
                for cell in cells {
                    rows.push(SelectionRow {
                        entity: cell,
                        outer_index,
                    });
                }
            }
        }
        rows
    }

    /// Index of the selection row whose entity is `target`, if present.
    pub(super) fn selection_row_index_of(
        &self,
        rows: &[SelectionRow],
        target: EntityId,
    ) -> Option<usize> {
        rows.iter()
            .position(|row| row.entity.entity_id() == target)
    }

    /// Half-open range of indices in `rows` covering the contiguous run of rows
    /// that share the target row's `outer_index`.
    ///
    /// For a table cell this spans every cell of that table; for a non-table
    /// block it is the single row `index..index + 1`. Returns `None` when
    /// `target` is not among `rows`.
    pub(super) fn selection_row_outer_span(
        &self,
        rows: &[SelectionRow],
        target: EntityId,
    ) -> Option<Range<usize>> {
        let index = self.selection_row_index_of(rows, target)?;
        let outer_index = rows.get(index)?.outer_index;
        let mut end = index;
        while end + 1 < rows.len() && rows[end + 1].outer_index == outer_index {
            end += 1;
        }
        Some(index..end + 1)
    }
}