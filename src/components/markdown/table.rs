//! Native Markdown table data model plus parse and serialize helpers.
//!
//! Tables are supported as native blocks at the root level and inside
//! quote-like containers in rendered mode. More complex nested contexts that
//! are still outside the runtime-safe subset continue to use raw-Markdown
//! fallback paths.

use gpui::{Entity, Font, FontStyle, FontWeight, Pixels, SharedString, TextRun, Window, px};

use crate::components::{Block, BlockKind, InlineTextTree};
use crate::theme::Theme;

/// Horizontal alignment declared by the table's delimiter row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableColumnAlignment {
    /// No explicit alignment marker (`---`). Renders left, but stays distinct
    /// from [`Left`](Self::Left) so an unmarked column is not silently rewritten
    /// with a leading colon on the next serialize.
    Default,
    /// Explicit left alignment (`:---`).
    Left,
    /// Center-aligned cells (`:---:`).
    Center,
    /// Right-aligned cells (`---:`).
    Right,
}

/// Axis kinds addressable by rendered-mode native table maintenance UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableAxisKind {
    /// Table row axis.
    Row,
    /// Table column axis.
    Column,
}

/// A row or column marker inside one native table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableAxisMarker {
    /// Whether the marker addresses a row or column.
    pub kind: TableAxisKind,
    /// Zero-based axis index; row zero denotes the header.
    pub index: usize,
}

/// Visual emphasis level used when previewing or selecting table axes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TableAxisHighlight {
    /// No axis emphasis.
    #[default]
    None,
    /// Hover preview emphasis.
    Preview,
    /// Persistent selected-axis emphasis.
    Selected,
}

/// Persistent cell contents for a native table block; body rows may be empty.
/// Mutating helpers pad ragged vectors to a shared width of at least one column.
#[derive(Debug, Clone)]
pub struct TableData {
    /// Header cells in column order.
    pub header: Vec<InlineTextTree>,
    /// Body rows in display order, excluding the header.
    pub rows: Vec<Vec<InlineTextTree>>,
    /// Delimiter-row alignment for each column, preserving implicit versus explicit left.
    pub alignments: Vec<TableColumnAlignment>,
    /// Explicit column widths as fractions summing to ~1.0, or `None` to size
    /// columns from their content. All-or-nothing rather than per-column
    /// `Option`: mixing measured and explicit columns makes the distribution
    /// ambiguous, and the first drag can capture the current measured
    /// fractions for every column before adjusting one pair.
    ///
    /// Invariant: when `Some`, `widths.len() == alignments.len()`.
    pub widths: Option<Vec<f32>>,
}

impl PartialEq for TableData {
    /// Compares persistent inline contents and alignment, without runtime cell entities.
    fn eq(&self, other: &Self) -> bool {
        self.header == other.header
            && self.rows == other.rows
            && self.alignments == other.alignments
            && self.widths == other.widths
    }
}

impl Eq for TableData {}

impl TableData {
    /// Creates empty cells with implicit left alignment and a header row.
    /// Both `body_rows` and `columns` are clamped to at least one.
    pub fn new_empty(body_rows: usize, columns: usize) -> Self {
        let columns = columns.max(1);
        let header = (0..columns)
            .map(|_| InlineTextTree::plain(String::new()))
            .collect::<Vec<_>>();
        let rows = (0..body_rows.max(1))
            .map(|_| {
                (0..columns)
                    .map(|_| InlineTextTree::plain(String::new()))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let alignments = vec![TableColumnAlignment::Default; columns];
        Self {
            header,
            rows,
            alignments,
            widths: None,
        }
    }

    /// Returns the widest content/alignment vector length, with a minimum of one.
    pub(crate) fn column_count(&self) -> usize {
        self.header
            .len()
            .max(self.alignments.len())
            .max(self.rows.iter().map(Vec::len).max().unwrap_or(0))
            .max(1)
    }

    /// Pads every content/alignment vector to the widest one without adding body rows.
    fn normalize_shape(&mut self) {
        let columns = self.column_count();
        while self.header.len() < columns {
            self.header.push(InlineTextTree::plain(String::new()));
        }
        while self.alignments.len() < columns {
            self.alignments.push(TableColumnAlignment::Default);
        }
        for row in &mut self.rows {
            while row.len() < columns {
                row.push(InlineTextTree::plain(String::new()));
            }
        }
    }

    /// Appends one empty body row while preserving the current column count.
    pub fn append_row(&mut self) {
        self.normalize_shape();
        let columns = self.column_count();
        self.rows.push(
            (0..columns)
                .map(|_| InlineTextTree::plain(String::new()))
                .collect(),
        );
    }

    /// Appends one empty column to the header and every body row.
    pub fn append_column(&mut self, alignment: TableColumnAlignment) {
        self.normalize_shape();
        self.header.push(InlineTextTree::plain(String::new()));
        self.alignments.push(alignment);
        for row in &mut self.rows {
            row.push(InlineTextTree::plain(String::new()));
        }
        // A new column gets the mean of the existing fractions rather than
        // resetting to auto-sizing, so a resized table keeps its proportions
        // when a column is added. Renormalizing after keeps the invariant
        // (widths.len() == alignments.len(), sum ~1.0) intact.
        if let Some(widths) = &mut self.widths {
            let mean = widths.iter().sum::<f32>() / widths.len().max(1) as f32;
            widths.push(mean);
            normalize_widths(widths);
        }
    }

    /// Sets the alignment of one column if it exists.
    pub fn set_column_alignment(&mut self, column: usize, alignment: TableColumnAlignment) {
        self.normalize_shape();
        if let Some(slot) = self.alignments.get_mut(column) {
            *slot = alignment;
        }
    }

    /// Replaces every column's width fraction at once, keeping the
    /// `widths.len() == alignments.len()` invariant. Takes the whole vector
    /// rather than one column at a time because a per-column setter would have
    /// to renormalize the row on each call, perturbing columns the caller never
    /// meant to touch.
    ///
    /// No production caller today: widths reach a table by parsing delimiter-row
    /// dash counts, not programmatically. Kept because it is the tested seam a
    /// width-setting affordance would use, now that drag-to-resize is gone.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_column_widths(&mut self, widths: Vec<f32>) {
        self.normalize_shape();
        let columns = self.column_count();
        let mut widths = widths;
        widths.resize(columns, 1.0 / columns as f32);
        normalize_widths(&mut widths);
        self.widths = Some(widths);
    }

    /// Swaps two rows addressed by their visual index, where row `0` is the
    /// header and rows `1..=rows.len()` are the body rows. Swapping the header
    /// with the first body row exchanges header and body content, mirroring how
    /// the row handles treat the header as just another movable row.
    pub fn swap_visual_rows(&mut self, row_a: usize, row_b: usize) {
        self.normalize_shape();
        let total = self.rows.len() + 1;
        if row_a >= total || row_b >= total || row_a == row_b {
            return;
        }
        match (row_a, row_b) {
            (0, other) | (other, 0) => {
                std::mem::swap(&mut self.header, &mut self.rows[other - 1]);
            }
            (a, b) => self.rows.swap(a - 1, b - 1),
        }
    }

    /// Swaps two columns across header, body, and alignment vectors.
    pub fn swap_columns(&mut self, col_a: usize, col_b: usize) {
        self.normalize_shape();
        let columns = self.column_count();
        if col_a >= columns || col_b >= columns || col_a == col_b {
            return;
        }

        self.header.swap(col_a, col_b);
        self.alignments.swap(col_a, col_b);
        for row in &mut self.rows {
            row.swap(col_a, col_b);
        }
        // Widths must move with the columns they belong to, or a move would
        // silently reattach a fraction to the wrong column. The sum is
        // unchanged by a swap, so no renormalization is needed.
        if let Some(widths) = &mut self.widths {
            if col_a < widths.len() && col_b < widths.len() {
                widths.swap(col_a, col_b);
            }
        }
    }

    /// Removes a zero-based body row, allowing a header-only table; ignores invalid indices.
    pub fn remove_body_row(&mut self, row_index: usize) {
        self.normalize_shape();
        if row_index >= self.rows.len() {
            return;
        }
        // A table may be left header-only; the editor removes the whole block
        // when the header itself is then deleted.
        self.rows.remove(row_index);
    }

    /// Removes the header row by promoting the first body row into its place.
    /// Returns false when no body row exists; shape normalization still runs first.
    pub fn remove_header_row(&mut self) -> bool {
        self.normalize_shape();
        if self.rows.is_empty() {
            return false;
        }
        self.header = self.rows.remove(0);
        true
    }

    /// Removes one column while preserving at least one column.
    pub fn remove_column(&mut self, col_index: usize) {
        self.normalize_shape();
        let columns = self.column_count();
        if columns <= 1 || col_index >= columns {
            return;
        }

        self.header.remove(col_index);
        self.alignments.remove(col_index);
        for row in &mut self.rows {
            row.remove(col_index);
        }
        // Drop the removed column's fraction and renormalize the remainder,
        // so removing a column keeps the user's relative sizing instead of
        // resetting to auto-sizing.
        if let Some(widths) = &mut self.widths {
            if col_index < widths.len() {
                widths.remove(col_index);
            }
            normalize_widths(widths);
        }
    }
}

/// Renormalizes width fractions in place so they sum to ~1.0, guarding
/// against a degenerate all-zero vector that would otherwise divide by ~0.
fn normalize_widths(widths: &mut [f32]) {
    let sum = widths.iter().sum::<f32>();
    if sum > f32::EPSILON {
        for width in widths.iter_mut() {
            *width /= sum;
        }
    }
}

/// Responsive width fractions shared by every row of a native table.
#[derive(Debug, Clone, PartialEq)]
pub struct TableColumnLayout {
    /// Width shares normalized across all columns, with at least one entry.
    fractions: Vec<f32>,
}

impl TableColumnLayout {
    /// Assigns equal shares to at least one column, even if the requested count is zero.
    pub fn equal(column_count: usize) -> Self {
        let column_count = column_count.max(1);
        let fraction = 1.0 / column_count as f32;
        Self {
            fractions: vec![fraction; column_count],
        }
    }

