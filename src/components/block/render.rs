//! Rendering for [`Block`] via GPUI's high-level [`Render`] trait.
//!
//! Block kinds produce distinct visual styles: H1 and H2 have bottom borders,
//! list items render marker columns, and raw Markdown fallback uses text.

use std::sync::Arc;

use gpui::*;

/// Test-only registry of painted media bounds.
///
/// The [`Block::render_image_content`] path records two entries:
/// - `probe_key` (as produced by `painted_media_key_for`): the painted
///   bounds of the image element itself.
/// - `image-content-{probe_key}`: the painted bounds of the laid-out
///   content-column wrapper (`bounded`) that the image is centered inside.
///
/// Both entries are readable through
/// [`Block::painted_media_bounds_for_test`] and cleared by
/// [`Block::clear_painted_media_bounds_for_test`].
#[cfg(test)]
pub(crate) mod painted_media_bounds {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use gpui::{Bounds, Pixels};

    thread_local! {
        static REGISTRY: RefCell<HashMap<String, Bounds<Pixels>>> =
            RefCell::new(HashMap::new());
    }

    pub(crate) fn record(key: String, bounds: Bounds<Pixels>) {
        REGISTRY.with(|registry| {
            registry.borrow_mut().insert(key, bounds);
        });
    }

    pub(crate) fn get(key: &str) -> Option<Bounds<Pixels>> {
        REGISTRY.with(|registry| registry.borrow().get(key).copied())
    }

    pub(crate) fn clear() {
        REGISTRY.with(|registry| registry.borrow_mut().clear());
    }
}

/// Key context used by a focused block's action handlers.
const BLOCK_EDITOR_CONTEXT: &str = "BlockEditor";

use super::element::{BlockTextElement, CodeLanguageInputElement};
use super::{Block, BlockEvent, BlockKind, ImageResolvedSource, ImageRuntime, InlineLinkHit};
use crate::components::{
    Editor, HtmlContainerImage, HtmlCssColor, HtmlDocument, HtmlImageLength, HtmlNode,
    HtmlNodeKind, InlineScript, MermaidPalette, TableAxisHighlight, TableAxisKind,
    TableCellInlineImageSegment, TableColumnLayout, attr_value, display_math_font_size,
    inline_math_font_size, parse_display_math_source, parse_html_image_block,
    parse_mermaid_fence_source, parse_table_cell_inline_images, render_display_math_svg,
    render_inline_math_svg, render_mermaid_svg_for_display, style_for_node,
};
use crate::fonts::FontSettings;
use crate::i18n::{I18nManager, I18nStrings};
use crate::theme::{Theme, ThemeDimensions, ThemeManager};

/// Bullet glyph for top-level list items.
const BULLET_FILLED: &str = "\u{2022}";
/// Bullet glyph for second-level list items.
const BULLET_HOLLOW: &str = "\u{25E6}";
/// Bullet glyph for deeper list items.
const BULLET_SQUARE: &str = "\u{25A1}";
/// Glyph painted for a checked task item.
const TASK_CHECKMARK: &str = "\u{2713}";

/// Chooses a bullet glyph from the list nesting depth.
fn bulleted_list_marker(depth: usize) -> &'static str {
    match depth {
        0 => BULLET_FILLED,
        1 => BULLET_HOLLOW,
        _ => BULLET_SQUARE,
    }
}

/// Makes a row-axis highlight color more opaque (more solid, still translucent)
/// for the header row, keeping the theme's hue so the header handle reads as a
/// stronger version of the body-row handles in whatever colors the theme uses.
fn header_axis_emphasis(color: Hsla) -> Hsla {
    Hsla {
        a: color.a + (1.0 - color.a) * 0.5,
        ..color
    }
}

/// Converts an HTML `width`/`height` attribute to a concrete inline size.
///
/// Percentages are dropped: an inline image has no meaningful percentage
/// reference box inside a wrapping text row, so the caller falls back to the
/// line-box cap instead of guessing one.
fn inline_image_pixel_length(length: Option<HtmlImageLength>, zoom: f32) -> Option<Pixels> {
    match length? {
        HtmlImageLength::Pixels(value) => Some(px(value * zoom)),
        HtmlImageLength::Percent(_) => None,
    }
}

/// Uses image alt text, or the localized placeholder when it is empty.
fn fallback_image_label(alt: &str, strings: &I18nStrings) -> SharedString {
    if alt.trim().is_empty() {
        SharedString::from(strings.image_placeholder.clone())
    } else {
        SharedString::from(alt.to_string())
    }
}

/// Renders the fallback shown when an image cannot be loaded.
fn render_image_placeholder(
    runtime: &ImageRuntime,
    width: Length,
    height: Pixels,
    theme: &Theme,
    strings: &I18nStrings,
) -> AnyElement {
    let c = &theme.colors;
    let d = &theme.dimensions;
    let t = &theme.typography;
    div()
        .w(width)
        .h(height)
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(d.image_radius))
        .border(px(1.0))
        .border_color(c.image_placeholder_border)
        .bg(c.image_placeholder_bg)
        .px(px(d.block_padding_x))
        .text_center()
        .text_size(px(t.text_size))
        .text_color(c.image_placeholder_text)
        .child(fallback_image_label(&runtime.alt, strings))
        .into_any_element()
}

/// Fallback for an inline `<img>` whose source cannot be loaded.
///
/// Deliberately not the boxed [`render_image_placeholder`]: that one forces a
/// fixed width, so its label spills over the neighboring words in a wrapping
/// text row. Browsers show alt text inline for a broken inline image, and plain
/// text always lays out inside the row it belongs to.
fn render_inline_image_fallback(
    runtime: &ImageRuntime,
    font_size: f32,
    color: Hsla,
    strings: &I18nStrings,
) -> AnyElement {
    div()
        .flex_shrink_0()
        .text_size(px(font_size))
        .text_color(color)
        .child(fallback_image_label(&runtime.alt, strings))
        .into_any_element()
}

/// Renders localized placeholder text while an image loads.
fn render_loading_placeholder(
    runtime: &ImageRuntime,
    width: Length,
    height: Pixels,
    theme: &Theme,
    strings: &I18nStrings,
) -> AnyElement {
    let c = &theme.colors;
    let d = &theme.dimensions;
    let t = &theme.typography;
    div()
        .w(width)
        .h(height)
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(d.image_radius))
        .border(px(1.0))
        .border_color(c.image_placeholder_border)
        .bg(c.image_placeholder_bg)
        .px(px(d.block_padding_x))
        .text_center()
        .text_size(px(t.code_size))
        .text_color(c.image_placeholder_text)
        .child(if runtime.alt.trim().is_empty() {
            SharedString::from(strings.image_loading_without_alt.clone())
        } else {
            SharedString::from(
                strings
                    .image_loading_with_alt_template
                    .replace("{alt}", &runtime.alt),
            )
        })
        .into_any_element()
}

/// Adds one vertical guide per visible quote level around rendered content.
fn wrap_with_quote_guides(content: AnyElement, quote_depth: usize, theme: &Theme) -> AnyElement {
    if quote_depth == 0 {
        return content;
    }

    let c = &theme.colors;
    let d = &theme.dimensions;
    let guide_offset = d.quote_padding_left;
    let total_padding = guide_offset * quote_depth as f32;

    div()
        .w_full()
        .relative()
        .pl(px(total_padding))
        .child(content)
        .children((0..quote_depth).map(|level| {
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(guide_offset * level as f32))
                .w(px(d.quote_border_width))
                .bg(c.border_quote)
        }))
        .into_any_element()
}

/// Returns the theme accent and background colors for a callout variant.
fn callout_accent_and_background(variant: super::CalloutVariant, theme: &Theme) -> (Hsla, Hsla) {
    let c = &theme.colors;
    match variant {
        super::CalloutVariant::Note => (c.callout_note_border, c.callout_note_bg),
        super::CalloutVariant::Tip => (c.callout_tip_border, c.callout_tip_bg),
        super::CalloutVariant::Important => (c.callout_important_border, c.callout_important_bg),
        super::CalloutVariant::Warning => (c.callout_warning_border, c.callout_warning_bg),
        super::CalloutVariant::Caution => (c.callout_caution_border, c.callout_caution_bg),
    }
}

/// Returns the number of quote guides this block should display.
fn visible_quote_guides(block: &Block) -> usize {
    block.visible_quote_depth
}

/// Budgets native table width inside the centered column and quote insets.
fn effective_table_width(block: &Block, viewport_width: f32, d: &ThemeDimensions) -> f32 {
    // Wide mode stretches the table across the full editor content width; the
    // default keeps it inside the narrower centered reading column.
    let base_width = if block.table_wide_mode {
        (viewport_width - d.editor_padding * 2.0).max(1.0)
    } else {
        Editor::centered_column_width(viewport_width, d)
    };
    let visible_quote_guides = visible_quote_guides(block);
    let quote_inset = d.quote_padding_left * visible_quote_guides as f32;
    let callout_inset = if block.callout_depth > 0 {
        d.callout_padding_x * 2.0 + d.callout_border_width
    } else {
        0.0
    };

    (base_width - quote_inset - callout_inset).max((d.table_cell_padding_x * 2.0 + 80.0).max(120.0))
}

/// Returns the centered-column width left after quote and callout insets.
fn container_image_width_budget(block: &Block, viewport_width: f32, d: &ThemeDimensions) -> f32 {
    // Images stay inside the centered reading column; the full-frame view of a
    // clicked image is drawn by the editor overlay instead.
    let base_width = Editor::centered_column_width(viewport_width, d);
    let visible_quote_guides = visible_quote_guides(block);
    let quote_inset = d.quote_padding_left * visible_quote_guides as f32;
    let callout_inset = if block.callout_depth > 0 {
        d.callout_padding_x * 2.0 + d.callout_border_width
    } else {
        0.0
    };

    base_width - quote_inset - callout_inset
}

/// Budgets image width after block padding and list indentation.
fn effective_image_width(block: &Block, viewport_width: f32, d: &ThemeDimensions) -> f32 {
    let list_inset = d.nested_block_indent * block.render_depth as f32;
    (container_image_width_budget(block, viewport_width, d) - d.block_padding_x * 2.0 - list_inset)
        .max(160.0)
}

/// Kind-aware column budget shared by images and mermaid diagrams: list-item
/// blocks subtract their marker column and gap, everything else uses the
/// paragraph budget.
fn document_image_width_budget(block: &Block, viewport_width: f32, d: &ThemeDimensions) -> f32 {
    match block.kind() {
        BlockKind::BulletedListItem | BlockKind::NumberedListItem | BlockKind::TaskListItem { .. } => {
            effective_list_item_image_width(block, viewport_width, d)
        }
        _ => effective_image_width(block, viewport_width, d),
    }
}

/// Width of a list-item's marker column: the bullet glyph column, the task
/// checkbox column, or the ordered-list number column, per block kind.
fn list_item_marker_width(block: &Block, d: &ThemeDimensions) -> f32 {
    match block.kind() {
        BlockKind::BulletedListItem => d.list_marker_width,
        BlockKind::TaskListItem { .. } => d.list_marker_width.max(d.task_checkbox_size),
        BlockKind::NumberedListItem => d.ordered_list_marker_width,
        _ => 0.0,
    }
}

/// Viewport-relative left inset of a block's expanded media host, in pixels:
/// the distance from the viewport's left edge to the media host's left edge.
/// Composed from the centred-column offset (which already accounts for the
/// scroll container's editor padding), the block shell's depth padding, the
/// quote-guide inset, the callout's left padding and border, and — for the
/// three list kinds — the marker column plus gap. Non-list kinds add nothing
/// beyond the shell/quote/callout insets. Used to place the expanded media
/// host so its left edge sits at the viewport's left edge.
fn expanded_media_left_inset(
    block: &Block,
    viewport_width: f32,
    d: &ThemeDimensions,
) -> f32 {
    let column_offset =
        (viewport_width - Editor::centered_column_width(viewport_width, d)) / 2.0;
    let depth_padding = d.block_padding_x + d.nested_block_indent * block.render_depth as f32;
    let quote_inset = d.quote_padding_left * visible_quote_guides(block) as f32;
    let callout_left_inset = if block.callout_depth > 0 {
        d.callout_padding_x + d.callout_border_width
    } else {
        0.0
    };
    let marker_inset = match block.kind() {
        BlockKind::BulletedListItem
        | BlockKind::TaskListItem { .. }
        | BlockKind::NumberedListItem => list_item_marker_width(block, d) + d.list_marker_gap,
        _ => 0.0,
    };
    column_offset + depth_padding + quote_inset + callout_left_inset + marker_inset
}

/// Budgets a list-item image after its marker column and gap.
fn effective_list_item_image_width(block: &Block, viewport_width: f32, d: &ThemeDimensions) -> f32 {
    let marker_width = list_item_marker_width(block, d);
    let list_inset = d.nested_block_indent * block.render_depth as f32;

    (container_image_width_budget(block, viewport_width, d)
        - d.block_padding_x * 2.0
        - list_inset
        - marker_width
        - d.list_marker_gap)
        .max(160.0)
}

/// Width available to HTML content inside a `blockquote`: the quote adds its
/// left padding and border on top of any inherited width.
fn html_blockquote_image_width(available_width: f32, d: &ThemeDimensions) -> f32 {
    (available_width - d.quote_padding_left - d.quote_border_width).max(0.0)
}

/// Width available inside a `details` shell: it adds block padding and a 1px
/// border on each side.
fn html_details_image_width(available_width: f32, d: &ThemeDimensions) -> f32 {
    (available_width - d.block_padding_x * 2.0 - 2.0).max(0.0)
}

/// Width available inside an HTML table cell: the cell adds its horizontal
/// padding and a 1px border on each side.
fn html_table_cell_image_width(available_width: f32, d: &ThemeDimensions) -> f32 {
    (available_width - d.table_cell_padding_x * 2.0 - 2.0).max(0.0)
}

/// Width available to one cell of an HTML table row: the row's content width
/// shared across its cells, so an image fitted inside one cell cannot be
/// sized from the whole row width and overflow neighbouring cells.
fn html_table_row_cell_width(available_width: f32, cell_count: usize) -> f32 {
    let count = cell_count.max(1) as f32;
    (available_width / count).max(0.0)
}

/// Width strategy for a standalone image inside a native table cell. The
/// cell's per-column content width is not reliably knowable at render time, so
/// the image is bounded parent-relative and can never be emitted with a
/// definite width derived from the whole-table budget.
fn table_cell_image_width_strategy() -> ImageWidthStrategy {
    ImageWidthStrategy::ParentRelative
}

/// Width strategy for [`Block::render_image_content`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum ImageWidthStrategy {
    /// Fit against a definite pixel column budget (paragraph, list, HTML).
    DefiniteColumn(f32),
    /// Parent-relative: the image fills its parent's width with only a
    /// `max_h` ceiling, so it shrinks with an unknown-width container such as
    /// a table cell whose per-column content width is not known at render.
    ParentRelative,
}

/// Fits an image of `natural_width` x `natural_height` into a column of
/// `column_width` with a `max_height` ceiling, preserving the natural aspect
/// ratio and never upscaling beyond the natural size. Returns the definite
/// display box as `(width, height)`; degenerate inputs produce finite,
/// non-negative results.
fn fit_image_to_column(
    natural_width: f32,
    natural_height: f32,
    column_width: f32,
    max_height: f32,
) -> (f32, f32) {
    let natural_width = natural_width.max(0.0);
    let natural_height = natural_height.max(0.0);
    let column_width = column_width.max(0.0);
    let max_height = max_height.max(0.0);
    if natural_width <= 0.0 || natural_height <= 0.0 || column_width <= 0.0 || max_height <= 0.0
    {
        return (0.0, 0.0);
    }
    // Start from the natural size, then shrink uniformly until both axes fit;
    // this preserves the natural height/width ratio and never upscales.
    let scale = (column_width / natural_width).min(max_height / natural_height).min(1.0);
    (natural_width * scale, natural_height * scale)
}

/// Maximum number of leading bytes read when probing an image header.
const IMAGE_HEADER_PROBE_BYTES: u64 = 64 * 1024;

/// Extracts intrinsic pixel dimensions from the leading bytes of a raster
/// image. Supports PNG, GIF, BMP, and JPEG; returns `None` for anything else
/// (or a truncated header) so callers fall back to GPUI's own sizing.
fn image_header_size(bytes: &[u8]) -> Option<(f32, f32)> {
    if bytes.len() >= 24 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        // IHDR chunk: width and height are big-endian u32 at offsets 16/20.
        let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return Some((width as f32, height as f32));
    }
    if bytes.len() >= 10 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        let width = u16::from_le_bytes([bytes[6], bytes[7]]);
        let height = u16::from_le_bytes([bytes[8], bytes[9]]);
        return Some((width as f32, height as f32));
    }
    if bytes.len() >= 26 && bytes.starts_with(b"BM") {
        // BMP stores signed dimensions; top-down bitmaps use a negative height.
        let width = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]).abs();
        let height = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]).abs();
        return Some((width as f32, height as f32));
    }
    jpeg_header_size(bytes)
}

/// Walks JPEG marker segments looking for a start-of-frame marker, which
/// carries the intrinsic dimensions as big-endian u16 values.
fn jpeg_header_size(bytes: &[u8]) -> Option<(f32, f32)> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i + 9 < bytes.len() {
        if bytes[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = bytes[i + 1];
        // Standalone markers carry no payload; EOI/SOS end the header scan.
        if marker == 0x01 || (0xD0..=0xD8).contains(&marker) || marker == 0x00 {
            i += 2;
            if marker == 0xD9 {
                return None;
            }
            continue;
        }
        if marker == 0xDA {
            return None;
        }
        let segment_length = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
        // SOF0..SOF15 except the reserved DHT/JPG/DAC markers (C4, C8, CC).
        let is_start_of_frame =
            (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
        if is_start_of_frame && i + 9 < bytes.len() {
            let height = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]);
            let width = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]);
            return Some((width as f32, height as f32));
        }
        if segment_length < 2 {
            return None;
        }
        i += 2 + segment_length;
    }
    None
}

/// Best-effort intrinsic size for a resolved image source. Local files are
/// probed by reading their header; remote, inline, and unusable sources have
/// no synchronously available dimensions, so callers use GPUI's own sizing.
fn image_natural_size(source: &ImageResolvedSource) -> Option<(f32, f32)> {
    match source {
        ImageResolvedSource::Local(path) => {
            use std::io::Read;
            let mut file = std::fs::File::open(path).ok()?;
            let mut bytes = Vec::new();
            file.by_ref()
                .take(IMAGE_HEADER_PROBE_BYTES)
                .read_to_end(&mut bytes)
                .ok()?;
            image_header_size(&bytes)
        }
        ImageResolvedSource::Remote(_) | ImageResolvedSource::Inline(_) => None,
        ImageResolvedSource::Unusable => None,
    }
}

/// Returns a human-readable list ordinal: numbers at depth 0, lowercase
/// letters at depth 1, and unicode roman numerals at depth 2+.
fn numbered_list_marker(depth: usize, ordinal: usize) -> String {
    match depth {
        0 => format!("{ordinal}."),
        1 => format!("{}.", alphabetic_list_marker(ordinal)),
        _ => format!("{}.", roman_list_marker(ordinal)),
    }
}

