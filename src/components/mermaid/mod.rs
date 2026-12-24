//! Mermaid fenced-block parsing and SVG rendering helpers.

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, anyhow};
use directories::ProjectDirs;
use gpui::{Hsla, Rgba};

use crate::theme::Theme;

/// Maximum semantic line count that retains the renderer's original size.
const SIMPLE_MERMAID_LINE_LIMIT: usize = 8;
/// Desired fraction of the editor column for more complex diagrams.
const MERMAID_COMPLEX_TARGET_WIDTH_RATIO: f32 = 0.9;
/// Largest diagram dimension relative to the viewport during upscaling.
const MERMAID_MAX_VIEWPORT_WIDTH_RATIO: f32 = 1.15;
/// Added complexity scale for each line beyond the simple-diagram limit.
const MERMAID_SCALE_PER_EXTRA_LINE: f32 = 0.035;
/// Upper bound on editor display scale.
const MERMAID_MAX_SCALE: f32 = 1.75;

/// Opening fence metadata for a Mermaid fenced code block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MermaidFence {
    /// Fence marker, either backtick or tilde.
    pub(crate) marker: char,
    /// Opening fence run length.
    pub(crate) len: usize,
}

/// Parsed Mermaid source preserved from Markdown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MermaidSource {
    /// Full Markdown source, including the opening and closing fences.
    pub(crate) raw: String,
    /// Mermaid diagram source between the fences.
    pub(crate) body: String,
    /// The full info string after the opening fence.
    pub(crate) info: String,
}

/// Result of rendering a Mermaid diagram into an SVG cache file.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MermaidSvgRender {
    /// Path to the SVG file consumed by GPUI's image element.
    pub(crate) path: PathBuf,
    /// SVG document content, used by export paths.
    pub(crate) svg: String,
    /// Concrete display width encoded into the cached SVG.
    pub(crate) display_width: f32,
    /// Concrete display height encoded into the cached SVG.
    pub(crate) display_height: f32,
    /// Scale applied to the renderer's intrinsic SVG size for editor display.
    pub(crate) display_scale: f32,
}

/// Concrete dimensions encoded into a display SVG.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MermaidSvgSize {
    /// Intrinsic SVG width.
    pub(crate) width: f32,
    /// Intrinsic SVG height.
    pub(crate) height: f32,
}

/// Theme colors substituted for the renderer's hardcoded light palette.
///
/// `mermaid-rs-renderer` emits a fixed set of ten hex colors as literal
/// SVG attributes. This maps each of those exact colors onto the active
/// theme so the diagram matches the surrounding editor.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct MermaidPalette {
    background: String,
    text: String,
    node_fill: String,
    alt_node_fill: String,
    primary_line: String,
    secondary_line: String,
    subtle_line: String,
    note_fill: String,
    note_border: String,
    activation_fill: String,
}

impl MermaidPalette {
    pub(crate) fn from_theme(theme: &Theme) -> Self {
        let c = &theme.colors;
        Self {
            background: svg_color(c.editor_background),
            text: svg_color(c.text_default),
            node_fill: svg_color(c.code_bg),
            alt_node_fill: svg_color(c.dialog_surface),
            primary_line: svg_color(c.separator_color),
            secondary_line: svg_color(c.table_border),
            subtle_line: svg_color(c.table_border),
            note_fill: svg_color(c.callout_note_bg),
            note_border: svg_color(c.callout_note_border),
            activation_fill: svg_color(c.table_border),
        }
    }