    /// Test-only: asserting on the whole measured vector at once. Production
    /// code reads one column at a time through [`Self::fraction`].
    #[cfg(test)]
    pub(crate) fn fractions(&self) -> &[f32] {
        &self.fractions
    }

    /// Returns a column's share, falling back to an equal share for an invalid index.
    pub fn fraction(&self, column: usize) -> f32 {
        self.fractions
            .get(column)
            .copied()
            .unwrap_or_else(|| 1.0 / self.fractions.len().max(1) as f32)
    }

    /// Measures styled text and cell chrome, then distributes the available pixel width.
    pub fn measure(
        table: &TableData,
        table_width: f32,
        window: &mut Window,
        theme: &Theme,
        code_font: &Font,
    ) -> Self {
        // Explicit widths skip content measurement entirely: cheaper than the
        // per-frame text shaping below, and `from_preferred_widths` already
        // supplies the minimum-width floor and renormalization this needs.
        let preferred_widths = match &table.widths {
            Some(widths) => preferred_widths_from_fractions(widths, table_width),
            None => measure_preferred_column_widths(table, window, theme, code_font)
                .into_iter()
                .map(f32::from)
                .collect::<Vec<_>>(),
        };
        Self::from_preferred_widths(&preferred_widths, table_width, minimum_column_width(theme))
    }

    /// Keeps equal shares when content fits, otherwise weights widths with a feasible floor.
    /// Inputs are pixel widths; empty preferences produce one full-width column.
    pub fn from_preferred_widths(
        preferred_widths: &[f32],
        table_width: f32,
        min_column_width: f32,
    ) -> Self {
        if preferred_widths.is_empty() {
            return Self::equal(1);
        }

        let column_count = preferred_widths.len();
        let safe_table_width = table_width.max(1.0);
        let equal_share = safe_table_width / column_count as f32;
        if preferred_widths
            .iter()
            .all(|preferred| *preferred <= equal_share + f32::EPSILON)
        {
            return Self::equal(column_count);
        }

        let floor_width = min_column_width
            .max(0.0)
            .min(safe_table_width / column_count as f32);
        let weights = preferred_widths
            .iter()
            .map(|preferred| preferred.max(equal_share))
            .collect::<Vec<_>>();
        let mut assigned_widths = vec![0.0; column_count];
        let mut remaining_indices = (0..column_count).collect::<Vec<_>>();
        let mut remaining_width = safe_table_width;

        loop {
            if remaining_indices.is_empty() {
                break;
            }

            let weight_sum = remaining_indices
                .iter()
                .map(|index| weights[*index])
                .sum::<f32>();
            if weight_sum <= f32::EPSILON {
                let share = remaining_width / remaining_indices.len() as f32;
                for index in remaining_indices {
                    assigned_widths[index] = share;
                }
                break;
            }

            let mut newly_floored = Vec::new();
            for index in &remaining_indices {
                let width = remaining_width * (weights[*index] / weight_sum);
                if width < floor_width - f32::EPSILON {
                    newly_floored.push(*index);
                } else {
                    assigned_widths[*index] = width;
                }
            }

            if newly_floored.is_empty() {
                break;
            }

            if newly_floored.len() == remaining_indices.len() {
                let share = remaining_width / remaining_indices.len() as f32;
                for index in remaining_indices {
                    assigned_widths[index] = share;
                }
                break;
            }

            for index in &newly_floored {
                assigned_widths[*index] = floor_width;
                remaining_width -= floor_width;
            }
            remaining_indices.retain(|index| !newly_floored.contains(index));
        }

        let assigned_sum = assigned_widths.iter().sum::<f32>();
        if assigned_sum <= f32::EPSILON {
            return Self::equal(column_count);
        }

        let fractions = assigned_widths
            .into_iter()
            .map(|width| width / assigned_sum)
            .collect::<Vec<_>>();
        Self { fractions }
    }
}

/// Runtime-only location of a cell inside a native table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableCellPosition {
    /// Zero-based visual row. Header is row `0`; first body row is `1`.
    pub row: usize,
    /// Zero-based column index within either the header or a body row.
    pub column: usize,
}

impl TableCellPosition {
    /// Reports whether the visual row addresses the header.
    pub fn is_header(self) -> bool {
        self.row == 0
    }

    /// Converts a visual row to a zero-based body index, returning `None` for the header.
    pub fn body_row_index(self) -> Option<usize> {
        self.row.checked_sub(1)
    }
}

/// Runtime cell editors attached to one native table block.
#[derive(Clone)]
pub struct TableRuntime {
    /// Editable header entities in column order.
    pub header: Vec<Entity<Block>>,
    /// Editable body entities indexed by body row and column.
    pub rows: Vec<Vec<Entity<Block>>>,
}

impl TableRuntime {
    /// Clones the entity handle at a visual cell address, or returns `None` out of bounds.
    pub fn cell(&self, position: TableCellPosition) -> Option<Entity<Block>> {
        if position.is_header() {
            self.header.get(position.column).cloned()
        } else {
            self.rows
                .get(position.body_row_index()?)
                .and_then(|row| row.get(position.column))
                .cloned()
        }
    }
}

fn preferred_widths_from_fractions(widths: &[f32], table_width: f32) -> Vec<f32> {
    widths.iter().map(|fraction| fraction * table_width).collect()
}

fn measure_preferred_column_widths(
    table: &TableData,
    window: &mut Window,
    theme: &Theme,
    code_font: &Font,
) -> Vec<Pixels> {
    let column_count = table.header.len().max(1);
    let mut preferred_widths = vec![Pixels::ZERO; column_count];

    for (column, cell) in table.header.iter().enumerate() {
        preferred_widths[column] = preferred_widths[column].max(measure_cell_preferred_width(
            cell, true, window, theme, code_font,
        ));
    }

    for row in &table.rows {
        for (column, cell) in row.iter().enumerate().take(column_count) {
            preferred_widths[column] = preferred_widths[column].max(measure_cell_preferred_width(
                cell, false, window, theme, code_font,
            ));
        }
    }

    preferred_widths
}