/// Expands beyond 26 by wrapping: a...z, a1...z1, a2...z2, ...
fn alphabetic_list_marker(ordinal: usize) -> String {
    /// Alphabet used before numbered suffixes are added.
    const ALPHABET: &[u8; 26] = b"abcdefghijklmnopqrstuvwxyz";

    let ordinal = ordinal.max(1);
    if ordinal <= ALPHABET.len() {
        return char::from(ALPHABET[ordinal - 1]).to_string();
    }

    let wrapped = ordinal - (ALPHABET.len() + 1);
    let letter = char::from(ALPHABET[wrapped % ALPHABET.len()]);
    let suffix = wrapped + 1;
    format!("{letter}{suffix}")
}

/// Converts an ASCII roman numeral string to its unicode ligature equivalents
/// where possible (for example, "III" to a single roman numeral glyph).
fn roman_list_marker(ordinal: usize) -> String {
    let ascii = ascii_roman_numeral(ordinal.max(1));
    let mut index = 0;
    let mut marker = String::new();

    while index < ascii.len() {
        let remaining = &ascii[index..];
        if let Some((token_len, token)) = roman_unicode_token(remaining) {
            marker.push_str(token);
            index += token_len;
        } else {
            break;
        }
    }

    marker
}

/// Builds an ASCII Roman numeral before glyph substitution.
fn ascii_roman_numeral(mut ordinal: usize) -> String {
    /// Descending Roman numeral values and their ASCII symbols.
    const MAP: &[(usize, &str)] = &[
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];

    let mut result = String::new();
    for (value, symbol) in MAP {
        while ordinal >= *value {
            result.push_str(symbol);
            ordinal -= *value;
        }
    }
    result
}

/// Matches the longest supported leading Roman token to a Unicode glyph.
fn roman_unicode_token(remaining: &str) -> Option<(usize, &'static str)> {
    /// Longest-first substitutions for supported Roman numeral glyphs.
    const TOKENS: &[(&str, &str)] = &[
        ("XII", "\u{216B}"),
        ("XI", "\u{216A}"),
        ("IX", "\u{2168}"),
        ("VIII", "\u{2167}"),
        ("VII", "\u{2166}"),
        ("VI", "\u{2165}"),
        ("IV", "\u{2163}"),
        ("III", "\u{2162}"),
        ("II", "\u{2161}"),
        ("I", "\u{2160}"),
        ("V", "\u{2164}"),
        ("X", "\u{2169}"),
        ("L", "\u{216C}"),
        ("C", "\u{216D}"),
        ("D", "\u{216E}"),
        ("M", "\u{216F}"),
    ];

    TOKENS.iter().find_map(|(ascii, unicode)| {
        remaining
            .starts_with(ascii)
            .then_some((ascii.len(), *unicode))
    })
}

/// Flattens an HTML node's text children, converting `br` to newlines.
fn html_children_text(node: &HtmlNode) -> String {
    if node.children.is_empty() {
        return node.raw_source.clone();
    }

    let mut text = String::new();
    for child in &node.children {
        if child.tag_name == "br" {
            text.push('\n');
        } else {
            text.push_str(&html_children_text(child));
        }
    }
    text
}

/// Inheritable text styling while traversing an HTML document.
#[derive(Clone, Copy, Debug)]
struct HtmlComputedStyle {
    /// Computed foreground color.
    color: Hsla,
    /// Computed font size for this node.
    font_size: f32,
    /// Root font size used for relative CSS sizes.
    root_font_size: f32,
    /// Whether an enclosing HTML container centers its inline Markdown rows.
    centered: bool,
}

/// Computed text style plus this node's non-inherited background.
#[derive(Clone, Copy, Debug)]
struct HtmlNodeVisualStyle {
    /// Style passed to child nodes.
    computed: HtmlComputedStyle,
    /// Background applied only to this node.
    background: Option<Hsla>,
}

impl HtmlComputedStyle {
    /// Starts HTML styling from the theme's normal text values.
    fn root(theme: &Theme) -> Self {
        Self {
            color: theme.colors.text_default,
            font_size: theme.typography.text_size,
            root_font_size: theme.typography.text_size,
            centered: false,
        }
    }
}

/// Resolves an HTML CSS color against its current foreground color.
fn html_css_color_to_hsla(color: HtmlCssColor, current_color: Hsla) -> Hsla {
    match color {
        HtmlCssColor::CurrentColor => current_color,
        HtmlCssColor::Rgba(color) => Hsla::from(Rgba {
            r: color.red as f32 / 255.0,
            g: color.green as f32 / 255.0,
            b: color.blue as f32 / 255.0,
            a: color.alpha.clamp(0.0, 1.0),
        }),
    }
}

/// Combines inherited text style, tag defaults, and inline CSS for a node.
fn html_node_visual_style(
    node: &HtmlNode,
    parent: HtmlComputedStyle,
    theme: &Theme,
) -> HtmlNodeVisualStyle {
    let c = &theme.colors;
    let t = &theme.typography;
    let mut computed = parent;
    let mut background = None;

    match node.tag_name.as_str() {
        "div"
            if attr_value(node, "align")
                .is_some_and(|align| align.eq_ignore_ascii_case("center")) =>
        {
            computed.centered = true;
        }
        "a" => computed.color = c.text_link,
        "blockquote" => computed.color = c.text_quote,
        "code" | "kbd" | "pre" => {
            computed.color = c.code_text;
            computed.font_size = t.code_size;
            background = Some(c.code_bg);
        }
        "mark" => background = Some(c.comment_bg),
        "figcaption" => {
            computed.color = c.image_caption_text;
            computed.font_size = t.code_size;
        }
        "small" | "sup" | "sub" => computed.font_size = (computed.font_size * 0.8).max(6.0),
        "th" => background = Some(c.table_header_bg),
        "td" => background = Some(c.table_cell_bg),
        _ => {}
    }

    let inline_style = style_for_node(node);
    if let Some(color) = inline_style.color {
        computed.color = html_css_color_to_hsla(color, computed.color);
    }
    if let Some(font_size) = inline_style.font_size {
        computed.font_size = font_size.resolve(computed.font_size, computed.root_font_size);
    }
    if let Some(color) = inline_style.background_color {
        background = Some(html_css_color_to_hsla(color, computed.color));
    }

    HtmlNodeVisualStyle {
        computed,
        background,
    }
}

/// Extends a run across linked badges separated by one physical newline.
fn html_badge_run_end(nodes: &[HtmlNode], start: usize) -> Option<usize> {
    if !matches!(
        &nodes.get(start)?.kind,
        HtmlNodeKind::MarkdownImage(HtmlContainerImage {
            link_target: Some(_),
            ..
        })
    ) {
        return None;
    }

    let mut end = start + 1;
    while let (Some(separator), Some(next)) = (nodes.get(end), nodes.get(end + 1)) {
        let one_newline = separator.tag_name == "#text"
            && separator.raw_source.trim().is_empty()
            && separator
                .raw_source
                .bytes()
                .filter(|byte| *byte == b'\n')
                .count()
                == 1;
        if !one_newline
            || !matches!(
                &next.kind,
                HtmlNodeKind::MarkdownImage(HtmlContainerImage {
                    link_target: Some(_),
                    ..
                })
            )
        {
            break;
        }
        end += 2;
    }
    Some(end)
}

/// Derives a stable probe key from a resolved image source.
#[cfg(test)]
fn painted_media_key_for(source: &ImageResolvedSource) -> String {
    match source {
        ImageResolvedSource::Local(path) => path.to_string_lossy().into_owned(),
        ImageResolvedSource::Remote(uri) => format!("remote:{uri}"),
        ImageResolvedSource::Inline(image) => format!("inline:{}", image.id),
        ImageResolvedSource::Unusable => "unusable".to_string(),
    }
}

impl Block {
    /// Test-only accessor for the painted bounds recorded for a mounted image
    /// or Mermaid diagram, keyed by resolved source path or SVG path.
    #[cfg(test)]
    pub(crate) fn painted_media_bounds_for_test(key: &str) -> Option<Bounds<Pixels>> {
        painted_media_bounds::get(key)
    }

    /// Test-only reset of the painted-bounds probe registry.
    #[cfg(test)]
    pub(crate) fn clear_painted_media_bounds_for_test() {
        painted_media_bounds::clear();
    }

    /// Toggles the rendered HTML details body and consumes the click.
    fn on_html_details_toggle_mouse_down(
        &mut self,
        _: &MouseDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.html_details_open = !self.html_details_open;
        cx.stop_propagation();
        cx.notify();
    }

    /// Toggles the media block's full-size expansion and consumes the click.
    #[allow(dead_code)]
    fn on_media_expand_mouse_down(
        &mut self,
        _: &MouseDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.media_expanded = !self.media_expanded;
        cx.stop_propagation();
        cx.notify();
    }

    /// Toggles the media block's raw-source mode and consumes the click.
    #[allow(dead_code)]
    fn on_media_source_toggle_mouse_down(
        &mut self,
        _: &MouseDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.media_source_mode = !self.media_source_mode;
        cx.stop_propagation();
        cx.notify();
    }