    /// The renderer's fixed hex colors mapped to their themed replacement,
    /// keyed by uppercase 6-digit hex with no leading `#`.
    fn mapping(&self) -> [(&'static str, &str); 10] {
        [
            ("FFFFFF", self.background.as_str()),
            ("0F172A", self.text.as_str()),
            ("F8FAFC", self.node_fill.as_str()),
            ("F1F5F9", self.alt_node_fill.as_str()),
            ("64748B", self.primary_line.as_str()),
            ("94A3B8", self.secondary_line.as_str()),
            ("CBD5E1", self.subtle_line.as_str()),
            ("FFF7ED", self.note_fill.as_str()),
            ("FDBA74", self.note_border.as_str()),
            ("E2E8F0", self.activation_fill.as_str()),
        ]
    }

    fn lookup(&self, hex6_upper: &str) -> Option<&str> {
        self.mapping()
            .into_iter()
            .find(|(key, _)| *key == hex6_upper)
            .map(|(_, value)| value)
    }

    /// Stable fingerprint of the resolved colors, used in Mermaid cache keys
    /// so a theme switch invalidates cached SVGs instead of serving stale colors.
    pub(crate) fn cache_fingerprint(&self) -> String {
        let mut hasher = DefaultHasher::new();
        self.hash(&mut hasher);
        format!("{:016x}", hasher.finish())
    }
}

fn svg_color(color: Hsla) -> String {
    let color = Rgba::from(color);
    format!(
        "rgba({},{},{},{})",
        color_channel(color.r),
        color_channel(color.g),
        color_channel(color.b),
        trim_float(f64::from(color.a.clamp(0.0, 1.0)))
    )
}

fn color_channel(channel: f32) -> u8 {
    (channel.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn trim_float(value: f64) -> String {
    let formatted = format!("{value:.3}");
    formatted
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_string()
}

/// Recolors every renderer-emitted `#RRGGBB` token found in the palette map,
/// leaving everything else (including unmapped colors, 3-digit shorthands,
/// and 8-digit alpha forms) untouched.
///
/// This must be a single pass over `svg`, not chained `.replace()` calls: a
/// theme color substituted for one renderer color can itself equal another
/// renderer color's search key, so a second `.replace()` pass would find and
/// re-replace text this pass already wrote. Scanning once and copying
/// matched/unmatched spans straight to the output avoids ever re-scanning
/// text this function itself produced.
pub(crate) fn recolor_mermaid_svg(svg: &str, palette: &MermaidPalette) -> String {
    let chars: Vec<char> = svg.chars().collect();
    let len = chars.len();
    let mut result = String::with_capacity(svg.len());
    let mut index = 0;

    while index < len {
        if chars[index] != '#' {
            result.push(chars[index]);
            index += 1;
            continue;
        }

        let hex_start = index + 1;
        let mut hex_end = hex_start;
        while hex_end < len && chars[hex_end].is_ascii_hexdigit() {
            hex_end += 1;
        }

        if hex_end - hex_start == 6 {
            let token: String = chars[hex_start..hex_end].iter().collect();
            match palette.lookup(&token.to_ascii_uppercase()) {
                Some(replacement) => result.push_str(replacement),
                None => {
                    result.push('#');
                    result.push_str(&token);
                }
            }
            index = hex_end;
            continue;
        }

        result.push('#');
        index += 1;
    }

    result
}

/// Returns true when a fenced code info string declares Mermaid content.
pub(crate) fn is_mermaid_info_string(info: Option<&str>) -> bool {
    info.and_then(|info| info.split_whitespace().next())
        .is_some_and(|first| {
            first.eq_ignore_ascii_case("mermaid") || first.eq_ignore_ascii_case("mmd")
        })
}

/// Parse a line as a Mermaid opening fence.
pub(crate) fn parse_mermaid_fence_start(line: &str) -> Option<MermaidFence> {
    let trimmed = strip_fence_indent(line)?.trim_end();
    let marker = trimmed.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }

    let len = trimmed.chars().take_while(|ch| *ch == marker).count();
    if len < 3 {
        return None;
    }

    let info = trimmed[marker.len_utf8() * len..].trim();
    if marker == '`' && info.contains('`') {
        return None;
    }

    is_mermaid_info_string((!info.is_empty()).then_some(info))
        .then_some(MermaidFence { marker, len })
}

/// Returns true when `line` closes the given Mermaid fence.
pub(crate) fn is_mermaid_closing_fence(line: &str, fence: MermaidFence) -> bool {
    let Some(trimmed) = strip_fence_indent(line).map(str::trim_end) else {
        return false;
    };
    if !trimmed.starts_with(fence.marker) {
        return false;
    }

    let len = trimmed.chars().take_while(|ch| *ch == fence.marker).count();
    len >= fence.len && trimmed[fence.marker.len_utf8() * len..].trim().is_empty()
}

/// Parse raw fenced Markdown into the Mermaid diagram source it contains.
pub(crate) fn parse_mermaid_fence_source(raw: &str) -> Option<MermaidSource> {
    let raw = raw.trim_matches('\n').to_string();
    let lines = raw.split('\n').collect::<Vec<_>>();
    if lines.len() < 2 {
        return None;
    }

    let opening = strip_fence_indent(lines[0])?.trim_end();
    let fence = parse_mermaid_fence_start(opening)?;
    let info = opening[fence.marker.len_utf8() * fence.len..]
        .trim()
        .to_string();
    if !is_mermaid_closing_fence(lines.last()?, fence) {
        return None;
    }

    let body = lines[1..lines.len() - 1].join("\n");
    Some(MermaidSource { raw, body, info })
}

/// Render Mermaid source into a cached SVG sized for editor display.
pub(crate) fn render_mermaid_svg_for_display(
    source: &MermaidSource,
    available_width: f32,
    viewport_width: f32,
    palette: &MermaidPalette,
) -> anyhow::Result<MermaidSvgRender> {
    render_mermaid_svg_for_display_with(
        source,
        available_width,
        viewport_width,
        palette,
        render_mermaid_raw,
    )
}

/// Reuses base and scaled SVG caches with an injectable renderer.
fn render_mermaid_svg_for_display_with(
    source: &MermaidSource,
    available_width: f32,
    viewport_width: f32,
    palette: &MermaidPalette,
    renderer: MermaidRenderer,
) -> anyhow::Result<MermaidSvgRender> {
    let base_key = mermaid_cache_key(&source.body, palette);
    let base_path = mermaid_base_cache_path(&base_key)?;
    let base_svg = render_mermaid_to_svg_cached_with(&source.body, &base_path, palette, renderer)?;
    let intrinsic = mermaid_svg_intrinsic_size(&base_svg)?;
    let scale = mermaid_display_scale(
        &source.body,
        intrinsic.width,
        intrinsic.height,
        available_width,
        viewport_width,
    );

    let display_key = mermaid_display_cache_key(&source.body, scale, palette);
    let display_path = mermaid_display_cache_path(&display_key)?;
    if display_path.exists() {
        let svg = fs::read_to_string(&display_path).with_context(|| {
            format!(
                "failed to read Mermaid display SVG cache '{}'",
                display_path.display()
            )
        })?;
        let size = mermaid_svg_display_size(&svg)?;
        return Ok(MermaidSvgRender {
            path: display_path,
            svg,
            display_width: size.width,
            display_height: size.height,
            display_scale: scale,
        });
    }

    let (svg, size) = scale_mermaid_svg_for_display(&base_svg, scale)?;
    fs::write(&display_path, &svg).with_context(|| {
        format!(
            "failed to write Mermaid display SVG cache '{}'",
            display_path.display()
        )
    })?;
    Ok(MermaidSvgRender {
        path: display_path,
        svg,
        display_width: size.width,
        display_height: size.height,
        display_scale: scale,
    })
}

/// Render a Mermaid diagram body into cached SVG text.
pub(crate) fn render_mermaid_to_svg(
    source: &str,
    palette: &MermaidPalette,
) -> anyhow::Result<String> {
    let key = mermaid_cache_key(source, palette);
    let path = mermaid_base_cache_path(&key)?;
    render_mermaid_to_svg_cached_with(source, &path, palette, render_mermaid_raw)
}

/// Renderer callback used by the base SVG cache and its tests.
type MermaidRenderer = fn(&str) -> anyhow::Result<String>;

/// Reads a cached base SVG or renders and writes one on a cache miss.
fn render_mermaid_to_svg_cached_with(
    source: &str,
    path: &Path,
    palette: &MermaidPalette,
    renderer: MermaidRenderer,
) -> anyhow::Result<String> {
    if path.exists() {
        return fs::read_to_string(path).with_context(|| {
            format!("failed to read Mermaid base SVG cache '{}'", path.display())
        });
    }

    // Recolor the base SVG before it hits the cache, so both the base file
    // and any display SVG derived from it are already themed.
    let svg = recolor_mermaid_svg(&renderer(source)?, palette);
    fs::write(path, &svg).with_context(|| {
        format!(
            "failed to write Mermaid base SVG cache '{}'",
            path.display()
        )
    })?;
    Ok(svg)
}

/// Renders supported Mermaid syntax, rejecting renderer-produced error SVGs.
fn render_mermaid_raw(source: &str) -> anyhow::Result<String> {
    if !looks_like_supported_mermaid_source(source) {
        return Err(anyhow::anyhow!("unsupported Mermaid diagram"));
    }
    let svg = mermaid_rs_renderer::render(source).map_err(|err| anyhow::anyhow!("{err}"))?;
    if svg.contains("class=\"error-text\"") || svg.contains("Syntax error in text") {
        return Err(anyhow::anyhow!("Mermaid syntax error"));
    }
    Ok(svg)
}

/// Stable cache key for Mermaid content and its resolved theme palette.
///
/// The palette must be part of the key: without it, switching themes would
/// hit the previous theme's cached SVG and silently serve stale colors.
pub(crate) fn mermaid_cache_key(source: &str, palette: &MermaidPalette) -> String {
    let mut hasher = DefaultHasher::new();
    source.hash(&mut hasher);
    palette.cache_fingerprint().hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Normalizes a display scale for the SVG rewrite and its cache key. Any
/// finite positive scale is honored as-is (including scales far below 0.1 for
/// very wide diagrams); non-finite or non-positive inputs fall back to 1.0.
fn normalize_mermaid_display_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

/// Stable cache key for editor display SVG content, scale, and palette.
pub(crate) fn mermaid_display_cache_key(
    source: &str,
    scale: f32,
    palette: &MermaidPalette,
) -> String {
    let mut hasher = DefaultHasher::new();
    mermaid_cache_key(source, palette).hash(&mut hasher);
    normalize_mermaid_display_scale(scale).to_bits().hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Counts diagram lines that materially contribute to rendered complexity.
pub(crate) fn semantic_mermaid_line_count(source: &str) -> usize {
    let mut in_frontmatter = false;
    source
        .lines()
        .filter(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return false;
            }
            if trimmed == "---" {
                in_frontmatter = !in_frontmatter;
                return false;
            }
            !(in_frontmatter || trimmed.starts_with("%%"))
        })
        .count()
}

/// Display scale used by the editor for rendered Mermaid diagrams.
pub(crate) fn mermaid_display_scale(
    source: &str,
    intrinsic_width: f32,
    intrinsic_height: f32,
    available_width: f32,
    viewport_width: f32,
) -> f32 {
    // Guard against degenerate sizes so a NaN/inf scale can never reach the
    // display cache key or the SVG rewriter.
    if !intrinsic_width.is_finite() || intrinsic_width <= 0.0 {
        return 1.0;
    }
    if !available_width.is_finite() || available_width <= 0.0 {
        return 1.0;
    }

    // Uniform column clamp: the display width must not exceed the document
    // column budget. Because the same scale is applied to width and height,
    // the intrinsic aspect ratio is preserved.
    let column_fit_scale = available_width / intrinsic_width;

    let line_count = semantic_mermaid_line_count(source);
    if line_count <= SIMPLE_MERMAID_LINE_LIMIT {
        // Simple diagrams never upscale; they only shrink to fit the column.
        return column_fit_scale.min(1.0);
    }

    let intrinsic_width = intrinsic_width.max(1.0);
    let intrinsic_height = intrinsic_height.max(1.0);
    let available_width = available_width.max(1.0);
    let viewport_width = viewport_width.max(available_width);
    let extra_lines = line_count.saturating_sub(SIMPLE_MERMAID_LINE_LIMIT) as f32;

    let complexity_scale = (1.0 + extra_lines * MERMAID_SCALE_PER_EXTRA_LINE)
        .max(1.0)
        .min(MERMAID_MAX_SCALE);
    let target_column_width = available_width * MERMAID_COMPLEX_TARGET_WIDTH_RATIO;
    let column_fit_scale = if intrinsic_width < target_column_width {
        target_column_width / intrinsic_width
    } else {
        1.0
    };
    let viewport_limit_scale =
        (viewport_width * MERMAID_MAX_VIEWPORT_WIDTH_RATIO / intrinsic_width).max(1.0);
    let height_sanity_scale =
        (viewport_width * MERMAID_MAX_VIEWPORT_WIDTH_RATIO / intrinsic_height).max(1.0);

    (complexity_scale
        .max(column_fit_scale)
        .min(viewport_limit_scale)
        .min(height_sanity_scale)
        .min(MERMAID_MAX_SCALE)
        // Never upscale above natural size: diagrams only shrink to fit the
        // document column, and the same scale applies to width and height so
        // the intrinsic aspect ratio is preserved.
        .min(1.0)
        .min(available_width / intrinsic_width))
}

/// Removes up to three leading spaces from a Markdown fence line.
fn strip_fence_indent(line: &str) -> Option<&str> {
    let indent = line.bytes().take_while(|byte| *byte == b' ').count();
    (indent <= 3).then_some(&line[indent..])
}

/// Rewrites the root SVG element so GPUI sees the intended intrinsic size.
pub(crate) fn scale_mermaid_svg_for_display(
    svg: &str,
    scale: f32,
) -> anyhow::Result<(String, MermaidSvgSize)> {
    let scale = normalize_mermaid_display_scale(scale);
    let (start, end) = svg_root_tag_range(svg)?;
    let root_tag = &svg[start..end];
    let base_size = svg_root_size(root_tag)?;
    let size = MermaidSvgSize {
        width: (base_size.width * scale).max(1.0),
        height: (base_size.height * scale).max(1.0),
    };
    let rewritten_root = rewrite_svg_root_tag(root_tag, size)?;
    let mut rewritten = String::with_capacity(svg.len() + 48);
    rewritten.push_str(&svg[..start]);
    rewritten.push_str(&rewritten_root);
    rewritten.push_str(&svg[end..]);
    Ok((rewritten, size))
}

/// Reads intrinsic dimensions from an SVG root tag.
fn mermaid_svg_intrinsic_size(svg: &str) -> anyhow::Result<MermaidSvgSize> {
    let (start, end) = svg_root_tag_range(svg)?;
    svg_root_size(&svg[start..end])
}

/// Reads display dimensions from a cached display SVG.
///
/// Prefers the root element's explicit numeric `width`/`height` attributes,
/// because the display rewriter keeps the original `viewBox` while writing
/// fitted dimensions there. Falls back to the viewBox-first intrinsic size
/// when explicit numeric dimensions are missing (e.g. responsive bases).
fn mermaid_svg_display_size(svg: &str) -> anyhow::Result<MermaidSvgSize> {
    let (start, end) = svg_root_tag_range(svg)?;
    let root_tag = &svg[start..end];
    let width = svg_root_attr(root_tag, "width")
        .as_deref()
        .and_then(parse_svg_length);
    let height = svg_root_attr(root_tag, "height")
        .as_deref()
        .and_then(parse_svg_length);
    match (width, height) {
        (Some(width), Some(height)) => Ok(MermaidSvgSize { width, height }),
        _ => mermaid_svg_intrinsic_size(svg),
    }
}

/// Locates the SVG opening tag while respecting quoted `>` characters.
fn svg_root_tag_range(svg: &str) -> anyhow::Result<(usize, usize)> {
    let start = svg
        .find("<svg")
        .ok_or_else(|| anyhow!("Mermaid renderer output did not contain an SVG root"))?;
    let bytes = svg.as_bytes();
    let mut quote = None;
    let mut index = start;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(active_quote) = quote {
            if byte == active_quote {
                quote = None;
            }
        } else if byte == b'"' || byte == b'\'' {
            quote = Some(byte);
        } else if byte == b'>' {
            return Ok((start, index + 1));
        }
        index += 1;
    }
    Err(anyhow!(
        "Mermaid renderer output had an unterminated SVG root tag"
    ))
}

/// Prefers `viewBox` dimensions, falling back to root width and height.
fn svg_root_size(root_tag: &str) -> anyhow::Result<MermaidSvgSize> {
    if let Some(view_box) = svg_root_attr(root_tag, "viewBox")
        && let Some(size) = parse_view_box_size(&view_box)
    {
        return Ok(size);
    }

    let width = svg_root_attr(root_tag, "width")
        .and_then(|value| parse_svg_length(&value))
        .ok_or_else(|| anyhow!("Mermaid SVG root did not expose a usable width"))?;
    let height = svg_root_attr(root_tag, "height")
        .and_then(|value| parse_svg_length(&value))
        .ok_or_else(|| anyhow!("Mermaid SVG root did not expose a usable height"))?;
    Ok(MermaidSvgSize { width, height })
}

/// Parses the positive-clamped width and height from a four-value viewBox.
fn parse_view_box_size(view_box: &str) -> Option<MermaidSvgSize> {
    let values = view_box
        .split(|ch: char| ch.is_ascii_whitespace() || ch == ',')
        .filter(|part| !part.is_empty())
        .map(str::parse::<f32>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    (values.len() == 4 && values[2].is_finite() && values[3].is_finite()).then_some(
        MermaidSvgSize {
            width: values[2].max(1.0),
            height: values[3].max(1.0),
        },
    )
}

/// Parses a positive numeric SVG length, ignoring any unit suffix.
fn parse_svg_length(value: &str) -> Option<f32> {
    let value = value.trim();
    let end = value
        .char_indices()
        .take_while(|(_, ch)| ch.is_ascii_digit() || matches!(ch, '.' | '-' | '+' | 'e' | 'E'))
        .map(|(index, ch)| index + ch.len_utf8())
        .last()?;
    let parsed = value[..end].parse::<f32>().ok()?;
    (parsed.is_finite() && parsed > 0.0).then_some(parsed)
}

/// Returns a root attribute's value using case-insensitive name matching.
fn svg_root_attr(root_tag: &str, attr_name: &str) -> Option<String> {
    svg_root_attrs(root_tag)
        .into_iter()
        .find(|attr| attr.name.eq_ignore_ascii_case(attr_name))
        .and_then(|attr| attr.value)
}

/// Replaces responsive root sizing with explicit display dimensions.
fn rewrite_svg_root_tag(root_tag: &str, size: MermaidSvgSize) -> anyhow::Result<String> {
    let attrs = svg_root_attrs(root_tag)
        .into_iter()
        .filter(|attr| {
            !["width", "height", "style"]
                .iter()
                .any(|name| attr.name.eq_ignore_ascii_case(name))
        })
        .map(|attr| attr.raw)
        .collect::<Vec<_>>();

    let mut rewritten = String::from("<svg");
    for attr in attrs {
        rewritten.push(' ');
        rewritten.push_str(attr.trim());
    }
    rewritten.push_str(&format!(
        " width=\"{:.3}\" height=\"{:.3}\">",
        size.width, size.height
    ));
    Ok(rewritten)
}

/// Parsed root attribute with its original source text.
#[derive(Debug)]
struct SvgRootAttr {
    /// Attribute name used for filtering and lookup.
    name: String,
    /// Parsed value, when the attribute has an assignment.
    value: Option<String>,
    /// Original attribute text retained when rewriting the root.
    raw: String,
}

/// Parses SVG root attributes, retaining their original text and values.
fn svg_root_attrs(root_tag: &str) -> Vec<SvgRootAttr> {
    let Some(mut index) = root_tag.find("<svg").map(|index| index + "<svg".len()) else {
        return Vec::new();
    };
    let end = root_tag.rfind('>').unwrap_or(root_tag.len());
    let bytes = root_tag.as_bytes();
    let mut attrs = Vec::new();

    while index < end {
        while index < end && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= end || bytes[index] == b'/' {
            break;
        }

        let attr_start = index;
        while index < end
            && !bytes[index].is_ascii_whitespace()
            && bytes[index] != b'='
            && bytes[index] != b'/'
        {
            index += 1;
        }
        let name = root_tag[attr_start..index].to_string();
        if name.is_empty() {
            break;
        }

        while index < end && bytes[index].is_ascii_whitespace() {
            index += 1;
        }

        let mut value = None;
        if index < end && bytes[index] == b'=' {
            index += 1;
            while index < end && bytes[index].is_ascii_whitespace() {
                index += 1;
            }

            if index < end && (bytes[index] == b'"' || bytes[index] == b'\'') {
                let quote = bytes[index];
                index += 1;
                let value_start = index;
                while index < end && bytes[index] != quote {
                    index += 1;
                }
                value = Some(root_tag[value_start..index].to_string());
                if index < end {
                    index += 1;
                }
            } else {
                let value_start = index;
                while index < end && !bytes[index].is_ascii_whitespace() && bytes[index] != b'/' {
                    index += 1;
                }
                value = Some(root_tag[value_start..index].to_string());
            }
        }

        let raw = root_tag[attr_start..index].trim().to_string();
        attrs.push(SvgRootAttr { name, value, raw });
    }

    attrs
}

/// Creates the per-user Mermaid cache, falling back to the temp directory.
fn mermaid_cache_dir() -> anyhow::Result<PathBuf> {
    let root = ProjectDirs::from("com", "manyougz", "Velotype")
        .map(|dirs| dirs.cache_dir().to_path_buf())
        .unwrap_or_else(|| std::env::temp_dir().join("Velotype"));
    let dir = root.join("mermaid-svg");
    fs::create_dir_all(&dir)
        .with_context(|| format!("failed to create Mermaid SVG cache '{}'", dir.display()))?;
    Ok(dir)
}

/// Returns a base-render SVG path for a content hash.
fn mermaid_base_cache_path(key: &str) -> anyhow::Result<PathBuf> {
    mermaid_cache_file_path("base", key)
}

/// Returns a scaled-display SVG path for a content-and-scale hash.
fn mermaid_display_cache_path(key: &str) -> anyhow::Result<PathBuf> {
    mermaid_cache_file_path("display", key)
}

/// Creates a cache subdirectory and returns its keyed SVG path.
fn mermaid_cache_file_path(kind: &str, key: &str) -> anyhow::Result<PathBuf> {
    let dir = mermaid_cache_dir()?.join(kind);
    fs::create_dir_all(&dir).with_context(|| {
        format!(
            "failed to create Mermaid {kind} SVG cache '{}'",
            dir.display()
        )
    })?;
    Ok(dir.join(format!("{key}.svg")))
}

/// Checks the first non-comment diagram line for a supported Mermaid kind.
fn looks_like_supported_mermaid_source(source: &str) -> bool {
    let mut in_frontmatter = false;
    for line in source.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "---" {
            in_frontmatter = !in_frontmatter;
            continue;
        }
        if in_frontmatter || trimmed.starts_with("%%") {
            continue;
        }

        let lower = trimmed.to_ascii_lowercase();
        return [
            "sequencediagram",
            "classdiagram",
            "statediagram",
            "erdiagram",
            "pie",
            "mindmap",
            "journey",
            "timeline",
            "gantt",
            "requirementdiagram",
            "gitgraph",
            "c4",
            "sankey",
            "quadrantchart",
            "zenuml",
            "block",
            "packet",
            "kanban",
            "architecture",
            "radar",
            "treemap",
            "xychart",
            "flowchart",
            "graph",
        ]
        .iter()
        .any(|prefix| lower.starts_with(prefix));
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};

    static TEST_RENDERER_CALLS: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();

    fn test_renderer(source: &str) -> anyhow::Result<String> {
        let calls = TEST_RENDERER_CALLS.get_or_init(|| Mutex::new(HashMap::new()));
        let mut calls = calls.lock().expect("renderer calls mutex poisoned");
        *calls.entry(source.to_string()).or_default() += 1;
        drop(calls);
        render_mermaid_raw(source)
    }

    fn reset_renderer_calls(source: &str) {
        let calls = TEST_RENDERER_CALLS.get_or_init(|| Mutex::new(HashMap::new()));
        calls
            .lock()
            .expect("renderer calls mutex poisoned")
            .remove(source);
    }

    fn renderer_calls(source: &str) -> usize {
        let calls = TEST_RENDERER_CALLS.get_or_init(|| Mutex::new(HashMap::new()));
        calls
            .lock()
            .expect("renderer calls mutex poisoned")
            .get(source)
            .copied()
            .unwrap_or(0)
    }

    fn unique_mermaid_source(label: &str) -> MermaidSource {
        MermaidSource {
            raw: format!("```mermaid\nflowchart LR\nA[{}] --> B\n```", label),
            body: format!("flowchart LR\nA[{}] --> B", label),
            info: "mermaid".to_string(),
        }
    }

    fn remove_cache_file(path: &Path) {
        if path.exists() {
            fs::remove_file(path).expect("remove cache file");
        }
    }

    fn test_palette() -> MermaidPalette {
        MermaidPalette::from_theme(&Theme::default_theme())
    }

    fn custom_palette() -> MermaidPalette {
        MermaidPalette {
            background: "#F8FAFC".to_string(),
            text: "#000001".to_string(),
            node_fill: "#ABCDEF".to_string(),
            alt_node_fill: "#000002".to_string(),
            primary_line: "#000003".to_string(),
            secondary_line: "#000004".to_string(),
            subtle_line: "#000005".to_string(),
            note_fill: "#000006".to_string(),
            note_border: "#000007".to_string(),
            activation_fill: "#000008".to_string(),
        }
    }

    #[test]
    fn detects_mermaid_info_string() {
        assert!(is_mermaid_info_string(Some("mermaid")));
        assert!(is_mermaid_info_string(Some("MMD title")));
        assert!(!is_mermaid_info_string(Some("rust")));
        assert!(!is_mermaid_info_string(None));
    }

    #[test]
    fn parses_backtick_mermaid_fence() {
        let parsed = parse_mermaid_fence_source("```mermaid\nflowchart LR\nA --> B\n```")
            .expect("mermaid fence");
        assert_eq!(parsed.info, "mermaid");
        assert_eq!(parsed.body, "flowchart LR\nA --> B");
    }

    #[test]
    fn parses_tilde_mmd_fence() {
        let parsed = parse_mermaid_fence_source("~~~MMD\nflowchart LR\nA --> B\n~~~")
            .expect("mermaid fence");
        assert_eq!(parsed.info, "MMD");
        assert_eq!(parsed.body, "flowchart LR\nA --> B");
    }

    #[test]
    fn rejects_unclosed_mermaid_fence() {
        assert!(parse_mermaid_fence_source("```mermaid\nflowchart LR").is_none());
    }

    #[test]
    fn cache_key_changes_with_source() {
        let palette = test_palette();
        assert_ne!(
            mermaid_cache_key("flowchart LR\nA --> B", &palette),
            mermaid_cache_key("flowchart LR\nA --> C", &palette)
        );
    }

    #[test]
    fn cache_key_changes_with_palette_and_stable_without_change() {
        let source = "flowchart LR\nA --> B";
        let default_palette = test_palette();
        let custom = custom_palette();

        assert_ne!(
            mermaid_cache_key(source, &default_palette),
            mermaid_cache_key(source, &custom)
        );
        assert_eq!(
            mermaid_cache_key(source, &default_palette),
            mermaid_cache_key(source, &test_palette())
        );

        let scale = 1.5;
        assert_ne!(
            mermaid_display_cache_key(source, scale, &default_palette),
            mermaid_display_cache_key(source, scale, &custom)
        );
        assert_eq!(
            mermaid_display_cache_key(source, scale, &default_palette),
            mermaid_display_cache_key(source, scale, &test_palette())
        );
    }

    #[test]
    fn semantic_line_count_ignores_comments_blank_lines_and_frontmatter() {
        let source = "---\ntitle: Demo\n---\nflowchart LR\n%% comment\n\nA --> B\nB --> C";
        assert_eq!(semantic_mermaid_line_count(source), 3);
    }

    #[test]
    fn display_scale_never_upscales_complex_diagrams() {
        let simple = "flowchart LR\nA --> B\nB --> C";
        assert_eq!(
            mermaid_display_scale(simple, 240.0, 120.0, 720.0, 960.0),
            1.0
        );

        let complex = std::iter::once("flowchart LR".to_string())
            .chain((0..20).map(|index| format!("A{index} --> A{}", index + 1)))
            .collect::<Vec<_>>()
            .join("\n");
        let scale = mermaid_display_scale(&complex, 260.0, 140.0, 720.0, 960.0);
        // A complex diagram that already fits stays at natural size.
        assert!(scale <= 1.0);
        assert_eq!(scale, 1.0);
        assert!(260.0 * scale <= 720.0 + 0.5);
    }

    #[test]
    fn display_scale_does_not_overgrow_already_wide_diagrams() {
        let complex = std::iter::once("flowchart LR".to_string())
            .chain((0..30).map(|index| format!("A{index} --> A{}", index + 1)))
            .collect::<Vec<_>>()
            .join("\n");
        let scale = mermaid_display_scale(&complex, 1400.0, 400.0, 720.0, 960.0);

        // The column-width clamp keeps the diagram inside the budget.
        assert!(scale < 1.0);
        assert!(1400.0 * scale <= 720.0 + 0.5);
        // Uniform scale keeps the intrinsic aspect ratio intact.
        let display_width = 1400.0 * scale;
        let display_height = 400.0 * scale;
        assert!((display_height / display_width - 400.0 / 1400.0).abs() < 1e-6);
    }

    #[test]
    fn wide_simple_diagram_scales_down_preserving_aspect_ratio() {
        let simple = "flowchart LR\nA --> B\nB --> C";
        let scale = mermaid_display_scale(simple, 1200.0, 600.0, 600.0, 960.0);

        assert!(scale < 1.0);
        assert!(1200.0 * scale <= 600.0 + 0.5);
        // Uniform scale keeps the intrinsic aspect ratio intact.
        let display_width = 1200.0 * scale;
        let display_height = 600.0 * scale;
        assert!((display_height / display_width - 600.0 / 1200.0).abs() < 1e-6);
    }

    #[test]
    fn narrow_simple_diagram_stays_at_unit_scale() {
        let simple = "flowchart LR\nA --> B\nB --> C";
        assert_eq!(
            mermaid_display_scale(simple, 240.0, 120.0, 720.0, 960.0),
            1.0
        );
    }

    #[test]
    fn wide_complex_diagram_is_clamped_by_column_width() {
        let complex = std::iter::once("flowchart LR".to_string())
            .chain((0..40).map(|index| format!("A{index} --> A{}", index + 1)))
            .collect::<Vec<_>>()
            .join("\n");
        let scale = mermaid_display_scale(&complex, 2000.0, 500.0, 640.0, 960.0);

        assert!(scale.is_finite());
        assert!(2000.0 * scale <= 640.0 + 0.5);
        assert!(scale < 1.0);
        // Uniform scale keeps the intrinsic aspect ratio intact.
        let display_width = 2000.0 * scale;
        let display_height = 500.0 * scale;
        assert!((display_height / display_width - 500.0 / 2000.0).abs() < 1e-6);
    }

    #[test]
    fn degenerate_inputs_yield_finite_nonzero_scale() {
        let simple = "flowchart LR\nA --> B";
        let complex = std::iter::once("flowchart LR".to_string())
            .chain((0..20).map(|index| format!("A{index} --> A{}", index + 1)))
            .collect::<Vec<_>>()
            .join("\n");

        for scale in [
            mermaid_display_scale(simple, 0.0, 100.0, 720.0, 960.0),
            mermaid_display_scale(simple, -5.0, 100.0, 720.0, 960.0),
            mermaid_display_scale(simple, 200.0, 100.0, 0.0, 960.0),
            mermaid_display_scale(&complex, 0.0, 0.0, 0.0, 0.0),
        ] {
            assert!(scale.is_finite());
            assert!(scale > 0.0);
        }
    }

    #[test]
    fn display_render_reported_size_matches_scale_and_aspect_ratio() {
        let source =
            parse_mermaid_fence_source("```mermaid\nflowchart LR\nA --> B\nB --> C\n```")
                .expect("source");
        let palette = test_palette();
        let rendered =
            render_mermaid_svg_for_display_with(&source, 720.0, 960.0, &palette, test_renderer)
                .expect("display svg");

        let display_width = rendered.display_width;
        let display_height = rendered.display_height;
        assert!(display_width > 0.0 && display_height > 0.0);

        // Recover the intrinsic size from the reported display size and scale.
        let intrinsic_width = display_width / rendered.display_scale;
        let intrinsic_height = display_height / rendered.display_scale;
        assert!(display_width <= 720.0 + 0.5);

        // The reported scale is consistent with the scale function itself.
        let scale = mermaid_display_scale(
            &source.body,
            intrinsic_width,
            intrinsic_height,
            720.0,
            960.0,
        );
        assert!((scale - rendered.display_scale).abs() < 1e-3);

        // Uniform scaling preserves the intrinsic aspect ratio.
        assert!(
            (display_height / display_width - intrinsic_height / intrinsic_width).abs() < 1e-3
        );
    }

    #[test]
    fn display_cache_key_changes_with_scale() {
        let source = "flowchart LR\nA --> B";
        let palette = test_palette();
        assert_ne!(
            mermaid_display_cache_key(source, 1.0, &palette),
            mermaid_display_cache_key(source, 2.0, &palette)
        );
    }

    #[test]
    fn display_svg_scaling_rewrites_root_dimensions() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50" viewBox="0 0 100 50"><rect width="100" height="50"/></svg>"#;
        let (scaled, size) = scale_mermaid_svg_for_display(svg, 2.0).expect("scaled svg");

        assert_eq!(
            size,
            MermaidSvgSize {
                width: 200.0,
                height: 100.0
            }
        );
        assert!(scaled.contains(r#"width="200.000""#));
        assert!(scaled.contains(r#"height="100.000""#));
        assert!(scaled.contains(r#"viewBox="0 0 100 50""#));
    }

    #[test]
    fn display_svg_scaling_removes_responsive_root_attrs() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="100%" style="max-width: 240px; aspect-ratio: 2;" viewBox="0 0 120 60"><text>x</text></svg>"#;
        let (scaled, size) = scale_mermaid_svg_for_display(svg, 1.5).expect("scaled svg");

        assert_eq!(
            size,
            MermaidSvgSize {
                width: 180.0,
                height: 90.0
            }
        );
        let root = &scaled[..scaled.find('>').unwrap()];
        assert!(root.contains(r#"width="180.000""#));
        assert!(root.contains(r#"height="90.000""#));
        assert!(!root.contains("100%"));
        assert!(!root.contains("max-width"));
        assert!(!root.contains("style="));
    }

    #[test]
    fn display_svg_scaling_honors_sub_tenth_scales() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50" viewBox="0 0 100 50"><rect width="100" height="50"/></svg>"#;
        let (scaled, size) = scale_mermaid_svg_for_display(svg, 0.05).expect("scaled svg");

        // Display size must be base_size * 0.05, NOT clamped up to base_size * 0.1.
        assert!((size.width - 100.0 * 0.05).abs() < 0.01);
        assert!((size.height - 50.0 * 0.05).abs() < 0.01);
        assert!(size.width > 0.0 && size.height > 0.0);
        assert!(scaled.contains(r#"width="5.000""#));
        assert!(scaled.contains(r#"height="2.500""#));
    }

    #[test]
    fn display_cache_key_separates_sub_tenth_scales_and_is_stable() {
        let source = "flowchart LR\nA --> B";
        let palette = test_palette();

        let key_005 = mermaid_display_cache_key(source, 0.05, &palette);
        let key_01 = mermaid_display_cache_key(source, 0.1, &palette);
        assert_ne!(key_005, key_01);

        // Repeated calls with the same scale produce identical keys.
        assert_eq!(key_005, mermaid_display_cache_key(source, 0.05, &palette));
        assert_eq!(key_01, mermaid_display_cache_key(source, 0.1, &palette));
    }

    #[test]
    fn degenerate_scales_normalize_to_one_for_rewrite_and_key() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50" viewBox="0 0 100 50"><rect width="100" height="50"/></svg>"#;
        for scale in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            let (_, size) = scale_mermaid_svg_for_display(svg, scale).expect("scaled svg");
            assert_eq!(size.width, 100.0);
            assert_eq!(size.height, 50.0);

            let palette = test_palette();
            let key = mermaid_display_cache_key("flowchart LR\nA --> B", scale, &palette);
            assert_eq!(key, mermaid_display_cache_key("flowchart LR\nA --> B", 1.0, &palette));
        }
    }

    #[test]
    fn renders_basic_flowchart_svg() {
        let svg = render_mermaid_to_svg("flowchart LR\nA --> B", &test_palette()).expect("svg");
        assert!(svg.contains("<svg"));
        assert!(svg.contains("</svg>"));
    }

    #[test]
    fn themed_render_has_no_leftover_white_background() {
        let svg = render_mermaid_to_svg("flowchart LR\nA --> B", &test_palette()).expect("svg");
        assert!(!svg.to_ascii_uppercase().contains("#FFFFFF"));
    }

    #[test]
    fn display_render_uses_scaled_intrinsic_size() {
        let source =
            parse_mermaid_fence_source("```mermaid\nflowchart LR\nA --> B\n```").expect("source");
        let rendered = render_mermaid_svg_for_display(&source, 720.0, 960.0, &test_palette())
            .expect("display svg");

        assert!(rendered.display_width > 1.0);
        assert!(rendered.display_height > 1.0);
        assert!(rendered.display_scale <= 1.0);
        assert!(
            rendered
                .svg
                .contains(&format!("width=\"{:.3}\"", rendered.display_width))
        );
        assert!(
            rendered
                .svg
                .contains(&format!("height=\"{:.3}\"", rendered.display_height))
        );
        assert!(rendered.path.exists());
    }

    #[test]
    fn invalid_mermaid_returns_error() {
        assert!(
            render_mermaid_to_svg("not a real mermaid diagram ::::", &test_palette()).is_err()
        );
    }

    #[test]
    fn display_cache_hit_does_not_call_renderer_again() {
        let source = unique_mermaid_source("display-cache-hit-does-not-call-renderer-again");
        let palette = test_palette();
        let base_key = mermaid_cache_key(&source.body, &palette);
        let base_path = mermaid_base_cache_path(&base_key).expect("base path");
        remove_cache_file(&base_path);

        reset_renderer_calls(&source.body);
        let first =
            render_mermaid_svg_for_display_with(&source, 720.0, 960.0, &palette, test_renderer)
                .expect("first render");
        assert_eq!(renderer_calls(&source.body), 1);
        let display_path = first.path.clone();

        let second =
            render_mermaid_svg_for_display_with(&source, 720.0, 960.0, &palette, test_renderer)
                .expect("cached render");
        assert_eq!(renderer_calls(&source.body), 1);
        assert_eq!(second.path, display_path);
        // The cached SVG stores dimensions rounded to three decimals, so
        // compare with a small tolerance.
        assert!((second.display_width - first.display_width).abs() < 0.01);
        assert!((second.display_height - first.display_height).abs() < 0.01);

        remove_cache_file(&display_path);
        remove_cache_file(&base_path);
    }

    #[test]
    fn oversized_display_cache_hit_reports_fitted_dimensions() {
        let body = std::iter::once("flowchart LR".to_string())
            .chain((0..24).map(|index| {
                format!(
                    "A{index}[Node {index} with a long descriptive label] --> B{}",
                    index + 1
                )
            }))
            .collect::<Vec<_>>()
            .join("\n");
        let source = MermaidSource {
            raw: format!("```mermaid\n{body}\n```"),
            body: body.clone(),
            info: "mermaid".to_string(),
        };
        let palette = test_palette();
        let available_width = 240.0;

        let base_key = mermaid_cache_key(&body, &palette);
        let base_path = mermaid_base_cache_path(&base_key).expect("base path");
        remove_cache_file(&base_path);

        let first = render_mermaid_svg_for_display_with(
            &source,
            available_width,
            960.0,
            &palette,
            test_renderer,
        )
        .expect("first render");
        assert!(first.display_scale < 1.0);
        assert!(first.display_width <= available_width + 0.5);

        // Sanity check the fixture: the intrinsic width must exceed the budget.
        let intrinsic_width = first.display_width / first.display_scale;
        assert!(intrinsic_width > available_width);

        let second = render_mermaid_svg_for_display_with(
            &source,
            available_width,
            960.0,
            &palette,
            test_renderer,
        )
        .expect("cached render");
        // The second render must be a display-cache hit.
        assert_eq!(second.path, first.path);
        // The cached SVG stores dimensions rounded to three decimals, so
        // compare with a small tolerance.
        assert!((second.display_width - first.display_width).abs() < 0.01);
        assert!((second.display_height - first.display_height).abs() < 0.01);
        assert_eq!(second.display_scale, first.display_scale);
        assert!(second.display_width <= available_width + 0.5);

        // Both renders report dimensions equal to intrinsic size * scale.
        for rendered in [&first, &second] {
            assert!((rendered.display_width - intrinsic_width * rendered.display_scale).abs() < 0.5);
            let intrinsic_height = first.display_height / first.display_scale;
            assert!(
                (rendered.display_height - intrinsic_height * rendered.display_scale).abs() < 0.5
            );
        }

        remove_cache_file(&second.path);
        remove_cache_file(&base_path);
    }

    #[test]
    fn display_size_prefers_explicit_root_dimensions_over_viewbox() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="120.000" height="60.000" viewBox="0 0 600 300"><rect/></svg>"#;
        assert_eq!(
            mermaid_svg_display_size(svg).expect("display size"),
            MermaidSvgSize {
                width: 120.0,
                height: 60.0
            }
        );

        // Responsive width falls back to the viewBox-first intrinsic size.
        let responsive = r#"<svg xmlns="http://www.w3.org/2000/svg" width="100%" viewBox="0 0 600 300"><rect/></svg>"#;
        assert_eq!(
            mermaid_svg_display_size(responsive).expect("fallback size"),
            MermaidSvgSize {
                width: 600.0,
                height: 300.0
            }
        );
    }

    #[test]
    fn display_cache_miss_reuses_base_cache() {
        let source = unique_mermaid_source("display-cache-miss-reuses-base-cache");
        let palette = test_palette();
        let base_key = mermaid_cache_key(&source.body, &palette);
        let base_path = mermaid_base_cache_path(&base_key).expect("base path");
        remove_cache_file(&base_path);

        reset_renderer_calls(&source.body);
        let first =
            render_mermaid_svg_for_display_with(&source, 720.0, 960.0, &palette, test_renderer)
                .expect("first render");
        assert_eq!(renderer_calls(&source.body), 1);
        remove_cache_file(&first.path);

        let second =
            render_mermaid_svg_for_display_with(&source, 720.0, 960.0, &palette, test_renderer)
                .expect("display rebuild");
        assert_eq!(renderer_calls(&source.body), 1);
        assert!(second.path.exists());
        assert_eq!(second.display_width, first.display_width);
        assert_eq!(second.display_height, first.display_height);

        remove_cache_file(&second.path);
        remove_cache_file(&base_path);
    }

    #[test]
    fn display_scale_change_reuses_base_cache_with_new_display_file() {
        let source = unique_mermaid_source("display-scale-change-reuses-base-cache");
        let palette = test_palette();
        let base_key = mermaid_cache_key(&source.body, &palette);
        let base_path = mermaid_base_cache_path(&base_key).expect("base path");
        remove_cache_file(&base_path);

        reset_renderer_calls(&source.body);
        let narrow =
            render_mermaid_svg_for_display_with(&source, 240.0, 320.0, &palette, test_renderer)
                .expect("narrow render");
        assert_eq!(renderer_calls(&source.body), 1);

        let wide =
            render_mermaid_svg_for_display_with(&source, 900.0, 1200.0, &palette, test_renderer)
                .expect("wide render");
        assert_eq!(renderer_calls(&source.body), 1);
        assert!(wide.path.exists());

        remove_cache_file(&narrow.path);
        remove_cache_file(&wide.path);
        remove_cache_file(&base_path);
    }

    #[test]
    fn recolor_maps_every_palette_entry() {
        let palette = test_palette();
        let svg = "#FFFFFF #0F172A #F8FAFC #F1F5F9 #64748B #94A3B8 #CBD5E1 #FFF7ED #FDBA74 #E2E8F0";
        let recolored = recolor_mermaid_svg(svg, &palette);
        let expected = [
            &palette.background,
            &palette.text,
            &palette.node_fill,
            &palette.alt_node_fill,
            &palette.primary_line,
            &palette.secondary_line,
            &palette.subtle_line,
            &palette.note_fill,
            &palette.note_border,
            &palette.activation_fill,
        ]
        .iter()
        .map(|value| value.as_str())
        .collect::<Vec<_>>()
        .join(" ");
        assert_eq!(recolored, expected);
    }

    #[test]
    fn recolor_is_single_pass_not_chained() {
        let palette = custom_palette();
        let svg = r##"<rect fill="#FFFFFF"/><rect fill="#F8FAFC"/>"##;
        let recolored = recolor_mermaid_svg(svg, &palette);

        // A chained `.replace("#FFFFFF", "#F8FAFC").replace("#F8FAFC", "#ABCDEF")`
        // would turn both rects into #ABCDEF, because the first replacement's
        // output becomes the second replacement's input. A single pass must
        // not re-scan text it just wrote, so only the originally-#F8FAFC rect
        // becomes #ABCDEF.
        assert_eq!(
            recolored,
            r##"<rect fill="#F8FAFC"/><rect fill="#ABCDEF"/>"##
        );
    }

    #[test]
    fn recolor_leaves_unknown_colors_untouched() {
        let palette = test_palette();
        let svg = r##"<rect fill="#123456"/>"##;
        assert_eq!(recolor_mermaid_svg(svg, &palette), svg);
    }

    #[test]
    fn recolor_matches_lowercase_hex() {
        let palette = test_palette();
        let svg = r##"<rect fill="#0f172a"/>"##;
        let recolored = recolor_mermaid_svg(svg, &palette);
        assert_eq!(recolored, format!(r#"<rect fill="{}"/>"#, palette.text));
    }

    #[test]
    fn recolor_leaves_non_six_digit_hex_forms_untouched() {
        let palette = test_palette();
        let three_digit = r##"<rect fill="#abc"/>"##;
        let eight_digit = r##"<rect fill="#0F172A80"/>"##;
        assert_eq!(recolor_mermaid_svg(three_digit, &palette), three_digit);
        assert_eq!(recolor_mermaid_svg(eight_digit, &palette), eight_digit);
    }

    #[test]
    fn recolor_maps_sequence_note_and_activation_colors() {
        let palette = test_palette();
        let svg = r##"<path d="M 0 0 L 10 0 L 10 10 Z" fill="#FFF7ED" stroke="#FDBA74" stroke-width="1.1"/><circle cx="1" cy="1" r="5" fill="#E2E8F0"/>"##;
        let recolored = recolor_mermaid_svg(svg, &palette);
        assert_eq!(
            recolored,
            format!(
                r##"<path d="M 0 0 L 10 0 L 10 10 Z" fill="{}" stroke="{}" stroke-width="1.1"/><circle cx="1" cy="1" r="5" fill="{}"/>"##,
                palette.note_fill, palette.note_border, palette.activation_fill
            )
        );
        assert!(!recolored.contains("#FFF7ED"));
        assert!(!recolored.contains("#FDBA74"));
        assert!(!recolored.contains("#E2E8F0"));
    }
}