/// Measures the widest shaped text line plus horizontal chrome, with heavier header text.
/// Failed shaping contributes no text width.
fn measure_cell_preferred_width(
    cell: &InlineTextTree,
    is_header: bool,
    window: &mut Window,
    theme: &Theme,
    code_font: &Font,
) -> Pixels {
    let cache = cell.render_cache();
    let text = cache.visible_text();
    let cell_chrome_width = cell_chrome_width(theme);
    if text.is_empty() {
        return cell_chrome_width;
    }

    let display_text = SharedString::from(text.to_string());
    let mut font = window.text_style().font();
    if is_header && font.weight < FontWeight::MEDIUM {
        font.weight = FontWeight::MEDIUM;
    }
    let base_run = TextRun {
        len: display_text.len(),
        font,
        color: theme.colors.text_default,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let runs = measurement_runs(&cache, &base_run, code_font);
    let font_size = px(theme.typography.text_size);

    let text_width = window
        .text_system()
        .shape_text(display_text, font_size, &runs, None, None)
        .ok()
        .map(|lines| {
            lines
                .iter()
                .map(|line| line.width())
                .max()
                .unwrap_or(Pixels::ZERO)
        })
        .unwrap_or(Pixels::ZERO);

    text_width + cell_chrome_width
}

/// Partitions visible UTF-8 bytes into runs with the fonts needed for width measurement.
fn measurement_runs(
    cache: &crate::components::InlineRenderCache,
    base_run: &TextRun,
    code_font: &Font,
) -> Vec<TextRun> {
    let mut boundaries = vec![0, cache.visible_text().len()];
    for span in cache.spans() {
        boundaries.push(span.range.start);
        boundaries.push(span.range.end);
    }
    boundaries.sort_unstable();
    boundaries.dedup();

    let mut runs = Vec::new();
    for boundary_pair in boundaries.windows(2) {
        let start = boundary_pair[0];
        let end = boundary_pair[1];
        if start >= end {
            continue;
        }

        let inline_style = cache.style_at(start);
        let mut font = if inline_style.code {
            code_font.clone()
        } else {
            base_run.font.clone()
        };
        if inline_style.bold && font.weight < FontWeight::BOLD {
            font.weight = FontWeight::BOLD;
        }
        if inline_style.italic {
            font.style = FontStyle::Italic;
        }

        runs.push(TextRun {
            len: end - start,
            font,
            color: base_run.color,
            background_color: None,
            underline: None,
            strikethrough: None,
        });
    }

    if runs.is_empty() {
        vec![base_run.clone()]
    } else {
        runs
    }
}

/// Returns the horizontal cell padding plus the two-pixel border allowance.
fn cell_chrome_width(theme: &Theme) -> Pixels {
    px(theme.dimensions.table_cell_padding_x * 2.0 + 2.0)
}

/// Computes a preferred width floor from padding, four text-size units, and borders.
pub(crate) fn minimum_column_width(theme: &Theme) -> f32 {
    theme.dimensions.table_cell_padding_x * 2.0 + theme.typography.text_size * 4.0 + 2.0
}

/// Removes at most three leading ASCII spaces; deeper space indentation is rejected.
fn strip_table_indent(line: &str) -> Option<&str> {
    let indent = line.bytes().take_while(|b| *b == b' ').count();
    (indent <= 3).then_some(&line[indent..])
}

/// One table-row cell with byte spans into the ORIGINAL line passed to the
/// parser (leading indent included). `start..end` is the raw segment between
/// `|` delimiters (delimiters excluded); `content_start..content_end` is the
/// whitespace-trimmed content span inside that segment (equal when the cell
/// is empty); `text` is the unescaped, trimmed cell text.
#[derive(Clone)]
#[allow(dead_code)]
pub(crate) struct TableRowCell {
    pub start: usize,
    pub end: usize,
    pub content_start: usize,
    pub content_end: usize,
    pub text: String,
}

/// Splits a nonblank row into [`TableRowCell`]s whose spans index into the
/// original `line`. Rules mirror the historical cell scanner: at most three
/// leading ASCII spaces, trailing whitespace trimmed, one optional leading
/// and one optional trailing `|` stripped, then split on unescaped `|` where
/// `\\` escapes `|` and `\\` (any other escaped char keeps its backslash).
/// Whitespace-only/empty segments still produce cells so the cell count is
/// preserved; callers apply their own `>= 2` filtering.
///
/// This is the single span-accurate row-cell scanner shared with
/// `Editor::table_row_cells` in `src/editor/history.rs`.
pub(crate) fn table_row_cells_with_spans(line: &str) -> Option<Vec<TableRowCell>> {
    let indent = line.bytes().take_while(|b| *b == b' ').count();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let rest = rest.trim_end();
    if rest.is_empty() {
        return None;
    }
    // Outer pipes are optional (GFM): strip them when present so pipeless rows
    // like `Name | Score` split the same way as `| Name | Score |`.
    let inner_start = if rest.starts_with('|') {
        indent + 1
    } else {
        indent
    };
    let inner_end = indent + rest.strip_suffix('|').unwrap_or(rest).len();
    // A line of only pipes (e.g. "|") has an empty interior slice; emit one
    // empty cell so the cell count always matches `split_table_cells`.
    let mut cells = Vec::new();
    let mut seg_start = inner_start;
    let mut current = String::new();
    let mut escaping = false;
    let mut byte_pos = inner_start;

    // Guard the degenerate empty interior (e.g. "|") where the optional
    // leading pipe can push `inner_start` past `inner_end`.
    let interior = if inner_start <= inner_end {
        &line[inner_start..inner_end]
    } else {
        ""
    };

    for ch in interior.chars() {
        if escaping {
            match ch {
                '|' | '\\' => current.push(ch),
                _ => {
                    current.push('\\');
                    current.push(ch);
                }
            }
            escaping = false;
            byte_pos += ch.len_utf8();
            continue;
        }

        match ch {
            '\\' => {
                escaping = true;
                byte_pos += ch.len_utf8();
            }
            '|' => {
                cells.push(make_table_row_cell(line, seg_start, byte_pos, &current));
                current.clear();
                byte_pos += ch.len_utf8();
                seg_start = byte_pos;
            }
            _ => {
                current.push(ch);
                byte_pos += ch.len_utf8();
            }
        }
    }

    if escaping {
        current.push('\\');
    }
    cells.push(make_table_row_cell(line, seg_start, byte_pos, &current));
    Some(cells)
}

/// Builds a [`TableRowCell`] from the raw segment span and the unescaped text.
fn make_table_row_cell(line: &str, start: usize, end: usize, text: &str) -> TableRowCell {
    let raw = &line[start..end];
    // Whitespace-only segments collapse to a zero-width span at the segment
    // start; otherwise trim the surrounding whitespace off the raw slice.
    let (content_start, content_end) = if raw.trim().is_empty() {
        (start, start)
    } else {
        (
            start + (raw.len() - raw.trim_start().len()),
            end.saturating_sub(raw.len() - raw.trim_end().len()),
        )
    };
    TableRowCell {
        start,
        end,
        content_start,
        content_end,
        text: text.trim().to_string(),
    }
}

/// Splits a nonblank row with optional outer pipes, trimming cells and unescaping pipes/backslashes.
/// Non-pipe text is accepted as one cell; delimiter context is checked by callers.
fn split_table_cells(line: &str) -> Option<Vec<String>> {
    table_row_cells_with_spans(line).map(|cells| cells.into_iter().map(|cell| cell.text).collect())
}

/// Parses one delimiter cell, returning its alignment and dash count. The
/// count lets callers recover Pandoc-style relative column widths; see
/// [`widths_from_dash_counts`].
fn parse_alignment_cell(cell: &str) -> Option<(TableColumnAlignment, usize)> {
    let trimmed = cell.trim();
    if trimmed.len() < 3 {
        return None;
    }

    let left = trimmed.starts_with(':');
    let right = trimmed.ends_with(':');
    let core = trimmed.trim_start_matches(':').trim_end_matches(':');
    if core.len() < 3 || !core.chars().all(|ch| ch == '-') {
        return None;
    }

    let alignment = match (left, right) {
        (true, true) => TableColumnAlignment::Center,
        (false, true) => TableColumnAlignment::Right,
        (true, false) => TableColumnAlignment::Left,
        (false, false) => TableColumnAlignment::Default,
    };
    Some((alignment, core.len()))
}

/// Minimum dash count a delimiter cell serializes with, matching the
/// pre-width-feature fixed literals (and keeping `:---:` valid).
const MIN_DASHES: usize = 3;
/// Dash budget a full-width column is scaled against; ~1.7% resolution per
/// dash at this value.
const DASH_BUDGET: usize = 60;

fn serialize_alignment(alignment: TableColumnAlignment) -> &'static str {
    match alignment {
        TableColumnAlignment::Default => "---",
        TableColumnAlignment::Left => ":---",
        TableColumnAlignment::Center => ":---:",
        TableColumnAlignment::Right => "---:",
    }
}

/// Serializes one delimiter cell with a dash count proportional to `fraction`
/// of the width budget, floored at [`MIN_DASHES`]. Colons still bracket the
/// dashes, so alignment stays independent of width.
fn serialize_alignment_with_width(alignment: TableColumnAlignment, fraction: f32) -> String {
    let dashes = MIN_DASHES.max((fraction * DASH_BUDGET as f32).round() as usize);
    let dashes = "-".repeat(dashes);
    match alignment {
        TableColumnAlignment::Default => dashes,
        TableColumnAlignment::Left => format!(":{dashes}"),
        TableColumnAlignment::Center => format!(":{dashes}:"),
        TableColumnAlignment::Right => format!("{dashes}:"),
    }
}

/// Builds explicit column-width fractions from a delimiter row's dash
/// counts, or `None` when the counts are uniform. A conventional
/// `| --- | --- |` row must stay auto-sized — otherwise every document
/// written before this feature (or by another editor) would become
/// width-pinned the moment it loads.
fn widths_from_dash_counts(dash_counts: &[usize]) -> Option<Vec<f32>> {
    let first = *dash_counts.first()?;
    if dash_counts.iter().all(|count| *count == first) {
        return None;
    }

    let total = dash_counts.iter().sum::<usize>() as f32;
    if total <= 0.0 {
        return None;
    }
    Some(
        dash_counts
            .iter()
            .map(|count| *count as f32 / total)
            .collect(),
    )
}

pub(crate) fn serialize_table_cell_markdown(tree: &InlineTextTree) -> String {
    // `serialize_markdown` already emits GFM-escaped literal text (backslash,
    // emphasis markers, code backticks), so only the pipe needs escaping here:
    // a bare `|` would otherwise split the cell.
    tree.serialize_markdown()
        .replace('|', "\\|")
        .replace('\n', " ")
}

/// Serializes cells as one canonical row with outer pipes and padded separators.
fn serialize_row<'a>(cells: impl IntoIterator<Item = &'a InlineTextTree>) -> String {
    let rendered = cells
        .into_iter()
        .map(serialize_table_cell_markdown)
        .collect::<Vec<_>>();
    format!("| {} |", rendered.join(" | "))
}

/// Checks for a leading pipe after at most three spaces in the current container scope.
pub fn is_table_candidate_line(line: &str) -> bool {
    strip_table_indent(line)
        .map(str::trim_end)
        .is_some_and(|rest| rest.starts_with('|'))
}

/// Number of pipe-separated cells in `line`, treating outer pipes as optional
/// (GFM) so pipeless rows like `Name | Score` are recognized. Returns `None`
/// for single-column lines; multi-column prose still needs delimiter-row validation.
pub fn table_row_column_count(line: &str) -> Option<usize> {
    split_table_cells(line)
        .map(|cells| cells.len())
        .filter(|count| *count >= 2)
}