    /// Shared overlay button row for media blocks (images and Mermaid
    /// diagrams): a compact, right-aligned `+` / `</>` control row that both
    /// media renderers consume so the controls cannot drift apart. The row is
    /// `flex_shrink_0` and each button likewise, so the row never pushes the
    /// media content out of the column.
    fn media_overlay_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeManager>().current_arc();
        let c = &theme.colors;
        let t = &theme.typography;
        let record_id = self.record.id;
        #[cfg(test)]
        let overlay_key = format!("media-overlay-{record_id}");
        #[cfg(test)]
        let expand_key = format!("media-expand-{record_id}");
        #[cfg(test)]
        let source_key = format!("media-source-{record_id}");
        // Test-only painted-bounds probes: the row's own bounds come from a
        // wrapper whose only child is the row, and each button's bounds come
        // from a listener on the row's own `Div` (attached before `.id()`,
        // which would otherwise wrap it in a `Stateful` that has no listener
        // API). The row's children are the two buttons in source order.
        // Neither probe alters layout or element ordering.
        let mut row = div()
            .w_full()
            .flex()
            .flex_row()
            .justify_end()
            .items_center()
            .gap(px(4.0))
            .flex_shrink_0();
        #[cfg(test)]
        {
            row = row.on_children_prepainted(move |child_bounds, _, _| {
                if let Some(bounds) = child_bounds.first().copied() {
                    painted_media_bounds::record(expand_key.clone(), bounds);
                }
                if let Some(bounds) = child_bounds.get(1).copied() {
                    painted_media_bounds::record(source_key.clone(), bounds);
                }
            });
        }
        let row = row
            .id(ElementId::Name(format!("media-overlay-{record_id}").into()))
            .child(
                div()
                    .id(ElementId::Name(
                        format!("media-expand-{record_id}").into(),
                    ))
                    .cursor_pointer()
                    .text_size(px(t.code_size))
                    .text_color(c.dialog_muted)
                    .px(px(6.0))
                    .py(px(2.0))
                    .flex_shrink_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(Self::on_media_expand_mouse_down),
                    )
                    .child("+"),
            )
            .child(
                div()
                    .id(ElementId::Name(
                        format!("media-source-{record_id}").into(),
                    ))
                    .cursor_pointer()
                    .text_size(px(t.code_size))
                    .text_color(c.dialog_muted)
                    .px(px(6.0))
                    .py(px(2.0))
                    .flex_shrink_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(Self::on_media_source_toggle_mouse_down),
                    )
                    .child("</>"),
            );
        #[cfg(test)]
        let row = div()
            .on_children_prepainted(move |child_bounds, _, _| {
                if let Some(bounds) = child_bounds.first().copied() {
                    painted_media_bounds::record(overlay_key.clone(), bounds);
                }
            })
            .child(row)
            .into_any_element();
        #[cfg(not(test))]
        let row: AnyElement = row.into_any_element();
        row
    }

    /// Renders a resolved image with loading, fallback, and optional caption.
    fn render_image_content(
        &self,
        cx: &mut Context<Self>,
        show_overlay: bool,
        runtime: &ImageRuntime,
        max_width: Length,
        width_strategy: ImageWidthStrategy,
        max_height: Pixels,
        placeholder_height: Pixels,
        theme: &Theme,
        strings: &I18nStrings,
    ) -> AnyElement {
        let c = &theme.colors;
        let d = &theme.dimensions;
        let t = &theme.typography;
        let source = runtime.resolved_source.clone();
        #[cfg(test)]
        let probe_key = painted_media_key_for(&source);

        // Source mode: skip the image entirely and paint the block's raw
        // markdown source on the same source surface the Mermaid error branch
        // uses, while keeping the overlay row mounted above so the user can
        // toggle back to the rendered image.
        if show_overlay && self.media_source_mode {
            let raw = self
                .record
                .raw_fallback
                .as_deref()
                .unwrap_or_else(|| self.display_text());
            return div()
                .w_full()
                .flex()
                .flex_col()
                .child(self.media_overlay_row(cx))
                .child(
                    div()
                        .w_full()
                        .rounded_sm()
                        .bg(c.source_mode_block_bg)
                        .px(px(d.block_padding_x))
                        .py(px(d.block_padding_y))
                        .text_size(px(t.text_size))
                        .line_height(rems(t.text_line_height))
                        .text_color(c.text_default)
                        .child(SharedString::from(raw.to_string())),
                )
                .into_any_element();
        }
        let placeholder_theme = theme.clone();
        let loading_theme = theme.clone();
        let placeholder_strings = strings.clone();
        let loading_strings = strings.clone();
        let runtime_for_fallback = runtime.clone();
        let runtime_for_loading = runtime.clone();

        // Fit the image into the document column through the pure aspect-fit
        // helper: when the intrinsic size is known (local files are probed by
        // header), emit a definite box that preserves the natural ratio, fits
        // both axes, and never upscales. Sources without synchronously known
        // dimensions keep GPUI's max-width/max-height clamping with
        // ObjectFit::Contain inside the same bounded column box.
        // Parent-relative mode (table cells with unknown column width) skips
        // the definite fitted box entirely: the image is clamped to the parent
        // width via `max_w(relative(1.0))` and keeps its natural ratio under a
        // max-height ceiling. Small images paint at their natural size instead
        // of being upscaled to fill the cell, and oversized images shrink into
        // the cell, so the image can never be emitted wider than the cell.
        let fitted = match width_strategy {
            ImageWidthStrategy::DefiniteColumn(column_width) => image_natural_size(&source)
                .map(|(natural_width, natural_height)| {
                    // Expanded mode drops the height ceiling entirely: the
                    // image fits against the width budget only, preserving the
                    // natural aspect ratio without upscaling. Collapsed mode
                    // keeps the passed max-height ceiling.
                    let height_ceiling = if self.media_expanded {
                        f32::MAX
                    } else {
                        f32::from(max_height)
                    };
                    fit_image_to_column(
                        natural_width,
                        natural_height,
                        column_width,
                        height_ceiling,
                    )
                })
                .filter(|(width, height)| *width > 0.0 && *height > 0.0),
            ImageWidthStrategy::ParentRelative => None,
        };
        let placeholder_width = match width_strategy {
            ImageWidthStrategy::ParentRelative => Length::Definite(relative(1.0)),
            ImageWidthStrategy::DefiniteColumn(_) => fitted
                .map(|(width, _)| px(width).into())
                .unwrap_or(max_width),
        };
        let loading_placeholder_width = placeholder_width.clone();

        let image = match source {
            ImageResolvedSource::Local(path) => img(path),
            ImageResolvedSource::Remote(uri) => crate::net::remote_image(uri),
            ImageResolvedSource::Inline(image) => img(image),
            // Empty bytes never decode, which routes straight to the fallback
            // element below — the placeholder this case should show anyway.
            ImageResolvedSource::Unusable => img(Arc::new(Image::empty())),
        };

        let image = match (fitted, width_strategy) {
            (Some((width, height)), _) => image.w(px(width)).h(px(height)),
            (None, ImageWidthStrategy::ParentRelative) => {
                image.max_w(max_width).max_h(max_height)
            }
            (None, ImageWidthStrategy::DefiniteColumn(_)) => {
                if self.media_expanded {
                    image.max_w(max_width)
                } else {
                    image.max_w(max_width).max_h(max_height)
                }
            }
        };
        let image = if self.media_expanded { image.flex_shrink_0() } else { image };
        let image = image
            .object_fit(ObjectFit::Contain)
            .with_fallback(move || {
                render_image_placeholder(
                    &runtime_for_fallback,
                    placeholder_width,
                    placeholder_height,
                    &placeholder_theme,
                    &placeholder_strings,
                )
            })
            .with_loading(move || {
                render_loading_placeholder(
                    &runtime_for_loading,
                    loading_placeholder_width,
                    placeholder_height,
                    &loading_theme,
                    &loading_strings,
                )
            });

        // Bound the image inside a full-width column box so the painted image
        // scales down into the column in both axes (the same bounded container
        // idiom used for display math), instead of keeping its natural height
        // while only the width is clamped. The image child is left without
        // `flex_grow`, so the flex row centers it without stretching a
        // parent-relative image beyond its clamped natural size.
        let bounded = div()
            .w_full()
            .flex()
            .justify_center()
            .child(image);
        #[cfg(test)]
        let bounded = {
            let probe_key_for_image = probe_key.clone();
            bounded.on_children_prepainted(move |child_bounds, _, _| {
                if let Some(bounds) = child_bounds.first().copied() {
                    painted_media_bounds::record(probe_key_for_image.clone(), bounds);
                }
            })
        };

        let mut container = div()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(d.image_caption_gap))
            .child(bounded);

        if let Some(title) = runtime
            .title
            .as_ref()
            .filter(|title| !title.trim().is_empty())
        {
            container = container.child(
                div()
                    .w_full()
                    .text_center()
                    .text_size(px(t.code_size))
                    .text_color(c.image_caption_text)
                    .child(SharedString::from(title.clone())),
            );
        }

        #[cfg(test)]
        let container = {
            container.on_children_prepainted(move |child_bounds, _, _| {
                // `bounded` is the first child of `container`; record the
                // laid-out content-column wrapper's bounds alongside the
                // image element's own bounds recorded above.
                if let Some(bounds) = child_bounds.first().copied() {
                    painted_media_bounds::record(
                        format!("image-content-{probe_key}"),
                        bounds,
                    );
                }
            })
        };

        // While expanded, place the media host explicitly viewport-relative:
        // the threaded `DefiniteColumn` width budget IS the viewport width in
        // expanded mode, so wrap the (probe-bearing) container in a
        // full-viewport-wide, non-shrinking host whose left edge is pulled to
        // the viewport's left edge by the full left inset. The inner `bounded`
        // row then has non-negative free space and centres the image normally.
        // Collapsed media (and `ParentRelative` strategies) keep the exact
        // pre-existing layout with no wrapper, width override or margin.
        let expanded_viewport_width: Option<f32> = if self.media_expanded {
            match width_strategy {
                ImageWidthStrategy::DefiniteColumn(w) => Some(w),
                ImageWidthStrategy::ParentRelative => None,
            }
        } else {
            None
        };
        let container = match expanded_viewport_width {
            Some(viewport_width) => {
                let left_inset = expanded_media_left_inset(self, viewport_width, d);
                div()
                    .w(px(viewport_width))
                    .flex_shrink_0()
                    .ml(px(-left_inset))
                    .child(container)
                    .into_any_element()
            }
            None => container.into_any_element(),
        };

        if show_overlay {
            div()
                .w_full()
                .flex()
                .flex_col()
                .child(self.media_overlay_row(cx))
                .child(container)
                .into_any_element()
        } else {
            container.into_any_element()
        }
    }

    /// Renders display math as SVG, retaining source text on parse/render failure.
    fn render_math_content(&self, theme: &Theme) -> AnyElement {
        let c = &theme.colors;
        let d = &theme.dimensions;
        let t = &theme.typography;
        let raw = self
            .record
            .raw_fallback
            .as_deref()
            .unwrap_or_else(|| self.display_text());

        let Some(source) = parse_display_math_source(raw) else {
            return div()
                .w_full()
                .text_size(px(t.text_size))
                .line_height(rems(t.text_line_height))
                .text_color(c.text_default)
                .child(SharedString::from(raw.to_string()))
                .into_any_element();
        };

        match render_display_math_svg(&source, c.text_default, display_math_font_size(t.text_size))
        {
            Ok(rendered) => div()
                .w_full()
                .flex()
                .justify_center()
                .py(px(d.block_padding_y.max(6.0)))
                .child(
                    img(rendered.path)
                        .max_w(Length::Definite(relative(1.0)))
                        .max_h(px(d.image_root_max_height))
                        .object_fit(ObjectFit::Contain),
                )
                .into_any_element(),
            Err(err) => div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .rounded_sm()
                .bg(c.source_mode_block_bg)
                .px(px(d.block_padding_x))
                .py(px(d.block_padding_y))
                .text_size(px(t.text_size))
                .line_height(rems(t.text_line_height))
                .text_color(c.text_default)
                .child(SharedString::from(raw.to_string()))
                .child(
                    div()
                        .text_size(px(t.code_size))
                        .text_color(c.dialog_muted)
                        .child(SharedString::from(format!("LaTeX render error: {err}"))),
                )
                .into_any_element(),
        }
    }

    /// Whether a rendered "widget" block (math, mermaid) should swap its
    /// rendered visual for raw Markdown source. Two opt-in paths reveal the
    /// source: focusing the block while `reveal_source_on_focus` is enabled
    /// (default off), or the user-toggled `diagram_source_revealed` state set
    /// by double-clicking when `reveal_diagram_source_on_double_click` is on.
    /// A revealed block stays raw until toggled back, even while unfocused.
    pub(crate) fn reveals_raw_source_when_focused(&self, focused: bool, cx: &App) -> bool {
        self.diagram_source_revealed
            || (focused && crate::config::EditorSettings::reveal_source_on_focus(cx))
    }

    /// Whether the block renders as raw Markdown text in source-raw mode.
    /// Raw-only blocks (comment, raw markdown) always render raw. Widget
    /// blocks (HTML, math, mermaid) render raw only while focused; math and
    /// mermaid additionally require the opt-in `reveal_source_on_focus` setting
    /// (default off), while HTML keeps its existing focus-reveals-raw behavior.
    pub(crate) fn renders_raw_source_in_source_mode(&self, focused: bool, cx: &App) -> bool {
        if !self.is_source_raw_mode() {
            return false;
        }
        let renders_widget = matches!(
            self.kind(),
            BlockKind::HtmlBlock | BlockKind::MathBlock | BlockKind::MermaidBlock
        );
        let focused_reveals_raw = match self.kind() {
            BlockKind::MathBlock | BlockKind::MermaidBlock => {
                self.reveals_raw_source_when_focused(focused, cx)
            }
            _ => focused,
        };
        focused_reveals_raw || !renders_widget
    }

    /// Renders Mermaid as SVG, scrolling wide output and showing source on error.
    fn render_mermaid_content(
        &self,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = &theme.colors;
        let d = &theme.dimensions;
        let t = &theme.typography;
        let raw = self
            .record
            .raw_fallback
            .as_deref()
            .unwrap_or_else(|| self.display_text());

        if self.media_source_mode {
            return div()
                .w_full()
                .flex()
                .flex_col()
                .child(self.media_overlay_row(cx))
                .child(
                    div()
                        .w_full()
                        .rounded_sm()
                        .bg(c.source_mode_block_bg)
                        .px(px(d.block_padding_x))
                        .py(px(d.block_padding_y))
                        .text_size(px(t.text_size))
                        .line_height(rems(t.text_line_height))
                        .text_color(c.text_default)
                        .child(SharedString::from(raw.to_string())),
                )
                .into_any_element();
        }

        let Some(source) = parse_mermaid_fence_source(raw) else {
            return div()
                .w_full()
                .text_size(px(t.text_size))
                .line_height(rems(t.text_line_height))
                .text_color(c.text_default)
                .child(SharedString::from(raw.to_string()))
                .into_any_element();
        };

        let viewport_width = f32::from(window.viewport_size().width.max(px(1.0)));
        let available_width = document_image_width_budget(self, viewport_width, d);
        let budget = if self.media_expanded { viewport_width } else { available_width };

        let palette = MermaidPalette::from_theme(theme);
        match render_mermaid_svg_for_display(&source, budget, viewport_width, &palette) {
            Ok(rendered) => {
                let display_width = rendered.display_width.max(1.0);
                let display_height = rendered.display_height.max(1.0);
                let image_path = rendered.path.clone();
                #[cfg(test)]
                let probe_key = image_path.to_string_lossy().into_owned();
                let media_expanded = self.media_expanded;
                let image = move || {
                    let image = img(image_path.clone())
                        .w(px(display_width))
                        .h(px(display_height));
                    if media_expanded {
                        image.flex_shrink_0()
                    } else {
                        image
                    }
                };
                let fits_column = media_expanded || display_width <= available_width + 0.5;
                let content = if fits_column {
                    #[cfg(test)]
                    let diagram = {
                        let probe_key = probe_key.clone();
                        div()
                            .w_full()
                            .flex()
                            .justify_center()
                            .on_children_prepainted(move |child_bounds, _, _| {
                                if let Some(bounds) = child_bounds.first().copied() {
                                    painted_media_bounds::record(probe_key.clone(), bounds);
                                }
                            })
                            .child(image())
                    };
                    #[cfg(not(test))]
                    let diagram = div()
                        .w_full()
                        .flex()
                        .justify_center()
                        .child(image());
                    diagram.into_any_element()
                } else {
                    #[cfg(test)]
                    {
                        painted_media_bounds::record(
                            format!("mermaid-scroll-{}", self.record.id),
                            Bounds::default(),
                        );
                    }
                    #[cfg(test)]
                    let scroll_child = {
                        let probe_key = probe_key.clone();
                        div()
                            .w(px(display_width))
                            .on_children_prepainted(move |child_bounds, _, _| {
                                if let Some(bounds) = child_bounds.first().copied() {
                                    painted_media_bounds::record(probe_key.clone(), bounds);
                                }
                            })
                            .child(image())
                    };
                    #[cfg(not(test))]
                    let scroll_child = div().w(px(display_width)).child(image());
                    div()
                        .id(ElementId::Name(
                            format!("mermaid-scroll-{}", self.record.id).into(),
                        ))
                        .w_full()
                        .overflow_x_scroll()
                        .scrollbar_width(px(0.0))
                        .child(scroll_child)
                        .into_any_element()
                };

                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .child(self.media_overlay_row(cx))
                    .child(
                        div()
                            .w_full()
                            .py(px(d.block_padding_y.max(6.0)))
                            .child(content),
                    )
                    .into_any_element()
            }
            Err(err) => div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .rounded_sm()
                .bg(c.source_mode_block_bg)
                .px(px(d.block_padding_x))
                .py(px(d.block_padding_y))
                .text_size(px(t.text_size))
                .line_height(rems(t.text_line_height))
                .text_color(c.text_default)
                .child(SharedString::from(raw.to_string()))
                .child(
                    div()
                        .text_size(px(t.code_size))
                        .text_color(c.dialog_muted)
                        .child(SharedString::from(format!("Mermaid render error: {err}"))),
                )
                .into_any_element(),
        }
    }

    /// Uses editable text on focus and mixed inline visuals in display mode.
    fn render_text_or_mixed_inline_visuals(
        &self,
        theme: &Theme,
        focused: bool,
        is_placeholder: bool,
        placeholder_text: Option<SharedString>,
        placeholder_color: Option<Hsla>,
        text_color: Hsla,
        font_size: f32,
        font_weight: FontWeight,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Mixed inline visuals are display-only. Once focused, the text element
        // takes over so caret movement, projection markers, and IME ranges stay
        // anchored to editable text rather than rendered SVG/script offsets.
        //
        // An inline image is decoration in a mostly-textual title, so mere focus
        // must not replace it with its raw tag the way it does for inline math.
        // Revealing source takes the same explicit click-to-edit gesture a
        // standalone image block uses, and reverts on blur.
        let suppress_focus_reveal =
            self.record.title.has_inline_images() && !self.image_edit_expanded();
        if (focused && !suppress_focus_reveal) || is_placeholder || !self.has_mixed_inline_visuals()
        {
            return match placeholder_text {
                Some(placeholder) => BlockTextElement::with_placeholder(
                    cx.entity(),
                    is_placeholder,
                    placeholder,
                    placeholder_color,
                )
                .into_any_element(),
                None => BlockTextElement::new(cx.entity(), is_placeholder).into_any_element(),
            };
        }

        self.render_mixed_inline_visual_runs(theme, text_color, font_size, font_weight, cx)
    }

    /// Renders the title tree as wrapping text, scripts, and inline math.
    fn render_mixed_inline_visual_runs(
        &self,
        theme: &Theme,
        base_color: Hsla,
        font_size: f32,
        font_weight: FontWeight,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.render_inline_tree_runs(
            &self.record.title,
            theme,
            base_color,
            font_size,
            font_weight,
            cx,
        )
    }

    /// Builds a wrapping container for one inline text tree.
    fn render_inline_tree_runs(
        &self,
        tree: &crate::components::InlineTextTree,
        theme: &Theme,
        base_color: Hsla,
        font_size: f32,
        font_weight: FontWeight,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(0.0))
            .text_size(px(font_size))
            .line_height(rems(theme.typography.text_line_height))
            .children(self.render_inline_tree_children(
                tree,
                theme,
                base_color,
                font_size,
                font_weight,
                cx,
            ))
            .into_any_element()
    }

    /// Renders cached spans and any unstyled gaps in an inline tree.
    fn render_inline_tree_children(
        &self,
        tree: &crate::components::InlineTextTree,
        theme: &Theme,
        base_color: Hsla,
        font_size: f32,
        font_weight: FontWeight,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let cache = tree.render_cache();
        let text = cache.visible_text();
        let mut children = Vec::new();
        let mut cursor = 0usize;

        for span in cache.spans() {
            if cursor < span.range.start {
                let fallback_span = crate::components::InlineSpan {
                    range: cursor..span.range.start,
                    style: crate::components::InlineStyle::default(),
                    extras: None,
                };
                children.extend(self.render_inline_text_word_segments(
                    &text[cursor..span.range.start],
                    &fallback_span,
                    theme,
                    base_color,
                    font_size,
                    font_weight,
                    cx,
                ));
            }

            let span_text = &text[span.range.clone()];
            if let Some(math) = span.math() {
                children.push(
                    self.render_inline_math_segment(math, span, theme, base_color, font_size, cx),
                );
            } else if let Some(image) = span.image() {
                children.push(self.render_inline_html_image_segment(image, theme, font_size, cx));
            } else {
                children.extend(self.render_inline_text_word_segments(
                    span_text,
                    span,
                    theme,
                    base_color,
                    font_size,
                    font_weight,
                    cx,
                ));
            }
            cursor = span.range.end;
        }

        if cursor < text.len() {
            let fallback_span = crate::components::InlineSpan {
                range: cursor..text.len(),
                style: crate::components::InlineStyle::default(),
                extras: None,
            };
            children.extend(self.render_inline_text_word_segments(
                &text[cursor..],
                &fallback_span,
                theme,
                base_color,
                font_size,
                font_weight,
                cx,
            ));
        }

        children
    }

    /// Split a styled text run into wrap-friendly word segments. The mixed
    /// inline-visual layout is a `flex_wrap` row, so a long run rendered as one
    /// element wraps internally and claims the full row width, pushing the next
    /// item (inline math, a script, ...) onto its own line. Emitting one element
    /// per whitespace-delimited word lets the row break between words and keeps
    /// adjacent visuals on the same visual line. Inline code and background
    /// highlights stay a single element so their pill/background is continuous.
    fn render_inline_text_word_segments(
        &self,
        text: &str,
        span: &crate::components::InlineSpan,
        theme: &Theme,
        base_color: Hsla,
        font_size: f32,
        font_weight: FontWeight,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let has_background = span
            .html_style()
            .is_some_and(|style| style.background_color.is_some());
        let mut segments = Vec::new();
        for word in inline_word_chunks(text, span.style.code, has_background) {
            segments.push(self.render_inline_text_segment(
                word,
                span,
                theme,
                base_color,
                font_size,
                font_weight,
                cx,
            ));
        }
        segments
    }

    /// Renders one text fragment with inline formatting and link activation.
    fn render_inline_text_segment(
        &self,
        text: &str,
        span: &crate::components::InlineSpan,
        theme: &Theme,
        base_color: Hsla,
        font_size: f32,
        font_weight: FontWeight,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if text.is_empty() {
            return div().into_any_element();
        }

        let mut color = if span.link().is_some() || span.footnote().is_some() {
            theme.colors.text_link
        } else {
            base_color
        };
        if let Some(style) = span.html_style()
            && let Some(html_color) = style.color
        {
            color = html_css_color_to_hsla(html_color, color);
        }

        let script_offset = match span.style.script {
            InlineScript::Normal => 0.0,
            InlineScript::Superscript => -font_size * 0.28,
            InlineScript::Subscript => font_size * 0.22,
        };
        let display_font_size = if span.style.has_script() {
            (font_size * 0.72).max(6.0)
        } else {
            font_size
        };

        let mut element = div()
            .min_w(px(0.0))
            .text_size(px(display_font_size))
            .line_height(rems(theme.typography.text_line_height))
            .text_color(color)
            .font_weight(if span.style.bold {
                FontWeight::BOLD
            } else {
                font_weight
            })
            .child(SharedString::from(text.to_string()));

        if script_offset != 0.0 {
            element = element.relative().top(px(script_offset));
        }

        if span.style.underline || span.link().is_some() || span.footnote().is_some() {
            element = element.underline();
        }
        if span.style.code {
            element = element
                .font(FontSettings::code_font(cx))
                .rounded(px(theme.dimensions.code_bg_radius))
                .px(px(theme.dimensions.code_bg_pad_x))
                .py(px(theme.dimensions.code_bg_pad_y))
                .bg(theme.colors.code_bg);
        }
        if let Some(style) = span.html_style()
            && let Some(background) = style.background_color
        {
            element = element
                .rounded(px(3.0))
                .px(px(2.0))
                .bg(html_css_color_to_hsla(background, color));
        }

        // This run renders as plain (non-interactive) text, so a link inside a
        // mixed inline-visual block (alongside math or a script) would otherwise
        // have no way to be followed. Attach the open-link handlers directly to
        // the segment; they act only on Cmd/Ctrl+click so a plain click still
        // falls through and focuses the block for editing. The wrapper element
        // gates the hand cursor on that same modifier, matching the normal-text
        // path where links render through `BlockTextElement`.
        if let Some(link) = span.link().cloned() {
            let element = element
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(Self::on_rendered_link_mouse_down),
                )
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |block, event: &MouseUpEvent, _window, cx| {
                        if event.modifiers.secondary() {
                            block.open_rendered_link(&link, cx);
                        }
                    }),
                );
            return LinkFollowCursor {
                child: element.into_any_element(),
            }
            .into_any_element();
        }

        element.into_any_element()
    }

    /// Renders inline math as SVG or its source when rendering fails.
    fn render_inline_math_segment(
        &self,
        math: &crate::components::InlineMath,
        span: &crate::components::InlineSpan,
        theme: &Theme,
        base_color: Hsla,
        font_size: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut color = base_color;
        if let Some(style) = span.html_style()
            && let Some(html_color) = style.color
        {
            color = html_css_color_to_hsla(html_color, color);
        }
        let math_size = inline_math_font_size(font_size);
        match render_inline_math_svg(&math.body, color, math_size) {
            Ok(rendered) => div()
                .flex()
                .items_center()
                .h(px(math_size * 1.65))
                .child(
                    img(rendered.path)
                        .max_h(px(math_size * 1.65))
                        .object_fit(ObjectFit::Contain),
                )
                .into_any_element(),
            Err(_) => self.render_inline_text_segment(
                &math.source,
                span,
                theme,
                base_color,
                font_size,
                FontWeight::NORMAL,
                cx,
            ),
        }
    }

    /// Renders an inline `<img>` embedded in a block title as a widget sized to
    /// sit on the text line.
    ///
    /// Explicit pixel `width`/`height` attributes win; otherwise the image is
    /// capped to the line box so a large source cannot blow up the row.
    /// Percentage sizes have no sensible inline reference box, so they fall back
    /// to the line-box cap.
    fn render_inline_html_image_segment(
        &self,
        image: &crate::components::InlineImage,
        theme: &Theme,
        font_size: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // A reference-style inline image carries only its label; the definition
        // is block-scoped and may be declared after the image, so it resolves
        // here rather than at parse time. An unresolved label keeps an empty
        // src, which renders the alt-text placeholder.
        let (src, title) = match image.label.as_deref() {
            Some(label) => self
                .resolved_image_reference(label)
                .map(|target| (target.src, target.title))
                .unwrap_or_default(),
            None => (image.src.clone(), None),
        };
        let runtime = ImageRuntime {
            alt: image.alt.clone(),
            src: src.clone(),
            title,
            resolved_source: self.resolve_image_source_cached(&src, self.image_base_dir()),
        };
        let strings = cx.global::<I18nManager>().strings_arc();
        self.render_inline_sized_image(
            &runtime,
            inline_image_pixel_length(image.width, image.zoom),
            inline_image_pixel_length(image.height, image.zoom),
            px(font_size * 1.65),
            font_size,
            theme,
            &strings,
        )
    }

    /// Builds the inline image element, honoring explicit pixel sizes and
    /// falling back to a line-box-capped intrinsic size.
    fn render_inline_sized_image(
        &self,
        runtime: &ImageRuntime,
        explicit_width: Option<Pixels>,
        explicit_height: Option<Pixels>,
        line_box: Pixels,
        font_size: f32,
        theme: &Theme,
        strings: &I18nStrings,
    ) -> AnyElement {
        let source = runtime.resolved_source.clone();
        // A loading image reserves its box so the row does not reflow when the
        // bytes land; explicit sizes win, otherwise fall back to the line box
        // and the cell placeholder aspect used elsewhere.
        let reserved_height = explicit_height.unwrap_or(line_box);
        let reserved_width = explicit_width.unwrap_or(px(f32::from(reserved_height) * 1.6));
        let fallback_color = theme.colors.image_placeholder_text;
        let fallback_strings = strings.clone();
        let runtime_for_fallback = runtime.clone();

        let mut image = match source {
            ImageResolvedSource::Local(path) => img(path),
            ImageResolvedSource::Remote(uri) => crate::net::remote_image(uri),
            ImageResolvedSource::Inline(image) => img(image),
            // Empty bytes never decode, which routes straight to the fallback
            // element below — the placeholder this case should show anyway.
            ImageResolvedSource::Unusable => img(Arc::new(Image::empty())),
        }
        .object_fit(ObjectFit::Contain)
        .with_fallback(move || {
            render_inline_image_fallback(
                &runtime_for_fallback,
                font_size,
                fallback_color,
                &fallback_strings,
            )
        })
        .with_loading(move || {
            div()
                .w(reserved_width)
                .h(reserved_height)
                .into_any_element()
        });

        // `img` publishes the decoded image's aspect ratio to the layout, so a
        // single explicit axis derives the other one the way HTML does. With
        // neither axis given, cap the height to the line box instead of letting
        // the intrinsic size dictate the row height.
        image = match (explicit_width, explicit_height) {
            (Some(width), Some(height)) => image.w(width).h(height),
            (Some(width), None) => image.w(width),
            (None, Some(height)) => image.h(height),
            (None, None) => image.max_h(line_box),
        };

        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .child(image)
            .into_any_element()
    }

    /// Renders a compact image suitable for a native table cell.
    fn render_inline_image_content(
        &self,
        runtime: &ImageRuntime,
        theme: &Theme,
        strings: &I18nStrings,
    ) -> AnyElement {
        let d = &theme.dimensions;
        let max_height = px(d.image_cell_placeholder_height);
        let max_width =
            Length::Definite(px((d.image_cell_placeholder_height * 1.6).max(48.0)).into());
        self.render_bounded_inline_image_content(
            runtime, max_width, max_height, None, theme, strings,
        )
    }

    /// Shares the table-cell image loader with compact linked badges in HTML divs.
    fn render_bounded_inline_image_content(
        &self,
        runtime: &ImageRuntime,
        max_width: Length,
        max_height: Pixels,
        fixed_height: Option<Pixels>,
        theme: &Theme,
        strings: &I18nStrings,
    ) -> AnyElement {
        let source = runtime.resolved_source.clone();
        let placeholder_theme = theme.clone();
        let loading_theme = theme.clone();
        let placeholder_strings = strings.clone();
        let loading_strings = strings.clone();
        let runtime_for_fallback = runtime.clone();
        let runtime_for_loading = runtime.clone();

        let mut image = match source {
            ImageResolvedSource::Local(path) => img(path),
            ImageResolvedSource::Remote(uri) => crate::net::remote_image(uri),
            ImageResolvedSource::Inline(image) => img(image),
            // Empty bytes never decode, which routes straight to the fallback
            // element below — the placeholder this case should show anyway.
            ImageResolvedSource::Unusable => img(Arc::new(Image::empty())),
        }
        .max_w(max_width)
        .max_h(max_height)
        .object_fit(ObjectFit::Contain);
        if let Some(height) = fixed_height {
            image = image.h(height);
        }
        let image = image
            .with_fallback(move || {
                render_image_placeholder(
                    &runtime_for_fallback,
                    max_width,
                    max_height,
                    &placeholder_theme,
                    &placeholder_strings,
                )
            })
            .with_loading(move || {
                render_loading_placeholder(
                    &runtime_for_loading,
                    max_width,
                    max_height,
                    &loading_theme,
                    &loading_strings,
                )
            });

        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .child(image)
            .into_any_element()
    }

    /// Renders mixed image and text segments in a table cell when images exist.
    fn render_table_cell_inline_images(
        &self,
        theme: &Theme,
        strings: &I18nStrings,
        font_weight: FontWeight,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let segments = parse_table_cell_inline_images(&self.record.title.serialize_markdown());
        if !segments
            .iter()
            .any(|segment| matches!(segment, TableCellInlineImageSegment::Image { .. }))
        {
            return None;
        }

        let mut children = Vec::new();
        for segment in segments {
            match segment {
                TableCellInlineImageSegment::Text(text) => {
                    if text.is_empty() {
                        continue;
                    }
                    let tree = self.inline_tree_from_markdown_with_context(&text);
                    children.extend(self.render_inline_tree_children(
                        &tree,
                        theme,
                        theme.colors.text_default,
                        theme.typography.text_size,
                        font_weight,
                        cx,
                    ));
                }
                TableCellInlineImageSegment::Image { markdown, syntax } => {
                    if let Some(runtime) = self.image_runtime_for_syntax(syntax) {
                        children.push(self.render_inline_image_content(&runtime, theme, strings));
                    } else {
                        let tree = crate::components::InlineTextTree::plain(markdown);
                        children.extend(self.render_inline_tree_children(
                            &tree,
                            theme,
                            theme.colors.text_default,
                            theme.typography.text_size,
                            font_weight,
                            cx,
                        ));
                    }
                }
            }
        }

        Some(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .text_size(px(theme.typography.text_size))
                .line_height(rems(theme.typography.text_line_height))
                .children(children)
                .into_any_element(),
        )
    }

    /// Renders semantic HTML nodes or preserves non-semantic raw source.
    fn render_html_document(
        &self,
        document: &HtmlDocument,
        theme: &Theme,
        cx: &mut Context<Self>,
        available_width: f32,
    ) -> AnyElement {
        let c = &theme.colors;
        let d = &theme.dimensions;
        let t = &theme.typography;
        if !document.is_semantic() {
            return div()
                .w_full()
                .rounded_sm()
                .bg(c.source_mode_block_bg)
                .px(px(d.block_padding_x))
                .py(px(d.block_padding_y))
                .text_size(px(t.code_size))
                .font(FontSettings::code_font(cx))
                .text_color(c.text_default)
                .child(SharedString::from(document.raw_source.clone()))
                .into_any_element();
        }

        div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(d.block_gap * 0.4))
            .children(
                document.nodes.iter().map(|node| {
                    self.render_html_node(node, theme, HtmlComputedStyle::root(theme), cx, available_width)
                }),
            )
            .into_any_element()
    }

    /// Dispatches a parsed HTML node to its native visual representation.
    fn render_html_node(
        &self,
        node: &HtmlNode,
        theme: &Theme,
        inherited_style: HtmlComputedStyle,
        cx: &mut Context<Self>,
        available_width: f32,
    ) -> AnyElement {
        let c = &theme.colors;
        let d = &theme.dimensions;
        let t = &theme.typography;

        if node.kind == HtmlNodeKind::RawTextBlock {
            return div()
                .w_full()
                .rounded_sm()
                .bg(c.source_mode_block_bg)
                .px(px(d.block_padding_x * 0.6))
                .py(px(d.block_padding_y * 0.6))
                .text_size(px(t.code_size))
                .font(FontSettings::code_font(cx))
                .text_color(c.text_default)
                .child(SharedString::from(node.raw_source.clone()))
                .into_any_element();
        }

        if let HtmlNodeKind::MarkdownImage(syntax) = &node.kind {
            if let Some(runtime) = self.image_runtime_for_syntax(syntax.syntax.clone()) {
                let strings = cx.global::<I18nManager>().strings_arc();
                let column_width = px(available_width);
                return self.render_image_content(
                    cx,
                    false,
                    &runtime,
                    column_width.into(),
                    ImageWidthStrategy::DefiniteColumn(f32::from(column_width)),
                    px(d.image_root_max_height),
                    px(d.image_root_placeholder_height),
                    theme,
                    &strings,
                );
            }
            return div()
                .text_size(px(inherited_style.font_size))
                .text_color(inherited_style.color)
                .child(SharedString::from(node.raw_source.clone()))
                .into_any_element();
        }

        if let HtmlNodeKind::MarkdownInline(tree) = &node.kind {
            let mut row = div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_wrap()
                .items_center()
                .text_size(px(inherited_style.font_size))
                .line_height(rems(t.text_line_height))
                .children(self.render_inline_tree_children(
                    tree,
                    theme,
                    inherited_style.color,
                    inherited_style.font_size,
                    FontWeight::NORMAL,
                    cx,
                ));
            if inherited_style.centered {
                row = row.justify_center();
            }
            return row.into_any_element();
        }

        if node.tag_name == "#text" {
            return div()
                .min_w(px(0.0))
                .text_size(px(inherited_style.font_size))
                .text_color(inherited_style.color)
                .child(SharedString::from(node.raw_source.clone()))
                .into_any_element();
        }

        let node_style = html_node_visual_style(node, inherited_style, theme);
        match node.tag_name.as_str() {
            "div" => {
                let has_markdown_children = node.children.iter().any(|child| {
                    matches!(
                        child.kind,
                        HtmlNodeKind::MarkdownImage(_) | HtmlNodeKind::MarkdownInline(_)
                    )
                });
                let mut element = div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(if has_markdown_children {
                        d.block_gap
                    } else {
                        0.0
                    }))
                    .text_size(px(node_style.computed.font_size))
                    .text_color(node_style.computed.color)
                    .children(self.render_html_div_children(
                        node,
                        theme,
                        node_style.computed,
                        has_markdown_children,
                        cx,
                        available_width,
                    ));
                if node_style.computed.centered {
                    element = element.items_center().text_center();
                }
                if let Some(bg) = node_style.background {
                    element = element.bg(bg);
                }
                element.into_any_element()
            }
            "strong" | "b" => {
                self.render_html_inline_container(node, theme, node_style, FontWeight::BOLD, cx, available_width)
            }
            "em" | "i" | "span" | "abbr" | "dfn" | "time" | "u" | "ins" | "del" | "small"
            | "sup" | "sub" | "a" => {
                self.render_html_inline_container(node, theme, node_style, FontWeight::NORMAL, cx, available_width)
            }
            "mark" => {
                self.render_html_inline_container(node, theme, node_style, FontWeight::NORMAL, cx, available_width)
            }
            "code" | "kbd" => {
                let mut element =
                    div()
                        .flex()
                        .font(FontSettings::code_font(cx))
                        .rounded(px(4.0))
                        .px(px(4.0))
                        .text_size(px(node_style.computed.font_size))
                        .text_color(node_style.computed.color)
                        .children(node.children.iter().map(|child| {
                            self.render_html_node(
                                child,
                                theme,
                                node_style.computed,
                                cx,
                                (available_width - 8.0).max(0.0),
                            )
                        }));
                if let Some(bg) = node_style.background {
                    element = element.bg(bg);
                }
                element.into_any_element()
            }
            "q" => {
                let mut element = div()
                    .flex()
                    .text_size(px(node_style.computed.font_size))
                    .text_color(node_style.computed.color)
                    .children([
                        div().child("\u{201C}").into_any_element(),
                        div()
                            .children(node.children.iter().map(|child| {
                                self.render_html_node(
                                    child,
                                    theme,
                                    node_style.computed,
                                    cx,
                                    (available_width - if node_style.background.is_some() { 4.0 } else { 0.0 }).max(0.0),
                                )
                            }))
                            .into_any_element(),
                        div().child("\u{201D}").into_any_element(),
                    ]);
                if let Some(bg) = node_style.background {
                    element = element.bg(bg).rounded(px(3.0)).px(px(2.0));
                }
                element.into_any_element()
            }
            "br" => div().child("\n").into_any_element(),
            "hr" => div()
                .w_full()
                .h(px(d.separator_thickness))
                .my(px(d.separator_margin_y))
                .bg(c.separator_color)
                .rounded(px(999.0))
                .into_any_element(),
            "blockquote" => {
                let mut element =
                    div()
                        .w_full()
                        .pl(px(d.quote_padding_left))
                        .border_l(px(d.quote_border_width))
                        .border_color(c.border_quote)
                        .text_size(px(node_style.computed.font_size))
                        .text_color(node_style.computed.color)
                        .children(node.children.iter().map(|child| {
                            self.render_html_node(
                                child,
                                theme,
                                node_style.computed,
                                cx,
                                html_blockquote_image_width(available_width, d),
                            )
                        }));
                if let Some(bg) = node_style.background {
                    element = element.bg(bg);
                }
                element.into_any_element()
            }
            "pre" => {
                let mut element = div()
                    .w_full()
                    .font(FontSettings::code_font(cx))
                    .rounded_sm()
                    .px(px(d.code_block_padding_x))
                    .py(px(d.code_block_padding_y))
                    .text_size(px(node_style.computed.font_size))
                    .text_color(node_style.computed.color)
                    .child(SharedString::from(html_children_text(node)));
                if let Some(bg) = node_style.background {
                    element = element.bg(bg);
                }
                element.into_any_element()
            }
            "img" => self.render_html_image(node, theme, node_style, cx, available_width),
            "table" => {
                self.render_html_table(node, theme, node_style, cx, available_width)
            }
            "thead" | "tbody" | "tfoot" => {
                let mut element =
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .text_size(px(node_style.computed.font_size))
                        .text_color(node_style.computed.color)
                        .children(node.children.iter().map(|child| {
                            self.render_html_node(child, theme, node_style.computed, cx, available_width)
                        }));
                if let Some(bg) = node_style.background {
                    element = element.bg(bg);
                }
                element.into_any_element()
            }
            "tr" => {
                self.render_html_table_row(node, theme, node_style, cx, available_width)
            }
            "th" | "td" => {
                let mut element =
                    div()
                        .min_w(px(0.0))
                        .flex_grow(1.0)
                        .border(px(1.0))
                        .border_color(c.table_border)
                        .px(px(d.table_cell_padding_x))
                        .py(px(d.table_cell_padding_y))
                        .text_size(px(node_style.computed.font_size))
                        .text_color(node_style.computed.color)
                        .font_weight(if node.tag_name == "th" {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .children(node.children.iter().map(|child| {
                            self.render_html_node(
                                child,
                                theme,
                                node_style.computed,
                                cx,
                                html_table_cell_image_width(available_width, d),
                            )
                        }));
                if let Some(bg) = node_style.background {
                    element = element.bg(bg);
                }
                element.into_any_element()
            }
            "details" => {
                self.render_html_details(node, theme, node_style, cx, available_width)
            }
            "summary" => {
                let mut element =
                    div()
                        .w_full()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(node_style.computed.font_size))
                        .text_color(node_style.computed.color)
                        .children(node.children.iter().map(|child| {
                            self.render_html_node(child, theme, node_style.computed, cx, available_width)
                        }));
                if let Some(bg) = node_style.background {
                    element = element.bg(bg);
                }
                element.into_any_element()
            }
            "figure" => {
                let mut element =
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(d.image_caption_gap))
                        .text_size(px(node_style.computed.font_size))
                        .text_color(node_style.computed.color)
                        .children(node.children.iter().map(|child| {
                            self.render_html_node(child, theme, node_style.computed, cx, available_width)
                        }));
                if let Some(bg) = node_style.background {
                    element = element.bg(bg);
                }
                element.into_any_element()
            }
            "figcaption" => {
                let mut element =
                    div()
                        .w_full()
                        .text_center()
                        .text_size(px(node_style.computed.font_size))
                        .text_color(node_style.computed.color)
                        .children(node.children.iter().map(|child| {
                            self.render_html_node(child, theme, node_style.computed, cx, available_width)
                        }));
                if let Some(bg) = node_style.background {
                    element = element.bg(bg);
                }
                element.into_any_element()
            }
            _ => {
                let mut element =
                    div()
                        .w_full()
                        .text_size(px(node_style.computed.font_size))
                        .text_color(node_style.computed.color)
                        .children(node.children.iter().map(|child| {
                            self.render_html_node(child, theme, node_style.computed, cx, available_width)
                        }));
                if let Some(bg) = node_style.background {
                    element = element.bg(bg);
                }
                element.into_any_element()
            }
        }
    }

    /// Keeps consecutive linked badges in a wrapping row; other children retain block order.
    fn render_html_div_children(
        &self,
        node: &HtmlNode,
        theme: &Theme,
        inherited_style: HtmlComputedStyle,
        has_markdown_children: bool,
        cx: &mut Context<Self>,
        available_width: f32,
    ) -> Vec<AnyElement> {
        let mut children = Vec::new();
        let mut index = 0;
        while index < node.children.len() {
            if let Some(end) = html_badge_run_end(&node.children, index) {
                let strings = cx.global::<I18nManager>().strings_arc();
                let badges = node.children[index..end].iter().filter_map(|child| {
                    let HtmlNodeKind::MarkdownImage(image) = &child.kind else {
                        return None;
                    };
                    Some(self.render_html_badge_image(
                        image,
                        &child.raw_source,
                        theme,
                        &strings,
                        cx,
                        available_width,
                    ))
                });
                children.push(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_center()
                        .gap(px(theme.dimensions.image_caption_gap))
                        .children(badges)
                        .into_any_element(),
                );
                index = end;
                continue;
            }

            let child = &node.children[index];
            if !has_markdown_children
                || child.tag_name != "#text"
                || !child.raw_source.trim().is_empty()
            {
                children.push(self.render_html_node(child, theme, inherited_style, cx, available_width));
            }
            index += 1;
        }
        children
    }

    /// Uses the existing image loader and link prompt for a compact badge.
    fn render_html_badge_image(
        &self,
        image: &HtmlContainerImage,
        source: &str,
        theme: &Theme,
        strings: &I18nStrings,
        cx: &mut Context<Self>,
        // Badge images keep their fixed inline budget; the available width is
        // accepted for call-signature uniformity with the other HTML renderers.
        _available_width: f32,
    ) -> AnyElement {
        let Some(runtime) = self.image_runtime_for_syntax(image.syntax.clone()) else {
            return div()
                .child(SharedString::from(source.to_string()))
                .into_any_element();
        };
        let max_height = px((theme.typography.text_size * 1.4).clamp(18.0, 32.0));
        let content = self.render_bounded_inline_image_content(
            &runtime,
            Length::Definite(px(220.0).into()),
            max_height,
            Some(max_height),
            theme,
            strings,
        );
        let Some(target) = &image.link_target else {
            return content;
        };
        let hit = InlineLinkHit {
            prompt_target: target.clone(),
            open_target: target.clone(),
        };
        let badge = div()
            .flex()
            .items_center()
            .child(content)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(Self::on_rendered_link_mouse_down),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |block, event: &MouseUpEvent, _window, cx| {
                    if event.modifiers.secondary() {
                        block.open_rendered_link(&hit, cx);
                    }
                }),
            );
        LinkFollowCursor {
            child: badge.into_any_element(),
        }
        .into_any_element()
    }

    /// Renders inline HTML children with computed typography and background.
    fn render_html_inline_container(
        &self,
        node: &HtmlNode,
        theme: &Theme,
        node_style: HtmlNodeVisualStyle,
        weight: FontWeight,
        cx: &mut Context<Self>,
        available_width: f32,
    ) -> AnyElement {
        // Inline containers with a background apply 2px horizontal padding.
        let child_width = if node_style.background.is_some() {
            (available_width - 4.0).max(0.0)
        } else {
            available_width
        };
        let mut element = div()
            .flex()
            .min_w(px(0.0))
            .text_size(px(node_style.computed.font_size))
            .text_color(node_style.computed.color)
            .font_weight(weight)
            .children(
                node.children
                    .iter()
                    .map(|child| self.render_html_node(child, theme, node_style.computed, cx, child_width)),
            );
        if let Some(bg) = node_style.background {
            element = element.bg(bg).rounded(px(3.0)).px(px(2.0));
        }
        match node.tag_name.as_str() {
            "sup" => {
                element = element
                    .relative()
                    .top(px(-node_style.computed.font_size * 0.28))
            }
            "sub" => {
                element = element
                    .relative()
                    .top(px(node_style.computed.font_size * 0.22))
            }
            _ => {}
        }
        element.into_any_element()
    }

    /// Renders a resolved HTML image or its raw node when no source exists.
    fn render_html_image(
        &self,
        node: &HtmlNode,
        theme: &Theme,
        node_style: HtmlNodeVisualStyle,
        cx: &mut Context<Self>,
        available_width: f32,
    ) -> AnyElement {
        let parsed_image = parse_html_image_block(&node.raw_source);
        let src = parsed_image
            .as_ref()
            .map(|image| image.src.as_str())
            .or_else(|| attr_value(node, "src"))
            .filter(|src| !src.trim().is_empty());
        let Some(src) = src else {
            let mut element = div()
                .text_size(px(node_style.computed.font_size))
                .text_color(node_style.computed.color)
                .child(SharedString::from(node.raw_source.clone()));
            if let Some(bg) = node_style.background {
                element = element.bg(bg);
            }
            return element.into_any_element();
        };
        let alt = parsed_image
            .as_ref()
            .map(|image| image.alt.clone())
            .unwrap_or_else(|| attr_value(node, "alt").unwrap_or_default().to_string());
        let zoom = parsed_image
            .as_ref()
            .map(|image| image.zoom_factor())
            .unwrap_or(1.0);
        let runtime = ImageRuntime {
            alt,
            src: src.to_string(),
            title: None,
            resolved_source: self.resolve_image_source_cached(src, self.image_base_dir()),
        };
        let strings = cx.global::<I18nManager>().strings_arc();
        let column_width = px(available_width * zoom);
        let content = self.render_image_content(
            cx,
            false,
            &runtime,
            column_width.into(),
            ImageWidthStrategy::DefiniteColumn(f32::from(column_width)),
            px(theme.dimensions.image_root_max_height * zoom),
            px(theme.dimensions.image_root_placeholder_height * zoom),
            theme,
            &strings,
        );
        if let Some(bg) = node_style.background {
            div().w_full().bg(bg).child(content).into_any_element()
        } else {
            content
        }
    }

    /// Renders an HTML table container and its parsed child rows.
    fn render_html_table(
        &self,
        node: &HtmlNode,
        theme: &Theme,
        node_style: HtmlNodeVisualStyle,
        cx: &mut Context<Self>,
        available_width: f32,
    ) -> AnyElement {
        let mut element = div()
            .w_full()
            .border(px(1.0))
            .border_color(theme.colors.table_border)
            .text_size(px(node_style.computed.font_size))
            .text_color(node_style.computed.color)
            .children(
                node.children
                    .iter()
                    .map(|child| {
                        self.render_html_node(
                            child,
                            theme,
                            node_style.computed,
                            cx,
                            (available_width - 2.0).max(0.0),
                        )
                    }),
            );
        if let Some(bg) = node_style.background {
            element = element.bg(bg);
        }
        element.into_any_element()
    }

    /// Renders an HTML table row as a horizontal cell layout.
    fn render_html_table_row(
        &self,
        node: &HtmlNode,
        theme: &Theme,
        node_style: HtmlNodeVisualStyle,
        cx: &mut Context<Self>,
        available_width: f32,
    ) -> AnyElement {
        let cell_count = node
            .children
            .iter()
            .filter(|child| matches!(child.tag_name.as_str(), "td" | "th"))
            .count();
        let cell_width = html_table_row_cell_width(available_width, cell_count);
        let mut element = div()
            .w_full()
            .flex()
            .text_size(px(node_style.computed.font_size))
            .text_color(node_style.computed.color)
            .children(
                node.children.iter().map(|child| {
                    let child_width = if matches!(child.tag_name.as_str(), "td" | "th") {
                        cell_width
                    } else {
                        available_width
                    };
                    self.render_html_node(child, theme, node_style.computed, cx, child_width)
                }),
            );
        if let Some(bg) = node_style.background {
            element = element.bg(bg);
        }
        element.into_any_element()
    }

    /// Renders an HTML details disclosure and its conditional body.
    fn render_html_details(
        &self,
        node: &HtmlNode,
        theme: &Theme,
        node_style: HtmlNodeVisualStyle,
        cx: &mut Context<Self>,
        available_width: f32,
    ) -> AnyElement {
        let is_open = attr_value(node, "open").is_some() || self.html_details_open;
        // The details shell adds block padding and a 1px border on each side.
        let inner_width = html_details_image_width(available_width, &theme.dimensions);
        let summary = node
            .children
            .iter()
            .find(|child| child.tag_name == "summary");
        let body = node
            .children
            .iter()
            .filter(|child| child.tag_name != "summary");

        let mut container = div()
            .w_full()
            .rounded_sm()
            .border(px(1.0))
            .border_color(theme.colors.table_border)
            .px(px(theme.dimensions.block_padding_x))
            .py(px(theme.dimensions.block_padding_y))
            .text_size(px(node_style.computed.font_size))
            .text_color(node_style.computed.color)
            .child(
                div()
                    .w_full()
                    .flex()
                    .gap(px(theme.dimensions.list_marker_gap))
                    .font_weight(FontWeight::SEMIBOLD)
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(Self::on_html_details_toggle_mouse_down),
                    )
                    .child(if is_open { "\u{25BE}" } else { "\u{25B8}" })
                    .children(summary.into_iter().map(|summary| {
                        self.render_html_node(summary, theme, node_style.computed, cx, inner_width)
                    })),
            );
        if let Some(bg) = node_style.background {
            container = container.bg(bg);
        }

        if is_open {
            container =
                container.child(
                    div()
                        .w_full()
                        .pt(px(theme.dimensions.block_padding_y))
                        .children(body.map(|child| {
                            self.render_html_node(child, theme, node_style.computed, cx, inner_width)
                        })),
                );
        }

        container.into_any_element()
    }

    /// Registers block keyboard and pointer actions on the shared wrapper.
    fn render_shell(
        &self,
        block_id: ElementId,
        source_mode: bool,
        cursor_style: CursorStyle,
        padding_left: f32,
        padding_right: f32,
        dimensions: &ThemeDimensions,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let base = div()
            .id(block_id)
            .key_context(BLOCK_EDITOR_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_newline))
            .on_action(cx.listener(Self::on_delete_back))
            .on_action(cx.listener(Self::on_delete))
            .on_action(cx.listener(Self::on_word_delete_back))
            .on_action(cx.listener(Self::on_word_delete_forward))
            .on_action(cx.listener(Self::on_delete_to_line_start))
            .on_action(cx.listener(Self::on_delete_to_line_end))
            .on_action(cx.listener(Self::on_focus_prev))
            .on_action(cx.listener(Self::on_focus_next))
            .on_action(cx.listener(Self::on_select_up))
            .on_action(cx.listener(Self::on_select_down))
            .on_action(cx.listener(Self::on_select_block_up))
            .on_action(cx.listener(Self::on_select_block_down))
            .on_action(cx.listener(Self::on_move_left))
            .on_action(cx.listener(Self::on_move_right))
            .on_action(cx.listener(Self::on_word_move_left))
            .on_action(cx.listener(Self::on_word_move_right))
            .on_action(cx.listener(Self::on_home))
            .on_action(cx.listener(Self::on_end))
            .on_action(cx.listener(Self::on_block_up))
            .on_action(cx.listener(Self::on_block_down))
            .on_action(cx.listener(Self::on_select_left))
            .on_action(cx.listener(Self::on_select_right))
            .on_action(cx.listener(Self::on_word_select_left))
            .on_action(cx.listener(Self::on_word_select_right))
            .on_action(cx.listener(Self::on_select_home))
            .on_action(cx.listener(Self::on_select_end))
            .on_action(cx.listener(Self::on_select_all))
            .on_action(cx.listener(Self::on_copy))
            .on_action(cx.listener(Self::on_cut))
            .on_action(cx.listener(Self::on_paste))
            .on_action(cx.listener(Self::on_exit_code_block))
            .on_key_down(cx.listener(Self::on_block_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .w_full()
            .min_w(px(0.0))
            .flex_shrink_0()
            .min_h(px(dimensions.block_min_height))
            .py(px(dimensions.block_padding_y))
            .pl(px(padding_left))
            .pr(px(padding_right))
            .cursor(cursor_style);

        if source_mode {
            base
        } else {
            base.on_action(cx.listener(Self::on_indent_block))
                .on_action(cx.listener(Self::on_outdent_block))
                .on_action(cx.listener(Self::on_bold_selection))
                .on_action(cx.listener(Self::on_italic_selection))
                .on_action(cx.listener(Self::on_underline_selection))
                .on_action(cx.listener(Self::on_code_selection))
        }
    }
}

impl Focusable for Block {
    /// Returns the focus handle used by this block's render shell.
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// The render method builds the full element tree for a block:
/// - Common wrapper: key_context, track_focus, action handlers, mouse events.
/// - Kind-specific styling: headings get size/weight, the top two also get
///   borders, and list items get a marker beside their content.
/// - The [`BlockTextElement`] handles text layout, selection, and cursor.
impl Render for Block {
    /// Builds the block-kind-specific element tree and interaction shell.
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus_handle.is_focused(window);
        let code_language_focused = self.code_language_focus_handle.is_focused(window);
        // The caret blink repaints the whole window ~30x/second, so it must not
        // run for a window the user is not looking at: an inactive window would
        // otherwise keep re-laying-out its document forever in the background.
        let blink_active = (focused || code_language_focused) && window.is_window_active();
        let input_active = focused || code_language_focused;
        if self.sync_image_focus_state(focused) {
            cx.notify();
        }
        let edit_tables_as_markdown = crate::config::EditorSettings::edit_tables_as_markdown(cx);
        let table_focus_active = self.table_focus_active(window, cx);
        if self.sync_table_markdown_focus_state(table_focus_active, edit_tables_as_markdown) {
            cx.notify();
        }

        let showing_rendered_image = self.showing_rendered_image();
        // Inline math stays in the projected view while focused (its `$...$`
        // source shows as editable text), so links and other styling in the same
        // block keep their attributes instead of collapsing to raw Markdown, the
        // same way script spans already behave. This focus reveal is opt-in via
        // `reveal_source_on_focus` (default off): a focused block stays rendered
        // unless the user enables the preference.
        // Both the focus reveal and the settled-selection reveal are opt-in
        // through `reveal_source_on_focus`, so a stale `editor_selection_settled`
        // flag can never reveal delimiters on its own.
        let reveal_source_on_focus = crate::config::EditorSettings::reveal_source_on_focus(cx);
        let reveal_for_selection = self.editor_selection_settled && reveal_source_on_focus;
        self.sync_inline_projection_for_focus(
            ((focused && reveal_source_on_focus) || reveal_for_selection)
                && !showing_rendered_image,
        );