/// True when `line` could be a table row, including a pipeless GFM row.
pub fn is_table_row_candidate(line: &str) -> bool {
    table_row_column_count(line).is_some()
}

/// True when `line` (after at most three leading spaces) begins a Markdown
/// block that interrupts a table body: an ATX heading, thematic break, block
/// quote, list marker, code fence, or HTML block start. Conservative and
/// total: never true for a line whose first non-indent byte is `|`.
fn line_starts_markdown_block(line: &str) -> bool {
    let Some(rest) = strip_table_indent(line) else {
        return false;
    };
    let rest = rest.trim_end();
    if rest.starts_with('|') {
        return false;
    }
    // Reuse the block parser's predicates where they exist.
    if BlockKind::parse_atx_heading_line(line).is_some()
        || BlockKind::parse_separator_line(line)
        || BlockKind::parse_code_fence_opening(rest).is_some()
    {
        return true;
    }
    let Some(first) = rest.chars().next() else {
        return false;
    };
    if first == '>' {
        return true; // blockquote
    }
    if BlockKind::is_html_block_start(rest) {
        return true;
    }
    if matches!(first, '-' | '*' | '+') {
        return rest.len() == first.len_utf8() || rest[first.len_utf8()..].starts_with(' ');
    }
    // Ordered list marker: digits followed by `.` or `)`, then a space or EOL.
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0
        && rest.len() > digits
        && matches!(rest.as_bytes()[digits], b'.' | b')')
        && (rest.len() == digits + 1 || rest.as_bytes()[digits + 1] == b' ')
}

/// Returns the exclusive end of a table region after a known candidate at `start`.
/// The starting line is assumed valid and is not checked. The delimiter row may
/// omit its outer pipes (`--- | ---`), and body rows may be pipeless GFM rows
/// (`alpha | beta`) as long as their column count matches the header row's.
/// Blank lines, other blocks, or rows with a different cell count end the region.
pub fn collect_table_candidate_region(lines: &[String], start: usize) -> usize {
    let header_columns = table_row_column_count(&lines[start]).unwrap_or(0);
    let mut index = start + 1;
    // Delimiter row: reachable with or without outer pipes.
    if index < lines.len()
        && (is_table_candidate_line(&lines[index])
            || is_delimiter_row(&lines[index], header_columns))
    {
        index += 1;
    }
    while index < lines.len() {
        let line = &lines[index];
        if is_table_candidate_line(line)
            || (!line_starts_markdown_block(line)
                && table_row_column_count(line) == Some(header_columns))
        {
            index += 1;
        } else {
            break;
        }
    }
    index
}

/// Parses a header and matching delimiter, with optional outer pipes on all rows.
/// Body rows are padded or truncated to header width; zero body rows are allowed.
pub fn parse_table_region(lines: &[String]) -> Option<TableData> {
    if lines.len() < 2 {
        return None;
    }

    let header = split_table_cells(&lines[0])?;
    let alignment_cells = split_table_cells(&lines[1])?;
    if header.is_empty() || alignment_cells.len() != header.len() {
        return None;
    }

    let parsed_alignments = alignment_cells
        .iter()
        .map(|cell| parse_alignment_cell(cell))
        .collect::<Option<Vec<_>>>()?;
    let alignments = parsed_alignments
        .iter()
        .map(|(alignment, _)| *alignment)
        .collect::<Vec<_>>();
    let dash_counts = parsed_alignments
        .iter()
        .map(|(_, dashes)| *dashes)
        .collect::<Vec<_>>();
    let widths = widths_from_dash_counts(&dash_counts);

    let mut rows = Vec::new();
    for line in &lines[2..] {
        // GFM normalizes body rows to the header width: short rows are padded
        // with empty cells and long rows drop their trailing cells, instead of
        // invalidating the whole table.
        let mut cells = split_table_cells(line)?;
        cells.resize(header.len(), String::new());
        rows.push(
            cells
                .into_iter()
                .map(|cell| InlineTextTree::from_markdown(&cell))
                .collect::<Vec<_>>(),
        );
    }

    Some(TableData {
        header: header
            .into_iter()
            .map(|cell| InlineTextTree::from_markdown(&cell))
            .collect(),
        rows,
        alignments,
        widths,
    })
}

/// Returns true when `line` is a delimiter row of exactly `columns` cells, each
/// a valid alignment specifier.
fn is_delimiter_row(line: &str, columns: usize) -> bool {
    split_table_cells(line).is_some_and(|cells| {
        cells.len() == columns
            && cells
                .iter()
                .all(|cell| parse_alignment_cell(cell).is_some())
    })
}

/// Detects a table that starts at `start` without requiring outer pipes,
/// returning the region end (exclusive) when `lines[start]` is a multi-column
/// header followed by a matching delimiter row. Body rows extend until a blank
/// line or a line that begins another Markdown block
/// (`line_starts_markdown_block`), without validating their structure. Headers without a matching
/// delimiter and single-column candidates are rejected.
pub fn collect_pipeless_table_region(lines: &[String], start: usize) -> Option<usize> {
    let header = split_table_cells(lines.get(start)?)?;
    if header.len() < 2 {
        return None;
    }
    if !is_delimiter_row(lines.get(start + 1)?, header.len()) {
        return None;
    }

    let mut end = start + 2;
    while end < lines.len()
        && !lines[end].trim().is_empty()
        && !line_starts_markdown_block(&lines[end])
    {
        end += 1;
    }
    Some(end)
}

/// Returns true when a root-level line is a candidate native table row.
pub fn is_root_table_candidate_line(line: &str) -> bool {
    is_table_candidate_line(line)
}

/// Collects a contiguous root-level table candidate region.
pub fn collect_root_table_candidate_region(lines: &[String], start: usize) -> usize {
    collect_table_candidate_region(lines, start)
}

/// Parses a root-level pipe table region into native table data.
pub fn parse_root_table_region(lines: &[String]) -> Option<TableData> {
    parse_table_region(lines)
}

/// Parses a nonblank body line, padding or truncating to `columns` cells.
/// Accepts non-pipe text as one cell; rejects blank or deeply space-indented lines.
pub fn parse_table_body_row(line: &str, columns: usize) -> Option<Vec<InlineTextTree>> {
    let mut cells = split_table_cells(line)?;
    cells.resize(columns, String::new());
    Some(
        cells
            .into_iter()
            .map(|cell| InlineTextTree::from_markdown(&cell))
            .collect(),
    )
}

/// Serializes native table data to canonical pipe-table Markdown lines without normalizing shape.
pub fn serialize_table_markdown_lines(table: &TableData) -> Vec<String> {
    let mut lines = Vec::with_capacity(2 + table.rows.len());
    lines.push(serialize_row(table.header.iter()));
    let delimiter_cells = match &table.widths {
        // Byte-identical to the pre-width fixed literals: every document
        // nobody has resized keeps serializing exactly as it did before.
        None => table
            .alignments
            .iter()
            .map(|alignment| serialize_alignment(*alignment).to_string())
            .collect::<Vec<_>>(),
        Some(widths) => table
            .alignments
            .iter()
            .zip(widths.iter())
            .map(|(alignment, fraction)| serialize_alignment_with_width(*alignment, *fraction))
            .collect::<Vec<_>>(),
    };
    lines.push(format!("| {} |", delimiter_cells.join(" | ")));
    lines.extend(table.rows.iter().map(|row| serialize_row(row.iter())));
    lines
}

#[cfg(test)]
mod tests {
    use super::{
        TableColumnAlignment, TableColumnLayout, TableData, collect_pipeless_table_region,
        collect_root_table_candidate_region, collect_table_candidate_region,
        is_root_table_candidate_line, line_starts_markdown_block, parse_root_table_region,
        parse_table_region, serialize_table_markdown_lines, split_table_cells,
        table_row_cells_with_spans,
    };
    use crate::components::InlineTextTree;

    fn assert_close(left: f32, right: f32) {
        assert!(
            (left - right).abs() < 0.0001,
            "expected {left} to be close to {right}"
        );
    }