        if blink_active && self.cursor_blink_task.is_none() {
            self.start_cursor_blink(cx);
        } else if !blink_active && self.cursor_blink_task.is_some() {
            self.cursor_blink_task = None;
        }
        if !input_active {
            self.reset_code_language_input_layout();
        }

        let block_id = ElementId::Name(format!("block-{}", self.record.id).into());
        let is_placeholder =
            focused && self.display_text().is_empty() && self.marked_range.is_none();

        let theme = cx.global::<ThemeManager>().current_arc();
        let strings = cx.global::<I18nManager>().strings_arc();
        let c = &theme.colors;
        let d = &theme.dimensions;
        let t = &theme.typography;
        let depth_padding = d.block_padding_x + d.nested_block_indent * self.render_depth as f32;

        if self.is_table_cell() {
            let is_header = self
                .table_cell_position()
                .map(|position| position.is_header())
                .unwrap_or(false);
            // The header row is only styled distinctly (shaded background, medium
            // weight) when the show-table-headers preference is enabled.
            let style_as_header =
                is_header && crate::config::EditorSettings::show_table_headers(cx);
            let highlight = self.table_axis_highlight;
            let base_bg = if style_as_header {
                c.table_header_bg
            } else {
                c.table_cell_bg
            };
            let bg = match highlight {
                TableAxisHighlight::None => base_bg,
                TableAxisHighlight::Preview => c.table_axis_preview_bg,
                TableAxisHighlight::Selected => c.table_axis_selected_bg,
            };
            let border_color = if focused {
                c.table_cell_active_outline
            } else {
                match highlight {
                    TableAxisHighlight::None => c.table_border,
                    TableAxisHighlight::Preview => c.table_axis_preview_bg,
                    TableAxisHighlight::Selected => c.table_axis_selected_bg,
                }
            };
            let cell_base = self
                .render_shell(
                    block_id,
                    false,
                    if showing_rendered_image {
                        CursorStyle::PointingHand
                    } else {
                        CursorStyle::IBeam
                    },
                    0.0,
                    0.0,
                    d,
                    cx,
                )
                .w_full()
                .h_full()
                .min_h(px(d.table_cell_min_height))
                .px(px(d.table_cell_padding_x))
                .py(px(d.table_cell_padding_y))
                .rounded(px(2.0))
                .border(px(1.0))
                .border_color(border_color)
                .bg(bg)
                .text_size(px(t.text_size))
                .text_color(c.text_default)
                .line_height(rems(t.text_line_height));

            let cell_base = if style_as_header {
                cell_base.font_weight(FontWeight::MEDIUM)
            } else {
                cell_base
            };

            if showing_rendered_image && let Some(runtime) = self.image_runtime() {
                // The cell's own content width (column share minus padding and
                // border) is not reliably knowable at render time, so the image
                // is bounded parent-relative: it is clamped to the cell content
                // box, keeps its natural aspect ratio under the height ceiling,
                // never upscales a small image, and can never be emitted with a
                // definite width from the whole-table budget.
                return cell_base
                    .child(self.render_image_content(
                        cx,
                        false,
                        &runtime,
                        Length::Definite(relative(1.0)),
                        table_cell_image_width_strategy(),
                        px(d.image_cell_max_height),
                        px(d.image_cell_placeholder_height),
                        &theme,
                        &strings,
                    ))
                    .into_any_element();
            }

            if !focused
                && let Some(inline_images) = self.render_table_cell_inline_images(
                    &theme,
                    &strings,
                    if style_as_header {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    },
                    cx,
                )
            {
                return cell_base.child(inline_images).into_any_element();
            }

            return cell_base
                .child(self.render_text_or_mixed_inline_visuals(
                    &theme,
                    focused,
                    is_placeholder,
                    None,
                    None,
                    c.text_default,
                    t.text_size,
                    if style_as_header {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    },
                    cx,
                ))
                .into_any_element();
        }

        // Source-mode rendering: raw text with no formatting. Widget blocks
        // (HTML, math, mermaid) render their visual while unfocused and reveal
        // raw source while focused; math and mermaid honor the opt-in
        // `reveal_source_on_focus` setting (default off), while HTML keeps its
        // existing focus-reveals-raw behavior.
        if self.renders_raw_source_in_source_mode(focused, cx) {
            if blink_active && self.cursor_blink_task.is_none() {
                self.start_cursor_blink(cx);
            } else if !blink_active && self.cursor_blink_task.is_some() {
                self.cursor_blink_task = None;
            }
            let source_base = self
                .render_shell(
                    block_id.clone(),
                    true,
                    CursorStyle::IBeam,
                    d.block_padding_x,
                    d.block_padding_x,
                    d,
                    cx,
                )
                .text_size(px(t.text_size))
                .text_color(c.text_default)
                .line_height(rems(t.text_line_height));

            let source_base = if self.kind() == BlockKind::Comment {
                source_base.bg(c.comment_bg).rounded_sm()
            } else if focused {
                source_base.bg(c.source_mode_block_bg).rounded_sm()
            } else {
                source_base
            };

            return source_base
                .child(BlockTextElement::new(cx.entity(), is_placeholder))
                .into_any_element();
        }

        let focused_base = self.render_shell(
            block_id.clone(),
            false,
            if showing_rendered_image {
                CursorStyle::PointingHand
            } else {
                CursorStyle::IBeam
            },
            if self.kind().is_separator() {
                depth_padding + d.separator_inset_x
            } else {
                depth_padding
            },
            if self.kind().is_separator() {
                d.block_padding_x + d.separator_inset_x
            } else {
                d.block_padding_x
            },
            d,
            cx,
        );

        // A rendered standalone paragraph image is built here but not returned
        // early: it flows through the same shared tail (`wrap_with_quote_guides`)
        // as every other block kind, so quote-guide insets apply to it too.
        let rendered_paragraph_image =
            if showing_rendered_image && self.kind() == BlockKind::Paragraph {
                let viewport_width = f32::from(window.viewport_size().width.max(px(1.0)));
                let budget = if self.media_expanded {
                    viewport_width
                } else {
                    document_image_width_budget(self, viewport_width, d)
                };
                let max_width = px(budget);
                self.image_runtime().map(|runtime| {
                    self.render_image_content(
                        cx,
                        true,
                        &runtime,
                        max_width.into(),
                        ImageWidthStrategy::DefiniteColumn(f32::from(max_width)),
                        px(d.image_root_max_height),
                        px(d.image_root_placeholder_height),
                        &theme,
                        &strings,
                    )
                    .into_any_element()
                })
            } else {
                None
            };

        let content = match self.kind() {
            BlockKind::Separator => {
                let mut separator_row = focused_base.py(px(d.separator_margin_y));
                if self.cross_block_selection_active {
                    // Separators own no text quads, so while a cross-block
                    // selection spans them the row paints the selection band
                    // itself to keep the highlight visually continuous.
                    let band = theme.text_selection_color(theme.colors.editor_background, c.text_default);
                    separator_row = separator_row.bg(band);
                }
                separator_row
                    .child(
                        div()
                            .w_full()
                            .h(px(d.separator_thickness))
                            .bg(c.separator_color)
                            .rounded(px(999.0)),
                    )
                    .into_any_element()
            }
            BlockKind::Heading { level: 1 } => focused_base
                .text_size(px(t.h1_size))
                .font_weight(t.h1_weight.to_font_weight())
                .text_color(c.text_h1)
                .pb(px(d.h1_padding_bottom))
                .mb(px(d.h1_margin_bottom))
                .border_b(px(d.h1_border_width))
                .border_color(c.border_h1)
                .child(self.render_text_or_mixed_inline_visuals(
                    &theme,
                    focused,
                    is_placeholder,
                    None,
                    None,
                    c.text_h1,
                    t.h1_size,
                    t.h1_weight.to_font_weight(),
                    cx,
                ))
                .into_any_element(),
            BlockKind::Heading { level: 2 } => focused_base
                .text_size(px(t.h2_size))
                .font_weight(t.h2_weight.to_font_weight())
                .text_color(c.text_h2)
                .pb(px(d.h1_padding_bottom))
                .mb(px(d.h1_margin_bottom))
                .border_b(px(d.h1_border_width))
                .border_color(c.border_h2)
                .child(self.render_text_or_mixed_inline_visuals(
                    &theme,
                    focused,
                    is_placeholder,
                    None,
                    None,
                    c.text_h2,
                    t.h2_size,
                    t.h2_weight.to_font_weight(),
                    cx,
                ))
                .into_any_element(),
            BlockKind::Heading { level: 3 } => focused_base
                .text_size(px(t.h3_size))
                .font_weight(t.h3_weight.to_font_weight())
                .text_color(c.text_h3)
                .child(self.render_text_or_mixed_inline_visuals(
                    &theme,
                    focused,
                    is_placeholder,
                    None,
                    None,
                    c.text_h3,
                    t.h3_size,
                    t.h3_weight.to_font_weight(),
                    cx,
                ))
                .into_any_element(),
            BlockKind::Heading { level: 4 } => focused_base
                .text_size(px(t.h4_size))
                .font_weight(t.h4_weight.to_font_weight())
                .text_color(c.text_h4)
                .child(self.render_text_or_mixed_inline_visuals(
                    &theme,
                    focused,
                    is_placeholder,
                    None,
                    None,
                    c.text_h4,
                    t.h4_size,
                    t.h4_weight.to_font_weight(),
                    cx,
                ))
                .into_any_element(),
            BlockKind::Heading { level: 5 } => focused_base
                .text_size(px(t.h5_size))
                .font_weight(t.h5_weight.to_font_weight())
                .text_color(c.text_h5)
                .child(self.render_text_or_mixed_inline_visuals(
                    &theme,
                    focused,
                    is_placeholder,
                    None,
                    None,
                    c.text_h5,
                    t.h5_size,
                    t.h5_weight.to_font_weight(),
                    cx,
                ))
                .into_any_element(),
            BlockKind::Heading { level: 6 } => focused_base
                .text_size(px(t.h6_size))
                .font_weight(t.h6_weight.to_font_weight())
                .text_color(c.text_h6)
                .child(self.render_text_or_mixed_inline_visuals(
                    &theme,
                    focused,
                    is_placeholder,
                    None,
                    None,
                    c.text_h6,
                    t.h6_size,
                    t.h6_weight.to_font_weight(),
                    cx,
                ))
                .into_any_element(),
            BlockKind::BulletedListItem => focused_base
                .text_size(px(t.text_size))
                .text_color(c.text_default)
                .line_height(rems(t.text_line_height))
                .w_full()
                .flex()
                .flex_row()
                .items_start()
                .gap(px(d.list_marker_gap))
                .children([
                    div()
                        .min_w(px(d.list_marker_width))
                        .child(SharedString::new(bulleted_list_marker(self.render_depth))),
                    if showing_rendered_image {
                        let viewport_width = f32::from(window.viewport_size().width.max(px(1.0)));
                        let budget = if self.media_expanded {
                            viewport_width
                        } else {
                            document_image_width_budget(self, viewport_width, d)
                        };
                        let max_width = px(budget);
                        if let Some(runtime) = self.image_runtime() {
                            div().flex_grow(1.0).child(self.render_image_content(
                                cx,
                                true,
                                &runtime,
                                max_width.into(),
                                ImageWidthStrategy::DefiniteColumn(f32::from(max_width)),
                                px(d.image_root_max_height),
                                px(d.image_root_placeholder_height),
                                &theme,
                                &strings,
                            ))
                        } else {
                            div().min_w(px(0.0)).flex_grow(1.0).child(
                                self.render_text_or_mixed_inline_visuals(
                                    &theme,
                                    focused,
                                    is_placeholder,
                                    None,
                                    None,
                                    c.text_default,
                                    t.text_size,
                                    FontWeight::NORMAL,
                                    cx,
                                ),
                            )
                        }
                    } else {
                        div().min_w(px(0.0)).flex_grow(1.0).child(
                            self.render_text_or_mixed_inline_visuals(
                                &theme,
                                focused,
                                is_placeholder,
                                None,
                                None,
                                c.text_default,
                                t.text_size,
                                FontWeight::NORMAL,
                                cx,
                            ),
                        )
                    },
                ])
                .into_any_element(),
            BlockKind::TaskListItem { checked } => {
                let marker_width = d.list_marker_width.max(d.task_checkbox_size);
                let first_line_height = t.text_size * t.text_line_height;
                focused_base
                    .text_size(px(t.text_size))
                    .text_color(c.text_default)
                    .line_height(rems(t.text_line_height))
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(d.list_marker_gap))
                    .children([
                        div()
                            .min_w(px(marker_width))
                            .h(px(first_line_height))
                            .flex()
                            .items_center()
                            .child(
                                div()
                                    .size(px(d.task_checkbox_size))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(d.task_checkbox_radius))
                                    .border(px(d.task_checkbox_border_width))
                                    .border_color(c.task_checkbox_border)
                                    .bg(if checked {
                                        c.task_checkbox_checked_bg
                                    } else {
                                        c.task_checkbox_bg
                                    })
                                    .text_size(px(d.task_checkbox_check_size))
                                    .text_color(c.task_checkbox_check)
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(Self::on_task_checkbox_mouse_down),
                                    )
                                    .on_mouse_up(
                                        MouseButton::Left,
                                        cx.listener(Self::on_task_checkbox_mouse_up),
                                    )
                                    .child(if checked {
                                        SharedString::new(TASK_CHECKMARK)
                                    } else {
                                        SharedString::new("")
                                    }),
                            ),
                        if showing_rendered_image {
                            let viewport_width =
                                f32::from(window.viewport_size().width.max(px(1.0)));
                            let budget = if self.media_expanded {
                                viewport_width
                            } else {
                                document_image_width_budget(self, viewport_width, d)
                            };
                            let max_width = px(budget);
                            if let Some(runtime) = self.image_runtime() {
                                div().flex_grow(1.0).child(self.render_image_content(
                                    cx,
                                    true,
                                    &runtime,
                                    max_width.into(),
                                    ImageWidthStrategy::DefiniteColumn(f32::from(max_width)),
                                    px(d.image_root_max_height),
                                    px(d.image_root_placeholder_height),
                                    &theme,
                                    &strings,
                                ))
                            } else {
                                div().min_w(px(0.0)).flex_grow(1.0).child(
                                    self.render_text_or_mixed_inline_visuals(
                                        &theme,
                                        focused,
                                        is_placeholder,
                                        None,
                                        None,
                                        c.text_default,
                                        t.text_size,
                                        FontWeight::NORMAL,
                                        cx,
                                    ),
                                )
                            }
                        } else {
                            div().min_w(px(0.0)).flex_grow(1.0).child(
                                self.render_text_or_mixed_inline_visuals(
                                    &theme,
                                    focused,
                                    is_placeholder,
                                    None,
                                    None,
                                    c.text_default,
                                    t.text_size,
                                    FontWeight::NORMAL,
                                    cx,
                                ),
                            )
                        },
                    ])
                    .into_any_element()
            }
            BlockKind::NumberedListItem => focused_base
                .text_size(px(t.text_size))
                .text_color(c.text_default)
                .line_height(rems(t.text_line_height))
                .w_full()
                .flex()
                .flex_row()
                .items_start()
                .gap(px(d.list_marker_gap))
                .children([
                    div()
                        .min_w(px(d.ordered_list_marker_width))
                        .child(SharedString::from(numbered_list_marker(
                            self.render_depth,
                            self.list_ordinal.unwrap_or(1),
                        ))),
                    if showing_rendered_image {
                        let viewport_width = f32::from(window.viewport_size().width.max(px(1.0)));
                        let budget = if self.media_expanded {
                            viewport_width
                        } else {
                            document_image_width_budget(self, viewport_width, d)
                        };
                        let max_width = px(budget);
                        if let Some(runtime) = self.image_runtime() {
                            div().flex_grow(1.0).child(self.render_image_content(
                                cx,
                                true,
                                &runtime,
                                max_width.into(),
                                ImageWidthStrategy::DefiniteColumn(f32::from(max_width)),
                                px(d.image_root_max_height),
                                px(d.image_root_placeholder_height),
                                &theme,
                                &strings,
                            ))
                        } else {
                            div().min_w(px(0.0)).flex_grow(1.0).child(
                                self.render_text_or_mixed_inline_visuals(
                                    &theme,
                                    focused,
                                    is_placeholder,
                                    None,
                                    None,
                                    c.text_default,
                                    t.text_size,
                                    FontWeight::NORMAL,
                                    cx,
                                ),
                            )
                        }
                    } else {
                        div().min_w(px(0.0)).flex_grow(1.0).child(
                            self.render_text_or_mixed_inline_visuals(
                                &theme,
                                focused,
                                is_placeholder,
                                None,
                                None,
                                c.text_default,
                                t.text_size,
                                FontWeight::NORMAL,
                                cx,
                            ),
                        )
                    },
                ])
                .into_any_element(),
            BlockKind::Quote => focused_base
                .text_size(px(t.text_size))
                .text_color(c.text_quote)
                .line_height(rems(t.text_line_height))
                .child(self.render_text_or_mixed_inline_visuals(
                    &theme,
                    focused,
                    is_placeholder,
                    None,
                    None,
                    c.text_quote,
                    t.text_size,
                    FontWeight::NORMAL,
                    cx,
                ))
                .into_any_element(),
            BlockKind::Callout(variant) => {
                let (accent, _) = callout_accent_and_background(variant, &theme);
                let title_is_empty = self.record.title.visible_text().is_empty();
                let show_static_default_label = title_is_empty && !focused;
                let header_label = SharedString::from(variant.label());
                let header_text = if show_static_default_label {
                    div()
                        .text_size(px(t.text_size))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(accent)
                        .child(header_label.clone())
                        .into_any_element()
                } else {
                    div()
                        .min_w(px(0.0))
                        .flex_grow(1.0)
                        .text_size(px(t.text_size))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(accent)
                        .child(self.render_text_or_mixed_inline_visuals(
                            &theme,
                            focused,
                            is_placeholder,
                            Some(header_label),
                            Some(accent),
                            accent,
                            t.text_size,
                            FontWeight::SEMIBOLD,
                            cx,
                        ))
                        .into_any_element()
                };

                focused_base
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(d.callout_header_gap))
                    .child(
                        div()
                            .text_size(px(t.text_size))
                            .font_weight(FontWeight::BOLD)
                            .text_color(accent)
                            .child(variant.icon()),
                    )
                    .child(header_text)
                    .into_any_element()
            }
            BlockKind::FootnoteDefinition => {
                let ordinal = self.footnote_definition_ordinal();
                let badge = ordinal
                    .map(|ordinal| ordinal.to_string())
                    .unwrap_or_else(|| "?".to_string());
                let badge_text_size = px((t.code_size - 1.0).max(10.0));
                let header = focused_base
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(d.list_marker_gap))
                    .text_size(px(t.code_size))
                    .text_color(c.text_quote)
                    .child(
                        div()
                            .px(px(d.footnote_badge_padding_x))
                            .py(px(d.footnote_badge_padding_y))
                            .rounded(px(999.0))
                            .bg(c.footnote_badge_bg)
                            .text_size(badge_text_size)
                            .text_color(c.footnote_badge_text)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(SharedString::from(badge)),
                    )
                    .child(
                        div()
                            .min_w(px(0.0))
                            .flex_grow(1.0)
                            .text_color(c.text_quote)
                            .child(self.render_text_or_mixed_inline_visuals(
                                &theme,
                                focused,
                                is_placeholder,
                                None,
                                None,
                                c.text_quote,
                                t.code_size,
                                FontWeight::NORMAL,
                                cx,
                            )),
                    );

                if self.footnote_definition_has_backref() {
                    header
                        .child(
                            div()
                                .text_color(c.footnote_backref)
                                .hover(|this| this.text_color(c.text_link))
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(Self::on_footnote_backref_mouse_down),
                                )
                                .on_mouse_up(
                                    MouseButton::Left,
                                    cx.listener(Self::on_footnote_backref_mouse_up),
                                )
                                .child("\u{21A9}"),
                        )
                        .into_any_element()
                } else {
                    header.into_any_element()
                }
            }
            BlockKind::CodeBlock { .. } => {
                let show_language_input = focused || code_language_focused;
                let language_placeholder =
                    SharedString::from(strings.code_language_placeholder.clone());
                let code_panel = focused_base
                    .bg(c.code_bg)
                    .rounded_sm()
                    .pl(px(d.code_block_padding_x))
                    .pr(px(d.code_block_padding_x))
                    .py(px(d.code_block_padding_y))
                    .text_size(px(t.code_size))
                    .text_color(c.code_text)
                    .line_height(rems(t.text_line_height))
                    .child(
                        div()
                            .font(FontSettings::code_font(cx))
                            .min_w(px(0.0))
                            .w_full()
                            .child(BlockTextElement::new(cx.entity(), is_placeholder)),
                    );

                // Hover-revealed copy button for the fenced code content.
                // Rendered while the pointer hovers the block OR the button
                // itself (the two flags are OR-ed because the button sits on
                // top of the block and blocks the container's hover hitbox);
                // positioned at the top-right and blocking mouse (except
                // scroll) so it never interferes with text selection in the
                // panel behind it while staying steady under the pointer.
                let copy_button = if self.code_block_hovered || self.code_block_button_hovered {
                    Some(
                        div()
                            .id(ElementId::Name(
                                format!("code-copy-{}", self.record.id).into(),
                            ))
                            .absolute()
                            .top(px(6.0))
                            .right(px(6.0))
                            .size(px(24.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(hsla(0.0, 0.0, 0.0, 0.0))
                            .hover(|this| this.bg(c.table_append_button_hover))
                            .cursor_pointer()
                            .block_mouse_except_scroll()
                            .on_hover(cx.listener(Self::on_code_block_button_hover))
                            .on_click(cx.listener(Self::on_copy_code_block))
                            .child(
                                svg()
                                    .path("icon/copy.svg")
                                    .size(px(14.0))
                                    .text_color(c.code_text)
                                    .into_any_element(),
                            ),
                    )
                } else {
                    None
                };

                // Short "copied!" toast shown next to the copy button after a
                // successful copy. Gated on `code_block_copied` (not hover) so
                // it persists for its ~1.5s duration even if the pointer moves
                // away. Positioned to the LEFT of the 24x24 button (right:36
                // leaves a 6px gap between the toast and the button).
                let copied_toast = if self.code_block_copied {
                    Some(
                        div()
                            .id(ElementId::Name(
                                format!("code-copied-toast-{}", self.record.id).into(),
                            ))
                            .absolute()
                            .top(px(6.0))
                            .right(px(36.0))
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .bg(c.dialog_surface)
                            .text_size(px(11.0))
                            .text_color(c.code_text)
                            .child(SharedString::from("copied!")),
                    )
                } else {
                    None
                };

                if show_language_input {
                    let input_height = d.code_language_input_height
                        + d.code_language_input_padding_y * 2.0
                        + d.code_language_input_border_width * 2.0;
                    let entity = cx.entity();
                    let mut container = div()
                        .id(ElementId::Name(
                            format!("code-block-wrap-{}", self.record.id).into(),
                        ))
                        .w_full()
                        .relative()
                        .pb(px(input_height + d.code_language_input_gap))
                        .child(code_panel)
                        .child(
                            div()
                                .absolute()
                                .right(px(d.code_language_input_gap))
                                .bottom(px(0.0))
                                .occlude()
                                .key_context(BLOCK_EDITOR_CONTEXT)
                                .track_focus(&self.code_language_focus_handle)
                                .on_action(cx.listener(Self::on_code_language_newline))
                                .on_action(cx.listener(Self::on_code_language_dismiss))
                                .on_action(cx.listener(Self::on_code_language_delete_back))
                                .on_action(cx.listener(Self::on_code_language_delete))
                                .on_action(cx.listener(Self::on_code_language_focus_content))
                                .on_action(cx.listener(Self::on_code_language_focus_next))
                                .on_action(cx.listener(Self::on_code_language_move_left))
                                .on_action(cx.listener(Self::on_code_language_move_right))
                                .on_action(cx.listener(Self::on_code_language_home))
                                .on_action(cx.listener(Self::on_code_language_end))
                                .on_action(cx.listener(Self::on_code_language_select_left))
                                .on_action(cx.listener(Self::on_code_language_select_right))
                                .on_action(cx.listener(Self::on_code_language_select_all))
                                .on_action(cx.listener(Self::on_code_language_copy))
                                .on_action(cx.listener(Self::on_code_language_cut))
                                .on_action(cx.listener(Self::on_code_language_paste))
                                .on_action(cx.listener(Self::on_code_language_indent))
                                .on_action(cx.listener(Self::on_code_language_outdent))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(Self::on_code_language_mouse_down),
                                )
                                .on_mouse_up(
                                    MouseButton::Left,
                                    cx.listener(Self::on_code_language_mouse_up),
                                )
                                .on_mouse_up_out(
                                    MouseButton::Left,
                                    cx.listener(Self::on_code_language_mouse_up_out),
                                )
                                .on_mouse_move(cx.listener(Self::on_code_language_mouse_move))
                                .w(px(d.code_language_input_width))
                                .px(px(d.code_language_input_padding_x))
                                .py(px(d.code_language_input_padding_y))
                                .rounded(px(d.code_language_input_radius))
                                .border(px(d.code_language_input_border_width))
                                .border_color(c.code_language_input_border)
                                .bg(c.code_language_input_bg)
                                .font(FontSettings::code_font(cx))
                                .text_size(px((t.code_size - 1.0).max(10.0)))
                                .text_color(c.code_language_input_text)
                                .cursor(CursorStyle::IBeam)
                                .child(CodeLanguageInputElement::new(
                                    cx.entity(),
                                    language_placeholder,
                                )),
                        );
                    if let Some(btn) = copy_button {
                        container = container.child(btn);
                    }
                    if let Some(toast) = copied_toast {
                        container = container.child(toast);
                    }
                    container = container.on_hover(move |hovered, window, app| {
                        let _ = entity.update(app, |block, cx| {
                            block.on_code_block_hover(hovered, window, cx);
                        });
                    });
                    container.into_any_element()
                } else {
                    let entity = cx.entity();
                    let mut container = div()
                        .id(ElementId::Name(
                            format!("code-block-wrap-{}", self.record.id).into(),
                        ))
                        .w_full()
                        .relative()
                        .child(code_panel);
                    if let Some(btn) = copy_button {
                        container = container.child(btn);
                    }
                    if let Some(toast) = copied_toast {
                        container = container.child(toast);
                    }
                    container = container.on_hover(move |hovered, window, app| {
                        let _ = entity.update(app, |block, cx| {
                            block.on_code_block_hover(hovered, window, cx);
                        });
                    });
                    container.into_any_element()
                }
            }
            BlockKind::Table => {
                // Opt-in `edit_tables_as_markdown` preference: while raw-edit
                // mode is active (see `sync_table_markdown_focus_state`),
                // show the table's Markdown as plain editable text instead of
                // the native grid, exactly like `MathBlock`/`MermaidBlock`.
                if self.is_table_markdown_editing() {
                    return focused_base
                        .w_full()
                        .child(BlockTextElement::new(cx.entity(), is_placeholder))
                        .into_any_element();
                }

                let Some(runtime) = self.table_runtime.clone() else {
                    return focused_base
                        .text_size(px(t.text_size))
                        .text_color(c.text_default)
                        .line_height(rems(t.text_line_height))
                        .child(self.render_text_or_mixed_inline_visuals(
                            &theme,
                            focused,
                            is_placeholder,
                            None,
                            None,
                            c.text_default,
                            t.text_size,
                            FontWeight::NORMAL,
                            cx,
                        ))
                        .into_any_element();
                };

                let viewport_width = f32::from(window.viewport_size().width.max(px(1.0)));
                let table_width = effective_table_width(self, viewport_width, d);
                let column_layout = self
                    .record
                    .table
                    .as_ref()
                    .map(|table| {
                        TableColumnLayout::measure(
                            table,
                            table_width,
                            window,
                            &theme,
                            &FontSettings::code_font(cx),
                        )
                    })
                    .unwrap_or_else(|| TableColumnLayout::equal(runtime.header.len()));
                let preview_marker = self.table_axis_preview;
                let selected_marker = self.table_axis_selection;
                let body_row_count = runtime.rows.len();
                let append_extent = px(d.table_append_button_extent);
                let append_inset = px(d.table_append_button_inset);
                let activation_band = px(d.table_append_activation_band);
                // Reserve a fixed gutter above the header row and a fixed footer
                // below the last row, so the column highlight and the row append
                // control appear without shifting the table or following content.
                let column_append_top = activation_band + activation_band;
                let column_control_visible = self.table_append_column_hovered;
                let row_control_visible = self.table_append_row_hovered;
                let right_gutter = if column_control_visible {
                    append_extent + append_inset
                } else {
                    px(0.0)
                };
                let bottom_gutter = append_extent + append_inset;
                let weak_table_block = cx.entity().downgrade();

                let header_cells = runtime.header;
                // The column axis handle lives in its own reserved row above the
                // header rather than overlapping the header cells, so hovering or
                // right-clicking it never falls through to a cell (which would
                // flip the table into raw Markdown under edit_tables_as_markdown).
                let column_axis_row = div()
                    .w_full()
                    .h(activation_band)
                    .flex()
                    .gap(px(0.0))
                    .children(header_cells.iter().enumerate().map(|(column, _cell)| {
                        let hover_block = weak_table_block.clone();
                        let select_block = weak_table_block.clone();
                        let menu_block = weak_table_block.clone();
                        let marker = crate::components::TableAxisMarker {
                            kind: TableAxisKind::Column,
                            index: column,
                        };
                        let band_bg = if selected_marker == Some(marker) {
                            c.table_axis_selected_bg
                        } else if preview_marker == Some(marker) {
                            c.table_axis_preview_bg
                        } else {
                            hsla(0.0, 0.0, 0.0, 0.0)
                        };
                        div()
                            .relative()
                            .flex_none()
                            .flex_basis(relative(column_layout.fraction(column)))
                            .w(relative(column_layout.fraction(column)))
                            .h_full()
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .id(ElementId::Name(
                                        format!(
                                            "table-column-axis-band-{}-{}",
                                            self.record.id, column
                                        )
                                        .into(),
                                    ))
                                    .w_full()
                                    .h_full()
                                    .rounded(px(6.0))
                                    .bg(band_bg)
                                    .cursor_pointer()
                                    .on_hover(move |hovered, _window, cx| {
                                        let _ = hover_block.update(cx, |_block, cx| {
                                            cx.emit(BlockEvent::RequestTableAxisPreview {
                                                kind: TableAxisKind::Column,
                                                index: column,
                                                hovered: *hovered,
                                            });
                                        });
                                    })
                                    .on_mouse_down(MouseButton::Left, move |_event, _window, cx| {
                                        let _ = select_block.update(cx, |_block, cx| {
                                            cx.stop_propagation();
                                            cx.emit(BlockEvent::RequestSelectTableAxis {
                                                kind: TableAxisKind::Column,
                                                index: column,
                                            });
                                        });
                                    })
                                    .on_mouse_down(MouseButton::Right, move |event, _window, cx| {
                                        let _ = menu_block.update(cx, |_block, cx| {
                                            cx.stop_propagation();
                                            cx.emit(BlockEvent::RequestOpenTableAxisMenu {
                                                kind: TableAxisKind::Column,
                                                index: column,
                                                position: event.position,
                                            });
                                        });
                                    })
                                    .block_mouse_except_scroll(),
                            )
                    }));

                let header_hover_block = weak_table_block.clone();
                let header_select_block = weak_table_block.clone();
                let header_menu_block = weak_table_block.clone();
                // The header is visual row 0; its handle uses a more opaque
                // version of the body-row color to signal its distinct role.
                let header_marker = crate::components::TableAxisMarker {
                    kind: TableAxisKind::Row,
                    index: 0,
                };
                let header_band_bg = if selected_marker == Some(header_marker) {
                    header_axis_emphasis(c.table_axis_selected_bg)
                } else if preview_marker == Some(header_marker) {
                    header_axis_emphasis(c.table_axis_preview_bg)
                } else {
                    hsla(0.0, 0.0, 0.0, 0.0)
                };
                let header_row = div()
                    .relative()
                    .w_full()
                    .flex()
                    .gap(px(0.0))
                    .child(
                        // Left-edge band mirrors the body rows so the header row
                        // can be hovered, selected, and right-clicked just like
                        // them, with the Header Row toggle added to its menu.
                        div()
                            .id(ElementId::Name(
                                format!("table-header-axis-band-{}", self.record.id).into(),
                            ))
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(-activation_band)
                            .w(activation_band)
                            .rounded(px(6.0))
                            .bg(header_band_bg)
                            .cursor_pointer()
                            .on_hover(move |hovered, _window, cx| {
                                let _ = header_hover_block.update(cx, |_block, cx| {
                                    cx.emit(BlockEvent::RequestTableAxisPreview {
                                        kind: TableAxisKind::Row,
                                        index: 0,
                                        hovered: *hovered,
                                    });
                                });
                            })
                            .on_mouse_down(MouseButton::Left, move |_event, _window, cx| {
                                let _ = header_select_block.update(cx, |_block, cx| {
                                    cx.stop_propagation();
                                    cx.emit(BlockEvent::RequestSelectTableAxis {
                                        kind: TableAxisKind::Row,
                                        index: 0,
                                    });
                                });
                            })
                            .on_mouse_down(MouseButton::Right, move |event, _window, cx| {
                                let _ = header_menu_block.update(cx, |_block, cx| {
                                    cx.stop_propagation();
                                    cx.emit(BlockEvent::RequestOpenTableAxisMenu {
                                        kind: TableAxisKind::Row,
                                        index: 0,
                                        position: event.position,
                                    });
                                });
                            })
                            .block_mouse_except_scroll(),
                    )
                    .children(header_cells.into_iter().enumerate().map(|(column, cell)| {
                        let hover_block = weak_table_block.clone();
                        let select_block = weak_table_block.clone();
                        let menu_block = weak_table_block.clone();
                        div()
                            .relative()
                            .flex_none()
                            .flex_basis(relative(column_layout.fraction(column)))
                            .w(relative(column_layout.fraction(column)))
                            .h_full()
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .id(ElementId::Name(
                                        format!(
                                            "table-column-axis-activation-{}-{}",
                                            self.record.id, column
                                        )
                                        .into(),
                                    ))
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .right_0()
                                    .h(activation_band)
                                    .cursor_pointer()
                                    .on_hover(move |hovered, _window, cx| {
                                        let _ = hover_block.update(cx, |_block, cx| {
                                            cx.emit(BlockEvent::RequestTableAxisPreview {
                                                kind: TableAxisKind::Column,
                                                index: column,
                                                hovered: *hovered,
                                            });
                                        });
                                    })
                                    .on_mouse_down(MouseButton::Left, move |_event, _window, cx| {
                                        let _ = select_block.update(cx, |_block, cx| {
                                            cx.stop_propagation();
                                            cx.emit(BlockEvent::RequestSelectTableAxis {
                                                kind: TableAxisKind::Column,
                                                index: column,
                                            });
                                        });
                                    })
                                    .on_mouse_down(MouseButton::Right, move |event, _window, cx| {
                                        let _ = menu_block.update(cx, |_block, cx| {
                                            cx.stop_propagation();
                                            cx.emit(BlockEvent::RequestOpenTableAxisMenu {
                                                kind: TableAxisKind::Column,
                                                index: column,
                                                position: event.position,
                                            });
                                        });
                                    })
                                    .block_mouse_except_scroll(),
                            )
                            .child(cell)
                    }));

                let body_rows =
                    runtime
                        .rows
                        .into_iter()
                        .enumerate()
                        .map(|(body_row_index, row)| {
                            let hover_block = weak_table_block.clone();
                            let select_block = weak_table_block.clone();
                            let menu_block = weak_table_block.clone();
                            // Row selections are addressed by visual index, where
                            // the header is `0` and body rows follow at `1..`.
                            let visual_row = body_row_index + 1;
                            let marker = crate::components::TableAxisMarker {
                                kind: TableAxisKind::Row,
                                index: visual_row,
                            };
                            let band_bg = if selected_marker == Some(marker) {
                                c.table_axis_selected_bg
                            } else if preview_marker == Some(marker) {
                                c.table_axis_preview_bg
                            } else {
                                hsla(0.0, 0.0, 0.0, 0.0)
                            };
                            div()
                                .relative()
                                .w_full()
                                .flex()
                                .gap(px(0.0))
                                .child(
                                    div()
                                        .id(ElementId::Name(
                                            format!(
                                                "table-row-axis-band-{}-{}",
                                                self.record.id, body_row_index
                                            )
                                            .into(),
                                        ))
                                        .absolute()
                                        .top_0()
                                        .bottom_0()
                                        .left(-activation_band)
                                        .w(activation_band)
                                        .rounded(px(6.0))
                                        .bg(band_bg)
                                        .cursor_pointer()
                                        .on_hover(move |hovered, _window, cx| {
                                            let _ = hover_block.update(cx, |_block, cx| {
                                                cx.emit(BlockEvent::RequestTableAxisPreview {
                                                    kind: TableAxisKind::Row,
                                                    index: visual_row,
                                                    hovered: *hovered,
                                                });
                                            });
                                        })
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            move |_event, _window, cx| {
                                                let _ = select_block.update(cx, |_block, cx| {
                                                    cx.stop_propagation();
                                                    cx.emit(BlockEvent::RequestSelectTableAxis {
                                                        kind: TableAxisKind::Row,
                                                        index: visual_row,
                                                    });
                                                });
                                            },
                                        )
                                        .on_mouse_down(
                                            MouseButton::Right,
                                            move |event, _window, cx| {
                                                let _ = menu_block.update(cx, |_block, cx| {
                                                    cx.stop_propagation();
                                                    cx.emit(BlockEvent::RequestOpenTableAxisMenu {
                                                        kind: TableAxisKind::Row,
                                                        index: visual_row,
                                                        position: event.position,
                                                    });
                                                });
                                            },
                                        )
                                        .block_mouse_except_scroll(),
                                )
                                .children(row.into_iter().enumerate().map(|(column, cell)| {
                                    div()
                                        .flex_none()
                                        .flex_basis(relative(column_layout.fraction(column)))
                                        .w(relative(column_layout.fraction(column)))
                                        .h_full()
                                        .min_w(px(0.0))
                                        .child(cell)
                                }))
                        });

                {
                    let mut rows = Vec::with_capacity(2 + body_row_count);
                    rows.push(column_axis_row.into_any_element());
                    rows.push(header_row.into_any_element());
                    rows.extend(body_rows.map(|row| row.into_any_element()));

                    let column_edge_band = div()
                        .id(ElementId::Name(
                            format!("table-append-column-edge-{}", self.record.id).into(),
                        ))
                        .absolute()
                        .top(column_append_top)
                        .bottom(bottom_gutter)
                        .right(right_gutter)
                        .w(activation_band)
                        .on_hover(cx.listener(Self::on_table_append_column_edge_hover));

                    let row_edge_band = div()
                        .id(ElementId::Name(
                            format!("table-append-row-edge-{}", self.record.id).into(),
                        ))
                        .absolute()
                        .left_0()
                        .right(right_gutter)
                        .bottom(bottom_gutter)
                        .h(activation_band)
                        .on_hover(cx.listener(Self::on_table_append_row_edge_hover));

                    let column_control = {
                        let base = div()
                            .id(ElementId::Name(
                                format!("table-append-column-zone-{}", self.record.id).into(),
                            ))
                            .absolute()
                            .top(column_append_top)
                            .bottom(bottom_gutter)
                            .right_0()
                            .w(right_gutter)
                            .on_hover(cx.listener(Self::on_table_append_column_zone_hover));

                        if column_control_visible {
                            base.child(
                                div()
                                    .id(ElementId::Name(
                                        format!("table-append-column-button-{}", self.record.id)
                                            .into(),
                                    ))
                                    .absolute()
                                    .top(append_inset)
                                    .bottom_0()
                                    .right_0()
                                    .w(append_extent)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(999.0))
                                    .bg(c.table_append_button_bg)
                                    .hover(|this| this.bg(c.table_append_button_hover))
                                    .cursor_pointer()
                                    .text_size(px(t.text_size))
                                    .text_color(c.table_append_button_text)
                                    .block_mouse_except_scroll()
                                    .on_hover(
                                        cx.listener(Self::on_table_append_column_button_hover),
                                    )
                                    .on_click(cx.listener(Self::on_append_table_column))
                                    .child("+"),
                            )
                        } else {
                            base
                        }
                    };

                    let row_control = {
                        let base = div()
                            .id(ElementId::Name(
                                format!("table-append-row-zone-{}", self.record.id).into(),
                            ))
                            .absolute()
                            .left_0()
                            .right(right_gutter)
                            .bottom_0()
                            .h(bottom_gutter)
                            .on_hover(cx.listener(Self::on_table_append_row_zone_hover));

                        if row_control_visible {
                            base.child(
                                div()
                                    .id(ElementId::Name(
                                        format!("table-append-row-button-{}", self.record.id)
                                            .into(),
                                    ))
                                    .absolute()
                                    .left(append_inset)
                                    .right(append_inset)
                                    .bottom_0()
                                    .h(append_extent)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(999.0))
                                    .bg(c.table_append_button_bg)
                                    .hover(|this| this.bg(c.table_append_button_hover))
                                    .cursor_pointer()
                                    .text_size(px(t.text_size))
                                    .text_color(c.table_append_button_text)
                                    .block_mouse_except_scroll()
                                    .on_hover(cx.listener(Self::on_table_append_row_button_hover))
                                    .on_click(cx.listener(Self::on_append_table_row))
                                    .child("+"),
                            )
                        } else {
                            base
                        }
                    };

                    // Always-visible control in the reserved top-right gutter
                    // that flips this table between the centered column and
                    // wide mode (full editor content width).
                    let wide_mode_active = self.table_wide_mode;
                    let wide_toggle = div()
                        .id(ElementId::Name(
                            format!("table-wide-toggle-{}", self.record.id).into(),
                        ))
                        .absolute()
                        .occlude()
                        .top_0()
                        .right_0()
                        .w(px(d.table_append_button_extent))
                        .h(activation_band)
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.0))
                        .bg(if wide_mode_active {
                            c.table_axis_selected_bg
                        } else {
                            c.table_append_button_bg
                        })
                        .hover(|this| this.bg(c.table_append_button_hover))
                        .cursor_pointer()
                        .text_size(px((t.text_size - 2.0).max(9.0)))
                        .text_color(c.table_append_button_text)
                        .block_mouse_except_scroll()
                        .on_click(cx.listener(Self::on_toggle_table_wide_mode))
                        .child("\u{2194}");

                    div()
                        .id(block_id)
                        .w_full()
                        .relative()
                        .flex()
                        .flex_col()
                        .pr(right_gutter)
                        .pb(bottom_gutter)
                        .gap(px(0.0))
                        .children(rows)
                        .child(column_edge_band)
                        .child(row_edge_band)
                        .child(column_control)
                        .child(row_control)
                        .child(wide_toggle)
                        .into_any_element()
                }
            }
            BlockKind::HtmlBlock => {
                let html = self.record.html.as_ref().cloned().unwrap_or_else(|| {
                    crate::components::parse_html_document(
                        self.record
                            .raw_fallback
                            .as_deref()
                            .unwrap_or_else(|| self.display_text()),
                    )
                });
                focused_base
                    .text_size(px(t.text_size))
                    .text_color(c.text_default)
                    .line_height(rems(t.text_line_height))
                    .child(self.render_html_document(
                        &html,
                        &theme,
                        cx,
                        document_image_width_budget(
                            self,
                            f32::from(window.viewport_size().width.max(px(1.0))),
                            &theme.dimensions,
                        ),
                    ))
                    .into_any_element()
            }
            BlockKind::MathBlock => {
                if !focused {
                    self.last_layout = None;
                    self.last_layout_source_len = None;
                    self.last_bounds = None;
                }
                let child = if self.reveals_raw_source_when_focused(focused, cx) {
                    BlockTextElement::new(cx.entity(), is_placeholder).into_any_element()
                } else {
                    self.render_math_content(&theme)
                };
                focused_base.w_full().child(child).into_any_element()
            }
            BlockKind::MermaidBlock => {
                if !focused {
                    self.last_layout = None;
                    self.last_layout_source_len = None;
                    self.last_bounds = None;
                }
                let child = if self.reveals_raw_source_when_focused(focused, cx) {
                    BlockTextElement::new(cx.entity(), is_placeholder).into_any_element()
                } else {
                    self.render_mermaid_content(&theme, window, cx)
                };
                focused_base.w_full().child(child).into_any_element()
            }
            BlockKind::Paragraph
            | BlockKind::Comment
            | BlockKind::RawMarkdown
            | BlockKind::Heading { .. } => {
                if let Some(image) = rendered_paragraph_image {
                    focused_base.child(image).into_any_element()
                } else {
                    focused_base
                        .text_size(px(t.text_size))
                        .text_color(c.text_default)
                        .line_height(rems(t.text_line_height))
                        .child(self.render_text_or_mixed_inline_visuals(
                            &theme,
                            focused,
                            is_placeholder,
                            None,
                            None,
                            c.text_default,
                            t.text_size,
                            FontWeight::NORMAL,
                            cx,
                        ))
                        .into_any_element()
                }
            }
        };

        wrap_with_quote_guides(content, visible_quote_guides(self), &theme)
    }
}