    #[test]
    fn region_stops_before_interrupting_markdown_blocks() {
        // A heading that would otherwise match the header column count must
        // not be consumed as a body row.
        let lines = vec![
            "| Name | Value |".to_string(),
            "| --- | --- |".to_string(),
            "# Status | Notes".to_string(),
        ];
        let end = collect_table_candidate_region(&lines, 0);
        assert_eq!(end, 2, "interrupting heading should end the region");
        let table = parse_table_region(&lines[..end]).expect("table should parse");
        assert_eq!(table.header.len(), 2);
        assert!(table.rows.is_empty());

        // Other block starts that would match the column count also stop it.
        for interrupting in ["> quoted | text", "- item | more", "~~~", "***"] {
            let lines = vec![
                "| Name | Value |".to_string(),
                "| --- | --- |".to_string(),
                interrupting.to_string(),
            ];
            let end = collect_table_candidate_region(&lines, 0);
            assert_eq!(end, 2, "{interrupting} should end the region");
        }

        // Control: a pipeless body row before a block start is still consumed.
        let lines = vec![
            "| Name | Value |".to_string(),
            "| --- | --- |".to_string(),
            "alpha | beta |".to_string(),
            "# Status | Notes".to_string(),
        ];
        let end = collect_table_candidate_region(&lines, 0);
        assert_eq!(end, 3, "pipeless body row should stay inside the region");
        let table = parse_table_region(&lines[..end]).expect("table should parse");
        assert_eq!(table.rows.len(), 1);

        // Control: a pipeless delimiter row still lets the region extend.
        let lines = vec![
            "Name | Value".to_string(),
            "--- | ---".to_string(),
            "alpha | beta".to_string(),
        ];
        let end = collect_table_candidate_region(&lines, 0);
        assert_eq!(end, 3);
        let table = parse_table_region(&lines[..end]).expect("table should parse");
        assert_eq!(table.header.len(), 2);
        assert_eq!(table.rows.len(), 1);

        // Pipeless collector: a heading ends the region instead of being
        // absorbed as a body row.
        let lines = vec![
            "Name | Value".to_string(),
            "--- | ---".to_string(),
            "alpha | beta".to_string(),
            "# Status | Notes".to_string(),
        ];
        assert_eq!(collect_pipeless_table_region(&lines, 0), Some(3));
        let table = parse_root_table_region(&lines[..3]).expect("table should parse");
        assert_eq!(table.header.len(), 2);
        assert_eq!(table.rows.len(), 1);
        assert_eq!(table.rows[0].len(), 2);
        assert_eq!(table.rows[0][0].serialize_markdown(), "alpha");
        assert_eq!(table.rows[0][1].serialize_markdown(), "beta");

        // Other interrupting lines also end the pipeless region.
        for interrupting in ["> quoted | text", "- item | more", "~~~", "***"] {
            let lines = vec![
                "Name | Value".to_string(),
                "--- | ---".to_string(),
                "alpha | beta".to_string(),
                interrupting.to_string(),
            ];
            assert_eq!(
                collect_pipeless_table_region(&lines, 0),
                Some(3),
                "{interrupting} should end the pipeless region"
            );
        }

        // Control: adjacent pipeless rows are still absorbed.
        let lines = vec![
            "Name | Value".to_string(),
            "--- | ---".to_string(),
            "alpha | beta".to_string(),
            "gamma | delta".to_string(),
        ];
        assert_eq!(collect_pipeless_table_region(&lines, 0), Some(4));

        // Control: a pipe-bearing body row still extends the pipeless region.
        let lines = vec![
            "Name | Value".to_string(),
            "--- | ---".to_string(),
            "alpha | beta".to_string(),
            "| alpha | beta |".to_string(),
        ];
        assert_eq!(collect_pipeless_table_region(&lines, 0), Some(4));
    }

    #[test]
    fn region_keeps_pipeless_body_rows_with_matching_column_count() {
        let lines = vec![
            "| Name | Value |".to_string(),
            "| --- | --- |".to_string(),
            "alpha | beta |".to_string(),
        ];
        let end = collect_table_candidate_region(&lines, 0);
        assert_eq!(end, 3, "pipeless body row should stay inside the region");
        let table = parse_table_region(&lines[..end]).expect("table should parse");
        assert_eq!(table.header.len(), 2);
        assert_eq!(table.rows.len(), 1);
        assert_eq!(table.rows[0].len(), 2);
        assert_eq!(table.rows[0][0].serialize_markdown(), "alpha");
        assert_eq!(table.rows[0][1].serialize_markdown(), "beta");

        // Control: a single-cell line ends the region and is not consumed.
        let lines = vec![
            "| Name | Value |".to_string(),
            "| --- | --- |".to_string(),
            "alpha".to_string(),
        ];
        let end = collect_table_candidate_region(&lines, 0);
        assert_eq!(end, 2);
        let table = parse_table_region(&lines[..end]).expect("table should parse");
        assert!(table.rows.is_empty());

        // Control: a blank line ends the region.
        let lines = vec![
            "| Name | Value |".to_string(),
            "| --- | --- |".to_string(),
            String::new(),
            "alpha | beta |".to_string(),
        ];
        assert_eq!(collect_table_candidate_region(&lines, 0), 2);

        // Control: a differing-column-count pipeless line ends the region.
        let lines = vec![
            "| Name | Value |".to_string(),
            "| --- | --- |".to_string(),
            "a | b | c |".to_string(),
        ];
        assert_eq!(collect_table_candidate_region(&lines, 0), 2);

        // A pipeless delimiter row under a pipe header does not end the region.
        let lines = vec![
            "| Name | Value |".to_string(),
            "--- | ---".to_string(),
            "alpha | beta |".to_string(),
        ];
        assert_eq!(collect_table_candidate_region(&lines, 0), 3);
    }

    #[test]
    fn region_keeps_pipeless_body_row_starting_with_autolink() {
        for body in ["<https://example.com> | beta", "<user@example.com> | beta"] {
            let lines = vec![
                "| Name | Value |".to_string(),
                "| --- | --- |".to_string(),
                body.to_string(),
            ];
            let end = collect_table_candidate_region(&lines, 0);
            assert_eq!(end, 3, "{body} should stay inside the region");
            let table = parse_table_region(&lines[..end]).expect("table should parse");
            assert_eq!(table.header.len(), 2);
            assert_eq!(table.rows.len(), 1);
            assert_eq!(table.rows[0].len(), 2);
            assert_eq!(table.rows[0][0].serialize_markdown(), body.split(" | ").next().unwrap());
            assert_eq!(table.rows[0][1].serialize_markdown(), "beta");
        }

        for html_block in ["<div> | text", "<!-- comment | x -->"] {
            let lines = vec![
                "| Name | Value |".to_string(),
                "| --- | --- |".to_string(),
                html_block.to_string(),
            ];
            assert_eq!(collect_table_candidate_region(&lines, 0), 2, "{html_block} should end the region");
        }

        for pipe_line in ["| alpha", " | alpha", "  | alpha", "   | alpha", "| alpha | beta |"] {
            assert!(!line_starts_markdown_block(pipe_line), "{pipe_line} should never start a markdown block");
        }
    }

    #[test]
    fn region_keeps_threshold_row_and_stops_at_closing_tag() {
        use crate::components::BlockKind;

        // Truth table for the HTML-block-start predicate: numeric comparisons
        // and autolinks are not block starts; real tags and closing tags are.
        for non_start in ["<10 kg | beta", "<https://example.com>", "<user@example.com>", "</10>"] {
            assert!(
                !BlockKind::is_html_block_start(non_start),
                "{non_start} should not start an HTML block"
            );
        }
        for start in ["<div>", "<br/>", "</div>", "</div> | text", "<!-- comment -->"] {
            assert!(
                BlockKind::is_html_block_start(start),
                "{start} should start an HTML block"
            );
        }
        assert!(
            !BlockKind::is_html_block_start("    <div>"),
            "a four-space-indented tag should not start an HTML block"
        );

        // A threshold row like "<10 kg | beta" is not an HTML block start, so
        // it stays inside the candidate region and parses as a body row.
        let lines = vec![
            "| Name | Value |".to_string(),
            "| --- | --- |".to_string(),
            "<10 kg | beta".to_string(),
        ];
        let end = collect_table_candidate_region(&lines, 0);
        assert_eq!(end, 3, "threshold row should stay inside the region");
        let table = parse_table_region(&lines[..end]).expect("table should parse");
        assert_eq!(table.header.len(), 2);
        assert_eq!(table.rows.len(), 1);
        assert_eq!(table.rows[0].len(), 2);
        assert_eq!(table.rows[0][0].serialize_markdown(), "<10 kg");
        assert_eq!(table.rows[0][1].serialize_markdown(), "beta");

        // Control: the pipeless collector still extends over the threshold row
        // and adjacent pipeless rows.
        let lines = vec![
            "Name | Value".to_string(),
            "--- | ---".to_string(),
            "alpha | beta".to_string(),
            "<10 kg | beta".to_string(),
        ];
        assert_eq!(
            collect_pipeless_table_region(&lines, 0),
            Some(4),
            "threshold row should extend the pipeless region"
        );

        // Closing tags end both regions again.
        for closing in ["</div>", "</div> | text"] {
            let lines = vec![
                "| Name | Value |".to_string(),
                "| --- | --- |".to_string(),
                closing.to_string(),
            ];
            assert_eq!(
                collect_table_candidate_region(&lines, 0),
                2,
                "{closing} should end the candidate region"
            );

            let lines = vec![
                "Name | Value".to_string(),
                "--- | ---".to_string(),
                "alpha | beta".to_string(),
                closing.to_string(),
            ];
            assert_eq!(
                collect_pipeless_table_region(&lines, 0),
                Some(3),
                "{closing} should end the pipeless region"
            );
        }

        // Controls: pipe-led lines never start a Markdown block.
        for pipe_line in ["| alpha", " | alpha", "  | alpha", "   | alpha", "| alpha | beta |"] {
            assert!(
                !line_starts_markdown_block(pipe_line),
                "{pipe_line} should never start a markdown block"
            );
        }
    }