/// Wraps a rendered inline link run so the hand cursor only appears while the
/// Cmd/Ctrl follow modifier is held. Links in mixed inline-visual blocks (math,
/// scripts, inline images) render as plain divs, so this sets `PointingHand`
/// when its hitbox is hovered and the modifier is down, like `BlockTextElement`
/// does for normal text. The editor root repaints on follow-modifier toggles,
/// so the cursor re-evaluates without the pointer moving. Layout and painting
/// are delegated to the child.
struct LinkFollowCursor {
    /// Rendered link segment whose layout and painting are delegated.
    child: AnyElement,
}

impl IntoElement for LinkFollowCursor {
    /// Uses the cursor wrapper itself as the GPUI element.
    type Element = Self;

    /// Passes the wrapper into GPUI unchanged.
    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for LinkFollowCursor {
    /// The child owns layout state.
    type RequestLayoutState = ();
    /// Hitbox used to gate the pointing-hand cursor.
    type PrepaintState = Hitbox;

    /// This wrapper does not expose a stable element ID.
    fn id(&self) -> Option<ElementId> {
        None
    }

    /// This wrapper does not expose a source location.
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    /// Delegates the layout request to the rendered link child.
    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (self.child.request_layout(window, cx), ())
    }

    /// Prepaints the child and creates a hover hitbox over its bounds.
    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.child.prepaint(window, cx);
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    /// Paints the child and shows a hand cursor while the follow key is held.
    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if hitbox.is_hovered(window) && window.modifiers().secondary() {
            // The editor root repaints on follow-modifier toggles, so the hand
            // cursor re-evaluates here even while the pointer stays still.
            window.set_cursor_style(CursorStyle::PointingHand, hitbox);
        }
        self.child.paint(window, cx);
    }
}

/// Splits plain text at whitespace for flex wrapping while keeping boxed
/// code and highlighted spans intact.
fn inline_word_chunks(text: &str, code: bool, has_background: bool) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    if code || has_background {
        return vec![text];
    }
    text.split_inclusive(char::is_whitespace).collect()
}

#[cfg(test)]
mod tests {
    use super::{
        HtmlComputedStyle, ImageWidthStrategy, document_image_width_budget, effective_table_width,
        fit_image_to_column, html_badge_run_end, html_details_image_width,
        html_node_visual_style, html_table_cell_image_width, html_table_row_cell_width,
        image_header_size, inline_word_chunks, table_cell_image_width_strategy,
    };
    use crate::components::{Block, BlockKind, BlockRecord, InlineTextTree, parse_html_document};
    use crate::i18n::I18nManager;
    use crate::theme::{Theme, ThemeManager};
    use gpui::{Hsla, Rgba, TestAppContext, px};

    #[test]
    fn html_table_row_cell_width_shares_row_width_across_cells() {
        let d = Theme::default_theme().dimensions.clone();
        let two_cell = html_table_row_cell_width(1200.0, 2);
        assert!((two_cell - 600.0).abs() < 1e-3);
        assert!(two_cell < 1200.0);
        assert!(two_cell > 0.0);
        assert_eq!(html_table_row_cell_width(1200.0, 1), 1200.0);
        assert!(html_table_row_cell_width(1200.0, 0).is_finite());
        assert!(html_table_row_cell_width(1200.0, 0) >= 0.0);
        assert!(html_table_row_cell_width(-50.0, 2).is_finite());
        assert!(html_table_row_cell_width(-50.0, 2) >= 0.0);
        assert!(html_table_cell_image_width(html_table_row_cell_width(1200.0, 2), &d)
            < html_table_cell_image_width(1200.0, &d));
    }

    #[test]
    fn consecutive_linked_badges_share_a_row_but_blank_lines_break_it() {
        let document = parse_html_document(
            "<div align=\"center\">\n[![one](one.svg)](https://one.test)\n[![two](two.svg)](https://two.test)\n\n[![three](three.svg)](https://three.test)\n</div>",
        );
        let nodes = &document.nodes[0].children;
        let badge_indices = nodes
            .iter()
            .enumerate()
            .filter_map(|(index, node)| {
                matches!(node.kind, crate::components::HtmlNodeKind::MarkdownImage(_))
                    .then_some(index)
            })
            .collect::<Vec<_>>();
        assert_eq!(badge_indices.len(), 3);
        assert_eq!(
            html_badge_run_end(nodes, badge_indices[0]),
            Some(badge_indices[1] + 1)
        );
        assert_eq!(
            html_badge_run_end(nodes, badge_indices[2]),
            Some(badge_indices[2] + 1)
        );

        let banner = parse_html_document("<div>\n![banner](banner.png)\n</div>");
        let banner_index = banner.nodes[0]
            .children
            .iter()
            .position(|node| matches!(node.kind, crate::components::HtmlNodeKind::MarkdownImage(_)))
            .expect("banner image");
        assert_eq!(
            html_badge_run_end(&banner.nodes[0].children, banner_index),
            None
        );
    }
    fn assert_color_near(color: Hsla, red: u8, green: u8, blue: u8, alpha: u8) {
        let color = Rgba::from(color);
        let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as i16;
        assert!((channel(color.r) - red as i16).abs() <= 1);
        assert!((channel(color.g) - green as i16).abs() <= 1);
        assert!((channel(color.b) - blue as i16).abs() <= 1);
        assert!((channel(color.a) - alpha as i16).abs() <= 1);
    }

    #[test]
    fn inline_word_chunks_split_text_runs_for_wrapping() {
        // Plain runs split per word so the flex-wrap row can break between
        // words and keep neighboring inline math on the same visual line.
        assert_eq!(
            inline_word_chunks("Fusce x malesuada", false, false),
            vec!["Fusce ", "x ", "malesuada"],
        );
        // Trailing whitespace stays attached so spacing survives the split.
        assert_eq!(inline_word_chunks("end ", false, false), vec!["end "]);
        assert!(inline_word_chunks("", false, false).is_empty());
    }

    #[test]
    fn inline_word_chunks_keep_boxed_runs_whole() {
        // Inline code and background highlights keep their box continuous.
        assert_eq!(
            inline_word_chunks("let x = 2", true, false),
            vec!["let x = 2"],
        );
        assert_eq!(
            inline_word_chunks("highlighted text", false, true),
            vec!["highlighted text"],
        );
    }

    #[test]
    fn html_render_style_inherits_color_and_font_size() {
        let theme = Theme::default_theme();
        let doc = parse_html_document(
            "<div style=\"color:blue; font-size:20px\"><span style=\"font-size:120%\">x</span></div>",
        );
        let root = HtmlComputedStyle::root(&theme);
        let parent = html_node_visual_style(&doc.nodes[0], root, &theme);
        let child = html_node_visual_style(&doc.nodes[0].children[0], parent.computed, &theme);

        assert_color_near(parent.computed.color, 0, 0, 255, 255);
        assert_color_near(child.computed.color, 0, 0, 255, 255);
        assert!((child.computed.font_size - 24.0).abs() < 0.01);
    }

    #[test]
    fn html_render_style_overrides_link_and_mark_defaults() {
        let theme = Theme::default_theme();
        let link_doc = parse_html_document("<a style=\"color:red\">x</a>");
        let link_style =
            html_node_visual_style(&link_doc.nodes[0], HtmlComputedStyle::root(&theme), &theme);
        assert_color_near(link_style.computed.color, 255, 0, 0, 255);

        let mark_doc = parse_html_document("<mark style=\"background-color:#123\">x</mark>");
        let mark_style =
            html_node_visual_style(&mark_doc.nodes[0], HtmlComputedStyle::root(&theme), &theme);
        assert_color_near(mark_style.background.unwrap(), 0x11, 0x22, 0x33, 0xff);
    }

    #[test]
    fn html_render_style_does_not_inherit_background_color() {
        let theme = Theme::default_theme();
        let doc =
            parse_html_document("<div style=\"background-color:#112233\"><span>child</span></div>");
        let root = HtmlComputedStyle::root(&theme);
        let parent = html_node_visual_style(&doc.nodes[0], root, &theme);
        let child = html_node_visual_style(&doc.nodes[0].children[0], parent.computed, &theme);

        assert_color_near(parent.background.unwrap(), 0x11, 0x22, 0x33, 0xff);
        assert!(child.background.is_none());
    }

    #[gpui::test]
    async fn code_language_input_docks_to_right_edge(cx: &mut TestAppContext) {
        cx.update(|cx| {
            I18nManager::init(cx);
            ThemeManager::init(cx);
        });
        let (block, cx) = cx.add_window_view(|_window, cx| {
            Block::with_record(
                cx,
                BlockRecord::new(
                    BlockKind::CodeBlock {
                        language: Some("rust".into()),
                    },
                    InlineTextTree::plain("fn main() {}\n"),
                ),
            )
        });

        cx.update(|window, cx| {
            block.update(cx, |block, cx| {
                block.focus_handle.focus(window, cx);
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();

        let (text_bounds, language_bounds) = block.read_with(cx, |block, _cx| {
            (
                block.last_bounds.expect("code text should render"),
                block
                    .code_language_last_bounds
                    .expect("language input should render"),
            )
        });
        assert!(language_bounds.left() > text_bounds.left());
        assert!(language_bounds.top() > text_bounds.bottom());
        let right_gap = f32::from(language_bounds.right() - text_bounds.right());
        assert!(
            right_gap.abs() <= 12.0,
            "expected language input to sit near the code block right edge; right_gap={right_gap}, text_bounds={text_bounds:?}, language_bounds={language_bounds:?}"
        );
        assert!(language_bounds.size.width <= px(156.0));
    }

    #[test]
    fn fit_image_to_column_shrinks_oversized_landscape_image() {
        // A 2000x1000 image in a 500px column shrinks to 500x250, keeping the
        // 1:2 natural ratio and never exceeding the column width.
        let (width, height) = fit_image_to_column(2000.0, 1000.0, 500.0, 2000.0);
        assert!(width <= 500.0 + f32::EPSILON);
        assert!(height <= 2000.0 + f32::EPSILON);
        assert!((width - 500.0).abs() < 0.01);
        assert!((height - 250.0).abs() < 0.01);
        assert!((width / height - 2000.0 / 1000.0).abs() < 0.001);
    }

    #[test]
    fn fit_image_to_column_clamps_tall_image_by_max_height() {
        // A 400x4000 image in a 800px column with a 600px ceiling clamps to
        // 60x600, keeping the 1:10 natural ratio.
        let (width, height) = fit_image_to_column(400.0, 4000.0, 800.0, 600.0);
        assert!(width <= 800.0 + f32::EPSILON);
        assert!(height <= 600.0 + f32::EPSILON);
        assert!((width - 60.0).abs() < 0.01);
        assert!((height - 600.0).abs() < 0.01);
        assert!((width / height - 400.0 / 4000.0).abs() < 0.001);
    }

    #[test]
    fn fit_image_to_column_never_upsizes_small_image() {
        // A 100x50 image in a 800px column stays at its natural size.
        let (width, height) = fit_image_to_column(100.0, 50.0, 800.0, 600.0);
        assert!((width - 100.0).abs() < 0.01);
        assert!((height - 50.0).abs() < 0.01);
    }

    #[gpui::test]
    async fn table_cell_image_budget_is_parent_relative_and_never_table_wide(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            I18nManager::init(cx);
            ThemeManager::init(cx);
        });
        let (block, cx) = cx.add_window_view(|_window, cx| {
            Block::with_record(
                cx,
                BlockRecord::new(
                    BlockKind::Paragraph,
                    InlineTextTree::plain("![banner](banner.png)"),
                ),
            )
        });
        let theme = Theme::default_theme();
        let d = &theme.dimensions;
        let viewport_width = 1200.0_f32;

        // The production strategy helper for table-cell images must be
        // parent-relative, so no definite pixel width derived from the
        // whole-table budget can ever be emitted inside a single cell.
        let table_cell_strategy = table_cell_image_width_strategy();
        assert_eq!(table_cell_strategy, ImageWidthStrategy::ParentRelative);
        // A parent-relative strategy carries no definite pixel width at all.
        let definite_width = match table_cell_strategy {
            ImageWidthStrategy::DefiniteColumn(width) => Some(width),
            ImageWidthStrategy::ParentRelative => None,
        };
        assert_eq!(definite_width, None);

        // The enclosing document column budget for images must never exceed
        // the table-wide budget, and the definite-column strategy used by
        // non-table images stays inside that document budget.
        let (document_budget, table_budget) = cx.update(|_, cx| {
            let block = block.read(cx);
            (
                document_image_width_budget(block, viewport_width, d),
                effective_table_width(block, viewport_width, d),
            )
        });
        assert!(
            document_budget <= table_budget + f32::EPSILON,
            "document budget {document_budget} must not exceed table budget {table_budget}"
        );
        let paragraph_strategy = ImageWidthStrategy::DefiniteColumn(document_budget);
        match paragraph_strategy {
            ImageWidthStrategy::DefiniteColumn(width) => {
                assert!(width <= document_budget + f32::EPSILON);
                assert!(width <= table_budget + f32::EPSILON);
            }
            ImageWidthStrategy::ParentRelative => unreachable!(),
        }

        // Regression guard: the table is clearly wider than a single cell's
        // content width, so a table-cell image that reverted to a definite
        // width derived from `effective_table_width` would exceed the
        // document column budget and fail the assertions above.
        assert!(
            table_budget > document_budget + 1.0,
            "table budget {table_budget} must be clearly wider than document budget {document_budget}"
        );
        let reverted_table_cell_strategy = ImageWidthStrategy::DefiniteColumn(table_budget);
        assert_ne!(reverted_table_cell_strategy, table_cell_strategy);
        match reverted_table_cell_strategy {
            ImageWidthStrategy::DefiniteColumn(width) => {
                assert!(
                    width > document_budget + f32::EPSILON,
                    "reverted table-wide width {width} must exceed document budget {document_budget}"
                );
            }
            ImageWidthStrategy::ParentRelative => unreachable!(),
        }
    }

    #[gpui::test]
    async fn html_container_image_width_shrinks_monotonically_through_nesting(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            I18nManager::init(cx);
            ThemeManager::init(cx);
        });
        let (block, cx) = cx.add_window_view(|_window, cx| {
            Block::with_record(
                cx,
                BlockRecord::new(
                    BlockKind::Paragraph,
                    InlineTextTree::plain("![banner](banner.png)"),
                ),
            )
        });
        let theme = Theme::default_theme();
        let d = &theme.dimensions;
        let viewport_width = 1200.0_f32;

        // Root document budget for an HTML block: the block-level
        // `document_image_width_budget` threaded into `render_html_document`.
        let root_budget = cx.update(|_, cx| {
            let block = block.read(cx);
            document_image_width_budget(block, viewport_width, d)
        });
        assert!(root_budget.is_finite() && root_budget > 0.0);

        // Each nesting level that adds horizontal insets must shrink the
        // available width monotonically and stay <= the block-level budget.
        let details_width = html_details_image_width(root_budget, d);
        let div_width = details_width; // plain divs pass width through unchanged
        let cell_width = html_table_cell_image_width(div_width, d);

        assert!(
            details_width <= root_budget + f32::EPSILON,
            "details width {details_width} must not exceed root budget {root_budget}"
        );
        assert!(
            cell_width <= details_width + f32::EPSILON,
            "table-cell width {cell_width} must not exceed details width {details_width}"
        );
        assert!(
            cell_width <= root_budget + f32::EPSILON,
            "table-cell width {cell_width} must not exceed root budget {root_budget}"
        );
        // Insets are strictly positive, so the reductions are strict.
        assert!(
            details_width < root_budget,
            "details must strictly shrink the available width"
        );
        assert!(
            cell_width < div_width,
            "table cell must strictly shrink the available width"
        );

        // Regression guard: HTML images must not use the wider
        // `container_image_width_budget` (which skips block padding); the
        // root budget is strictly narrower, so a revert would fail the
        // monotonicity assertions above.
        let container_budget = cx.update(|_, cx| {
            let block = block.read(cx);
            super::container_image_width_budget(block, viewport_width, d)
        });
        assert!(
            root_budget < container_budget,
            "document budget {root_budget} must be strictly narrower than container budget {container_budget}"
        );

        // A very small viewport clamps to finite, non-negative widths.
        let tiny_root = 10.0_f32;
        let tiny_details = html_details_image_width(tiny_root, d);
        let tiny_cell = html_table_cell_image_width(tiny_details, d);
        assert!(tiny_details.is_finite() && tiny_details >= 0.0);
        assert!(tiny_cell.is_finite() && tiny_cell >= 0.0);
        assert_eq!(tiny_details, 0.0);
        assert_eq!(tiny_cell, 0.0);
    }

    #[gpui::test]
    async fn image_budgets_handle_degenerate_viewport_widths(cx: &mut TestAppContext) {
        cx.update(|cx| {
            I18nManager::init(cx);
            ThemeManager::init(cx);
        });
        let (block, cx) = cx.add_window_view(|_window, cx| {
            Block::with_record(
                cx,
                BlockRecord::new(
                    BlockKind::Paragraph,
                    InlineTextTree::plain("![banner](banner.png)"),
                ),
            )
        });
        let theme = Theme::default_theme();
        let d = &theme.dimensions;
        for viewport_width in [0.0_f32, -500.0, 1.0, f32::MIN] {
            // The pure inset helpers clamp to non-negative finite values.
            let details = html_details_image_width(viewport_width, d);
            let cell = html_table_cell_image_width(details, d);
            assert!(details.is_finite() && details >= 0.0, "details={details}");
            assert!(cell.is_finite() && cell >= 0.0, "cell={cell}");

            // The block-level budget helpers clamp via `.max(...)` floors.
            let (document_budget, table_budget) = cx.update(|_, cx| {
                let block = block.read(cx);
                (
                    document_image_width_budget(block, viewport_width, d),
                    effective_table_width(block, viewport_width, d),
                )
            });
            assert!(
                document_budget.is_finite() && document_budget >= 0.0,
                "document_budget={document_budget}"
            );
            assert!(
                table_budget.is_finite() && table_budget >= 0.0,
                "table_budget={table_budget}"
            );
        }
    }

    #[test]
    fn fit_image_to_column_handles_degenerate_inputs() {
        // Zero or negative dimensions produce finite, non-negative results
        // instead of NaN or panic.
        for (nw, nh, cw, mh) in [
            (0.0, 100.0, 500.0, 600.0),
            (100.0, 0.0, 500.0, 600.0),
            (100.0, 100.0, 0.0, 600.0),
            (100.0, 100.0, 500.0, 0.0),
            (-10.0, -20.0, 500.0, 600.0),
            (100.0, 100.0, -500.0, -600.0),
        ] {
            let (width, height) = fit_image_to_column(nw, nh, cw, mh);
            assert!(width.is_finite() && width >= 0.0, "width={width}");
            assert!(height.is_finite() && height >= 0.0, "height={height}");
        }
    }

    #[test]
    fn image_header_size_reads_png_gif_and_bmp_headers() {
        // PNG: signature + IHDR chunk with big-endian dimensions.
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&13u32.to_be_bytes()); // IHDR length
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&1920u32.to_be_bytes());
        png.extend_from_slice(&1080u32.to_be_bytes());
        assert_eq!(image_header_size(&png), Some((1920.0, 1080.0)));

        // GIF: signature + logical screen descriptor (little-endian).
        // GIF logical screen descriptor: dimensions sit directly after the
        // 6-byte signature as little-endian u16 values.
        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&640u16.to_le_bytes());
        gif.extend_from_slice(&480u16.to_le_bytes());
        assert_eq!(image_header_size(&gif), Some((640.0, 480.0)));

        // BMP: "BM" + 16 bytes of padding + little-endian dimensions.
        let mut bmp = b"BM".to_vec();
        bmp.extend_from_slice(&[0u8; 16]);
        bmp.extend_from_slice(&320i32.to_le_bytes());
        bmp.extend_from_slice(&(-200i32).to_le_bytes()); // top-down bitmap
        assert_eq!(image_header_size(&bmp), Some((320.0, 200.0)));
    }

    #[test]
    fn image_header_size_reads_jpeg_start_of_frame() {
        // SOI + APP0 segment + SOF0 with big-endian dimensions.
        let mut jpeg = vec![0xFF, 0xD8];
        jpeg.extend_from_slice(&[0xFF, 0xE0]);
        jpeg.extend_from_slice(&10u16.to_be_bytes()); // APP0 length
        jpeg.extend_from_slice(&[0u8; 8]);
        jpeg.extend_from_slice(&[0xFF, 0xC0]);
        jpeg.extend_from_slice(&17u16.to_be_bytes()); // SOF0 length
        jpeg.push(8); // precision
        jpeg.extend_from_slice(&768u16.to_be_bytes()); // height
        jpeg.extend_from_slice(&1024u16.to_be_bytes()); // width
        jpeg.extend_from_slice(&[0u8; 3]); // component count + sample data
        assert_eq!(image_header_size(&jpeg), Some((1024.0, 768.0)));

        // Truncated or non-image data yields None so callers fall back.
        assert_eq!(image_header_size(&[0xFF, 0xD8, 0xFF]), None);
        assert_eq!(image_header_size(b"not an image at all"), None);
    }

    #[test]
    fn header_size_feeds_fit_image_to_column_without_upscaling() {
        // A 2000x1000 PNG probed into a 500px column shrinks to 500x250.
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&2000u32.to_be_bytes());
        png.extend_from_slice(&1000u32.to_be_bytes());
        let (natural_width, natural_height) = image_header_size(&png).unwrap();
        let (width, height) = fit_image_to_column(natural_width, natural_height, 500.0, 2000.0);
        assert!((width - 500.0).abs() < 0.01);
        assert!((height - 250.0).abs() < 0.01);
    }
}