    #[test]
    fn parses_valid_root_table_region() {
        let lines = vec![
            "| Left | Center | Right |".to_string(),
            "| :--- | :---: | ---: |".to_string(),
            "| a | b | c |".to_string(),
        ];
        let table = parse_root_table_region(&lines).expect("table should parse");
        assert_eq!(table.alignments.len(), 3);
        assert_eq!(
            table.alignments,
            vec![
                TableColumnAlignment::Left,
                TableColumnAlignment::Center,
                TableColumnAlignment::Right
            ]
        );
        assert_eq!(table.header[0].serialize_markdown(), "Left");
        assert_eq!(table.rows[0][2].serialize_markdown(), "c");
    }

    #[test]
    fn rejects_invalid_alignment_row() {
        let lines = vec!["| Left | Right |".to_string(), "| nope | --- |".to_string()];
        assert!(parse_root_table_region(&lines).is_none());
    }

    #[test]
    fn rejects_alignment_row_with_wrong_column_count() {
        let lines = vec!["| A | B | C |".to_string(), "| --- | --- |".to_string()];
        assert!(parse_root_table_region(&lines).is_none());
    }

    #[test]
    fn preserves_explicit_left_alignment_colon() {
        // ":---" is explicit left and must survive a parse/serialize round-trip
        // instead of being silently rewritten to a bare "---".
        let lines = vec![
            "| L | D | R |".to_string(),
            "| :--- | --- | ---: |".to_string(),
            "| a | b | c |".to_string(),
        ];
        let table = parse_root_table_region(&lines).expect("table should parse");
        assert_eq!(
            table.alignments,
            vec![
                TableColumnAlignment::Left,
                TableColumnAlignment::Default,
                TableColumnAlignment::Right
            ]
        );
        assert_eq!(
            serialize_table_markdown_lines(&table)[1],
            "| :--- | --- | ---: |"
        );
    }

    #[test]
    fn pads_short_body_rows_and_truncates_long_ones() {
        let lines = vec![
            "| A | B | C |".to_string(),
            "| --- | --- | --- |".to_string(),
            "| short |".to_string(),
            "| 1 | 2 | 3 | 4 |".to_string(),
        ];
        let table = parse_root_table_region(&lines).expect("table should parse");
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.rows[0].len(), 3);
        assert_eq!(table.rows[0][0].serialize_markdown(), "short");
        assert!(table.rows[0][1].serialize_markdown().is_empty());
        assert!(table.rows[0][2].serialize_markdown().is_empty());
        assert_eq!(table.rows[1].len(), 3);
        assert_eq!(table.rows[1][2].serialize_markdown(), "3");
    }

    #[test]
    fn parses_pipeless_table() {
        let lines = vec![
            "Name | Score".to_string(),
            "--- | ---".to_string(),
            "Alice | 10".to_string(),
            "Bob | 7".to_string(),
        ];
        let end = collect_pipeless_table_region(&lines, 0).expect("region");
        assert_eq!(end, 4);
        let table = parse_root_table_region(&lines[..end]).expect("table should parse");
        assert_eq!(table.header.len(), 2);
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.header[0].serialize_markdown(), "Name");
        assert_eq!(table.rows[1][1].serialize_markdown(), "7");
    }

    #[test]
    fn closing_empty_cell_row_and_header_keep_both_columns() {
        assert_eq!(split_table_cells("|alpha||"), Some(vec!["alpha".to_string(), String::new()]));
        let cells = table_row_cells_with_spans("|alpha||").expect("cells");
        assert_eq!(cells.len(), 2);
        assert_eq!(&"|alpha||"[cells[0].start..cells[0].end], "alpha");
        assert_eq!(cells[1].content_start, cells[1].content_end);
        assert!(cells[1].text.is_empty());

        assert_eq!(split_table_cells("| Name ||"), Some(vec!["Name".to_string(), String::new()]));
        let lines = vec![
            "| Name ||".to_string(),
            "| --- | --- |".to_string(),
            "| alpha | beta |".to_string(),
        ];
        let table = parse_table_region(&lines).expect("table should parse");
        assert_eq!(table.header.len(), 2);
        assert_eq!(table.header[1].serialize_markdown(), "");
        assert_eq!(table.rows.len(), 1);
        assert_eq!(table.rows[0][0].serialize_markdown(), "alpha");
        assert_eq!(table.rows[0][1].serialize_markdown(), "beta");

        assert_eq!(split_table_cells("| |beta|"), Some(vec![String::new(), "beta".to_string()]));
        assert_eq!(split_table_cells("||beta|"), Some(vec![String::new(), "beta".to_string()]));
        assert_eq!(split_table_cells("|"), Some(vec![String::new()]));
        assert_eq!(split_table_cells(r"| a \| b | c |"), Some(vec!["a | b".to_string(), "c".to_string()]));
        assert_eq!(split_table_cells(""), None);
        assert_eq!(split_table_cells("    "), None);

        assert_eq!(split_table_cells("| a | b ||"), Some(vec!["a".to_string(), "b".to_string(), String::new()]));
    }

    #[test]
    fn prose_with_pipe_is_not_a_pipeless_table() {
        let lines = vec!["this | that".to_string(), "and the next line".to_string()];
        assert!(collect_pipeless_table_region(&lines, 0).is_none());
    }

    #[test]
    fn pipeless_table_requires_valid_delimiter_row() {
        let lines = vec!["Name | Score".to_string(), "Alice | 10".to_string()];
        assert!(collect_pipeless_table_region(&lines, 0).is_none());
    }

    #[test]
    fn single_column_pipeless_is_not_a_table() {
        // Ambiguous with a setext heading; must not be captured as a table.
        let lines = vec!["Title".to_string(), "---".to_string()];
        assert!(collect_pipeless_table_region(&lines, 0).is_none());
    }

    #[test]
    fn serializes_canonical_pipe_table() {
        let table = TableData {
            header: vec![
                InlineTextTree::from_markdown("**bold**"),
                InlineTextTree::from_markdown("[link](https://example.com)"),
            ],
            rows: vec![vec![
                InlineTextTree::plain("A | B".to_string()),
                InlineTextTree::plain("value".to_string()),
            ]],
            alignments: vec![TableColumnAlignment::Default, TableColumnAlignment::Right],
            widths: None,
        };
        assert_eq!(
            serialize_table_markdown_lines(&table),
            vec![
                "| **bold** | [link](https://example.com) |".to_string(),
                "| --- | ---: |".to_string(),
                "| A \\| B | value |".to_string(),
            ]
        );
    }

    #[test]
    fn detects_root_table_candidate_runs() {
        let lines = vec![
            "| A | B |".to_string(),
            "| --- | --- |".to_string(),
            "| 1 | 2 |".to_string(),
            "paragraph".to_string(),
        ];
        assert!(is_root_table_candidate_line(&lines[0]));
        assert_eq!(collect_root_table_candidate_region(&lines, 0), 3);
    }

    #[test]
    fn equal_share_fast_path_keeps_columns_uniform() {
        let layout = TableColumnLayout::from_preferred_widths(&[32.0, 64.0, 48.0], 360.0, 60.0);
        let fractions = layout.fractions();
        assert_eq!(fractions.len(), 3);
        assert_close(fractions[0], 1.0 / 3.0);
        assert_close(fractions[1], 1.0 / 3.0);
        assert_close(fractions[2], 1.0 / 3.0);
    }

    #[test]
    fn content_pressure_redistributes_width_across_the_whole_column() {
        let layout = TableColumnLayout::from_preferred_widths(&[48.0, 220.0, 48.0], 360.0, 60.0);
        let fractions = layout.fractions();
        assert_eq!(fractions.len(), 3);
        assert!(fractions[1] > fractions[0]);
        assert!(fractions[1] > fractions[2]);
        assert_close(fractions[0], fractions[2]);
    }

    #[test]
    fn minimum_column_floor_prevents_neighbor_collapse() {
        let layout = TableColumnLayout::from_preferred_widths(&[16.0, 900.0, 16.0], 300.0, 70.0);
        let fractions = layout.fractions();
        let widths = fractions
            .iter()
            .map(|fraction| fraction * 300.0)
            .collect::<Vec<_>>();
        assert!(widths[0] >= 70.0 - 0.001);
        assert!(widths[2] >= 70.0 - 0.001);
        assert_close(fractions.iter().sum::<f32>(), 1.0);
    }

    #[test]
    fn moderate_single_cell_growth_stays_equal_when_share_is_sufficient() {
        let layout = TableColumnLayout::from_preferred_widths(&[56.0, 92.0, 56.0], 360.0, 60.0);
        let fractions = layout.fractions();
        assert_close(fractions[0], 1.0 / 3.0);
        assert_close(fractions[1], 1.0 / 3.0);
        assert_close(fractions[2], 1.0 / 3.0);
    }

    #[test]
    fn append_row_preserves_column_count_and_creates_empty_cells() {
        let mut table = TableData::new_empty(1, 3);
        table.append_row();

        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.rows[1].len(), 3);
        assert!(
            table.rows[1]
                .iter()
                .all(|cell| cell.serialize_markdown().is_empty())
        );
    }

    #[test]
    fn append_column_extends_every_row_and_uses_requested_alignment() {
        let mut table = TableData {
            header: vec![
                InlineTextTree::plain("A".to_string()),
                InlineTextTree::plain("B".to_string()),
            ],
            rows: vec![
                vec![
                    InlineTextTree::plain("1".to_string()),
                    InlineTextTree::plain("2".to_string()),
                ],
                vec![
                    InlineTextTree::plain("3".to_string()),
                    InlineTextTree::plain("4".to_string()),
                ],
            ],
            alignments: vec![TableColumnAlignment::Left, TableColumnAlignment::Right],
            widths: None,
        };

        table.append_column(TableColumnAlignment::Right);

        assert_eq!(table.header.len(), 3);
        assert_eq!(table.rows[0].len(), 3);
        assert_eq!(table.rows[1].len(), 3);
        assert_eq!(
            table.alignments,
            vec![
                TableColumnAlignment::Left,
                TableColumnAlignment::Right,
                TableColumnAlignment::Right,
            ]
        );
        assert!(table.header[2].serialize_markdown().is_empty());
        assert!(table.rows[0][2].serialize_markdown().is_empty());
        assert!(table.rows[1][2].serialize_markdown().is_empty());
    }

    #[test]
    fn append_column_pads_missing_alignments_with_default() {
        let mut table = TableData {
            header: vec![InlineTextTree::plain("A".to_string())],
            rows: vec![vec![InlineTextTree::plain("1".to_string())]],
            alignments: Vec::new(),
            widths: None,
        };

        table.append_column(TableColumnAlignment::Left);

        assert_eq!(
            table.alignments,
            vec![TableColumnAlignment::Default, TableColumnAlignment::Left]
        );
        assert_eq!(table.header.len(), 2);
        assert_eq!(table.rows[0].len(), 2);
    }

    #[test]
    fn append_column_with_widths_gives_new_column_mean_share() {
        let mut table = TableData {
            header: vec![
                InlineTextTree::plain("A".to_string()),
                InlineTextTree::plain("B".to_string()),
            ],
            rows: vec![vec![
                InlineTextTree::plain("1".to_string()),
                InlineTextTree::plain("2".to_string()),
            ]],
            alignments: vec![TableColumnAlignment::Default, TableColumnAlignment::Default],
            widths: Some(vec![0.6, 0.4]),
        };

        table.append_column(TableColumnAlignment::Default);

        let widths = table.widths.as_ref().expect("widths should stay Some");
        assert_eq!(widths.len(), table.alignments.len());
        assert_close(widths.iter().sum::<f32>(), 1.0);
        // The two pre-existing columns' relative proportions are unchanged:
        // a uniform mean share was added and the whole row renormalized.
        assert_close(widths[0] / widths[1], 0.6 / 0.4);
    }

    #[test]
    fn set_column_alignment_updates_requested_column() {
        let mut table = TableData::new_empty(2, 3);
        table.set_column_alignment(1, TableColumnAlignment::Center);
        assert_eq!(
            table.alignments,
            vec![
                TableColumnAlignment::Default,
                TableColumnAlignment::Center,
                TableColumnAlignment::Default
            ]
        );
    }

    #[test]
    fn swap_visual_rows_exchanges_header_with_first_body_row() {
        let mut table = TableData {
            header: vec![InlineTextTree::plain("A".to_string())],
            rows: vec![
                vec![InlineTextTree::plain("1".to_string())],
                vec![InlineTextTree::plain("2".to_string())],
            ],
            alignments: vec![TableColumnAlignment::Left],
            widths: None,
        };
        // Visual row 0 is the header; swapping it with visual row 1 exchanges
        // header and first-body content.
        table.swap_visual_rows(0, 1);
        assert_eq!(table.header[0].serialize_markdown(), "1");
        assert_eq!(table.rows[0][0].serialize_markdown(), "A");
        assert_eq!(table.rows[1][0].serialize_markdown(), "2");

        // Two body rows (visual 1 and 2) swap like ordinary rows.
        table.swap_visual_rows(1, 2);
        assert_eq!(table.rows[0][0].serialize_markdown(), "2");
        assert_eq!(table.rows[1][0].serialize_markdown(), "A");
    }

    #[test]
    fn swap_columns_exchanges_header_body_and_alignment() {
        let mut table = TableData {
            header: vec![
                InlineTextTree::plain("A".to_string()),
                InlineTextTree::plain("B".to_string()),
            ],
            rows: vec![vec![
                InlineTextTree::plain("1".to_string()),
                InlineTextTree::plain("2".to_string()),
            ]],
            alignments: vec![TableColumnAlignment::Left, TableColumnAlignment::Right],
            widths: None,
        };
        table.swap_columns(0, 1);
        assert_eq!(table.header[0].serialize_markdown(), "B");
        assert_eq!(table.rows[0][0].serialize_markdown(), "2");
        assert_eq!(
            table.alignments,
            vec![TableColumnAlignment::Right, TableColumnAlignment::Left]
        );
    }

    #[test]
    fn swap_columns_with_widths_moves_fractions_with_the_columns() {
        // Clearly distinct widths so a wrong post-swap order is unmistakable.
        let mut table = TableData {
            header: vec![
                InlineTextTree::plain("A".to_string()),
                InlineTextTree::plain("B".to_string()),
                InlineTextTree::plain("C".to_string()),
            ],
            rows: vec![vec![
                InlineTextTree::plain("1".to_string()),
                InlineTextTree::plain("2".to_string()),
                InlineTextTree::plain("3".to_string()),
            ]],
            alignments: vec![TableColumnAlignment::Default; 3],
            widths: Some(vec![0.6, 0.2, 0.2]),
        };

        table.swap_columns(0, 2);

        assert_eq!(table.header[0].serialize_markdown(), "C");
        assert_eq!(table.header[2].serialize_markdown(), "A");
        let widths = table.widths.as_ref().expect("widths should stay Some");
        // Column "A" (originally 0.6) moved to index 2; column "C"
        // (originally 0.2) moved to index 0 — the fraction followed the
        // content instead of staying pinned to the index.
        assert_close(widths[0], 0.2);
        assert_close(widths[2], 0.6);
        assert_close(widths.iter().sum::<f32>(), 1.0);
    }

    #[test]
    fn width_mutations_are_noop_when_widths_none() {
        let mut table = TableData::new_empty(1, 3);
        assert!(table.widths.is_none());

        table.append_column(TableColumnAlignment::Default);
        assert!(table.widths.is_none());

        table.swap_columns(0, 1);
        assert!(table.widths.is_none());

        table.remove_column(0);
        assert!(table.widths.is_none());
    }

    #[test]
    fn remove_body_row_can_empty_the_table() {
        let mut table = TableData::new_empty(2, 2);
        table.remove_body_row(0);
        assert_eq!(table.rows.len(), 1);
        table.remove_body_row(0);
        // The last body row can be removed, leaving a header-only table.
        assert!(table.rows.is_empty());
        // Out-of-range removal is a no-op.
        table.remove_body_row(0);
        assert!(table.rows.is_empty());
    }

    #[test]
    fn remove_header_row_promotes_first_body_row() {
        let mut table = parse_root_table_region(&[
            "| A | B |".to_string(),
            "| --- | --- |".to_string(),
            "| 1 | 2 |".to_string(),
            "| 3 | 4 |".to_string(),
        ])
        .expect("valid table");

        assert!(table.remove_header_row());
        assert_eq!(table.header[0].serialize_markdown(), "1");
        assert_eq!(table.header[1].serialize_markdown(), "2");
        assert_eq!(table.rows.len(), 1);
        assert_eq!(table.rows[0][0].serialize_markdown(), "3");

        // Promoting the last remaining row leaves a header-only table.
        assert!(table.remove_header_row());
        assert!(table.rows.is_empty());
        assert!(!table.remove_header_row());
        assert_eq!(table.header[0].serialize_markdown(), "3");
    }

    #[test]
    fn remove_column_preserves_at_least_one_column() {
        let mut table = TableData::new_empty(2, 2);
        table.remove_column(0);
        assert_eq!(table.column_count(), 1);
        table.remove_column(0);
        assert_eq!(table.column_count(), 1);
    }

    #[test]
    fn remove_column_with_widths_drops_its_share_and_renormalizes() {
        let mut table = TableData {
            header: vec![
                InlineTextTree::plain("A".to_string()),
                InlineTextTree::plain("B".to_string()),
                InlineTextTree::plain("C".to_string()),
            ],
            rows: vec![vec![
                InlineTextTree::plain("1".to_string()),
                InlineTextTree::plain("2".to_string()),
                InlineTextTree::plain("3".to_string()),
            ]],
            alignments: vec![TableColumnAlignment::Default; 3],
            widths: Some(vec![0.5, 0.3, 0.2]),
        };

        // Remove column "B" (0.3); "A" and "C" should keep their 0.5:0.2
        // relative proportion after renormalizing.
        table.remove_column(1);

        assert_eq!(table.header[0].serialize_markdown(), "A");
        assert_eq!(table.header[1].serialize_markdown(), "C");
        let widths = table.widths.as_ref().expect("widths should stay Some");
        assert_eq!(widths.len(), table.alignments.len());
        assert_close(widths.iter().sum::<f32>(), 1.0);
        assert_close(widths[0] / widths[1], 0.5 / 0.2);
    }

    #[test]
    fn widths_none_serializes_byte_identically_to_fixed_literals() {
        // Guards the property everything else depends on: a document nobody
        // has resized must keep serializing exactly as it did before widths
        // existed.
        let table = TableData {
            header: vec![
                InlineTextTree::plain("A".to_string()),
                InlineTextTree::plain("B".to_string()),
                InlineTextTree::plain("C".to_string()),
                InlineTextTree::plain("D".to_string()),
            ],
            rows: vec![vec![
                InlineTextTree::plain("1".to_string()),
                InlineTextTree::plain("2".to_string()),
                InlineTextTree::plain("3".to_string()),
                InlineTextTree::plain("4".to_string()),
            ]],
            alignments: vec![
                TableColumnAlignment::Default,
                TableColumnAlignment::Left,
                TableColumnAlignment::Center,
                TableColumnAlignment::Right,
            ],
            widths: None,
        };
        assert_eq!(
            serialize_table_markdown_lines(&table)[1],
            "| --- | :--- | :---: | ---: |"
        );
    }

    #[test]
    fn explicit_widths_round_trip_through_serialize_and_parse() {
        let table = TableData {
            header: vec![
                InlineTextTree::plain("A".to_string()),
                InlineTextTree::plain("B".to_string()),
            ],
            rows: vec![vec![
                InlineTextTree::plain("1".to_string()),
                InlineTextTree::plain("2".to_string()),
            ]],
            alignments: vec![TableColumnAlignment::Default, TableColumnAlignment::Default],
            widths: Some(vec![0.25, 0.75]),
        };
        let lines = serialize_table_markdown_lines(&table);
        let parsed = parse_root_table_region(&lines).expect("table should parse");
        let widths = parsed.widths.expect("non-uniform dashes should parse to Some");
        assert_close(widths[0], 0.25);
        assert_close(widths[1], 0.75);
    }

    #[test]
    fn special_characters_round_trip_without_double_escaping() {
        // Regression: `serialize_table_cell_markdown` used to double-escape
        // every backslash, so a literal `*` cell serialized as `2 \\* 3`,
        // which re-parses with a visible backslash and corrupts the table.
        let table = TableData {
            header: vec![
                InlineTextTree::plain("Expr".to_string()),
                InlineTextTree::plain("Path".to_string()),
                InlineTextTree::plain("Ratio".to_string()),
            ],
            rows: vec![vec![
                InlineTextTree::plain("2 * 3".to_string()),
                InlineTextTree::plain("C:\\temp\\file".to_string()),
                InlineTextTree::plain("a | b".to_string()),
            ]],
            alignments: vec![TableColumnAlignment::Default; 3],
            widths: None,
        };
        let lines = serialize_table_markdown_lines(&table);

        // The serializer must escape each special character exactly once.
        assert_eq!(lines[2], "| 2 \\* 3 | C:\\\\temp\\\\file | a \\| b |");

        let parsed = parse_root_table_region(&lines).expect("table should parse");
        let cells = &parsed.rows[0];
        assert_eq!(cells[0].visible_text(), "2 * 3");
        assert_eq!(cells[1].visible_text(), "C:\\temp\\file");
        assert_eq!(cells[2].visible_text(), "a | b");
    }

    #[test]
    fn uniform_dashes_parse_to_none_widths() {
        // The compatibility rule: dragging to exactly equal widths serializes
        // uniform dashes, which must read back as auto-sized rather than
        // pinned, since auto-sizing already approximates equal widths.
        let table = TableData {
            header: vec![
                InlineTextTree::plain("A".to_string()),
                InlineTextTree::plain("B".to_string()),
            ],
            rows: vec![vec![
                InlineTextTree::plain("1".to_string()),
                InlineTextTree::plain("2".to_string()),
            ]],
            alignments: vec![TableColumnAlignment::Default, TableColumnAlignment::Default],
            widths: Some(vec![0.5, 0.5]),
        };
        let lines = serialize_table_markdown_lines(&table);
        let parsed = parse_root_table_region(&lines).expect("table should parse");
        assert!(parsed.widths.is_none());

        // A conventional delimiter row someone wrote by hand must land the
        // same way.
        let conventional = parse_root_table_region(&[
            "| A | B |".to_string(),
            "| --- | --- |".to_string(),
            "| 1 | 2 |".to_string(),
        ])
        .expect("table should parse");
        assert!(conventional.widths.is_none());
    }

    #[test]
    fn explicit_width_below_minimum_is_floored_and_row_renormalized() {
        let table_width = 300.0;
        let preferred = super::preferred_widths_from_fractions(&[0.05, 0.9, 0.05], table_width);
        let layout = TableColumnLayout::from_preferred_widths(&preferred, table_width, 70.0);
        let fractions = layout.fractions();
        let widths = fractions
            .iter()
            .map(|fraction| fraction * table_width)
            .collect::<Vec<_>>();
        assert!(widths[0] >= 70.0 - 0.001);
        assert!(widths[2] >= 70.0 - 0.001);
        assert_close(fractions.iter().sum::<f32>(), 1.0);
    }

    #[test]
    fn alignment_survives_width_round_trip() {
        let table = TableData {
            header: vec![
                InlineTextTree::plain("A".to_string()),
                InlineTextTree::plain("B".to_string()),
            ],
            rows: vec![vec![
                InlineTextTree::plain("1".to_string()),
                InlineTextTree::plain("2".to_string()),
            ]],
            alignments: vec![TableColumnAlignment::Center, TableColumnAlignment::Default],
            widths: Some(vec![0.3, 0.7]),
        };
        let lines = serialize_table_markdown_lines(&table);
        let parsed = parse_root_table_region(&lines).expect("table should parse");
        assert_eq!(parsed.alignments[0], TableColumnAlignment::Center);
        assert_eq!(parsed.alignments[1], TableColumnAlignment::Default);
        let widths = parsed.widths.expect("non-uniform dashes should parse to Some");
        assert_close(widths[0], 0.3);
        assert_close(widths[1], 0.7);
    }

    #[test]
    fn escaped_pipe_cell_span_ends_at_delimiter_or_interior_end() {
        let line = r"|alpha|beta\||";
        assert_eq!(
            split_table_cells(line),
            Some(vec!["alpha".to_string(), "beta|".to_string()])
        );
        let cells = table_row_cells_with_spans(line).expect("row should parse");
        assert_eq!(cells.len(), 2);
        assert_eq!(&line[cells[0].content_start..cells[0].content_end], "alpha");
        assert_eq!(&line[cells[1].content_start..cells[1].content_end], r"beta\|");

        let line = r"| a \| b | c |";
        let cells = table_row_cells_with_spans(line).expect("row should parse");
        assert_eq!(cells.len(), 2);
        assert_eq!(&line[cells[0].content_start..cells[0].content_end], r"a \| b");
        assert_eq!(&line[cells[1].content_start..cells[1].content_end], "c");
        assert_eq!(cells[0].text, "a | b");

        let line = r"| a\\| b |";
        let cells = table_row_cells_with_spans(line).expect("row should parse");
        assert_eq!(cells.len(), 2);
        assert_eq!(&line[cells[0].content_start..cells[0].content_end], r"a\\");
        assert_eq!(cells[0].text, "a\\");
        assert_eq!(cells[0].end, line.find("| b").expect("delimiter"));

        let cells = table_row_cells_with_spans("|").expect("row should parse");
        assert_eq!(cells.len(), 1);
        assert_eq!(cells[0].start, cells[0].end);
    }

    #[test]
    fn table_row_cells_with_spans_preserve_empty_cells_and_match_split_table_cells() {
        // Empty cells are preserved and split_table_cells stays byte-identical.
        assert_eq!(
            split_table_cells("| |beta|"),
            Some(vec![String::new(), "beta".to_string()])
        );
        let cells = table_row_cells_with_spans("| |beta|").expect("row should parse");
        assert_eq!(cells.len(), 2);
        assert_eq!(cells[0].content_start, cells[0].content_end);
        assert!(cells[0].text.is_empty());
        assert_eq!(&"| |beta|"[cells[1].content_start..cells[1].content_end], "beta");

        // Same empty-cell behaviour without a space in the empty cell.
        assert_eq!(
            split_table_cells("||beta|"),
            Some(vec![String::new(), "beta".to_string()])
        );
        let cells = table_row_cells_with_spans("||beta|").expect("row should parse");
        assert_eq!(cells.len(), 2);
        assert_eq!(cells[0].content_start, cells[0].content_end);
        assert!(cells[0].text.is_empty());
        assert_eq!(&"||beta|"[cells[1].content_start..cells[1].content_end], "beta");

        // Spans index into the ORIGINAL line, including the leading indent.
        let line = "  | alpha | beta |";
        let cells = table_row_cells_with_spans(line).expect("row should parse");
        assert_eq!(cells.len(), 2);
        assert_eq!(&line[cells[0].content_start..cells[0].content_end], "alpha");
        assert_eq!(&line[cells[1].content_start..cells[1].content_end], "beta");

        // Pre-existing behaviours still hold.
        assert_eq!(
            split_table_cells("Name | Score"),
            Some(vec!["Name".to_string(), "Score".to_string()])
        );
        assert_eq!(split_table_cells("   "), None);
        assert_eq!(split_table_cells("    | a | b |"), None);
        assert_eq!(
            split_table_cells(r"| a \| b | c |"),
            Some(vec!["a | b".to_string(), "c".to_string()])
        );
    }
}

