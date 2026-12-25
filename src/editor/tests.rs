use crate::editor::status_bar::count_words;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{
    AnyWindowHandle, AppContext, ClickEvent, Entity, EntityId, KeyDownEvent, Keystroke, Modifiers,
    Point, TestAppContext, VisualTestContext,
};

use super::search::{SearchField, load_search_preferences};
use super::{Editor, MountedRun, UndoSelectionSnapshot, ViewMode};
use crate::components::{
    BlockKind, CloseWindow, Find, FindNext, FindPrevious, FocusNext, ImageReferenceDefinitions,
    ImageResolvedSource, InlineTextTree, Newline, QuitApplication, Replace, SaveDocument,
    ShortcutCommand, TableCellInlineImageSegment, TableColumnAlignment,
    parse_table_cell_inline_images, superscript_ordinal,
};
use crate::export::ExportFormat;
use crate::i18n::{I18nManager, I18nStrings};
use crate::theme::{Theme, ThemeManager};
fn init_editor_test_app(cx: &mut TestAppContext) {
    cx.update(|cx| {
        I18nManager::init(cx);
        ThemeManager::init(cx);
        crate::components::init(cx);
    });
}

fn temp_markdown_path(test_name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before unix epoch")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "velotype-{test_name}-{}-{nanos}.md",
        std::process::id()
    ))
}

fn temp_export_path(test_name: &str, extension: &str) -> PathBuf {
    let mut path = temp_markdown_path(test_name);
    path.set_extension(extension);
    path
}

fn redraw(cx: &mut gpui::VisualTestContext) {
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
}

fn primary_shortcut_keystroke(command: ShortcutCommand) -> String {
    crate::components::default_primary_shortcut_key(command)
        .expect("command has a default key")
}

fn select_all_keystroke() -> String {
    primary_shortcut_keystroke(ShortcutCommand::SelectAll)
}

#[gpui::test]
async fn html_badges_keep_loaded_images_across_source_focus_round_trips(cx: &mut TestAppContext) {
    use gpui::http_client::{AsyncBody, FakeHttpClient, Response};
    use std::sync::{Arc, Mutex};

    init_editor_test_app(cx);
    let requests = Arc::new(Mutex::new(Vec::new()));
    cx.update(|cx| {
        let requests = requests.clone();
        cx.set_http_client(FakeHttpClient::create(move |request| {
            requests.lock().unwrap().push(request.uri().to_string());
            async move {
                Ok(Response::builder().status(200).body(AsyncBody::from(
                    "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"80\" height=\"20\"><rect width=\"80\" height=\"20\"/></svg>"
                ))?)
            }
        }));
    });
    let markdown = "<div align=\"center\">\n[![GPUI](https://test.example/GPUI%200.2.svg?logo=rust&color=white)](https://gpui.rs)\n[![Portable](https://test.example/portable.svg)](#features)\n</div>\n\noutside";
    let (editor, cx) = cx.add_window_view(|_, cx| Editor::from_markdown(cx, markdown.into(), None));
    let (html, outside) = editor.read_with(cx, |editor, _| {
        (
            editor.document.root_blocks()[0].clone(),
            editor.document.root_blocks()[1].clone(),
        )
    });
    for block in [&outside, &html, &outside, &html, &outside] {
        editor.update(cx, |editor, cx| {
            editor.pending_focus = Some(block.entity_id());
            cx.notify();
        });
        redraw(cx);
        redraw(cx);
    }
    html.read_with(cx, |block, _| {
        assert_eq!(
            block.record.raw_fallback.as_deref(),
            Some(markdown.split("\n\noutside").next().unwrap())
        );
    });
    let requests = requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        2,
        "unchanged badge URLs must not be downloaded again"
    );
    cx.update(|_, cx| {
        for uri in requests.iter() {
            assert!(matches!(
                cx.fetch_asset::<gpui::ImgResourceLoader>(&gpui::Resource::Uri(uri.clone().into())),
                Some(Ok(_))
            ));
        }
    });
}

#[gpui::test]
async fn picgo_failure_prompt_uses_the_editor_window(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, String::new(), None));
    editor.update(cx, |editor, cx| {
        editor
            .pending_image_paste_prompts
            .push_back(super::ImagePastePrompt::PicGoFallback(
                "upload failed".into(),
            ));
        cx.notify();
        assert_eq!(editor.pending_image_paste_prompts.len(), 1);
    });

    redraw(cx);
    editor.read_with(cx, |editor, _cx| {
        assert!(editor.pending_image_paste_prompts.is_empty());
    });
}

fn activate_visual_window(cx: &mut VisualTestContext) -> AnyWindowHandle {
    cx.update(|window, _cx| window.activate_window());
    cx.run_until_parked();
    cx.cx
        .update(|cx| cx.active_window().expect("window should be active"))
}

#[test]
fn centered_column_ratio_stays_full_before_shrink_start() {
    let theme = Theme::default_theme();
    assert_eq!(Editor::centered_column_ratio(900.0, &theme.dimensions), 1.0);
    assert_eq!(
        Editor::centered_column_ratio(theme.dimensions.centered_shrink_start, &theme.dimensions),
        1.0
    );
}

#[test]
fn centered_column_ratio_reaches_new_minimum() {
    let theme = Theme::default_theme();
    let ratio =
        Editor::centered_column_ratio(theme.dimensions.centered_shrink_end, &theme.dimensions);
    assert!((ratio - 0.58).abs() < f32::EPSILON);
}

#[test]
fn scrollbar_geometry_and_inverse_mapping_stay_aligned() {
    let geometry = Editor::scrollbar_geometry(400.0, 600.0, 300.0);
    assert_eq!(geometry.track_height, 400.0);
    assert!(geometry.thumb_height >= 28.0);
    assert!((geometry.thumb_top - (400.0 - geometry.thumb_height) * 0.5).abs() < 0.001);

    let scroll_y = Editor::scroll_offset_for_thumb_top(
        geometry.thumb_top,
        geometry.track_height,
        geometry.thumb_height,
        geometry.max_scroll_y,
    );
    assert!((scroll_y - 300.0).abs() < 0.001);
}

#[test]
fn scrollbar_offset_mapping_clamps_to_track_bounds() {
    let geometry = Editor::scrollbar_geometry(300.0, 450.0, 0.0);
    assert_eq!(
        Editor::scroll_offset_for_thumb_top(
            -25.0,
            geometry.track_height,
            geometry.thumb_height,
            geometry.max_scroll_y,
        ),
        0.0
    );
    assert_eq!(
        Editor::scroll_offset_for_thumb_top(
            999.0,
            geometry.track_height,
            geometry.thumb_height,
            geometry.max_scroll_y,
        ),
        geometry.max_scroll_y
    );
}

/// Equal-height rows as per-row footprints, the input `rendered_window` takes.
fn uniform_strides(count: usize, height: f32) -> Vec<f32> {
    vec![height; count]
}

#[test]
fn rendered_window_culls_offscreen_rows() {
    // 100 rows of 50px (total 5000). Scroll 2000, viewport 400 -> band [2000, 2400].
    let strides = uniform_strides(100, 50.0);
    let window = Editor::rendered_window(&strides, 2000.0, 400.0, 0.0, None);

    // Row i spans [50i, 50i+50). bottom>=2000 -> i>=39; top<=2400 -> i<=48.
    assert_eq!(window.run_start, 39);
    assert_eq!(window.run_end, 49);
    assert!((window.top_h - 1950.0).abs() < 0.01);
    assert!((window.bottom_h - 2550.0).abs() < 0.01);
}

#[test]
fn rendered_window_keeps_focus_row_mounted() {
    let strides = uniform_strides(100, 50.0);
    // Viewport at the top, caret parked far below at row 80.
    let window = Editor::rendered_window(&strides, 0.0, 400.0, 0.0, Some(80));

    // The caret rides its own island; the rows above it stay culled.
    assert_eq!(window.run_start, 0);
    assert_eq!(window.run_end, 9);
    let island = window.focus_island.expect("caret row stays mounted");
    assert_eq!(island.row, 80);
    assert!((island.lead_h - 3550.0).abs() < 0.01);
}

#[test]
fn rendered_window_focus_above_run_does_not_widen_it() {
    // Reading downward leaves the caret at the top of the document, so the rows
    // between it and the viewport must stay culled.
    let strides = uniform_strides(100, 50.0);
    let window = Editor::rendered_window(&strides, 2000.0, 400.0, 0.0, Some(0));

    assert_eq!(window.run_start, 39);
    assert_eq!(window.run_end, 49);
    let island = window.focus_island.expect("caret row stays mounted");
    assert_eq!(island.row, 0);
    assert_eq!(island.lead_h, 0.0);
    assert!((window.top_h - 1900.0).abs() < 0.01);
}

#[test]
fn rendered_window_focus_inside_run_needs_no_island() {
    let strides = uniform_strides(100, 50.0);
    let window = Editor::rendered_window(&strides, 2000.0, 400.0, 0.0, Some(42));

    assert_eq!(window.run_start, 39);
    assert_eq!(window.run_end, 49);
    assert_eq!(window.focus_island, None);
}

#[test]
fn rendered_window_tracks_current_scroll_offset() {
    // Scrolling by one row's height shifts the mounted run by exactly one row.
    let strides = uniform_strides(100, 50.0);

    let low = Editor::rendered_window(&strides, 2000.0, 400.0, 0.0, None);
    let high = Editor::rendered_window(&strides, 2050.0, 400.0, 0.0, None);

    assert_eq!(low.run_start, 39);
    assert_eq!(low.run_end, 49);
    assert_eq!(high.run_start, low.run_start + 1);
    assert_eq!(high.run_end, low.run_end + 1);
}

#[test]
fn rendered_window_has_no_spacer_at_document_edges() {
    let strides = uniform_strides(50, 40.0); // total 2000

    let at_top = Editor::rendered_window(&strides, 0.0, 400.0, 0.0, None);
    assert_eq!(at_top.run_start, 0);
    assert_eq!(at_top.top_h, 0.0);
    assert!(at_top.bottom_h > 0.0);

    let at_bottom = Editor::rendered_window(&strides, 1600.0, 400.0, 0.0, None);
    assert_eq!(at_bottom.run_end, 50);
    assert_eq!(at_bottom.bottom_h, 0.0);
    assert!(at_bottom.top_h > 0.0);
}

#[test]
fn rendered_window_preserves_total_height() {
    let strides = uniform_strides(200, 37.0);
    let total: f32 = strides.iter().sum();

    for &(scroll_y, viewport_height, focus) in &[
        (0.0f32, 500.0f32, None),
        (3000.0, 500.0, None),
        (37.0 * 150.0, 37.0 * 5.0, Some(10usize)),
    ] {
        let window = Editor::rendered_window(&strides, scroll_y, viewport_height, 200.0, focus);
        let rendered: f32 = strides[window.run_start..window.run_end].iter().sum();
        let island: f32 = window
            .focus_island
            .map_or(0.0, |island| island.lead_h + strides[island.row]);
        assert!(
            (window.top_h + rendered + island + window.bottom_h - total).abs() < 0.01,
            "height invariant broken at scroll {scroll_y}"
        );
    }
}

#[test]
fn rendered_window_estimated_row_keeps_culling_active() {
    // Row 60 is an estimated (unmeasured) row; it must not disable culling.
    let mut strides = uniform_strides(100, 50.0);
    strides[60] = 20.0;

    let window = Editor::rendered_window(&strides, 0.0, 400.0, 0.0, None);
    assert_eq!(window.run_start, 0);
    assert!(
        window.run_end < strides.len(),
        "a single estimated row must not disable culling"
    );
}

#[test]
fn rendered_window_all_estimated_windows_near_top() {
    // Cold start: all rows estimated. At the top the window still covers the
    // first rows, so the viewport is never blank while heights are learned.
    let strides = uniform_strides(500, 20.0);

    let window = Editor::rendered_window(&strides, 0.0, 400.0, 0.0, None);
    assert_eq!(window.run_start, 0);
    assert!(window.run_end < strides.len());
    // A viewport-plus-band worth of rows, not the whole document.
    assert!(window.run_end >= 20);
}

#[test]
fn rendered_window_scrolled_past_estimates_mounts_trailing_run() {
    // Rows the window has never mounted are lower bounds, so the scroll offset
    // can sit past their running sum. The tail must still fill the viewport.
    let strides = uniform_strides(100, 20.0); // total 2000
    let window = Editor::rendered_window(&strides, 9000.0, 400.0, 200.0, None);

    assert_eq!(window.run_end, 100);
    assert_eq!(window.bottom_h, 0.0);
    let mounted: f32 = strides[window.run_start..window.run_end].iter().sum();
    assert!(
        mounted >= 600.0,
        "a viewport plus overdraw must stay mounted, got {mounted}px"
    );
}

#[gpui::test]
async fn footprints_are_dropped_when_the_scroll_column_changes_shape(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // Footprints are read back by child index, so anything added to the scroll
    // column would pair them with the wrong rows. The count has to be re-checked
    // rather than assumed, or the mismatch is silent.
    let markdown = (0..60)
        .map(|index| format!("## Section {index}\n\nParagraph {index}.\n"))
        .collect::<Vec<_>>()
        .join("\n");
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }

    editor.read_with(cx, |editor, _cx| {
        let run = editor.prev_mounted_run.expect("a run was mounted");
        assert!(
            editor.mounted_run_is_addressable(run),
            "the run the column just emitted must be readable"
        );
        for drift in [run.child_count + 1, run.child_count - 1] {
            assert!(
                !editor.mounted_run_is_addressable(MountedRun {
                    child_count: drift,
                    ..run
                }),
                "a column emitting {drift} children instead of {} must not be trusted",
                run.child_count
            );
        }
    });
}

#[gpui::test]
async fn reading_to_the_bottom_leaves_the_caret_row_behind(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // Scrolling never moves the caret, so it stays where the document loaded.
    // The rows between it and the viewport must not ride along.
    let markdown = (0..200)
        .map(|index| format!("## Section {index}\n\nParagraph body for section {index}.\n"))
        .collect::<Vec<_>>()
        .join("\n");
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }

    for _ in 0..10 {
        editor.update(cx, |editor, _cx| {
            let max = editor.scroll_handle.max_offset().y;
            editor
                .scroll_handle
                .set_offset(gpui::point(gpui::px(0.0), -max));
        });
        redraw(cx);
        redraw(cx);
    }

    editor.read_with(cx, |editor, _cx| {
        let run = editor.prev_mounted_run.expect("a run was mounted");
        let (run_start, run_end) = (run.row_start, run.row_end);
        let rows = editor.document.visible_blocks().len();
        assert!(
            run_start > 0,
            "the caret's row dragged the whole prefix on screen"
        );
        assert!(
            run_end - run_start < rows / 4,
            "{} of {rows} rows mounted at the bottom of the document",
            run_end - run_start
        );
    });
}

#[gpui::test]
async fn document_present_on_the_first_frame_is_measured_at_the_real_width(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    // Launching with a file renders one frame before the scroll bounds exist,
    // collapsing the content column to its floor so every block wraps a
    // character per line. Caching those footprints would size the document from
    // a layout the reader never sees.
    let markdown = (0..40)
        .map(|index| {
            format!(
                "## Section {index}\n\nA paragraph with enough words in it to wrap many times over \
                 once the content column narrows to a sliver.\n"
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));

    for _ in 0..4 {
        redraw(cx);
    }

    editor.read_with(cx, |editor, _cx| {
        let widest = editor
            .row_stride_cache
            .values()
            .fold(0.0f32, |widest, stride| widest.max(*stride));
        assert!(
            widest > 0.0 && widest < 200.0,
            "headings and one-line paragraphs cannot be {widest}px tall; \
             the first frame's collapsed column was cached"
        );
        let run = editor.prev_mounted_run.expect("a run was mounted");
        assert_eq!(
            run.row_start, 0,
            "the top of the document must stay mounted"
        );
        assert!(
            run.row_end > 8,
            "only {} rows mounted, so the viewport is mostly spacer",
            run.row_end
        );
    });
}

/// Builds one PNG chunk (length, type, payload, CRC-32) for the test fixtures.
fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut chunk = Vec::with_capacity(data.len() + 12);
    chunk.extend_from_slice(&(data.len() as u32).to_be_bytes());
    chunk.extend_from_slice(kind);
    chunk.extend_from_slice(data);
    let mut crc = 0xFFFF_FFFFu32;
    for byte in &chunk[4..chunk.len() - 4] {
        crc ^= *byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    chunk.extend_from_slice(&(!crc).to_be_bytes());
    chunk
}

/// Writes a valid RGB PNG with the given pixel size so the editor's header
/// probe and GPUI's decoder both agree on its natural dimensions.
fn write_test_png(path: &std::path::Path, width: u32, height: u32) {
    use std::io::Write;

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(2); // color type: truecolor RGB
    ihdr.extend_from_slice(&[0, 0, 0]); // compression, filter, interlace

    let mut raw = Vec::with_capacity(height as usize * (1 + width as usize * 3));
    for _ in 0..height {
        raw.push(0); // no filter
        for _ in 0..width {
            raw.extend_from_slice(&[0x80, 0x40, 0x20]);
        }
    }
    let mut encoder =
        flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder
        .write_all(&raw)
        .expect("compress png scanlines");
    let idat = encoder.finish().expect("finish png deflate stream");

    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(&png_chunk(b"IHDR", &ihdr));
    png.extend_from_slice(&png_chunk(b"IDAT", &idat));
    png.extend_from_slice(&png_chunk(b"IEND", &[]));
    fs::write(path, png).expect("write test png");
}

/// A standalone image followed by a trailing paragraph: the trailing row keeps
/// the image row from being the run's last row, so its measured footprint is
/// cached in `row_stride_cache` like a real reading session.
fn image_column_fit_markdown(image_path: &std::path::Path) -> String {
    format!("![wide]( {} )\n\ntail paragraph after the image\n", image_path.display())
}

/// The paragraph-block column budget the render path uses for standalone
/// images: the centered column minus the block's horizontal padding.
fn paragraph_image_column_budget(viewport_width: f32) -> f32 {
    let theme = Theme::default_theme();
    let d = &theme.dimensions;
    let column = Editor::centered_column_width(viewport_width, d);
    (column - d.block_padding_x * 2.0).max(160.0)
}

/// Mounts an image document, drives frames until the render probe has recorded
/// the painted image element's bounds, and returns those bounds plus the
/// window's viewport width. The probe registry is thread-local and cleared
/// here so each measurement reads only this document's image.
fn mount_image_document_and_read_painted_bounds(
    cx: &mut TestAppContext,
    markdown: String,
    probe_key: &str,
) -> (gpui::Bounds<gpui::Pixels>, f32) {
    init_editor_test_app(cx);
    crate::components::Block::clear_painted_media_bounds_for_test();
    let (_editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..4 {
        redraw(cx);
    }
    let viewport_width = cx.update(|window, _cx| f32::from(window.viewport_size().width));
    let bounds = crate::components::Block::painted_media_bounds_for_test(probe_key)
        .expect("the image probe must record the painted image bounds after mounting");
    (bounds, viewport_width)
}

/// Asserts the painted bounds preserve the fixture's natural aspect ratio
/// within 1% or 0.5px, whichever is looser.
fn assert_painted_ratio_preserved(bounds: gpui::Bounds<gpui::Pixels>, natural_w: f32, natural_h: f32) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    assert!(width > 0.0 && height > 0.0, "painted image must have positive size");
    let expected_ratio = natural_h / natural_w;
    let actual_ratio = height / width;
    let tolerance = (expected_ratio * 0.01).max(0.5 / width);
    assert!(
        (actual_ratio - expected_ratio).abs() <= tolerance,
        "painted image ratio {actual_ratio} deviates from the natural {expected_ratio} ratio (painted {width}x{height} for natural {natural_w}x{natural_h})"
    );
}

/// Asserts the painted image is horizontally centered inside its block's
/// painted column box. Image blocks never populate `Block::last_bounds` (they
/// skip `BlockTextElement`), so the block box is reconstructed from the same
/// centered-column geometry the render path budgets against: the column is
/// centered in the viewport and the block's content area is the column minus
/// its horizontal padding, itself centered inside the column. Both insets
/// (image-left to content-left, content-right to image-right) must match
/// within a small tolerance.
fn assert_painted_image_horizontally_centered(
    bounds: gpui::Bounds<gpui::Pixels>,
    viewport_width: f32,
) {
    let theme = Theme::default_theme();
    let d = &theme.dimensions;
    let column_width = Editor::centered_column_width(viewport_width, d);
    let column_left = (viewport_width - column_width) / 2.0;
    let content_left = column_left + d.block_padding_x;
    let content_right = column_left + column_width - d.block_padding_x;
    let image_left = f32::from(bounds.origin.x);
    let image_right = image_left + f32::from(bounds.size.width);
    let left_inset = image_left - content_left;
    let right_inset = content_right - image_right;
    let tolerance = 2.0f32;
    assert!(
        (left_inset - right_inset).abs() <= tolerance,
        "painted image must be centered in its block: left inset {left_inset} vs right inset {right_inset} (image {image_left}..{image_right}, content {content_left}..{content_right})"
    );
}

#[gpui::test]
async fn image_block_fits_document_column_at_default_width(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!(
        "velotype-image-fit-wide-{}-{:?}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before unix epoch")
    ));
    fs::create_dir_all(&dir).expect("create fixture dir");
    let image_path = dir.join("wide.png");
    // 1600x800: natural width far beyond any centered column, 2:1 ratio.
    write_test_png(&image_path, 1600, 800);
    let markdown = image_column_fit_markdown(&image_path);
    // The probe keys image bounds by the resolved local path string, exactly
    // what the markdown `src` resolves to.
    let probe_key = image_path.to_string_lossy().into_owned();

    let (bounds, viewport_width) =
        mount_image_document_and_read_painted_bounds(cx, markdown, &probe_key);

    let painted_width = f32::from(bounds.size.width);
    let budget = paragraph_image_column_budget(viewport_width);
    assert!(
        painted_width <= budget + 0.5,
        "painted image width {painted_width} exceeds the {budget}px column budget"
    );
    assert_painted_ratio_preserved(bounds, 1600.0, 800.0);
    assert_painted_image_horizontally_centered(bounds, viewport_width);

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
async fn media_overlay_image_buttons_expand_and_toggle_source(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!(
        "velotype-media-overlay-{}-{:?}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before unix epoch")
    ));
    fs::create_dir_all(&dir).expect("create fixture dir");
    let image_path = dir.join("wide.png");
    // 3000x500 (6:1): the natural width is far beyond the centered column and
    // the aspect is wide enough that the 420px root max-height ceiling does
    // not cap the fitted width, so expansion (full-viewport budget) and the
    // column clamp are both observable in the painted bounds.
    write_test_png(&image_path, 3000, 500);
    let markdown = image_column_fit_markdown(&image_path);
    // The probe keys image bounds by the resolved local path string, exactly
    // what the markdown `src` resolves to.
    let probe_key = image_path.to_string_lossy().into_owned();

    init_editor_test_app(cx);
    crate::components::Block::clear_painted_media_bounds_for_test();
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..4 {
        redraw(cx);
    }
    let viewport_width = cx.update(|window, _cx| f32::from(window.viewport_size().width));
    let record_id = editor.read_with(cx, |editor, cx| {
        editor.document.root_blocks()[0].read(cx).record.id
    });
    let overlay_key = format!("media-overlay-{record_id}");
    let expand_key = format!("media-expand-{record_id}");
    let source_key = format!("media-source-{record_id}");

    let image_bounds = crate::components::Block::painted_media_bounds_for_test(&probe_key)
        .expect("image probe must record painted bounds after mounting");
    let row = crate::components::Block::painted_media_bounds_for_test(&overlay_key)
        .expect("overlay row probe must record painted bounds after mounting");
    let expand = crate::components::Block::painted_media_bounds_for_test(&expand_key)
        .expect("expand button probe must record painted bounds after mounting");
    let source = crate::components::Block::painted_media_bounds_for_test(&source_key)
        .expect("source button probe must record painted bounds after mounting");

    // 1. The row paints above the media, and both buttons sit inside the row
    //    with no overflow past the block's column bounds.
    let row_bottom = f32::from(row.origin.y) + f32::from(row.size.height);
    let image_top = f32::from(image_bounds.origin.y);
    assert!(
        row_bottom <= image_top + 0.5,
        "overlay row bottom {row_bottom} must paint above the image top {image_top}"
    );
    let row_left = f32::from(row.origin.x);
    let row_right = row_left + f32::from(row.size.width);
    let tolerance = 0.5f32;
    for (label, button) in [("expand", expand), ("source", source)] {
        let button_left = f32::from(button.origin.x);
        let button_right = button_left + f32::from(button.size.width);
        assert!(
            button_left >= row_left - tolerance && button_right <= row_right + tolerance,
            "{label} button {button_left}..{button_right} must sit within the row {row_left}..{row_right}"
        );
    }
    // The two buttons are side by side inside the row: the expand button's
    // right edge does not pass the source button's left edge (gap only adds
    // separation), and neither button overflows the column budget.
    let expand_right = f32::from(expand.origin.x) + f32::from(expand.size.width);
    let source_left = f32::from(source.origin.x);
    assert!(
        expand_right <= source_left + tolerance,
        "expand button right edge {expand_right} must not overlap the source button left edge {source_left}"
    );
    let budget = paragraph_image_column_budget(viewport_width);
    assert!(
        row_right <= row_left + budget + tolerance,
        "overlay row must not overflow the {budget}px column budget"
    );

    // 2. Expansion widens the painted image beyond the unexpanded width but
    //    never past the viewport width nor the image's natural width; clearing
    //    the flag restores the original painted width.
    let unexpanded_width = f32::from(image_bounds.size.width);
    editor.update(cx, |editor, cx| {
        let block = editor.document.root_blocks()[0].clone();
        block.update(cx, |block, _| block.media_expanded = true);
        cx.notify();
    });
    for _ in 0..4 {
        redraw(cx);
    }
    let expanded_bounds = crate::components::Block::painted_media_bounds_for_test(&probe_key)
        .expect("image probe must record painted bounds after expanding");
    let expanded_width = f32::from(expanded_bounds.size.width);
    assert!(
        expanded_width > unexpanded_width,
        "expanded painted width {expanded_width} must exceed the unexpanded width {unexpanded_width}"
    );
    assert!(
        expanded_width <= viewport_width + 0.5,
        "expanded painted width {expanded_width} must never exceed the viewport width {viewport_width}"
    );
    assert!(
        expanded_width <= 3000.0 + 0.5,
        "expanded painted width {expanded_width} must never exceed the image's natural width 3000"
    );
    editor.update(cx, |editor, cx| {
        let block = editor.document.root_blocks()[0].clone();
        block.update(cx, |block, _| block.media_expanded = false);
        cx.notify();
    });
    for _ in 0..4 {
        redraw(cx);
    }
    let restored_bounds = crate::components::Block::painted_media_bounds_for_test(&probe_key)
        .expect("image probe must record painted bounds after collapsing");
    let restored_width = f32::from(restored_bounds.size.width);
    assert!(
        (restored_width - unexpanded_width).abs() <= 0.5,
        "collapsed painted width {restored_width} must return to the original {unexpanded_width}"
    );

    // 3. Source mode drops the painted image while the overlay row stays
    //    painted so the user can toggle back; clearing it restores the image.
    //    The probe registry is thread-local and only overwritten on paint, so
    //    clear it first: a stale image record from the previous frame would
    //    otherwise survive the source-mode frames.
    crate::components::Block::clear_painted_media_bounds_for_test();
    editor.update(cx, |editor, cx| {
        let block = editor.document.root_blocks()[0].clone();
        block.update(cx, |block, _| block.media_source_mode = true);
        cx.notify();
    });
    for _ in 0..4 {
        redraw(cx);
    }
    assert!(
        crate::components::Block::painted_media_bounds_for_test(&probe_key).is_none(),
        "source mode must not record painted image bounds"
    );
    assert!(
        crate::components::Block::painted_media_bounds_for_test(&overlay_key).is_some(),
        "source mode must keep the overlay row painted so the user can toggle back"
    );
    crate::components::Block::clear_painted_media_bounds_for_test();
    editor.update(cx, |editor, cx| {
        let block = editor.document.root_blocks()[0].clone();
        block.update(cx, |block, _| block.media_source_mode = false);
        cx.notify();
    });
    for _ in 0..4 {
        redraw(cx);
    }
    assert!(
        crate::components::Block::painted_media_bounds_for_test(&probe_key).is_some(),
        "leaving source mode must record the image probe again"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// Regression test for the standalone-only media overlay: the `+` / `</>`
/// overlay row must mount only for standalone media blocks (paragraph,
/// bulleted list, task list, numbered list). Images nested inside an HTML
/// block or a table cell still paint their image probe, but no overlay entry
/// (`media-overlay-*` / `media-expand-*` / `media-source-*`) is recorded for
/// those blocks' record ids.
#[gpui::test]
async fn media_overlay_absent_for_html_and_table_cell_images(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!(
        "velotype-media-overlay-nested-{}-{:?}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before unix epoch")
    ));
    fs::create_dir_all(&dir).expect("create fixture dir");
    let image_path = dir.join("nested.png");
    // 3000x1200 (2.5:1): wide enough that the fitted image is observable.
    write_test_png(&image_path, 3000, 1200);
    let src = image_path.to_string_lossy().into_owned();
    let markdown = format!(
        "![standalone]( {src} )\n\n<img src=\"{src}\" alt=\"html\">\n\n| Preview |\n| --- |\n| ![cell]( {src} ) |\n"
    );
    // The probe keys image bounds by the resolved local path string, exactly
    // what the markdown `src` resolves to.
    let probe_key = src.clone();

    init_editor_test_app(cx);
    crate::components::Block::clear_painted_media_bounds_for_test();
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..4 {
        redraw(cx);
    }

    // Locate the three root blocks by kind: the standalone paragraph image,
    // the HTML block whose only content is the `<img>` tag, and the table
    // whose only cell content is a standalone image.
    let (standalone_id, html_id, table_id) = editor.read_with(cx, |editor, cx| {
        let mut standalone_id = None;
        let mut html_id = None;
        let mut table_id = None;
        for block in editor.document.root_blocks() {
            let record_id = block.read(cx).record.id;
            match block.read(cx).kind() {
                BlockKind::Paragraph if block.read(cx).image_runtime().is_some() => {
                    standalone_id = Some(record_id);
                }
                BlockKind::HtmlBlock => html_id = Some(record_id),
                BlockKind::Table => table_id = Some(record_id),
                _ => {}
            }
        }
        (
            standalone_id.expect("standalone paragraph image root"),
            html_id.expect("html block root"),
            table_id.expect("table root"),
        )
    });

    // 1. The standalone paragraph image still mounts the overlay row: all
    //    three probe entries exist for its record id.
    let standalone_overlay = format!("media-overlay-{standalone_id}");
    let standalone_expand = format!("media-expand-{standalone_id}");
    let standalone_source = format!("media-source-{standalone_id}");
    assert!(
        crate::components::Block::painted_media_bounds_for_test(&standalone_overlay).is_some(),
        "standalone paragraph image must mount the overlay row"
    );
    assert!(
        crate::components::Block::painted_media_bounds_for_test(&standalone_expand).is_some(),
        "standalone paragraph image must mount the expand button"
    );
    assert!(
        crate::components::Block::painted_media_bounds_for_test(&standalone_source).is_some(),
        "standalone paragraph image must mount the source button"
    );

    // 2. The nested images still paint their image element: the shared probe
    //    key (the resolved PNG path) is recorded.
    assert!(
        crate::components::Block::painted_media_bounds_for_test(&probe_key).is_some(),
        "nested images must still paint their image probe"
    );

    // 3. No overlay entry exists for the HTML block's or the table's record
    //    ids: nested images mount no media overlay.
    for (label, record_id) in [("html block", html_id), ("table cell", table_id)] {
        for prefix in ["media-overlay", "media-expand", "media-source"] {
            let key = format!("{prefix}-{record_id}");
            assert!(
                crate::components::Block::painted_media_bounds_for_test(&key).is_none(),
                "{label} image must not mount a {prefix} overlay entry"
            );
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

/// Pointer-driven counterpart of `media_overlay_image_buttons_expand_and_toggle_source`:
/// the overlay `+` / `</>` buttons must respond to real simulated pointer
/// input at their painted centers — the same coordinates the painted-bounds
/// probes record — flipping `media_expanded` / `media_source_mode` through the
/// production mouse handlers rather than by writing the flags directly. It
/// also asserts the button clicks are consumed by the buttons: the media
/// element's own click-to-expand gesture (which would surface as
/// `Editor::expanded_image`) and the raw source-reveal edit expansion never
/// fire from overlay clicks.
#[gpui::test]
async fn media_overlay_image_click_toggles_state(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!(
        "velotype-media-overlay-click-{}-{:?}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before unix epoch")
    ));
    fs::create_dir_all(&dir).expect("create fixture dir");
    let image_path = dir.join("wide.png");
    // 3000x500 (6:1): the natural width is far beyond the centered column and
    // the aspect is wide enough that the 420px root max-height ceiling does
    // not cap the fitted width, so expansion (full-viewport budget) and the
    // column clamp are both observable in the painted bounds.
    write_test_png(&image_path, 3000, 500);
    let markdown = image_column_fit_markdown(&image_path);
    // The probe keys image bounds by the resolved local path string, exactly
    // what the markdown `src` resolves to.
    let probe_key = image_path.to_string_lossy().into_owned();

    init_editor_test_app(cx);
    crate::components::Block::clear_painted_media_bounds_for_test();
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..4 {
        redraw(cx);
    }
    let viewport_width = cx.update(|window, _cx| f32::from(window.viewport_size().width));
    let record_id = editor.read_with(cx, |editor, cx| {
        editor.document.root_blocks()[0].read(cx).record.id
    });
    let overlay_key = format!("media-overlay-{record_id}");
    let expand_key = format!("media-expand-{record_id}");
    let source_key = format!("media-source-{record_id}");

    let image_bounds = crate::components::Block::painted_media_bounds_for_test(&probe_key)
        .expect("image probe must record painted bounds after mounting");
    crate::components::Block::painted_media_bounds_for_test(&overlay_key)
        .expect("overlay row probe must record painted bounds after mounting");
    let unexpanded_width = f32::from(image_bounds.size.width);

    // 1. Expansion by click: move the pointer to the `+` button center and
    //    click it. The click must toggle `media_expanded` through the button's
    //    own mouse handler and widen the painted image beyond the unexpanded
    //    width, never past the viewport width.
    let expand = crate::components::Block::painted_media_bounds_for_test(&expand_key)
        .expect("expand button probe must record painted bounds after mounting");
    {
        cx.simulate_mouse_move(expand.center(), None, Modifiers::none());
        cx.simulate_click(expand.center(), Modifiers::none());
    }
    for _ in 0..4 {
        redraw(cx);
    }
    let expanded_state = editor.read_with(cx, |editor, cx| {
        let block = editor.document.root_blocks()[0].clone();
        block.read(cx).media_expanded
    });
    assert!(
        expanded_state,
        "clicking the expand button must set media_expanded via the production handler"
    );
    let expanded_bounds = crate::components::Block::painted_media_bounds_for_test(&probe_key)
        .expect("image probe must record painted bounds after expanding");
    let expanded_width = f32::from(expanded_bounds.size.width);
    assert!(
        expanded_width > unexpanded_width,
        "expanded painted width {expanded_width} must exceed the unexpanded width {unexpanded_width}"
    );
    assert!(
        expanded_width <= viewport_width + 0.5,
        "expanded painted width {expanded_width} must never exceed the viewport width {viewport_width}"
    );

    // Clicking the same point again collapses the image: re-read the button
    // bounds first (the row may be laid out identically, but do not assume it).
    let expand_again = crate::components::Block::painted_media_bounds_for_test(&expand_key)
        .expect("expand button probe must record painted bounds after expanding");
    {
        cx.simulate_mouse_move(expand_again.center(), None, Modifiers::none());
        cx.simulate_click(expand_again.center(), Modifiers::none());
    }
    for _ in 0..4 {
        redraw(cx);
    }
    let collapsed_state = editor.read_with(cx, |editor, cx| {
        let block = editor.document.root_blocks()[0].clone();
        block.read(cx).media_expanded
    });
    assert!(
        !collapsed_state,
        "clicking the expand button again must clear media_expanded"
    );
    let restored_bounds = crate::components::Block::painted_media_bounds_for_test(&probe_key)
        .expect("image probe must record painted bounds after collapsing");
    let restored_width = f32::from(restored_bounds.size.width);
    assert!(
        (restored_width - unexpanded_width).abs() <= 0.5,
        "collapsed painted width {restored_width} must return to the original {unexpanded_width}"
    );

    // 2. Source toggle by click: the `</>` button flips `media_source_mode`,
    //    which drops the painted image probe while the overlay row stays
    //    painted so the user can toggle back.
    let source = crate::components::Block::painted_media_bounds_for_test(&source_key)
        .expect("source button probe must record painted bounds after mounting");
    {
        cx.simulate_mouse_move(source.center(), None, Modifiers::none());
        cx.simulate_click(source.center(), Modifiers::none());
    }
    for _ in 0..4 {
        redraw(cx);
    }
    let source_state = editor.read_with(cx, |editor, cx| {
        let block = editor.document.root_blocks()[0].clone();
        block.read(cx).media_source_mode
    });
    assert!(
        source_state,
        "clicking the source button must set media_source_mode via the production handler"
    );
    crate::components::Block::clear_painted_media_bounds_for_test();
    for _ in 0..4 {
        redraw(cx);
    }
    assert!(
        crate::components::Block::painted_media_bounds_for_test(&probe_key).is_none(),
        "source mode must not record painted image bounds"
    );
    assert!(
        crate::components::Block::painted_media_bounds_for_test(&overlay_key).is_some(),
        "source mode must keep the overlay row painted so the user can toggle back"
    );

    // Clicking `</>` again leaves source mode and the image probe is recorded
    // once more.
    let source_again = crate::components::Block::painted_media_bounds_for_test(&source_key)
        .expect("source button probe must record painted bounds in source mode");
    {
        cx.simulate_mouse_move(source_again.center(), None, Modifiers::none());
        cx.simulate_click(source_again.center(), Modifiers::none());
    }
    for _ in 0..4 {
        redraw(cx);
    }
    let source_off = editor.read_with(cx, |editor, cx| {
        let block = editor.document.root_blocks()[0].clone();
        block.read(cx).media_source_mode
    });
    assert!(
        !source_off,
        "clicking the source button again must clear media_source_mode"
    );
    crate::components::Block::clear_painted_media_bounds_for_test();
    for _ in 0..4 {
        redraw(cx);
    }
    assert!(
        crate::components::Block::painted_media_bounds_for_test(&probe_key).is_some(),
        "leaving source mode must record the image probe again"
    );

    // 3. Click consumption: the overlay button clicks must not reach the media
    //    element's own mouse handler. If they did, the block would emit
    //    `BlockEvent::RequestExpandImage` (surfacing as `Editor::expanded_image`)
    //    and/or enter the raw source-reveal edit expansion; neither may happen.
    let expanded_image = editor.read_with(cx, |editor, _cx| editor.expanded_image.is_some());
    assert!(
        !expanded_image,
        "overlay button clicks must be consumed by the buttons: no fullscreen image expansion may be requested"
    );
    let image_edit_expanded = editor.read_with(cx, |editor, cx| {
        let block = editor.document.root_blocks()[0].clone();
        block.read(cx).image_edit_expanded()
    });
    assert!(
        !image_edit_expanded,
        "overlay button clicks must not enter the raw source-reveal edit expansion"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// Height-cap regression test for the media overlay: a 4:3 image whose
/// collapsed painted height sits at the 420px root height ceiling must, once
/// expanded through a real pointer click on the overlay `+` button, paint
/// taller than that ceiling (the height cap is dropped while expanded) while
/// still fitting inside the viewport horizontally, preserving the natural
/// aspect ratio and never upscaling past the natural 1600x1200 size. Clicking
/// `+` again restores the collapsed painted width and height.
#[gpui::test]
async fn media_overlay_image_expanded_fits_viewport_without_height_cap(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!(
        "velotype-media-overlay-height-cap-{}-{:?}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before unix epoch")
    ));
    fs::create_dir_all(&dir).expect("create fixture dir");
    let image_path = dir.join("four_by_three.png");
    // 1600x1200 (4:3): the natural height is tall enough that the collapsed
    // fit is height-capped at the 420px root ceiling, and the expanded fit
    // (width budget = full viewport width, no height ceiling) must paint
    // taller than that ceiling while staying inside the viewport.
    write_test_png(&image_path, 1600, 1200);
    let markdown = image_column_fit_markdown(&image_path);
    // The probe keys image bounds by the resolved local path string, exactly
    // what the markdown `src` resolves to.
    let probe_key = image_path.to_string_lossy().into_owned();

    init_editor_test_app(cx);
    crate::components::Block::clear_painted_media_bounds_for_test();
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..4 {
        redraw(cx);
    }
    let viewport_width = cx.update(|window, _cx| f32::from(window.viewport_size().width));
    let record_id = editor.read_with(cx, |editor, cx| {
        editor.document.root_blocks()[0].read(cx).record.id
    });
    let expand_key = format!("media-expand-{record_id}");

    let image_bounds = crate::components::Block::painted_media_bounds_for_test(&probe_key)
        .expect("image probe must record painted bounds after mounting");
    let collapsed_width = f32::from(image_bounds.size.width);
    let collapsed_height = f32::from(image_bounds.size.height);

    // 1. Collapsed state: the painted image is height-capped at the 420px
    //    root ceiling (the 4:3 natural height exceeds what the column budget
    //    alone would allow, so the ceiling binds).
    const ROOT_HEIGHT_CAP: f32 = 420.0;
    assert!(
        collapsed_height <= ROOT_HEIGHT_CAP + 0.5,
        "collapsed painted height {collapsed_height} must stay at or below the {ROOT_HEIGHT_CAP}px root height cap (painted {collapsed_width}x{collapsed_height})"
    );

    // 2. Expansion by click: move the pointer to the `+` button center and
    //    click it, then assert the painted image grows past both the collapsed
    //    size and the collapsed height cap while fitting the viewport.
    let expand = crate::components::Block::painted_media_bounds_for_test(&expand_key)
        .expect("expand button probe must record painted bounds after mounting");
    {
        cx.simulate_mouse_move(expand.center(), None, Modifiers::none());
        cx.simulate_click(expand.center(), Modifiers::none());
    }
    for _ in 0..4 {
        redraw(cx);
    }
    let expanded_bounds = crate::components::Block::painted_media_bounds_for_test(&probe_key)
        .expect("image probe must record painted bounds after expanding");
    let expanded_width = f32::from(expanded_bounds.size.width);
    let expanded_height = f32::from(expanded_bounds.size.height);
    assert!(
        expanded_width > collapsed_width,
        "expanded painted width {expanded_width} must exceed the collapsed width {collapsed_width}"
    );
    assert!(
        expanded_width <= viewport_width + 0.5,
        "expanded painted width {expanded_width} must never exceed the viewport width {viewport_width}"
    );
    assert!(
        expanded_height > collapsed_height && expanded_height > ROOT_HEIGHT_CAP + 0.5,
        "expanded painted height {expanded_height} must exceed both the collapsed height {collapsed_height} and the {ROOT_HEIGHT_CAP}px height cap, proving the cap no longer applies while expanded"
    );
    // The natural 4:3 ratio is preserved and the image is never upscaled past
    // its natural 1600x1200 size.
    assert_painted_ratio_preserved(expanded_bounds, 1600.0, 1200.0);
    assert!(
        expanded_width <= 1600.0 + 0.5 && expanded_height <= 1200.0 + 0.5,
        "expanded painted {expanded_width}x{expanded_height} must never exceed the natural 1600x1200 size (no upscaling)"
    );
    // Both painted horizontal edges lie inside the viewport.
    let expanded_left = f32::from(expanded_bounds.origin.x);
    let expanded_right = expanded_left + expanded_width;
    assert!(
        expanded_left >= -0.5 && expanded_right <= viewport_width + 0.5,
        "expanded image edges {expanded_left}..{expanded_right} must lie inside the viewport (width {viewport_width})"
    );

    // 3. Clicking the same `+` button centre again collapses the image: re-read
    //    the button bounds first (the row may be laid out differently while
    //    expanded, but do not assume it).
    let expand_again = crate::components::Block::painted_media_bounds_for_test(&expand_key)
        .expect("expand button probe must record painted bounds after expanding");
    {
        cx.simulate_mouse_move(expand_again.center(), None, Modifiers::none());
        cx.simulate_click(expand_again.center(), Modifiers::none());
    }
    for _ in 0..4 {
        redraw(cx);
    }
    let restored_bounds = crate::components::Block::painted_media_bounds_for_test(&probe_key)
        .expect("image probe must record painted bounds after collapsing");
    let restored_width = f32::from(restored_bounds.size.width);
    let restored_height = f32::from(restored_bounds.size.height);
    assert!(
        (restored_width - collapsed_width).abs() <= 0.5,
        "collapsed painted width {restored_width} must return to the original {collapsed_width}"
    );
    assert!(
        (restored_height - collapsed_height).abs() <= 0.5,
        "collapsed painted height {restored_height} must return to the original {collapsed_height}"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// Mermaid counterpart of `media_overlay_image_buttons_expand_and_toggle_source`:
/// the media overlay row and its expand/source buttons paint above the diagram
/// inside the column budget, expansion widens the painted diagram (never past
/// the viewport) and collapsing restores it, and source mode drops the diagram
/// probe while keeping the overlay row painted. The diagram probe key is the
/// rendered display SVG path, derived through the production render path via
/// `measure_mermaid_column_fit_geometry` for both the default (column budget)
/// and expanded (full viewport width) states.
#[gpui::test]
async fn media_overlay_mermaid_buttons_expand_and_toggle_source(cx: &mut TestAppContext) {
    let markdown = wide_mermaid_column_fit_markdown();

    init_editor_test_app(cx);
    crate::components::Block::clear_painted_media_bounds_for_test();
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown.clone(), None));
    for _ in 0..4 {
        redraw(cx);
    }
    let viewport_width = cx.update(|window, _cx| f32::from(window.viewport_size().width));
    let record_id = mounted_mermaid_block_record_id(&editor, cx);
    let overlay_key = format!("media-overlay-{record_id}");
    let expand_key = format!("media-expand-{record_id}");
    let source_key = format!("media-source-{record_id}");

    // Derive both probe keys through the production render path: the default
    // state renders against the column budget, the expanded state renders
    // against the full viewport width (what the production code passes when
    // `media_expanded` is true).
    let budget = paragraph_image_column_budget(viewport_width);
    let default_geometry = measure_mermaid_column_fit_geometry(&markdown, budget, viewport_width);
    let expanded_geometry =
        measure_mermaid_column_fit_geometry(&markdown, viewport_width, viewport_width);

    let diagram_bounds =
        crate::components::Block::painted_media_bounds_for_test(&default_geometry.display_path)
            .expect("mermaid probe must record painted bounds after mounting");
    let row = crate::components::Block::painted_media_bounds_for_test(&overlay_key)
        .expect("overlay row probe must record painted bounds after mounting");
    let expand = crate::components::Block::painted_media_bounds_for_test(&expand_key)
        .expect("expand button probe must record painted bounds after mounting");
    let source = crate::components::Block::painted_media_bounds_for_test(&source_key)
        .expect("source button probe must record painted bounds after mounting");

    // 1. The row paints above the diagram, and both buttons sit inside the row
    //    with no overflow past the block's column bounds.
    let row_bottom = f32::from(row.origin.y) + f32::from(row.size.height);
    let diagram_top = f32::from(diagram_bounds.origin.y);
    assert!(
        row_bottom <= diagram_top + 0.5,
        "overlay row bottom {row_bottom} must paint above the diagram top {diagram_top}"
    );
    let row_left = f32::from(row.origin.x);
    let row_right = row_left + f32::from(row.size.width);
    let tolerance = 0.5f32;
    for (label, button) in [("expand", expand), ("source", source)] {
        let button_left = f32::from(button.origin.x);
        let button_right = button_left + f32::from(button.size.width);
        assert!(
            button_left >= row_left - tolerance && button_right <= row_right + tolerance,
            "{label} button {button_left}..{button_right} must sit within the row {row_left}..{row_right}"
        );
    }
    // The two buttons are side by side inside the row: the expand button's
    // right edge does not pass the source button's left edge (gap only adds
    // separation), and the row does not overflow the column budget.
    let expand_right = f32::from(expand.origin.x) + f32::from(expand.size.width);
    let source_left = f32::from(source.origin.x);
    assert!(
        expand_right <= source_left + tolerance,
        "expand button right edge {expand_right} must not overlap the source button left edge {source_left}"
    );
    assert!(
        row_right <= row_left + budget + tolerance,
        "overlay row must not overflow the {budget}px column budget"
    );

    // 2. Expansion widens the painted diagram beyond the unexpanded width but
    //    never past the viewport width; clearing the flag restores the original
    //    painted width. The expanded branch legitimately takes the scroll
    //    container, so this test never asserts on the `mermaid-scroll-<id>`
    //    marker; the strict-increase check only runs when the expanded display
    //    path differs from the default one (the fixture's intrinsic width
    //    exceeds the column budget, so the paths differ in practice).
    let unexpanded_width = f32::from(diagram_bounds.size.width);
    editor.update(cx, |editor, cx| {
        let block = editor.document.root_blocks()[0].clone();
        block.update(cx, |block, _| block.media_expanded = true);
        cx.notify();
    });
    for _ in 0..4 {
        redraw(cx);
    }
    if default_geometry.display_path != expanded_geometry.display_path {
        let expanded_bounds =
            crate::components::Block::painted_media_bounds_for_test(&expanded_geometry.display_path)
                .expect("mermaid probe must record painted bounds after expanding");
        let expanded_width = f32::from(expanded_bounds.size.width);
        assert!(
            expanded_width > unexpanded_width,
            "expanded painted width {expanded_width} must exceed the unexpanded width {unexpanded_width}"
        );
        assert!(
            expanded_width <= viewport_width + 0.5,
            "expanded painted width {expanded_width} must never exceed the viewport width {viewport_width}"
        );
    }
    editor.update(cx, |editor, cx| {
        let block = editor.document.root_blocks()[0].clone();
        block.update(cx, |block, _| block.media_expanded = false);
        cx.notify();
    });
    for _ in 0..4 {
        redraw(cx);
    }
    let restored_bounds =
        crate::components::Block::painted_media_bounds_for_test(&default_geometry.display_path)
            .expect("mermaid probe must record painted bounds after collapsing");
    let restored_width = f32::from(restored_bounds.size.width);
    assert!(
        (restored_width - unexpanded_width).abs() <= 0.5,
        "collapsed painted width {restored_width} must return to the original {unexpanded_width}"
    );

    // 3. Source mode drops the painted diagram while the overlay row stays
    //    painted so the user can toggle back; clearing it restores the diagram.
    //    The probe registry is thread-local and only overwritten on paint, so
    //    clear it first: a stale diagram record from the previous frame would
    //    otherwise survive the source-mode frames.
    crate::components::Block::clear_painted_media_bounds_for_test();
    editor.update(cx, |editor, cx| {
        let block = editor.document.root_blocks()[0].clone();
        block.update(cx, |block, _| block.media_source_mode = true);
        cx.notify();
    });
    for _ in 0..4 {
        redraw(cx);
    }
    assert!(
        crate::components::Block::painted_media_bounds_for_test(&default_geometry.display_path)
            .is_none(),
        "source mode must not record painted diagram bounds"
    );
    assert!(
        crate::components::Block::painted_media_bounds_for_test(&overlay_key).is_some(),
        "source mode must keep the overlay row painted so the user can toggle back"
    );
    crate::components::Block::clear_painted_media_bounds_for_test();
    editor.update(cx, |editor, cx| {
        let block = editor.document.root_blocks()[0].clone();
        block.update(cx, |block, _| block.media_source_mode = false);
        cx.notify();
    });
    for _ in 0..4 {
        redraw(cx);
    }
    assert!(
        crate::components::Block::painted_media_bounds_for_test(&default_geometry.display_path)
            .is_some(),
        "leaving source mode must record the diagram probe again"
    );
}

/// Regression test: expanding a Mermaid diagram must paint it at the full
/// viewport width instead of clipping it to the document column. The expanded
/// diagram's recorded painted bounds must match the production display
/// geometry, be strictly wider than the default column-fitted width, never
/// exceed the viewport width, and lie horizontally inside the viewport. The
/// `mermaid-scroll-<id>` marker must stay absent (the column-width
/// `overflow_x_scroll` host is not used), the overlay row must still paint
/// above the diagram, and clearing `media_expanded` must restore the original
/// default painted width.
#[gpui::test]
async fn media_overlay_mermaid_expanded_diagram_not_column_clipped(cx: &mut TestAppContext) {
    let markdown = wide_mermaid_column_fit_markdown();

    init_editor_test_app(cx);
    crate::components::Block::clear_painted_media_bounds_for_test();
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown.clone(), None));
    for _ in 0..4 {
        redraw(cx);
    }
    let viewport_width = cx.update(|window, _cx| f32::from(window.viewport_size().width));
    let record_id = mounted_mermaid_block_record_id(&editor, cx);
    let overlay_key = format!("media-overlay-{record_id}");

    // Derive both probe keys through the production render path: the default
    // state renders against the column budget, the expanded state renders
    // against the full viewport width (what the production code passes when
    // `media_expanded` is true).
    let budget = paragraph_image_column_budget(viewport_width);
    let default_geometry = measure_mermaid_column_fit_geometry(&markdown, budget, viewport_width);
    let expanded_geometry =
        measure_mermaid_column_fit_geometry(&markdown, viewport_width, viewport_width);

    // 1. The default painted diagram must exist and fit the column budget.
    let default_bounds =
        crate::components::Block::painted_media_bounds_for_test(&default_geometry.display_path)
            .expect("mermaid probe must record painted bounds after mounting");
    let default_width = f32::from(default_bounds.size.width);
    assert!(
        default_width <= budget + 0.5,
        "default painted width {default_width} must not exceed the {budget}px column budget"
    );

    // 2. Expansion must paint the diagram wider than the column-fitted default
    //    without ever exceeding the viewport, keep it inside the viewport
    //    horizontally, and never route it through the column-width
    //    `overflow_x_scroll` host. The strict-increase check only runs when the
    //    expanded display path differs from the default one (the fixture's
    //    intrinsic width exceeds the column budget, so the paths differ in
    //    practice).
    crate::components::Block::clear_painted_media_bounds_for_test();
    editor.update(cx, |editor, cx| {
        let block = editor.document.root_blocks()[0].clone();
        block.update(cx, |block, _| block.media_expanded = true);
        cx.notify();
    });
    for _ in 0..4 {
        redraw(cx);
    }
    if default_geometry.display_path != expanded_geometry.display_path {
        let expanded_bounds =
            crate::components::Block::painted_media_bounds_for_test(&expanded_geometry.display_path)
                .expect("mermaid probe must record painted bounds after expanding");
        let expanded_width = f32::from(expanded_bounds.size.width);
        assert!(
            expanded_width > default_width,
            "expanded painted width {expanded_width} must exceed the default column-fitted width {default_width}"
        );
        assert!(
            (expanded_width - expanded_geometry.display_width).abs() <= 0.5,
            "expanded painted width {expanded_width} must match the production display width {}",
            expanded_geometry.display_width
        );
        assert!(
            expanded_width <= viewport_width + 0.5,
            "expanded painted width {expanded_width} must never exceed the viewport width {viewport_width}"
        );
        let expanded_left = f32::from(expanded_bounds.origin.x);
        let expanded_right = expanded_left + expanded_width;
        assert!(
            expanded_left >= -0.5 && expanded_right <= viewport_width + 0.5,
            "expanded diagram {expanded_left}..{expanded_right} must stay inside the {viewport_width}px viewport"
        );
    }
    let scroll_key = format!("mermaid-scroll-{record_id}");
    assert!(
        crate::components::Block::painted_media_bounds_for_test(&scroll_key).is_none(),
        "the expanded mermaid block must not take the overflow_x_scroll branch (probe marker {scroll_key} is present)"
    );
    let expanded_row =
        crate::components::Block::painted_media_bounds_for_test(&overlay_key)
            .expect("overlay row probe must record painted bounds after expanding");
    let expanded_diagram =
        crate::components::Block::painted_media_bounds_for_test(&expanded_geometry.display_path)
            .expect("mermaid probe must record painted bounds after expanding");
    let row_bottom = f32::from(expanded_row.origin.y) + f32::from(expanded_row.size.height);
    let diagram_top = f32::from(expanded_diagram.origin.y);
    assert!(
        row_bottom <= diagram_top + 0.5,
        "overlay row bottom {row_bottom} must paint above the expanded diagram top {diagram_top}"
    );

    // 3. Clearing the flag must restore the original default painted width.
    crate::components::Block::clear_painted_media_bounds_for_test();
    editor.update(cx, |editor, cx| {
        let block = editor.document.root_blocks()[0].clone();
        block.update(cx, |block, _| block.media_expanded = false);
        cx.notify();
    });
    for _ in 0..4 {
        redraw(cx);
    }
    let restored_bounds =
        crate::components::Block::painted_media_bounds_for_test(&default_geometry.display_path)
            .expect("mermaid probe must record painted bounds after collapsing");
    let restored_width = f32::from(restored_bounds.size.width);
    assert!(
        (restored_width - default_width).abs() <= 0.5,
        "collapsed painted width {restored_width} must return to the original {default_width}"
    );
}

/// Pointer-driven counterpart of `media_overlay_mermaid_buttons_expand_and_toggle_source`:
/// the overlay `+` / `</>` buttons must respond to real simulated pointer
/// input at their painted centers — the same coordinates the painted-bounds
/// probes record — flipping `media_expanded` / `media_source_mode` through the
/// production mouse handlers rather than by writing the flags directly. It
/// also asserts the button clicks are consumed by the buttons: the diagram's
/// own click-to-expand gesture (which would surface as
/// `Editor::expanded_diagram` via `BlockEvent::RequestExpandDiagram`) never
/// fires from overlay clicks. The expanded branch legitimately takes the
/// scroll container, so this test never asserts on the `mermaid-scroll-<id>`
/// marker.
#[gpui::test]
async fn media_overlay_mermaid_click_toggles_state(cx: &mut TestAppContext) {
    let markdown = wide_mermaid_column_fit_markdown();

    init_editor_test_app(cx);
    crate::components::Block::clear_painted_media_bounds_for_test();
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown.clone(), None));
    for _ in 0..4 {
        redraw(cx);
    }
    let viewport_width = cx.update(|window, _cx| f32::from(window.viewport_size().width));
    let record_id = mounted_mermaid_block_record_id(&editor, cx);
    let overlay_key = format!("media-overlay-{record_id}");
    let expand_key = format!("media-expand-{record_id}");
    let source_key = format!("media-source-{record_id}");

    // Derive both probe keys through the production render path: the default
    // state renders against the column budget, the expanded state renders
    // against the full viewport width.
    let budget = paragraph_image_column_budget(viewport_width);
    let default_geometry = measure_mermaid_column_fit_geometry(&markdown, budget, viewport_width);
    let expanded_geometry =
        measure_mermaid_column_fit_geometry(&markdown, viewport_width, viewport_width);

    let diagram_bounds =
        crate::components::Block::painted_media_bounds_for_test(&default_geometry.display_path)
            .expect("mermaid probe must record painted bounds after mounting");
    crate::components::Block::painted_media_bounds_for_test(&overlay_key)
        .expect("overlay row probe must record painted bounds after mounting");
    let unexpanded_width = f32::from(diagram_bounds.size.width);

    // 1. Expansion by click: move the pointer to the `+` button center and
    //    click it. The click must toggle `media_expanded` through the button's
    //    own mouse handler and widen the painted diagram beyond the unexpanded
    //    width, never past the viewport width.
    let expand = crate::components::Block::painted_media_bounds_for_test(&expand_key)
        .expect("expand button probe must record painted bounds after mounting");
    {
        cx.simulate_mouse_move(expand.center(), None, Modifiers::none());
        cx.simulate_click(expand.center(), Modifiers::none());
    }
    for _ in 0..4 {
        redraw(cx);
    }
    let expanded_state = editor.read_with(cx, |editor, cx| {
        let block = editor.document.root_blocks()[0].clone();
        block.read(cx).media_expanded
    });
    assert!(
        expanded_state,
        "clicking the expand button must set media_expanded via the production handler"
    );
    if default_geometry.display_path != expanded_geometry.display_path {
        let expanded_bounds =
            crate::components::Block::painted_media_bounds_for_test(&expanded_geometry.display_path)
                .expect("mermaid probe must record painted bounds after expanding");
        let expanded_width = f32::from(expanded_bounds.size.width);
        assert!(
            expanded_width > unexpanded_width,
            "expanded painted width {expanded_width} must exceed the unexpanded width {unexpanded_width}"
        );
        assert!(
            expanded_width <= viewport_width + 0.5,
            "expanded painted width {expanded_width} must never exceed the viewport width {viewport_width}"
        );
    }

    // Clicking the same point again collapses the diagram: re-read the button
    // bounds first (the row may be laid out identically, but do not assume it).
    let expand_again = crate::components::Block::painted_media_bounds_for_test(&expand_key)
        .expect("expand button probe must record painted bounds after expanding");
    {
        cx.simulate_mouse_move(expand_again.center(), None, Modifiers::none());
        cx.simulate_click(expand_again.center(), Modifiers::none());
    }
    for _ in 0..4 {
        redraw(cx);
    }
    let collapsed_state = editor.read_with(cx, |editor, cx| {
        let block = editor.document.root_blocks()[0].clone();
        block.read(cx).media_expanded
    });
    assert!(
        !collapsed_state,
        "clicking the expand button again must clear media_expanded"
    );
    let restored_bounds =
        crate::components::Block::painted_media_bounds_for_test(&default_geometry.display_path)
            .expect("mermaid probe must record painted bounds after collapsing");
    let restored_width = f32::from(restored_bounds.size.width);
    assert!(
        (restored_width - unexpanded_width).abs() <= 0.5,
        "collapsed painted width {restored_width} must return to the original {unexpanded_width}"
    );

    // 2. Source toggle by click: the `</>` button flips `media_source_mode`,
    //    which drops the painted diagram probe while the overlay row stays
    //    painted so the user can toggle back. The probe registry is thread-local
    //    and only overwritten on paint, so clear it first: a stale diagram
    //    record from the previous frame would otherwise survive the source-mode
    //    frames.
    let source = crate::components::Block::painted_media_bounds_for_test(&source_key)
        .expect("source button probe must record painted bounds after mounting");
    {
        cx.simulate_mouse_move(source.center(), None, Modifiers::none());
        cx.simulate_click(source.center(), Modifiers::none());
    }
    for _ in 0..4 {
        redraw(cx);
    }
    let source_state = editor.read_with(cx, |editor, cx| {
        let block = editor.document.root_blocks()[0].clone();
        block.read(cx).media_source_mode
    });
    assert!(
        source_state,
        "clicking the source button must set media_source_mode via the production handler"
    );
    crate::components::Block::clear_painted_media_bounds_for_test();
    for _ in 0..4 {
        redraw(cx);
    }
    assert!(
        crate::components::Block::painted_media_bounds_for_test(&default_geometry.display_path)
            .is_none(),
        "source mode must not record painted diagram bounds"
    );
    assert!(
        crate::components::Block::painted_media_bounds_for_test(&overlay_key).is_some(),
        "source mode must keep the overlay row painted so the user can toggle back"
    );

    // Clicking `</>` again leaves source mode and the diagram probe is recorded
    // once more.
    let source_again = crate::components::Block::painted_media_bounds_for_test(&source_key)
        .expect("source button probe must record painted bounds in source mode");
    {
        cx.simulate_mouse_move(source_again.center(), None, Modifiers::none());
        cx.simulate_click(source_again.center(), Modifiers::none());
    }
    for _ in 0..4 {
        redraw(cx);
    }
    let source_off = editor.read_with(cx, |editor, cx| {
        let block = editor.document.root_blocks()[0].clone();
        block.read(cx).media_source_mode
    });
    assert!(
        !source_off,
        "clicking the source button again must clear media_source_mode"
    );
    crate::components::Block::clear_painted_media_bounds_for_test();
    for _ in 0..4 {
        redraw(cx);
    }
    assert!(
        crate::components::Block::painted_media_bounds_for_test(&default_geometry.display_path)
            .is_some(),
        "leaving source mode must record the diagram probe again"
    );

    // 3. Click consumption: the overlay button clicks must not reach the
    //    diagram's own mouse handler. If they did, the block would emit
    //    `BlockEvent::RequestExpandDiagram`, which the editor records as
    //    `Editor::expanded_diagram`; neither may happen.
    let expanded_diagram = editor.read_with(cx, |editor, _cx| editor.expanded_diagram.is_some());
    assert!(
        !expanded_diagram,
        "overlay button clicks must be consumed by the buttons: no diagram expand request may be emitted"
    );
}

#[gpui::test]
async fn image_block_fits_document_column_when_window_narrows(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!(
        "velotype-image-fit-narrow-{}-{:?}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before unix epoch")
    ));
    fs::create_dir_all(&dir).expect("create fixture dir");
    let image_path = dir.join("wide.png");
    write_test_png(&image_path, 1600, 800);
    let markdown = image_column_fit_markdown(&image_path);
    let probe_key = image_path.to_string_lossy().into_owned();

    // Default-width measurement first, for the strict shrink comparison.
    init_editor_test_app(cx);
    crate::components::Block::clear_painted_media_bounds_for_test();
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown.clone(), None));
    for _ in 0..4 {
        redraw(cx);
    }
    let default_bounds = crate::components::Block::painted_media_bounds_for_test(&probe_key)
        .expect("default-width image probe must record painted bounds");
    let default_width = cx.update(|window, _cx| f32::from(window.viewport_size().width));
    let default_budget = paragraph_image_column_budget(default_width);
    let default_painted_width = f32::from(default_bounds.size.width);
    assert!(
        default_painted_width <= default_budget + 0.5,
        "default-window painted image width {default_painted_width} exceeds the {default_budget}px budget"
    );
    drop(editor);

    // Same document in a narrower window: the fitted image must shrink.
    let narrow_width = 560.0f32;
    let handle = cx.open_window(
        gpui::size(gpui::px(narrow_width), gpui::px(800.0)),
        |_window, cx| Editor::from_markdown(cx, markdown.clone(), None),
    );
    let mut narrow_cx = VisualTestContext::from_window(handle.into(), cx);
    for _ in 0..4 {
        redraw(&mut narrow_cx);
    }
    let narrow_viewport_width =
        narrow_cx.update(|window, _cx| f32::from(window.viewport_size().width));
    let narrow_bounds = crate::components::Block::painted_media_bounds_for_test(&probe_key)
        .expect("narrow-window image probe must record painted bounds");
    let narrow_painted_width = f32::from(narrow_bounds.size.width);

    let narrow_budget = paragraph_image_column_budget(narrow_viewport_width);
    assert!(
        narrow_painted_width < default_painted_width,
        "narrowing the window must shrink the painted image: {narrow_painted_width} vs {default_painted_width}"
    );
    assert!(
        narrow_painted_width <= narrow_budget + 0.5,
        "narrow-window painted image width {narrow_painted_width} exceeds the {narrow_budget}px budget"
    );
    assert_painted_ratio_preserved(narrow_bounds, 1600.0, 800.0);

    // Widened again: open a second window at the default size and re-measure.
    // The harness cannot resize an existing window, so a fresh default-size
    // window is the deterministic way to prove the fit grows back.
    let wide_handle = cx.open_window(
        gpui::size(gpui::px(default_width), gpui::px(800.0)),
        |_window, cx| Editor::from_markdown(cx, markdown.clone(), None),
    );
    let mut wide_cx = VisualTestContext::from_window(wide_handle.into(), &mut narrow_cx);
    for _ in 0..4 {
        redraw(&mut wide_cx);
    }
    let wide_viewport_width =
        wide_cx.update(|window, _cx| f32::from(window.viewport_size().width));
    let wide_bounds = crate::components::Block::painted_media_bounds_for_test(&probe_key)
        .expect("widened-window image probe must record painted bounds");
    let wide_painted_width = f32::from(wide_bounds.size.width);
    let wide_budget = paragraph_image_column_budget(wide_viewport_width);
    assert!(
        wide_painted_width > narrow_painted_width,
        "widening the window must grow the painted image back: {wide_painted_width} vs {narrow_painted_width}"
    );
    assert!(
        wide_painted_width <= wide_budget + 0.5,
        "widened-window painted image width {wide_painted_width} exceeds the {wide_budget}px budget"
    );
    assert_painted_ratio_preserved(wide_bounds, 1600.0, 800.0);

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
async fn small_image_is_not_upscaled_past_natural_size_fits_document_column(
    cx: &mut TestAppContext,
) {
    let dir = std::env::temp_dir().join(format!(
        "velotype-image-fit-small-{}-{:?}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before unix epoch")
    ));
    fs::create_dir_all(&dir).expect("create fixture dir");
    let image_path = dir.join("small.png");
    // 100x50: narrower than any column, 2:1 ratio.
    write_test_png(&image_path, 100, 50);
    let markdown = image_column_fit_markdown(&image_path);
    let probe_key = image_path.to_string_lossy().into_owned();

    let (bounds, viewport_width) =
        mount_image_document_and_read_painted_bounds(cx, markdown, &probe_key);

    let budget = paragraph_image_column_budget(viewport_width);
    assert!(
        budget > 100.0,
        "fixture requires a column wider than the small image, got {budget}"
    );
    // No upscaling: the painted width must equal the natural 100px.
    let painted_width = f32::from(bounds.size.width);
    assert!(
        (painted_width - 100.0).abs() < 1.5,
        "small image must keep its natural 100px painted width, painted {painted_width}"
    );
    assert!(
        painted_width <= budget,
        "natural width must stay within the column budget"
    );
    assert_painted_ratio_preserved(bounds, 100.0, 50.0);

    let _ = fs::remove_dir_all(&dir);
}

/// Builds a Markdown document containing one fenced ```mermaid block whose
/// diagram is a deterministic `flowchart LR` chain of long-labeled nodes.
/// The fixture is authored so its intrinsic SVG width comfortably exceeds the
/// default test window's centered column budget (about 1262px); the
/// `mermaid_block_fits_document_column_at_default_width` test asserts that
/// requirement loudly instead of letting a too-narrow fixture pass silently.
fn wide_mermaid_column_fit_markdown() -> String {
    const LABELS: [&str; 10] = [
        "Alpha intake gateway collects incoming telemetry payloads from edge sensors",
        "Beta enrichment service augments each payload with contextual metadata",
        "Gamma validation pipeline rejects malformed events before further handling",
        "Delta routing layer distributes validated events to downstream consumers",
        "Epsilon storage cluster persists event streams with replication guarantees",
        "Zeta analytics engine computes rolling aggregates over the event stream",
        "Eta alerting service evaluates thresholds and dispatches notifications",
        "Theta audit trail records every transition for compliance reporting",
        "Iota replay queue supports deterministic reprocessing of historical events",
        "Kappa export bridge forwards curated events to partner systems securely",
    ];
    let mut diagram = String::from("flowchart LR\n");
    for (index, label) in LABELS.iter().enumerate() {
        diagram.push_str(&format!("    node{:02}[\"{label}\"]", index));
        if index + 1 < LABELS.len() {
            diagram.push_str(&format!(" --> node{:02}\n", index + 1));
        } else {
            diagram.push('\n');
        }
    }
    format!("```mermaid\n{diagram}```\n")
}

/// Intrinsic and display geometry of a mermaid fixture, measured through the
/// production `render_mermaid_svg_for_display` path rather than a hand-rolled
/// measurement. `intrinsic_*` comes from a very large available width (which
/// yields scale 1.0); `display_*` comes from the real column budget and the
/// real window viewport width.
///
/// The display cache is keyed by source + scale + palette, so a stale entry
/// from an earlier run would be served verbatim and its reported size would
/// not reflect the scale the production code computes for the current budget.
/// The helper therefore deletes the display cache entry for the scale it is
/// about to measure before rendering, keeping the measurement reproducible on
/// warm caches.
struct MermaidColumnFitGeometry {
    intrinsic_width: f32,
    intrinsic_height: f32,
    display_width: f32,
    display_height: f32,
    display_scale: f32,
    /// The display SVG file path the production render path uses, which is
    /// also the painted-media probe key `render_mermaid_content` records the
    /// mounted diagram's bounds under.
    display_path: String,
}

fn measure_mermaid_column_fit_geometry(
    markdown: &str,
    budget: f32,
    viewport_width: f32,
) -> MermaidColumnFitGeometry {
    use crate::components::mermaid::{
        MermaidPalette, parse_mermaid_fence_source, render_mermaid_svg_for_display,
    };

    let source = parse_mermaid_fence_source(markdown)
        .expect("fixture must contain a parseable mermaid fence");
    let palette = MermaidPalette::from_theme(&Theme::default_theme());

    // Intrinsic geometry: a very large available width makes the column clamp
    // a no-op, so the production path reports the diagram's intrinsic size.
    let intrinsic = render_mermaid_svg_for_display(&source, 1_000_000.0, viewport_width, &palette)
        .expect("intrinsic mermaid render must succeed");

    // Display geometry at the real budget. Compute the production scale for
    // this budget first and drop any stale cache entry at that scale, so the
    // render below rebuilds the display SVG from the current inputs.
    let display_scale = crate::components::mermaid::mermaid_display_scale(
        &source.body,
        intrinsic.display_width,
        intrinsic.display_height,
        budget,
        viewport_width,
    );
    clear_mermaid_display_cache_entry(&source.body, display_scale, &palette);
    let display = render_mermaid_svg_for_display(&source, budget, viewport_width, &palette)
        .expect("display mermaid render must succeed");

    MermaidColumnFitGeometry {
        intrinsic_width: intrinsic.display_width,
        intrinsic_height: intrinsic.display_height,
        display_width: display.display_width,
        display_height: display.display_height,
        display_scale: display.display_scale,
        display_path: display.path.to_string_lossy().into_owned(),
    }
}

/// Reads the mermaid block's `record.id` from the mounted document, so tests
/// can address the probe's `mermaid-scroll-<block id>` branch marker. The
/// fixture document is a single fenced mermaid block, so the mermaid block is
/// the first root block; the kind check keeps the helper honest if the fixture
/// ever grows sibling blocks.
fn mounted_mermaid_block_record_id(
    editor: &Entity<Editor>,
    cx: &impl gpui::AppContext,
) -> uuid::Uuid {
    let roots = editor.read_with(cx, |editor, _cx| editor.document.root_blocks().to_vec());
    let mermaid = roots
        .iter()
        .find(|block| {
            block.read_with(cx, |block, _cx| block.kind() == BlockKind::MermaidBlock)
        })
        .expect("fixture must contain a mermaid block");
    mermaid.read_with(cx, |block, _cx| block.record.id)
}

/// Resolves the mounted Mermaid block's `record.id` from the editor entity
/// mounted in the window behind `handle` (the handle returned by
/// `cx.open_window`), never from any other window's editor. Each window
/// opened by the viewport-phase tests gets its own editor document, so its
/// mermaid block has its own id and the `mermaid-scroll-<id>` probe marker
/// must be queried with THAT window's id.
fn mounted_mermaid_block_record_id_for_window(
    handle: &gpui::WindowHandle<Editor>,
    cx: &mut gpui::VisualTestContext,
) -> uuid::Uuid {
    let editor = handle
        .entity(cx)
        .expect("the window must expose its mounted editor root view");
    mounted_mermaid_block_record_id(&editor, cx)
}

/// Asserts the painted mermaid diagram is horizontally centered inside its
/// block's content box. Unfocused mermaid blocks never populate
/// `Block::last_bounds` (the render path clears it), so the block box is
/// reconstructed from the same centered-column geometry the render path
/// budgets against: the column is centered in the viewport and the block's
/// content area is the column minus its horizontal padding, itself centered
/// inside the column. Both insets (diagram-left to content-left, content-right
/// to diagram-right) must match within a small tolerance; this also fails if
/// the `overflow_x_scroll` branch laid the diagram out left-aligned.
fn assert_painted_mermaid_horizontally_centered(
    bounds: gpui::Bounds<gpui::Pixels>,
    viewport_width: f32,
) {
    let theme = Theme::default_theme();
    let d = &theme.dimensions;
    let column_width = Editor::centered_column_width(viewport_width, d);
    let column_left = (viewport_width - column_width) / 2.0;
    let content_left = column_left + d.block_padding_x;
    let content_right = column_left + column_width - d.block_padding_x;
    let diagram_left = f32::from(bounds.origin.x);
    let diagram_right = diagram_left + f32::from(bounds.size.width);
    let left_inset = diagram_left - content_left;
    let right_inset = content_right - diagram_right;
    let tolerance = 2.0f32;
    assert!(
        (left_inset - right_inset).abs() <= tolerance,
        "painted mermaid diagram must be centered in its block: left inset {left_inset} vs right inset {right_inset} (diagram {diagram_left}..{diagram_right}, content {content_left}..{content_right})"
    );
}

/// Mounted counterpart of the display-geometry column-fit tests: asserts the
/// *mounted* Mermaid diagram's real painted bounds (recorded by the
/// `painted_media_bounds` probe during the block's actual render) fit the
/// document column, preserve the intrinsic aspect ratio, stay centered inside
/// the block, and that the block did NOT take the `overflow_x_scroll`
/// fallback branch (the probe's `mermaid-scroll-<block id>` marker is absent).
#[gpui::test]
async fn mounted_mermaid_diagram_fits_document_column_at_default_width(cx: &mut TestAppContext) {
    let markdown = wide_mermaid_column_fit_markdown();

    // Mount the document first: the harness's `TestAppContext::update` only
    // exposes the app (no window), so the viewport width must come from the
    // actual mounted window. The mount helper clears the probe before the
    // first frame and drives the frames, so the recorded bounds belong to this
    // document's diagram.
    init_editor_test_app(cx);
    crate::components::Block::clear_painted_media_bounds_for_test();
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown.clone(), None));
    for _ in 0..4 {
        redraw(cx);
    }
    let record_id = mounted_mermaid_block_record_id(&editor, cx);
    let viewport_width = cx.update(|window, _cx| f32::from(window.viewport_size().width));

    // Derive the probe key and expected geometry through the production
    // render path: the probe records the diagram's bounds under the rendered
    // display SVG's path string, which `measure_mermaid_column_fit_geometry`
    // exposes as `display_path`.
    let budget = paragraph_image_column_budget(viewport_width);
    let geometry = measure_mermaid_column_fit_geometry(&markdown, budget, viewport_width);
    let bounds = crate::components::Block::painted_media_bounds_for_test(&geometry.display_path)
        .expect("the mermaid probe must record the painted diagram bounds after mounting");
    let mounted_viewport_width = viewport_width;

    let painted_width = f32::from(bounds.size.width);
    let painted_height = f32::from(bounds.size.height);

    // The fixture must be demonstrably wider than the centered column, or the
    // fit assertions below would prove nothing.
    assert!(
        geometry.intrinsic_width > budget,
        "fixture requires a diagram wider than the centered column: intrinsic {} vs budget {budget}",
        geometry.intrinsic_width
    );

    // The mounted diagram's painted width must fit the column budget.
    assert!(
        painted_width <= budget + 0.5,
        "painted mermaid width {painted_width} exceeds the {budget}px column budget"
    );
    // And must match the production display geometry the probe key came from.
    assert!(
        (painted_width - geometry.display_width).abs() <= 1.5,
        "painted mermaid width {painted_width} must match the production display width {}",
        geometry.display_width
    );
    assert!(
        (painted_height - geometry.display_height).abs() <= 1.5,
        "painted mermaid height {painted_height} must match the production display height {}",
        geometry.display_height
    );

    // Uniform scale preserves the intrinsic aspect ratio within 1% or 0.5px.
    let intrinsic_ratio = geometry.intrinsic_height / geometry.intrinsic_width;
    let painted_ratio = painted_height / painted_width;
    assert!(
        (painted_ratio - intrinsic_ratio).abs() <= intrinsic_ratio * 0.01
            || (painted_height - geometry.intrinsic_height * painted_width
                / geometry.intrinsic_width)
                .abs()
                <= 0.5,
        "painted mermaid ratio {painted_ratio} deviates from the intrinsic {intrinsic_ratio} ratio"
    );

    // The diagram must be centered inside the block; this also fails if the
    // scroll branch laid it out left-aligned.
    assert_painted_mermaid_horizontally_centered(bounds, mounted_viewport_width);

    // The block must NOT have taken the `overflow_x_scroll` branch: the probe
    // records a `mermaid-scroll-<block id>` marker only on that branch.
    let scroll_key = format!("mermaid-scroll-{record_id}");
    assert!(
        crate::components::Block::painted_media_bounds_for_test(&scroll_key).is_none(),
        "the mounted mermaid block must not take the overflow_x_scroll branch (probe marker {scroll_key} is present)"
    );
}

/// The mounted diagram must shrink strictly when the window narrows, grow
/// back when a second default-size window is opened (the harness cannot
/// resize an existing window, so a fresh default-size window is the
/// deterministic way to prove the fit grows back), stay within each viewport's
/// own budget, preserve the intrinsic ratio in every phase, and never take the
/// `overflow_x_scroll` branch.
#[gpui::test]
async fn mounted_mermaid_diagram_fits_document_column_across_viewport_phases(
    cx: &mut TestAppContext,
) {
    let markdown = wide_mermaid_column_fit_markdown();

    // Phase 1: default-width window. Mount first so the viewport width comes
    // from the actual mounted window (the harness's `TestAppContext::update`
    // only exposes the app, not a window); the mount helper clears the probe
    // before the first frame.
    init_editor_test_app(cx);
    crate::components::Block::clear_painted_media_bounds_for_test();
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown.clone(), None));
    for _ in 0..4 {
        redraw(cx);
    }
    let default_record_id = mounted_mermaid_block_record_id(&editor, cx);
    let default_viewport_width = cx.update(|window, _cx| f32::from(window.viewport_size().width));
    let default_budget = paragraph_image_column_budget(default_viewport_width);
    let default_geometry =
        measure_mermaid_column_fit_geometry(&markdown, default_budget, default_viewport_width);
    let default_bounds = crate::components::Block::painted_media_bounds_for_test(
        &default_geometry.display_path,
    )
    .expect("default-window mermaid probe must record painted bounds");
    let default_mounted_width = default_viewport_width;
    let default_painted_width = f32::from(default_bounds.size.width);
    assert!(
        default_painted_width <= default_budget + 0.5,
        "default-window painted mermaid width {default_painted_width} exceeds the {default_budget}px budget"
    );
    assert!(
        crate::components::Block::painted_media_bounds_for_test(&format!(
            "mermaid-scroll-{default_record_id}"
        ))
        .is_none(),
        "the default-width mounted mermaid block must not take the overflow_x_scroll branch"
    );
    assert_painted_mermaid_horizontally_centered(default_bounds, default_mounted_width);

    // Phase 2: narrow window. The fitted diagram must shrink strictly.
    let narrow_width = 560.0f32;
    let handle = cx.open_window(
        gpui::size(gpui::px(narrow_width), gpui::px(800.0)),
        |_window, cx| Editor::from_markdown(cx, markdown.clone(), None),
    );
    let mut narrow_cx = VisualTestContext::from_window(handle.into(), cx);
    crate::components::Block::clear_painted_media_bounds_for_test();
    for _ in 0..4 {
        redraw(&mut narrow_cx);
    }
    let narrow_viewport_width =
        narrow_cx.update(|window, _cx| f32::from(window.viewport_size().width));
    // Resolve the narrow window's OWN mounted mermaid block id: the marker
    // must be queried per window, not with the default window's id.
    let narrow_record_id = mounted_mermaid_block_record_id_for_window(&handle, &mut narrow_cx);
    assert_ne!(
        narrow_record_id, default_record_id,
        "the narrow window's mermaid block must be a distinct block from the default window's"
    );
    let narrow_budget = paragraph_image_column_budget(narrow_viewport_width);
    let narrow_geometry =
        measure_mermaid_column_fit_geometry(&markdown, narrow_budget, narrow_viewport_width);
    let narrow_bounds = crate::components::Block::painted_media_bounds_for_test(
        &narrow_geometry.display_path,
    )
    .expect("narrow-window mermaid probe must record painted bounds");
    let narrow_painted_width = f32::from(narrow_bounds.size.width);
    assert!(
        narrow_painted_width < default_painted_width,
        "narrowing the window must shrink the painted mermaid diagram: {narrow_painted_width} vs {default_painted_width}"
    );
    assert!(
        narrow_painted_width <= narrow_budget + 0.5,
        "narrow-window painted mermaid width {narrow_painted_width} exceeds the {narrow_budget}px budget"
    );
    let narrow_ratio = f32::from(narrow_bounds.size.height) / narrow_painted_width;
    let intrinsic_ratio =
        narrow_geometry.intrinsic_height / narrow_geometry.intrinsic_width;
    assert!(
        (narrow_ratio - intrinsic_ratio).abs() <= intrinsic_ratio * 0.01
            || (f32::from(narrow_bounds.size.height)
                - narrow_geometry.intrinsic_height * narrow_painted_width
                    / narrow_geometry.intrinsic_width)
                .abs()
                <= 0.5,
        "narrow-window painted mermaid ratio {narrow_ratio} deviates from the intrinsic {intrinsic_ratio} ratio"
    );
    assert!(
        crate::components::Block::painted_media_bounds_for_test(&format!(
            "mermaid-scroll-{narrow_record_id}"
        ))
        .is_none(),
        "the narrow-window mounted mermaid block must not take the overflow_x_scroll branch"
    );
    assert_painted_mermaid_horizontally_centered(narrow_bounds, narrow_viewport_width);

    // Phase 3: widened again via a second default-size window (the harness
    // cannot resize an existing window). The fitted diagram must grow back.
    let wide_handle = cx.open_window(
        gpui::size(gpui::px(default_viewport_width), gpui::px(800.0)),
        |_window, cx| Editor::from_markdown(cx, markdown.clone(), None),
    );
    let mut wide_cx = VisualTestContext::from_window(wide_handle.into(), &mut narrow_cx);
    crate::components::Block::clear_painted_media_bounds_for_test();
    for _ in 0..4 {
        redraw(&mut wide_cx);
    }
    let wide_viewport_width =
        wide_cx.update(|window, _cx| f32::from(window.viewport_size().width));
    // Resolve the widened window's OWN mounted mermaid block id and assert it
    // differs from both earlier windows' ids.
    let wide_record_id = mounted_mermaid_block_record_id_for_window(&wide_handle, &mut wide_cx);
    assert_ne!(
        wide_record_id, default_record_id,
        "the widened window's mermaid block must be a distinct block from the default window's"
    );
    assert_ne!(
        wide_record_id, narrow_record_id,
        "the widened window's mermaid block must be a distinct block from the narrow window's"
    );
    let wide_budget = paragraph_image_column_budget(wide_viewport_width);
    let wide_geometry =
        measure_mermaid_column_fit_geometry(&markdown, wide_budget, wide_viewport_width);
    let wide_bounds = crate::components::Block::painted_media_bounds_for_test(
        &wide_geometry.display_path,
    )
    .expect("widened-window mermaid probe must record painted bounds");
    let wide_painted_width = f32::from(wide_bounds.size.width);
    assert!(
        wide_painted_width > narrow_painted_width,
        "widening the window must grow the painted mermaid diagram back: {wide_painted_width} vs {narrow_painted_width}"
    );
    assert!(
        wide_painted_width <= wide_budget + 0.5,
        "widened-window painted mermaid width {wide_painted_width} exceeds the {wide_budget}px budget"
    );
    let wide_ratio = f32::from(wide_bounds.size.height) / wide_painted_width;
    assert!(
        (wide_ratio - intrinsic_ratio).abs() <= intrinsic_ratio * 0.01
            || (f32::from(wide_bounds.size.height)
                - narrow_geometry.intrinsic_height * wide_painted_width
                    / narrow_geometry.intrinsic_width)
                .abs()
                <= 0.5,
        "widened-window painted mermaid ratio {wide_ratio} deviates from the intrinsic {intrinsic_ratio} ratio"
    );
    assert!(
        crate::components::Block::painted_media_bounds_for_test(&format!(
            "mermaid-scroll-{wide_record_id}"
        ))
        .is_none(),
        "the widened-window mounted mermaid block must not take the overflow_x_scroll branch"
    );
    assert_painted_mermaid_horizontally_centered(wide_bounds, wide_viewport_width);
}

/// A second frame pass of the same narrow document must yield identical
/// painted diagram bounds: the display-cache-hit sizing fix means the cached
/// display SVG's recorded size is reused verbatim instead of being re-derived
/// (and possibly re-clamped) on every frame. The first pass is a cache miss
/// because the display cache entry is cleared before the first render.
#[gpui::test]
async fn mounted_mermaid_diagram_fits_document_column_second_frame_pass_is_stable(
    cx: &mut TestAppContext,
) {
    let markdown = wide_mermaid_column_fit_markdown();

    // Narrow window, with the display cache entry cleared so the first frame
    // pass is a cache miss.
    init_editor_test_app(cx);
    let narrow_width = 560.0f32;
    let handle = cx.open_window(
        gpui::size(gpui::px(narrow_width), gpui::px(800.0)),
        |_window, cx| Editor::from_markdown(cx, markdown.clone(), None),
    );
    let mut narrow_cx = VisualTestContext::from_window(handle.into(), cx);
    let narrow_viewport_width =
        narrow_cx.update(|window, _cx| f32::from(window.viewport_size().width));
    // Resolve this window's OWN mounted mermaid block id so the scroll marker
    // is asserted absent for the narrow window's block, not the default one.
    let narrow_record_id = mounted_mermaid_block_record_id_for_window(&handle, &mut narrow_cx);
    let narrow_budget = paragraph_image_column_budget(narrow_viewport_width);
    let geometry = measure_mermaid_column_fit_geometry(&markdown, narrow_budget, narrow_viewport_width);

    // The geometry measurement above rebuilt the display cache entry, so clear
    // it again at the narrow scale to make the first frame pass a genuine
    // cache miss: the mounted render path must rebuild the display SVG itself.
    {
        use crate::components::mermaid::{
            MermaidPalette, parse_mermaid_fence_source,
        };
        let source =
            parse_mermaid_fence_source(&markdown).expect("fixture must contain a mermaid fence");
        let palette = MermaidPalette::from_theme(&Theme::default_theme());
        clear_mermaid_display_cache_entry(&source.body, geometry.display_scale, &palette);
    }

    crate::components::Block::clear_painted_media_bounds_for_test();
    for _ in 0..4 {
        redraw(&mut narrow_cx);
    }
    let first_pass = crate::components::Block::painted_media_bounds_for_test(
        &geometry.display_path,
    )
    .expect("first-pass mermaid probe must record painted bounds");
    let first_width = f32::from(first_pass.size.width);
    assert!(
        first_width <= narrow_budget + 0.5,
        "first-pass painted mermaid width {first_width} exceeds the {narrow_budget}px budget"
    );
    assert!(
        crate::components::Block::painted_media_bounds_for_test(&format!(
            "mermaid-scroll-{narrow_record_id}"
        ))
        .is_none(),
        "the first frame pass must not take the overflow_x_scroll branch"
    );

    // Second frame pass: same document, same window, display cache now warm.
    // The painted diagram dimensions must be unchanged.
    crate::components::Block::clear_painted_media_bounds_for_test();
    for _ in 0..4 {
        redraw(&mut narrow_cx);
    }
    let second_pass = crate::components::Block::painted_media_bounds_for_test(
        &geometry.display_path,
    )
    .expect("second-pass mermaid probe must record painted bounds");
    assert_eq!(
        second_pass.size.width, first_pass.size.width,
        "second frame pass must not change the painted mermaid width: {:?} vs {:?}",
        second_pass.size.width, first_pass.size.width
    );
    assert_eq!(
        second_pass.size.height, first_pass.size.height,
        "second frame pass must not change the painted mermaid height: {:?} vs {:?}",
        second_pass.size.height, first_pass.size.height
    );
    assert_eq!(
        second_pass.origin.x, first_pass.origin.x,
        "second frame pass must not move the painted mermaid diagram horizontally: {:?} vs {:?}",
        second_pass.origin.x, first_pass.origin.x
    );
    assert!(
        crate::components::Block::painted_media_bounds_for_test(&format!(
            "mermaid-scroll-{narrow_record_id}"
        ))
        .is_none(),
        "the second frame pass must not take the overflow_x_scroll branch"
    );
}

/// Deletes the cached Mermaid display SVG that the production path would
/// serve for `source_body` at `scale`, so the next production render
/// recomputes the scaled SVG instead of reading a stale file. The display
/// cache is keyed by source + scale + palette; a stale entry would otherwise
/// make geometry measurements depend on whatever an earlier run cached.
///
/// The cache path is derived with the same production key function and the
/// same per-user cache directory layout (`<cache_dir>/mermaid-svg/display/
/// <key>.svg`) that the production code uses, so this removes exactly the
/// entry the next render looks up. When the project directories cannot be
/// resolved, the production code falls back to the system temp directory,
/// which tests never populate, so there is nothing to clear.
fn clear_mermaid_display_cache_entry(
    source_body: &str,
    scale: f32,
    palette: &crate::components::mermaid::MermaidPalette,
) {
    use crate::components::mermaid::mermaid_display_cache_key;
    use directories::ProjectDirs;

    let Some(dirs) = ProjectDirs::from("com", "manyougz", "Velotype") else {
        return;
    };
    let key = mermaid_display_cache_key(source_body, scale, palette);
    let path = dirs
        .cache_dir()
        .join("mermaid-svg")
        .join("display")
        .join(format!("{key}.svg"));
    let _ = fs::remove_file(path);
}

#[gpui::test]
async fn mermaid_block_fits_document_column_at_default_width(cx: &mut TestAppContext) {
    let markdown = wide_mermaid_column_fit_markdown();

    init_editor_test_app(cx);
    let (_editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..4 {
        redraw(cx);
    }
    let viewport_width = cx.update(|window, _cx| f32::from(window.viewport_size().width));
    let budget = paragraph_image_column_budget(viewport_width);

    let geometry = measure_mermaid_column_fit_geometry(&markdown, budget, viewport_width);

    // The fixture must be demonstrably wider than the centered column, or the
    // clamp assertions below would prove nothing.
    assert!(
        geometry.intrinsic_width >= 2200.0,
        "fixture requires a diagram wider than the centered column: intrinsic {} vs budget {budget}",
        geometry.intrinsic_width
    );
    assert!(
        geometry.intrinsic_width > budget,
        "fixture requires a diagram wider than the centered column: intrinsic {} vs budget {budget}",
        geometry.intrinsic_width
    );
    // The display width must fit the column budget.
    assert!(
        geometry.display_width <= budget + 0.5,
        "display width {} exceeds the {budget}px column budget",
        geometry.display_width
    );
    // The clamp must actually fire: the diagram had to shrink.
    assert!(
        geometry.display_width < geometry.intrinsic_width,
        "display width {} must be strictly smaller than the intrinsic width {}",
        geometry.display_width,
        geometry.intrinsic_width
    );
    assert!(
        geometry.display_scale < 1.0,
        "a diagram wider than the column must render below unit scale, got {}",
        geometry.display_scale
    );
    // Uniform scale preserves the aspect ratio.
    let intrinsic_ratio = geometry.intrinsic_height / geometry.intrinsic_width;
    let display_ratio = geometry.display_height / geometry.display_width;
    assert!(
        (display_ratio - intrinsic_ratio).abs() <= intrinsic_ratio * 0.01
            || (geometry.display_height - geometry.intrinsic_height
                * geometry.display_width
                / geometry.intrinsic_width)
                .abs()
                <= 0.5,
        "aspect ratio must be preserved: intrinsic {intrinsic_ratio} vs display {display_ratio}"
    );
}

/// Narrowing the window must shrink the fitted mermaid diagram: the display
/// geometry is measured through the production `render_mermaid_svg_for_display`
/// path with each window's own column budget (derived from that window's
/// *actual* viewport width), never by back-converting a measured row stride.
/// A mermaid block's measured stride includes `block_padding_y * 2`, the
/// inter-row `block_gap`, and the mermaid content wrapper's own
/// `py(px(d.block_padding_y.max(6.0)))`, so stride-derived widths are
/// chrome-sensitive and were the source of the earlier 488-vs-525.99
/// measurement error. Production display geometry avoids that entirely.
#[gpui::test]
async fn mermaid_block_fits_document_column_when_window_narrows(
    cx: &mut TestAppContext,
) {
    let markdown = wide_mermaid_column_fit_markdown();

    // Default-width measurement first, for the strict shrink comparison.
    init_editor_test_app(cx);
    let (_editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..4 {
        redraw(cx);
    }
    let default_width = cx.update(|window, _cx| f32::from(window.viewport_size().width));
    let default_budget = paragraph_image_column_budget(default_width);
    let default_geometry =
        measure_mermaid_column_fit_geometry(&markdown, default_budget, default_width);
    drop(_editor);

    // Same document in a narrower window; the fitted diagram must shrink.
    let narrow_width = 560.0f32;
    let handle = cx.open_window(
        gpui::size(gpui::px(narrow_width), gpui::px(800.0)),
        |_window, cx| Editor::from_markdown(cx, markdown.clone(), None),
    );
    let mut narrow_cx = VisualTestContext::from_window(handle.into(), cx);
    for _ in 0..4 {
        redraw(&mut narrow_cx);
    }
    // Budget from the narrow window's *actual* viewport width, not the
    // requested size, so window-manager chrome cannot skew the measurement.
    let narrow_viewport_width =
        narrow_cx.update(|window, _cx| f32::from(window.viewport_size().width));
    let narrow_budget = paragraph_image_column_budget(narrow_viewport_width);
    let narrow_geometry =
        measure_mermaid_column_fit_geometry(&markdown, narrow_budget, narrow_viewport_width);

    assert!(
        narrow_geometry.display_width < default_geometry.display_width,
        "narrowing the window must shrink the fitted diagram: {} vs {}",
        narrow_geometry.display_width,
        default_geometry.display_width
    );
    assert!(
        narrow_geometry.display_width <= narrow_budget + 0.5,
        "narrow-window display width {} exceeds the {narrow_budget}px budget",
        narrow_geometry.display_width
    );
    // The clamp must actually fire at the narrow width too.
    assert!(
        narrow_geometry.display_width < narrow_geometry.intrinsic_width,
        "narrow display width {} must be strictly smaller than the intrinsic width {}",
        narrow_geometry.display_width,
        narrow_geometry.intrinsic_width
    );
    // Uniform scale preserves the aspect ratio at the narrow width too.
    let intrinsic_ratio = narrow_geometry.intrinsic_height / narrow_geometry.intrinsic_width;
    let display_ratio = narrow_geometry.display_height / narrow_geometry.display_width;
    assert!(
        (display_ratio - intrinsic_ratio).abs() <= intrinsic_ratio * 0.01
            || (narrow_geometry.display_height - narrow_geometry.intrinsic_height
                * narrow_geometry.display_width
                / narrow_geometry.intrinsic_width)
                .abs()
                <= 0.5,
        "aspect ratio must be preserved: intrinsic {intrinsic_ratio} vs display {display_ratio}"
    );
}

/// The wide fixture must stay out of `render_mermaid_content`'s
/// `overflow_x_scroll` fallback branch: at the default viewport the fitted
/// display width must satisfy the centered-branch predicate
/// `display_width <= column_budget + 0.5`, with the intrinsic aspect ratio
/// preserved. The test measures through the production display geometry, so
/// it fails if `mermaid_display_scale`'s column clamp regresses (e.g. if the
/// display width would exceed the budget and the block would take the
/// horizontal-scroll branch instead).
#[gpui::test]
async fn wide_mermaid_diagram_stays_out_of_horizontal_scroll_branch_fits_document_column(
    cx: &mut TestAppContext,
) {
    let markdown = wide_mermaid_column_fit_markdown();

    init_editor_test_app(cx);
    let (_editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..4 {
        redraw(cx);
    }
    let viewport_width = cx.update(|window, _cx| f32::from(window.viewport_size().width));
    let budget = paragraph_image_column_budget(viewport_width);
    let geometry = measure_mermaid_column_fit_geometry(&markdown, budget, viewport_width);

    // The fixture must be demonstrably wider than the centered column, or the
    // branch-predicate assertion below would prove nothing.
    assert!(
        geometry.intrinsic_width > budget,
        "fixture requires a diagram wider than the centered column: intrinsic {} vs budget {budget}",
        geometry.intrinsic_width
    );
    // Centered-branch predicate: `render_mermaid_content` picks the centered
    // branch instead of the `overflow_x_scroll` fallback only when
    // `display_width <= available_width + 0.5`.
    assert!(
        geometry.display_width <= budget + 0.5,
        "display width {} exceeds the {budget}px column budget, so the block would take the horizontal-scroll branch",
        geometry.display_width
    );
    // Uniform scale preserves the aspect ratio.
    let intrinsic_ratio = geometry.intrinsic_height / geometry.intrinsic_width;
    let display_ratio = geometry.display_height / geometry.display_width;
    assert!(
        (display_ratio - intrinsic_ratio).abs() <= intrinsic_ratio * 0.01
            || (geometry.display_height - geometry.intrinsic_height
                * geometry.display_width
                / geometry.intrinsic_width)
                .abs()
                <= 0.5,
        "aspect ratio must be preserved: intrinsic {intrinsic_ratio} vs display {display_ratio}"
    );
}

#[test]
fn about_dialog_body_lines_include_repository_and_star_message() {
    let strings = I18nStrings::zh_cn();
    let lines = Editor::about_dialog_body_lines(&strings);

    assert_eq!(lines[0], format!("Velotype {}", env!("CARGO_PKG_VERSION")));
    assert_eq!(
        lines[2],
        format!("GitHub: {}", super::render::ABOUT_GITHUB_URL)
    );
    assert_eq!(
        lines[3],
        "如果本项目对您有帮助，那不妨给本项目一颗 Star⭐，十分感谢！"
    );
}

#[gpui::test]
async fn about_github_link_uses_gpui_url_opening(cx: &mut TestAppContext) {
    cx.update(|cx| {
        super::render::open_about_github_url(cx);
    });

    assert_eq!(
        cx.opened_url(),
        Some(super::render::ABOUT_GITHUB_URL.to_string())
    );
}

#[gpui::test]
async fn ctrl_s_saves_rendered_mode_edit_to_existing_file(cx: &mut TestAppContext) {
    init_editor_test_app(cx);

    let path = temp_markdown_path("ctrl-s-rendered-save");
    fs::write(&path, "alpha").expect("write initial markdown");
    let cleanup_path = path.clone();
    cx.on_quit(move || {
        let _ = fs::remove_file(&cleanup_path);
    });

    let (editor, cx) = cx.add_window_view({
        let path = path.clone();
        move |_window, cx| Editor::from_markdown(cx, "alpha".to_string(), Some(path))
    });

    cx.simulate_input("!");
    redraw(cx);
    let expected = editor.read_with(cx, |editor, cx| {
        assert!(editor.document_dirty);
        assert!(!editor.pending_save);
        editor.document.markdown_text(cx)
    });
    assert_ne!(expected, "alpha");

    cx.simulate_keystrokes("ctrl-s");
    redraw(cx);

    assert_eq!(
        fs::read_to_string(&path).expect("read saved markdown"),
        expected
    );
    editor.read_with(cx, |editor, _cx| {
        assert!(!editor.document_dirty);
        assert!(!editor.pending_save);
    });
}

#[gpui::test]
async fn window_save_action_saves_current_editor_without_global_menu_route(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);

    let path = temp_markdown_path("window-action-save");
    fs::write(&path, "alpha").expect("write initial markdown");
    let cleanup_path = path.clone();
    cx.on_quit(move || {
        let _ = fs::remove_file(&cleanup_path);
    });

    let (editor, cx) = cx.add_window_view({
        let path = path.clone();
        move |_window, cx| Editor::from_markdown(cx, "alpha".to_string(), Some(path))
    });

    cx.simulate_input(" action");
    redraw(cx);
    let expected = editor.read_with(cx, |editor, cx| {
        assert!(editor.document_dirty);
        editor.document.markdown_text(cx)
    });
    assert_ne!(expected, "alpha");

    cx.dispatch_action(SaveDocument);
    redraw(cx);

    assert_eq!(
        fs::read_to_string(&path).expect("read saved markdown"),
        expected
    );
    editor.read_with(cx, |editor, _cx| {
        assert!(!editor.document_dirty);
        assert!(!editor.pending_save);
    });
}

#[gpui::test]
async fn export_html_writes_rendered_document_without_changing_editor_state(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);

    let export_path = temp_export_path("rendered-export-html", "html");
    let cleanup_path = export_path.clone();
    cx.on_quit(move || {
        let _ = fs::remove_file(&cleanup_path);
    });

    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "# Title\n\nbody".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        editor.mark_dirty(cx);
        assert!(editor.document_dirty);
        assert!(editor.file_path.is_none());
        editor
            .export_document_to_path(ExportFormat::Html, &export_path, cx)
            .expect("html export should write");
        assert!(editor.document_dirty);
        assert!(editor.file_path.is_none());
    });

    let html = fs::read_to_string(&export_path).expect("read exported html");
    assert!(html.contains("<h1>Title</h1>"));
    assert!(html.contains("<p>body</p>"));
}

#[gpui::test]
async fn export_html_uses_source_mode_raw_text(cx: &mut TestAppContext) {
    init_editor_test_app(cx);

    let export_path = temp_export_path("source-export-html", "html");
    let cleanup_path = export_path.clone();
    cx.on_quit(move || {
        let _ = fs::remove_file(&cleanup_path);
    });

    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, "rendered".to_string(), None));

    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        let source_block = editor
            .document
            .first_root()
            .expect("source mode should keep one root block")
            .clone();
        source_block.update(cx, |block, _cx| {
            block.record.set_title(InlineTextTree::plain(
                "# Source\n\n<!--\n<strong>visible</strong>\n-->".to_string(),
            ));
            block.sync_render_cache();
        });
        editor
            .export_document_to_path(ExportFormat::Html, &export_path, cx)
            .expect("source html export should write");
    });

    let html = fs::read_to_string(&export_path).expect("read exported html");
    assert!(html.contains("<h1>Source</h1>"));
    assert!(html.contains("class=\"vlt-comment\""));
    assert!(html.contains("&lt;strong&gt;visible&lt;/strong&gt;"));
}

#[gpui::test]
async fn dropped_markdown_replaces_clean_editor_in_current_window(cx: &mut TestAppContext) {
    init_editor_test_app(cx);

    let dropped_path = temp_markdown_path("drop-clean-replace");
    fs::write(
        &dropped_path,
        "# Dropped\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n",
    )
    .expect("write dropped markdown");
    let cleanup_path = dropped_path.clone();
    cx.on_quit(move || {
        let _ = fs::remove_file(&cleanup_path);
    });

    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, "old".to_string(), None));

    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(editor.view_mode == ViewMode::Source);
    });

    cx.update(|window, cx| {
        editor.update(cx, |editor, cx| {
            editor.request_dropped_markdown_replace(dropped_path.clone(), window, cx);
        });
    });
    redraw(cx);

    editor.read_with(cx, |editor, cx| {
        assert_eq!(editor.file_path.as_ref(), Some(&dropped_path));
        assert!(editor.view_mode == ViewMode::Rendered);
        assert!(!editor.document_dirty);
        assert!(!editor.show_drop_replace_dialog);
        assert_eq!(editor.document.root_count(), 2);
        assert_eq!(
            editor
                .document
                .root_blocks()
                .last()
                .expect("table block")
                .read(cx)
                .kind(),
            BlockKind::Table
        );
        assert!(editor.document.markdown_text(cx).contains("# Dropped"));
    });
    assert_eq!(cx.cx.windows().len(), 1);
}

#[gpui::test]
async fn dropped_paths_pick_first_valid_markdown_file(cx: &mut TestAppContext) {
    init_editor_test_app(cx);

    let text_path = temp_export_path("drop-ignore-non-markdown", "txt");
    let markdown_path = temp_export_path("drop-pick-markdown", "markdown");
    fs::write(&text_path, "plain").expect("write text");
    fs::write(&markdown_path, "markdown").expect("write markdown");
    let cleanup_text = text_path.clone();
    let cleanup_markdown = markdown_path.clone();
    cx.on_quit(move || {
        let _ = fs::remove_file(&cleanup_text);
        let _ = fs::remove_file(&cleanup_markdown);
    });

    assert_eq!(
        Editor::first_dropped_markdown_path(&[text_path, markdown_path.clone()]),
        Some(markdown_path)
    );
}

#[gpui::test]
async fn dirty_drop_waits_for_replace_decision_and_cancel_preserves_document(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);

    let dropped_path = temp_markdown_path("drop-dirty-cancel");
    fs::write(&dropped_path, "dropped").expect("write dropped markdown");
    let cleanup_path = dropped_path.clone();
    cx.on_quit(move || {
        let _ = fs::remove_file(&cleanup_path);
    });

    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, "current".to_string(), None));
    editor.update(cx, |editor, cx| editor.mark_dirty(cx));

    cx.update(|window, cx| {
        editor.update(cx, |editor, cx| {
            editor.request_dropped_markdown_replace(dropped_path, window, cx);
        });
    });
    redraw(cx);

    editor.read_with(cx, |editor, cx| {
        assert!(editor.document_dirty);
        assert!(editor.show_drop_replace_dialog);
        assert_eq!(editor.document.markdown_text(cx), "current");
        assert!(editor.pending_drop_replace_path.is_some());
    });

    editor.update(cx, |editor, cx| editor.cancel_drop_replace_dialog(cx));

    editor.read_with(cx, |editor, cx| {
        assert!(editor.document_dirty);
        assert!(!editor.show_drop_replace_dialog);
        assert!(editor.pending_drop_replace_path.is_none());
        assert_eq!(editor.document.markdown_text(cx), "current");
    });
}

#[gpui::test]
async fn dirty_drop_can_replace_without_saving(cx: &mut TestAppContext) {
    init_editor_test_app(cx);

    let dropped_path = temp_markdown_path("drop-dirty-discard");
    fs::write(&dropped_path, "dropped").expect("write dropped markdown");
    let cleanup_path = dropped_path.clone();
    cx.on_quit(move || {
        let _ = fs::remove_file(&cleanup_path);
    });

    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, "current".to_string(), None));
    editor.update(cx, |editor, cx| editor.mark_dirty(cx));

    cx.update(|window, cx| {
        editor.update(cx, |editor, cx| {
            editor.request_dropped_markdown_replace(dropped_path.clone(), window, cx);
            editor.discard_pending_drop_replace(window, cx);
        });
    });
    redraw(cx);

    editor.read_with(cx, |editor, cx| {
        assert_eq!(editor.file_path.as_ref(), Some(&dropped_path));
        assert_eq!(editor.document.markdown_text(cx), "dropped");
        assert!(!editor.document_dirty);
        assert!(!editor.show_drop_replace_dialog);
    });
}

#[gpui::test]
async fn dirty_drop_saves_existing_document_before_replace(cx: &mut TestAppContext) {
    init_editor_test_app(cx);

    let current_path = temp_markdown_path("drop-save-current");
    let dropped_path = temp_markdown_path("drop-save-replace");
    fs::write(&current_path, "original").expect("write current markdown");
    fs::write(&dropped_path, "dropped").expect("write dropped markdown");
    let cleanup_current = current_path.clone();
    let cleanup_dropped = dropped_path.clone();
    cx.on_quit(move || {
        let _ = fs::remove_file(&cleanup_current);
        let _ = fs::remove_file(&cleanup_dropped);
    });

    let (editor, cx) = cx.add_window_view({
        let current_path = current_path.clone();
        move |_window, cx| Editor::from_markdown(cx, "original".to_string(), Some(current_path))
    });

    editor.update(cx, |editor, cx| {
        let first = editor.document.first_root().expect("current root").clone();
        first.update(cx, |block, _cx| {
            block
                .record
                .set_title(InlineTextTree::plain("edited".to_string()));
            block.sync_render_cache();
        });
        editor.mark_dirty(cx);
    });

    cx.update(|window, cx| {
        editor.update(cx, |editor, cx| {
            editor.request_dropped_markdown_replace(dropped_path.clone(), window, cx);
            editor.save_and_replace_pending_drop(window, cx);
        });
    });
    redraw(cx);

    assert_eq!(
        fs::read_to_string(&current_path).expect("read saved current"),
        "edited"
    );
    editor.read_with(cx, |editor, cx| {
        assert_eq!(editor.file_path.as_ref(), Some(&dropped_path));
        assert_eq!(editor.document.markdown_text(cx), "dropped");
        assert!(!editor.document_dirty);
        assert!(!editor.pending_drop_replace_after_save);
    });
}

#[gpui::test]
async fn close_window_menu_action_closes_only_active_editor_window(cx: &mut TestAppContext) {
    init_editor_test_app(cx);

    let (_first_editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, "first".to_string(), None));
    let first_window = activate_visual_window(cx);

    let (_second_editor, cx) = cx
        .cx
        .add_window_view(|_window, cx| Editor::from_markdown(cx, "second".to_string(), None));
    let second_window = activate_visual_window(cx);

    assert_ne!(first_window.window_id(), second_window.window_id());
    assert_eq!(cx.cx.windows().len(), 2);

    cx.cx.update(|cx| {
        crate::app_menu::dispatch_menu_action(&CloseWindow, cx);
    });
    cx.run_until_parked();

    let remaining = cx.cx.windows();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].window_id(), first_window.window_id());
    assert_ne!(remaining[0].window_id(), second_window.window_id());
}

#[gpui::test]
async fn app_menu_opened_windows_activate_and_close_independently(cx: &mut TestAppContext) {
    init_editor_test_app(cx);

    let first_window =
        cx.update(|cx| crate::app_menu::open_editor_window(cx, "first".to_string(), None));
    cx.run_until_parked();
    let second_window =
        cx.update(|cx| crate::app_menu::open_editor_window(cx, "second".to_string(), None));
    cx.run_until_parked();

    let active_window = cx.update(|cx| cx.active_window().expect("window should be active"));
    assert_eq!(active_window.window_id(), second_window.window_id());
    assert_ne!(first_window.window_id(), second_window.window_id());
    assert_eq!(cx.update(|cx| cx.windows().len()), 2);

    assert!(
        second_window
            .update(cx, |editor, _window, _cx| editor.close_guard_installed)
            .expect("second editor window should be open")
    );

    cx.update(|cx| {
        crate::app_menu::dispatch_menu_action(&CloseWindow, cx);
    });
    cx.run_until_parked();

    let remaining = cx.update(|cx| cx.windows());
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].window_id(), first_window.window_id());

    cx.update(|cx| {
        crate::app_menu::dispatch_menu_action(&CloseWindow, cx);
    });
    cx.run_until_parked();

    assert!(cx.update(|cx| cx.windows().is_empty()));
}

#[gpui::test]
async fn app_menu_opened_file_window_reinstalls_close_guard_after_registration(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);

    let opened_path = temp_markdown_path("app-menu-opened-file-window-close");
    fs::write(&opened_path, "opened from file").expect("write opened markdown");

    let first_window =
        cx.update(|cx| crate::app_menu::open_editor_window(cx, "first".to_string(), None));
    cx.run_until_parked();
    let second_window = cx.update(|cx| {
        crate::app_menu::open_editor_window(
            cx,
            fs::read_to_string(&opened_path).expect("read opened markdown"),
            Some(opened_path.clone()),
        )
    });
    cx.run_until_parked();

    let active_window = cx.update(|cx| cx.active_window().expect("window should be active"));
    assert_eq!(active_window.window_id(), second_window.window_id());
    assert_ne!(first_window.window_id(), second_window.window_id());

    second_window
        .update(cx, |editor, window, cx| {
            assert!(editor.close_guard_installed);
            assert!(editor.on_window_should_close(window, cx));
        })
        .expect("second editor window should be open");

    cx.update(|cx| {
        crate::app_menu::dispatch_menu_action(&CloseWindow, cx);
    });
    cx.run_until_parked();

    let remaining = cx.update(|cx| cx.windows());
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].window_id(), first_window.window_id());
    assert_ne!(remaining[0].window_id(), second_window.window_id());

    let _ = fs::remove_file(opened_path);
}

#[gpui::test]
async fn app_menu_opened_dirty_file_window_prompts_only_that_window(cx: &mut TestAppContext) {
    init_editor_test_app(cx);

    let opened_path = temp_markdown_path("app-menu-opened-dirty-file-window-close");
    fs::write(&opened_path, "opened from file").expect("write opened markdown");

    let first_window =
        cx.update(|cx| crate::app_menu::open_editor_window(cx, "first".to_string(), None));
    let second_window = cx.update(|cx| {
        crate::app_menu::open_editor_window(
            cx,
            fs::read_to_string(&opened_path).expect("read opened markdown"),
            Some(opened_path.clone()),
        )
    });
    cx.run_until_parked();

    second_window
        .update(cx, |editor, window, cx| {
            editor.mark_dirty(cx);
            assert!(!editor.on_window_should_close(window, cx));
        })
        .expect("second editor window should be open");

    first_window
        .update(cx, |editor, _window, _cx| {
            assert!(!editor.show_unsaved_changes_dialog);
        })
        .expect("first editor window should be open");
    second_window
        .update(cx, |editor, _window, _cx| {
            assert!(editor.show_unsaved_changes_dialog);
        })
        .expect("second editor window should be open");

    let _ = fs::remove_file(opened_path);
}

#[gpui::test]
async fn app_menu_opened_dirty_window_close_guard_prompts_only_that_window(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);

    let first_window =
        cx.update(|cx| crate::app_menu::open_editor_window(cx, "first".to_string(), None));
    let second_window =
        cx.update(|cx| crate::app_menu::open_editor_window(cx, "second".to_string(), None));
    cx.run_until_parked();

    second_window
        .update(cx, |editor, window, cx| {
            editor.mark_dirty(cx);
            assert!(!editor.on_window_should_close(window, cx));
        })
        .expect("second editor window should be open");

    first_window
        .update(cx, |editor, _window, _cx| {
            assert!(!editor.show_unsaved_changes_dialog);
        })
        .expect("first editor window should be open");
    second_window
        .update(cx, |editor, _window, _cx| {
            assert!(editor.show_unsaved_changes_dialog);
        })
        .expect("second editor window should be open");
}

#[gpui::test]
async fn quit_application_allows_clean_editor_windows_to_quit(cx: &mut TestAppContext) {
    init_editor_test_app(cx);

    let (first_editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, "first".to_string(), None));
    let _first_window = activate_visual_window(cx);

    let (second_editor, cx) = cx
        .cx
        .add_window_view(|_window, cx| Editor::from_markdown(cx, "second".to_string(), None));
    let _second_window = activate_visual_window(cx);

    assert_eq!(cx.cx.windows().len(), 2);

    cx.cx.update(|cx| {
        crate::app_menu::dispatch_menu_action(&QuitApplication, cx);
    });
    cx.run_until_parked();

    first_editor.read_with(cx, |editor, _cx| {
        assert!(!editor.show_unsaved_changes_dialog);
    });
    second_editor.read_with(cx, |editor, _cx| {
        assert!(!editor.show_unsaved_changes_dialog);
    });
}

#[gpui::test]
async fn updater_save_guard_keeps_dirty_window_open_after_saving(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("unsaved.md");
    let (editor, cx) = cx.add_window_view(|_, cx| {
        Editor::from_markdown(cx, "keep these changes".into(), Some(path.clone()))
    });
    let (save, cancel) = cx.update(|_, cx| {
        let strings = cx.global::<I18nManager>().strings_arc();
        (
            strings.menu_save.clone(),
            strings.unsaved_changes_cancel.clone(),
        )
    });
    editor.update_in(cx, |editor, window, cx| {
        editor.mark_dirty(cx);
        assert!(!editor.allow_update_restart(window, cx));
        assert!(editor.update_save_prompt_active);
        assert!(!editor.pending_close_after_save);
        assert!(!editor.show_unsaved_changes_dialog);
    });
    cx.cx.simulate_prompt_answer(&cancel);
    cx.run_until_parked();
    editor.update_in(cx, |editor, window, cx| {
        assert!(editor.document_dirty);
        assert!(!editor.update_save_prompt_active);
        assert!(!editor.allow_update_restart(window, cx));
    });
    cx.cx.simulate_prompt_answer(&save);
    cx.run_until_parked();
    editor.update_in(cx, |editor, window, cx| {
        assert!(!editor.document_dirty);
        assert!(!editor.pending_close_after_save);
        assert!(editor.allow_update_restart(window, cx));
    });
    assert_eq!(cx.cx.windows().len(), 1);
    assert_eq!(fs::read_to_string(path).unwrap(), "keep these changes");
}

#[gpui::test]
async fn quit_application_prompts_dirty_editor_without_quitting(cx: &mut TestAppContext) {
    init_editor_test_app(cx);

    let (first_editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, "first".to_string(), None));
    let first_window = activate_visual_window(cx);

    let (second_editor, cx) = cx
        .cx
        .add_window_view(|_window, cx| Editor::from_markdown(cx, "second".to_string(), None));
    let second_window = activate_visual_window(cx);

    second_editor.update(cx, |editor, cx| editor.mark_dirty(cx));
    assert_eq!(cx.cx.windows().len(), 2);

    cx.cx.update(|cx| {
        crate::app_menu::dispatch_menu_action(&QuitApplication, cx);
    });
    cx.run_until_parked();

    let open_windows = cx.cx.windows();
    assert_eq!(open_windows.len(), 2);
    assert!(
        open_windows
            .iter()
            .any(|window| window.window_id() == first_window.window_id())
    );
    assert!(
        open_windows
            .iter()
            .any(|window| window.window_id() == second_window.window_id())
    );
    first_editor.read_with(cx, |editor, _cx| {
        assert!(!editor.show_unsaved_changes_dialog);
    });
    second_editor.read_with(cx, |editor, _cx| {
        assert!(editor.show_unsaved_changes_dialog);
    });
}

#[gpui::test]
async fn quit_raise_path_refocuses_pending_dialog(cx: &mut TestAppContext) {
    init_editor_test_app(cx);

    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, "first".to_string(), None));
    let window_handle = activate_visual_window(cx);

    editor.update(cx, |editor, cx| editor.mark_dirty(cx));

    cx.cx.update(|cx| {
        crate::app_menu::dispatch_menu_action(&QuitApplication, cx);
    });
    cx.run_until_parked();

    editor.update(cx, |editor, _cx| {
        assert!(editor.show_unsaved_changes_dialog);
    });

    // Simulate focus leaving the dialog before quitting again, so the
    // re-raise has to put focus back for Escape to reach the dialog.
    editor.update_in(cx, |editor, window, cx| {
        window.blur(cx);
        assert!(
            !editor.unsaved_changes_focus_handle.is_focused(window),
            "blurring should drop dialog focus before the re-raise"
        );
    });

    cx.cx.update(|cx| {
        crate::app_menu::dispatch_menu_action(&QuitApplication, cx);
    });
    cx.run_until_parked();

    assert_eq!(
        cx.cx
            .update(|cx| cx.active_window().expect("active window").window_id()),
        window_handle.window_id(),
        "the paused window should be raised to active"
    );
    editor.update_in(cx, |editor, window, _cx| {
        assert!(editor.show_unsaved_changes_dialog);
        assert!(
            editor.unsaved_changes_focus_handle.is_focused(window),
            "the raised dialog should own focus again"
        );
    });
}

#[gpui::test]
async fn quit_application_prompts_each_dirty_window_in_turn(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // Subscribe the window-close hook so closing a paused window resumes the
    // quit walk on its own (handle_window_closed -> deferred quit_now).
    cx.update(|cx| crate::app_menu::init(cx, false));

    // Three editor windows: the first and third hold unsaved changes, the middle
    // one is clean. Cmd-Q must walk them in turn instead of stopping at the first
    // prompt, so every dirty window is asked about before the quit can finish.
    let (first_editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, "first".to_string(), None));
    let first_window = activate_visual_window(cx);

    let (second_editor, cx) = cx
        .cx
        .add_window_view(|_window, cx| Editor::from_markdown(cx, "second".to_string(), None));
    let second_window = activate_visual_window(cx);

    let (third_editor, cx) = cx
        .cx
        .add_window_view(|_window, cx| Editor::from_markdown(cx, "third".to_string(), None));
    let third_window = activate_visual_window(cx);

    first_editor.update(cx, |editor, cx| editor.mark_dirty(cx));
    third_editor.update(cx, |editor, cx| editor.mark_dirty(cx));
    assert_eq!(cx.cx.windows().len(), 3);

    // The first quit pauses on one unsaved document and skips the clean window;
    // the other dirty window stays quiet until the paused one is resolved.
    cx.cx.update(|cx| {
        crate::app_menu::dispatch_menu_action(&QuitApplication, cx);
    });
    cx.run_until_parked();

    second_editor.read_with(cx, |editor, _cx| {
        assert!(!editor.show_unsaved_changes_dialog);
    });
    let first_shown =
        first_editor.read_with(cx, |editor, _cx| editor.show_unsaved_changes_dialog);
    let third_shown =
        third_editor.read_with(cx, |editor, _cx| editor.show_unsaved_changes_dialog);
    assert_ne!(
        first_shown, third_shown,
        "exactly one dirty window should be prompted"
    );
    assert_eq!(cx.cx.windows().len(), 3);

    // The window whose dialog pauses the quit flow is raised to active.
    let prompted = if first_shown { first_window } else { third_window };
    assert_eq!(
        cx.cx
            .update(|cx| cx.active_window().expect("active window").window_id()),
        prompted.window_id(),
        "the prompted window should be raised to active"
    );

    // Resolve the paused window by discarding it. The walk must advance to the
    // remaining dirty window on its own instead of re-prompting or quitting.
    let (paused_editor, remaining_editor, paused_window, remaining_window) = if first_shown {
        (&first_editor, &third_editor, first_window, third_window)
    } else {
        (&third_editor, &first_editor, third_window, first_window)
    };
    paused_editor.update_in(cx, |editor, window, cx| {
        editor.on_discard_and_close(&ClickEvent::default(), window, cx);
    });
    cx.run_until_parked();

    let open_windows = cx.cx.windows();
    assert_eq!(open_windows.len(), 2);
    assert!(open_windows
        .iter()
        .any(|window| window.window_id() == remaining_window.window_id()));
    assert!(!open_windows
        .iter()
        .any(|window| window.window_id() == paused_window.window_id()));

    // Closing the paused window resumed the quit automatically (the window-close
    // hook deferred the next quit_now), so the walk reached the remaining dirty
    // window and raised it without another manual Cmd-Q. The clean window is
    // still never prompted.
    second_editor.read_with(cx, |editor, _cx| {
        assert!(!editor.show_unsaved_changes_dialog);
    });
    remaining_editor.read_with(cx, |editor, _cx| {
        assert!(editor.show_unsaved_changes_dialog);
    });
    assert_eq!(cx.cx.windows().len(), 2);
    assert_eq!(
        cx.cx
            .update(|cx| cx.active_window().expect("active window").window_id()),
        remaining_window.window_id(),
        "the auto-advanced prompt should raise the remaining window"
    );

    // Cancelling the dialog aborts the quit: the window stays open, the dialog is
    // dismissed, and no window is closed.
    remaining_editor.update_in(cx, |editor, window, cx| {
        editor.on_cancel_close_dialog(&ClickEvent::default(), window, cx);
    });
    cx.run_until_parked();

    // Canceling clears the pending quit, so the walk does not resume on its own.
    cx.cx
        .update(|cx| assert!(crate::app_menu::pending_quit_prompt_window(cx).is_none()));
    remaining_editor.read_with(cx, |editor, _cx| {
        assert!(!editor.show_unsaved_changes_dialog);
    });
    let open_windows = cx.cx.windows();
    assert_eq!(open_windows.len(), 2);
    assert!(open_windows
        .iter()
        .any(|window| window.window_id() == second_window.window_id()));
    assert!(open_windows
        .iter()
        .any(|window| window.window_id() == remaining_window.window_id()));

    // A fresh Cmd-Q starts a new walk and prompts the remaining dirty window
    // again, proving the cancel left no stale pending state behind.
    cx.cx.update(|cx| {
        crate::app_menu::dispatch_menu_action(&QuitApplication, cx);
    });
    cx.run_until_parked();
    remaining_editor.read_with(cx, |editor, _cx| {
        assert!(editor.show_unsaved_changes_dialog);
    });
    assert_eq!(cx.cx.windows().len(), 2);
    assert!(cx
        .cx
        .update(|cx| crate::app_menu::pending_quit_prompt_window(cx).is_some()));

    remaining_editor.update_in(cx, |editor, window, cx| {
        editor.on_cancel_close_dialog(&ClickEvent::default(), window, cx);
    });
    cx.run_until_parked();
    cx.cx
        .update(|cx| assert!(crate::app_menu::pending_quit_prompt_window(cx).is_none()));
}

/// Regression test for re-entrant quit. `cx.dispatch_action` routes the action
/// through the focused window the same way cmd-Q and the in-window menu do, so
/// the quit handler runs inside that window's update borrow. Before the fix,
/// `request_quit_application` re-entered the same window with `Window::update`,
/// which failed ("window not found"), was treated as "refuses to close", and
/// silently aborted the quit — so the unsaved-changes dialog never appeared.
/// Deferring the quit out of the borrow lets the close check actually run.
#[gpui::test]
async fn quit_dispatched_from_focused_window_runs_close_check(cx: &mut TestAppContext) {
    init_editor_test_app(cx);

    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, "draft".to_string(), None));
    let _window = activate_visual_window(cx);

    editor.update(cx, |editor, cx| editor.mark_dirty(cx));
    editor.read_with(cx, |editor, _cx| {
        assert!(!editor.show_unsaved_changes_dialog);
    });

    cx.dispatch_action(QuitApplication);
    cx.run_until_parked();

    // The close check ran (the re-entrant update no longer fails): a dirty
    // window surfaces the unsaved-changes dialog instead of silently aborting.
    editor.read_with(cx, |editor, _cx| {
        assert!(editor.show_unsaved_changes_dialog);
    });
}

/// Regression test for the cmd-Q *keystroke* path. `cx.dispatch_action` and
/// `dispatch_menu_action` route the action straight to the handler, bypassing
/// the keymap; this test instead feeds a real `cmd-q` keystroke through
/// `window.dispatch_keystroke`, which runs the same keymap-matching + action
/// dispatch that a physical cmd-Q on macOS goes through. If the `cmd-q` ->
/// `QuitApplication` binding is missing or shadowed, the keystroke never
/// reaches the quit handler and the dirty window never shows its dialog.
#[gpui::test]
async fn cmd_q_keystroke_triggers_quit_close_check(cx: &mut TestAppContext) {
    init_editor_test_app(cx);

    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, "draft".to_string(), None));
    let window = activate_visual_window(cx);

    editor.update(cx, |editor, cx| editor.mark_dirty(cx));
    editor.read_with(cx, |editor, _cx| {
        assert!(!editor.show_unsaved_changes_dialog);
    });

    cx.dispatch_keystroke(window, Keystroke::parse("cmd-q").unwrap());
    cx.run_until_parked();

    // The cmd-q keystroke reached the quit handler: a dirty window surfaces
    // the unsaved-changes dialog instead of the keystroke being dropped.
    editor.read_with(cx, |editor, _cx| {
        assert!(
            editor.show_unsaved_changes_dialog,
            "cmd-q keystroke should trigger the quit close-check"
        );
    });
}

#[gpui::test]
async fn windows_fallback_close_window_dispatch_closes_target_editor_window(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);

    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, "target".to_string(), None));
    let target_window = activate_visual_window(cx);

    cx.update(|window, cx| {
        let editor = editor.downgrade();
        crate::app_menu::dispatch_menu_action_for_editor(&CloseWindow, &editor, window, cx);
    });
    cx.run_until_parked();

    assert!(
        cx.cx
            .windows()
            .iter()
            .all(|window| window.window_id() != target_window.window_id())
    );
}

#[gpui::test]
async fn window_close_action_closes_current_editor_before_global_menu_route(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);

    let (_first_editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, "first".to_string(), None));
    let first_window = activate_visual_window(cx);

    let (_second_editor, cx) = cx
        .cx
        .add_window_view(|_window, cx| Editor::from_markdown(cx, "second".to_string(), None));
    let second_window = activate_visual_window(cx);

    cx.dispatch_action(CloseWindow);
    cx.run_until_parked();

    let remaining = cx.cx.windows();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].window_id(), first_window.window_id());
    assert_ne!(remaining[0].window_id(), second_window.window_id());
}

#[gpui::test]
async fn dismissing_menu_bar_from_body_clears_open_state(cx: &mut TestAppContext) {
    let editor = cx.new(|cx| Editor::from_markdown(cx, "alpha".to_string(), None));

    editor.update(cx, |editor, cx| {
        editor.open_menu_bar(0, cx);
        editor.set_menu_bar_hovered(true, cx);
        editor.set_menu_panel_hovered(true, cx);
        assert_eq!(editor.menu_bar_open, Some(0));

        editor.dismiss_menu_bar_from_body(cx);
        assert_eq!(editor.menu_bar_open, None);
        assert!(!editor.menu_bar_hovered);
        assert!(!editor.menu_panel_hovered);
        assert!(!editor.menu_submenu_panel_hovered);
        assert!(editor.menu_close_task.is_none());
    });
}

#[gpui::test]
async fn submenu_panel_hover_keeps_in_window_menu_open(cx: &mut TestAppContext) {
    let editor = cx.new(|cx| Editor::from_markdown(cx, "alpha".to_string(), None));

    editor.update(cx, |editor, cx| {
        editor.open_menu_bar(0, cx);
        editor.open_menu_submenu(2, cx);
        editor.set_menu_submenu_panel_hovered(true, cx);
        editor.set_menu_panel_hovered(false, cx);
        editor.set_menu_bar_hovered(false, cx);

        assert_eq!(editor.menu_bar_open, Some(0));
        assert_eq!(editor.menu_submenu_open, Some(2));
        assert!(editor.menu_submenu_panel_hovered);
        assert!(editor.menu_close_task.is_none());

        editor.set_menu_submenu_panel_hovered(false, cx);
        assert!(editor.menu_close_task.is_some());

        editor.close_menu_bar(cx);
    });
}

// The gap bridge and the submenu panel overlap, so moving the cursor from the
// bridge onto the submenu emits `bridge: false` and `panel: true` in the same
// gesture. With both regions sharing one hover flag the stale `bridge: false`
// could win and tear the menu down, which made reaching the recent-files list
// fail intermittently. Track the two regions independently so the handoff
// always keeps the menu open, regardless of event order.
#[gpui::test]
async fn submenu_survives_bridge_to_panel_hover_handoff(cx: &mut TestAppContext) {
    let editor = cx.new(|cx| Editor::from_markdown(cx, "alpha".to_string(), None));

    editor.update(cx, |editor, cx| {
        editor.open_menu_bar(0, cx);
        editor.open_menu_submenu(3, cx);

        // Crossing the gap: only the bridge is hovered.
        editor.set_menu_panel_hovered(false, cx);
        editor.set_menu_bar_hovered(false, cx);
        editor.set_menu_submenu_bridge_hovered(true, cx);
        assert!(editor.menu_close_task.is_none());

        // Handoff into the submenu panel. The bridge reporting `false` after
        // the panel is already hovered must not schedule a close.
        editor.set_menu_submenu_panel_hovered(true, cx);
        editor.set_menu_submenu_bridge_hovered(false, cx);

        assert_eq!(editor.menu_bar_open, Some(0));
        assert_eq!(editor.menu_submenu_open, Some(3));
        assert!(editor.menu_submenu_panel_hovered);
        assert!(
            editor.menu_close_task.is_none(),
            "menu must stay open across the bridge-to-panel handoff"
        );

        editor.close_menu_bar(cx);
    });
}

#[gpui::test]
async fn starting_and_ending_scrollbar_drag_updates_editor_state(cx: &mut TestAppContext) {
    let editor = cx.new(|cx| Editor::from_markdown(cx, "alpha".to_string(), None));

    editor.update(cx, |editor, cx| {
        editor.pending_scroll_active_block_into_view = true;
        editor.pending_scroll_recheck_after_layout = true;

        editor.start_scrollbar_drag(12.0, 320.0, 64.0, 500.0, cx);
        assert_eq!(
            editor.scrollbar_drag,
            Some(super::ScrollbarDragSession {
                pointer_offset_y: 12.0,
                track_height: 320.0,
                thumb_height: 64.0,
                max_scroll_y: 500.0,
            })
        );
        assert!(!editor.pending_scroll_active_block_into_view);
        assert!(!editor.pending_scroll_recheck_after_layout);

        editor.update_scrollbar_drag(172.0, cx);
        let offset_y = -f32::from(editor.scroll_handle.offset().y);
        assert!(offset_y > 0.0);

        editor.end_scrollbar_drag(cx);
        assert!(editor.scrollbar_drag.is_none());
    });
}

#[gpui::test]
async fn parsed_table_runtime_installs_column_alignment_on_cells(cx: &mut TestAppContext) {
    let markdown = [
        "| Left | Center | Right |",
        "| :--- | :---: | ---: |",
        "| a | b | c |",
    ]
    .join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.read_with(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        assert_eq!(table.read(cx).kind(), BlockKind::Table);
        let runtime = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime");
        assert_eq!(
            runtime.header[0].read(cx).table_cell_alignment(),
            Some(TableColumnAlignment::Left)
        );
        assert_eq!(
            runtime.header[1].read(cx).table_cell_alignment(),
            Some(TableColumnAlignment::Center)
        );
        assert_eq!(
            runtime.rows[0][2].read(cx).table_cell_alignment(),
            Some(TableColumnAlignment::Right)
        );
    });
}

#[gpui::test]
async fn selection_rows_expand_table_cells_into_one_row_per_cell(
    cx: &mut TestAppContext,
) {
    let markdown = "intro\n\n| a | b |\n| --- | --- |\n| 1 | 2 |\n\ntail".to_string();
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    let rows = editor.read_with(cx, |editor, cx| editor.selection_rows(cx));
    assert_eq!(rows.len(), 6);
    let outer: Vec<usize> = rows.iter().map(|row| row.outer_index).collect();
    assert_eq!(outer, vec![0, 1, 1, 1, 1, 2]);
}

#[gpui::test]
async fn table_markdown_edit_mode_saves_live_text_before_reparsing(cx: &mut TestAppContext) {
    let markdown = ["| A | B |", "| --- | ---: |", "| 1 | 2 |"].join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        table.update(cx, |block, _cx| {
            assert!(block.sync_table_markdown_focus_state(true, true));
            block.record.set_title(InlineTextTree::plain(
                "| A | B | C |\n| --- | --- | --- |\n| 1 | 2 | 3 |".to_string(),
            ));
        });

        // Still mid-edit (not blurred yet): a save must reflect the live
        // text on screen rather than the pre-edit table `record.table`
        // still holds.
        let saved = editor.document.markdown_text(cx);
        assert!(saved.contains("| A | B | C |"));
        assert!(!saved.contains("| A | B |\n"));
    });
}

#[gpui::test]
async fn append_column_updates_table_and_focuses_new_header_cell(cx: &mut TestAppContext) {
    let markdown = ["| A | B |", "| --- | ---: |", "| 1 | 2 |"].join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        editor.append_table_column(&table, cx);

        let record = table
            .read(cx)
            .record
            .table
            .as_ref()
            .expect("table record after append");
        assert_eq!(record.header.len(), 3);
        assert_eq!(record.rows[0].len(), 3);
        assert_eq!(
            record.alignments,
            vec![
                TableColumnAlignment::Default,
                TableColumnAlignment::Right,
                TableColumnAlignment::Right,
            ]
        );

        let runtime = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("rebuilt runtime");
        let focused = runtime.header[2].entity_id();
        assert_eq!(editor.pending_focus, Some(focused));
    });
}

#[gpui::test]
async fn append_row_updates_table_and_focuses_first_cell_of_new_row(cx: &mut TestAppContext) {
    let markdown = ["| A | B |", "| --- | :---: |", "| 1 | 2 |"].join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        editor.append_table_row(&table, cx);

        let record = table
            .read(cx)
            .record
            .table
            .as_ref()
            .expect("table record after append");
        assert_eq!(record.rows.len(), 2);
        assert_eq!(record.rows[1].len(), 2);
        assert!(
            record.rows[1]
                .iter()
                .all(|cell| cell.serialize_markdown().is_empty())
        );

        let runtime = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("rebuilt runtime");
        let focused = runtime.rows[1][0].entity_id();
        assert_eq!(editor.pending_focus, Some(focused));
    });
}

#[gpui::test]
async fn setting_column_alignment_updates_record_and_selection(cx: &mut TestAppContext) {
    let markdown = ["| A | B |", "| --- | --- |", "| 1 | 2 |"].join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        editor.set_table_column_alignment(&table, 1, TableColumnAlignment::Right, cx);

        let record = table.read(cx).record.table.as_ref().expect("table record");
        assert_eq!(
            record.alignments,
            vec![TableColumnAlignment::Default, TableColumnAlignment::Right]
        );
        assert_eq!(
            editor.table_axis_selection,
            Some(super::TableAxisSelection {
                table_block_id: table.entity_id(),
                kind: crate::components::TableAxisKind::Column,
                index: 1,
            })
        );
    });
}

#[gpui::test]
async fn setting_column_width_persists_and_survives_rebuild(cx: &mut TestAppContext) {
    let markdown = ["| A | B |", "| --- | --- |", "| 1 | 2 |"].join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        editor.set_table_column_widths(&table, vec![0.75, 0.25], 0, cx);

        let record = table.read(cx).record.table.as_ref().expect("table record");
        let widths = record.widths.clone().expect("widths should be Some");
        assert_eq!(widths.len(), record.alignments.len());
        // The whole-vector setter writes exactly what a drag computed; it does
        // not renormalize against an equal-share seed, which is why a drag can
        // move one boundary without disturbing the other columns.
        assert!((widths[0] - 0.75).abs() < 0.01);
        assert!((widths[1] - 0.25).abs() < 0.01);

        // Rebuilding runtimes (e.g. a later structural edit) must not drop
        // the persisted width.
        editor.rebuild_table_runtimes(cx);
        let record = table
            .read(cx)
            .record
            .table
            .as_ref()
            .expect("table record after rebuild");
        let widths = record
            .widths
            .clone()
            .expect("widths should survive rebuild");
        assert!((widths[0] - 0.75).abs() < 0.01);
    });
}

#[gpui::test]
async fn setting_column_width_is_a_single_undo_step(cx: &mut TestAppContext) {
    let markdown = ["| A | B |", "| --- | --- |", "| 1 | 2 |"].join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        assert!(
            table
                .read(cx)
                .record
                .table
                .as_ref()
                .expect("table record")
                .widths
                .is_none()
        );

        editor.set_table_column_widths(&table, vec![0.75, 0.25], 0, cx);
        assert_eq!(editor.undo_history.len(), 1);
        assert!(
            table
                .read(cx)
                .record
                .table
                .as_ref()
                .expect("table record")
                .widths
                .is_some()
        );

        editor.undo_document(cx);
        // Undo reparses markdown into fresh root blocks, so re-fetch the
        // table entity rather than reusing the pre-undo handle.
        let table_after_undo = editor.document.first_root().expect("table root after undo");
        let widths = table_after_undo
            .read(cx)
            .record
            .table
            .as_ref()
            .expect("table record after undo")
            .widths
            .clone();
        assert!(widths.is_none());
    });
}

#[gpui::test]
async fn moving_table_row_updates_focus_and_selection(cx: &mut TestAppContext) {
    let markdown = ["| A | B |", "| --- | --- |", "| 1 | 2 |", "| 3 | 4 |"].join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        // Visual row 2 is the second body row; move it up above the first.
        editor.move_table_row(&table, 2, -1, cx);

        let record = table.read(cx).record.table.as_ref().expect("table record");
        assert_eq!(record.rows[0][0].serialize_markdown(), "3");
        assert_eq!(
            editor.table_axis_selection,
            Some(super::TableAxisSelection {
                table_block_id: table.entity_id(),
                kind: crate::components::TableAxisKind::Row,
                index: 1,
            })
        );

        let runtime = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("rebuilt runtime");
        assert_eq!(editor.pending_focus, Some(runtime.rows[0][0].entity_id()));
    });
}

#[gpui::test]
async fn moving_first_body_row_up_swaps_with_header(cx: &mut TestAppContext) {
    let markdown = ["| A | B |", "| --- | --- |", "| 1 | 2 |", "| 3 | 4 |"].join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        // Visual row 1 (first body row) moves up into the header position.
        editor.move_table_row(&table, 1, -1, cx);

        let record = table.read(cx).record.table.as_ref().expect("table record");
        assert_eq!(record.header[0].serialize_markdown(), "1");
        assert_eq!(record.rows[0][0].serialize_markdown(), "A");
        assert_eq!(
            editor.table_axis_selection,
            Some(super::TableAxisSelection {
                table_block_id: table.entity_id(),
                kind: crate::components::TableAxisKind::Row,
                index: 0,
            })
        );
    });
}

#[gpui::test]
async fn moving_header_row_down_swaps_with_first_body(cx: &mut TestAppContext) {
    let markdown = ["| A | B |", "| --- | --- |", "| 1 | 2 |", "| 3 | 4 |"].join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        // Visual row 0 (header) moves down, swapping with the first body row.
        editor.move_table_row(&table, 0, 1, cx);

        let record = table.read(cx).record.table.as_ref().expect("table record");
        assert_eq!(record.header[0].serialize_markdown(), "1");
        assert_eq!(record.rows[0][0].serialize_markdown(), "A");
        assert_eq!(
            editor.table_axis_selection,
            Some(super::TableAxisSelection {
                table_block_id: table.entity_id(),
                kind: crate::components::TableAxisKind::Row,
                index: 1,
            })
        );
    });
}

#[gpui::test]
async fn selecting_first_body_row_does_not_highlight_header(cx: &mut TestAppContext) {
    use crate::components::{TableAxisHighlight, TableAxisKind};
    let markdown = ["| A | B |", "| --- | --- |", "| 1 | 2 |", "| 3 | 4 |"].join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        // Visual row 1 is the first body row; the header (row 0) must stay clear.
        editor.select_table_axis(table.entity_id(), TableAxisKind::Row, 1, cx);

        let runtime = table.read(cx).table_runtime.clone().expect("runtime");
        for cell in &runtime.header {
            assert_eq!(
                cell.read(cx).table_axis_highlight,
                TableAxisHighlight::None,
                "header should not be highlighted"
            );
        }
        for cell in &runtime.rows[0] {
            assert_eq!(
                cell.read(cx).table_axis_highlight,
                TableAxisHighlight::Selected
            );
        }
        for cell in &runtime.rows[1] {
            assert_eq!(cell.read(cx).table_axis_highlight, TableAxisHighlight::None);
        }
    });
}

#[gpui::test]
async fn selecting_header_row_highlights_only_header(cx: &mut TestAppContext) {
    use crate::components::{TableAxisHighlight, TableAxisKind};
    let markdown = ["| A | B |", "| --- | --- |", "| 1 | 2 |"].join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        editor.select_table_axis(table.entity_id(), TableAxisKind::Row, 0, cx);

        let runtime = table.read(cx).table_runtime.clone().expect("runtime");
        for cell in &runtime.header {
            assert_eq!(
                cell.read(cx).table_axis_highlight,
                TableAxisHighlight::Selected
            );
        }
        for cell in &runtime.rows[0] {
            assert_eq!(cell.read(cx).table_axis_highlight, TableAxisHighlight::None);
        }
    });
}

#[gpui::test]
async fn body_row_preview_survives_stale_header_leave(cx: &mut TestAppContext) {
    use crate::components::TableAxisKind;
    let markdown = ["| A | B |", "| --- | --- |", "| 1 | 2 |"].join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        let id = table.entity_id();

        // Pointer crosses from the header handle down onto the first body row.
        // The body handle's enter arrives first, then the header handle's leave;
        // the stale leave must not clear the preview the pointer moved onto.
        editor.preview_table_axis(id, TableAxisKind::Row, 1, true, cx);
        editor.preview_table_axis(id, TableAxisKind::Row, 0, false, cx);
        assert_eq!(
            editor.table_axis_preview,
            Some(super::TableAxisSelection {
                table_block_id: id,
                kind: TableAxisKind::Row,
                index: 1,
            }),
            "body row preview must survive the header's stale leave"
        );

        // Leaving the body handle that owns the preview still clears it.
        editor.preview_table_axis(id, TableAxisKind::Row, 1, false, cx);
        assert_eq!(editor.table_axis_preview, None);
    });
}

#[gpui::test]
async fn deleting_table_column_moves_selection_to_nearest_survivor(cx: &mut TestAppContext) {
    let markdown = ["| A | B | C |", "| --- | --- | --- |", "| 1 | 2 | 3 |"].join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        editor.delete_table_column(&table, 2, cx);

        let record = table.read(cx).record.table.as_ref().expect("table record");
        assert_eq!(record.header.len(), 2);
        assert_eq!(
            editor.table_axis_selection,
            Some(super::TableAxisSelection {
                table_block_id: table.entity_id(),
                kind: crate::components::TableAxisKind::Column,
                index: 1,
            })
        );
    });
}

#[gpui::test]
async fn deleting_table_header_promotes_next_row(cx: &mut TestAppContext) {
    let markdown = ["| A | B |", "| --- | --- |", "| 1 | 2 |"].join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        editor.delete_table_header_row(&table, cx);

        let record = table.read(cx).record.table.as_ref().expect("table record");
        assert_eq!(record.header[0].serialize_markdown(), "1");
        assert_eq!(record.header[1].serialize_markdown(), "2");
        assert!(record.rows.is_empty());

        let runtime = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("rebuilt runtime");
        assert_eq!(editor.pending_focus, Some(runtime.header[0].entity_id()));
    });
}

#[gpui::test]
async fn deleting_last_body_row_leaves_header_only_table(cx: &mut TestAppContext) {
    let markdown = ["| A | B |", "| --- | --- |", "| 1 | 2 |"].join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        // Deleting the only body row used to be blocked; now it leaves a
        // header-only table behind.
        editor.delete_table_row(&table, 0, cx);

        let record = table.read(cx).record.table.as_ref().expect("table record");
        assert!(record.rows.is_empty());
        assert_eq!(record.header[0].serialize_markdown(), "A");
        assert_eq!(editor.document.root_count(), 1);
        assert_eq!(table.read(cx).kind(), BlockKind::Table);
    });
}

#[gpui::test]
async fn removing_table_block_replaces_it_with_empty_paragraph(cx: &mut TestAppContext) {
    let markdown = [
        "intro",
        "",
        "| A | B |",
        "| --- | --- |",
        "| 1 | 2 |",
        "",
        "outro",
    ]
    .join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        let table = editor.document.root_blocks()[1].clone();
        assert_eq!(table.read(cx).kind(), BlockKind::Table);
        editor.remove_table_block(&table, cx);

        let roots = editor.document.root_blocks();
        assert_eq!(roots.len(), 3);
        assert_eq!(roots[0].read(cx).display_text(), "intro");
        assert_eq!(roots[1].read(cx).kind(), BlockKind::Paragraph);
        assert_eq!(roots[1].read(cx).display_text(), "");
        assert_eq!(roots[2].read(cx).display_text(), "outro");
        assert_eq!(editor.pending_focus, Some(roots[1].entity_id()));
    });
}

#[gpui::test]
async fn removing_the_only_table_leaves_one_empty_paragraph(cx: &mut TestAppContext) {
    let markdown = ["| A | B |", "| --- | --- |", "| 1 | 2 |"].join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        editor.remove_table_block(&table, cx);

        let roots = editor.document.root_blocks();
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].read(cx).kind(), BlockKind::Paragraph);
        assert_eq!(roots[0].read(cx).display_text(), "");
    });
}

#[gpui::test]
async fn standalone_root_image_installs_runtime_and_resolves_relative_path(
    cx: &mut TestAppContext,
) {
    let markdown = "![diagram](./assets/diagram.png \"System diagram\")".to_string();
    let file_path = PathBuf::from("D:/workspace/docs/note.md");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, Some(file_path.clone())));

    editor.read_with(cx, |editor, cx| {
        let block = editor.document.first_root().expect("root block").clone();
        let runtime = block.read(cx).image_runtime().expect("image runtime");
        assert_eq!(runtime.alt, "diagram");
        assert_eq!(runtime.title.as_deref(), Some("System diagram"));
        assert_eq!(
            runtime.resolved_source,
            ImageResolvedSource::Local(
                file_path
                    .parent()
                    .expect("file parent")
                    .join("assets/diagram.png")
            )
        );
    });
}

#[gpui::test]
async fn standalone_root_image_with_underscores_installs_runtime(cx: &mut TestAppContext) {
    let markdown =
        "![1.1_进制转换例子](./NetworkEngineerSummer.assets/1.1_进制转换例子.jpg)".to_string();
    let file_path = PathBuf::from("D:/workspace/docs/note.md");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown.clone(), Some(file_path.clone())));

    editor.read_with(cx, |editor, cx| {
        let block = editor.document.first_root().expect("root block").clone();
        let runtime = block.read(cx).image_runtime().expect("image runtime");
        assert_eq!(runtime.alt, "1.1_进制转换例子");
        assert_eq!(
            runtime.resolved_source,
            ImageResolvedSource::Local(
                file_path
                    .parent()
                    .expect("file parent")
                    .join("NetworkEngineerSummer.assets/1.1_进制转换例子.jpg")
            )
        );
        assert_eq!(editor.document.markdown_text(cx), markdown);
    });
}

#[gpui::test]
async fn indented_root_images_install_runtime_before_indented_code(cx: &mut TestAppContext) {
    let url1 = "https://gitee.com/jikeyang/typera_picgo/raw/master/sias/202508201435626.png";
    let url2 = "https://gitee.com/jikeyang/typera_picgo/raw/master/sias/202508201438742.png";
    let url3 = "https://gitee.com/jikeyang/typera_picgo/raw/master/sias/202508201439288.png";
    let url4 = "https://gitee.com/jikeyang/typera_picgo/raw/master/sias/202508201419865.png";
    let markdown = [
        format!("![image-1]({})", url1.replace("_", "\\_")),
        String::new(),
        format!("   ![image-2]({})", url2.replace("_", "\\_")),
        String::new(),
        format!("        ![image-3]({})", url3.replace("_", "\\_")),
        String::new(),
        "   所有组或用户名均对**Anaconda安装目录**的权限设置为**完全控制**后，如下图所示："
            .to_string(),
        String::new(),
        format!("![image-4]({})", url4.replace("_", "\\_")),
        String::new(),
        "    plain indented code".to_string(),
    ]
    .join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.read_with(cx, |editor, cx| {
        let roots = editor.document.root_blocks();
        let image_sources = roots
            .iter()
            .filter_map(|block| {
                block
                    .read(cx)
                    .image_runtime()
                    .map(|runtime| runtime.src.clone())
            })
            .collect::<Vec<_>>();
        assert_eq!(image_sources, vec![url1, url2, url3, url4]);
        assert!(
            roots
                .iter()
                .any(|block| matches!(block.read(cx).kind(), BlockKind::CodeBlock { .. }))
        );
    });
}

#[gpui::test]
async fn mixed_text_does_not_activate_image_runtime(cx: &mut TestAppContext) {
    let markdown = "before ![diagram](./assets/diagram.png)".to_string();
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.read_with(cx, |editor, cx| {
        let block = editor.document.first_root().expect("root block").clone();
        assert!(block.read(cx).image_runtime().is_none());
    });
}

#[gpui::test]
async fn reference_style_root_image_installs_runtime(cx: &mut TestAppContext) {
    let markdown =
        "![reference image][ref-image]\n\n[ref-image]: ./assets/ref-image.png \"Caption\""
            .to_string();
    let file_path = PathBuf::from("D:/workspace/docs/note.md");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, Some(file_path.clone())));

    editor.read_with(cx, |editor, cx| {
        let block = editor.document.first_root().expect("root block").clone();
        let runtime = block.read(cx).image_runtime().expect("image runtime");
        assert_eq!(runtime.alt, "reference image");
        assert_eq!(runtime.src, "./assets/ref-image.png");
        assert_eq!(runtime.title.as_deref(), Some("Caption"));
        assert_eq!(
            runtime.resolved_source,
            ImageResolvedSource::Local(
                file_path
                    .parent()
                    .expect("file parent")
                    .join("assets/ref-image.png")
            )
        );
    });
}

#[gpui::test]
async fn quote_child_standalone_image_installs_runtime(cx: &mut TestAppContext) {
    let markdown = ">     ![diagram](./assets/diagram.png \"Caption\")".to_string();
    let file_path = PathBuf::from("D:/workspace/docs/note.md");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, Some(file_path.clone())));

    editor.read_with(cx, |editor, cx| {
        let quote = editor.document.first_root().expect("quote root").clone();
        let image_block = quote
            .read(cx)
            .children
            .first()
            .expect("quote image child")
            .clone();
        let runtime = image_block.read(cx).image_runtime().expect("image runtime");
        assert_eq!(runtime.alt, "diagram");
        assert_eq!(runtime.src, "./assets/diagram.png");
        assert_eq!(runtime.title.as_deref(), Some("Caption"));
        assert_eq!(
            runtime.resolved_source,
            ImageResolvedSource::Local(
                file_path
                    .parent()
                    .expect("file parent")
                    .join("assets/diagram.png")
            )
        );
    });
}

#[gpui::test]
async fn bulleted_list_item_standalone_image_installs_runtime(cx: &mut TestAppContext) {
    let markdown = "-     ![diagram](./assets/diagram.png \"Caption\")".to_string();
    let file_path = PathBuf::from("D:/workspace/docs/note.md");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, Some(file_path.clone())));

    editor.read_with(cx, |editor, cx| {
        let block = editor
            .document
            .first_root()
            .expect("list item root")
            .clone();
        let runtime = block.read(cx).image_runtime().expect("image runtime");
        assert_eq!(runtime.alt, "diagram");
        assert_eq!(runtime.src, "./assets/diagram.png");
        assert_eq!(runtime.title.as_deref(), Some("Caption"));
        assert_eq!(
            runtime.resolved_source,
            ImageResolvedSource::Local(
                file_path
                    .parent()
                    .expect("file parent")
                    .join("assets/diagram.png")
            )
        );
    });
}

#[gpui::test]
async fn html_fallback_before_image_does_not_swallow_standalone_image(cx: &mut TestAppContext) {
    let image_url = "https://gitee.com/jikeyang/typera_picgo/raw/master/sias/202508200941158.png";
    let markdown = format!(
        "<span style='color:blue;'>Anaconda下载地址</span>：https://mirrors.tuna.tsinghua.edu.cn/anaconda/archive/\n\n![image-20250820094109009]({image_url})"
    );
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.read_with(cx, |editor, cx| {
        assert_eq!(editor.document.root_count(), 2);
        {
            let html = editor.document.root_blocks()[0].read(cx);
            assert_eq!(html.kind(), BlockKind::HtmlBlock);
            assert!(
                html.display_text()
                    .starts_with("<span style='color:blue;'>")
            );
            assert!(
                html.record
                    .html
                    .as_ref()
                    .is_some_and(|html| html.is_semantic())
            );
        }

        let image = editor.document.root_blocks()[1].read(cx);
        let runtime = image.image_runtime().expect("image runtime");
        assert_eq!(runtime.alt, "image-20250820094109009");
        assert_eq!(runtime.src, image_url);
        match &runtime.resolved_source {
            ImageResolvedSource::Remote(uri) => assert_eq!(uri.to_string(), image_url),
            other => panic!("expected remote image, got {other:?}"),
        }
    });
}

#[gpui::test]
async fn unclosed_html_fallback_stops_before_standalone_image_without_blank(
    cx: &mut TestAppContext,
) {
    let image_url = "https://example.com/image.png";
    let markdown = format!("<span>unclosed html\n![image]({image_url})");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.read_with(cx, |editor, cx| {
        assert_eq!(editor.document.root_count(), 2);
        assert_eq!(
            editor.document.root_blocks()[0].read(cx).kind(),
            BlockKind::RawMarkdown
        );
        let image = editor.document.root_blocks()[1].read(cx);
        let runtime = image.image_runtime().expect("image runtime");
        assert_eq!(runtime.alt, "image");
        assert_eq!(runtime.src, image_url);
    });
}

#[gpui::test]
async fn numbered_list_item_standalone_image_installs_runtime(cx: &mut TestAppContext) {
    let markdown = "1. ![diagram](https://example.com/diagram.gif \"Caption\")".to_string();
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.read_with(cx, |editor, cx| {
        let block = editor
            .document
            .first_root()
            .expect("list item root")
            .clone();
        let runtime = block.read(cx).image_runtime().expect("image runtime");
        assert_eq!(runtime.alt, "diagram");
        assert_eq!(runtime.title.as_deref(), Some("Caption"));
        match &runtime.resolved_source {
            ImageResolvedSource::Remote(uri) => {
                assert_eq!(uri.to_string(), "https://example.com/diagram.gif");
            }
            other => panic!("expected remote source, got {other:?}"),
        }
    });
}

#[gpui::test]
async fn task_list_item_reference_style_image_installs_runtime(cx: &mut TestAppContext) {
    let markdown = "- [ ] ![diagram][cover]\n\n[cover]: ./assets/diagram.png \"Cover\"".to_string();
    let file_path = PathBuf::from("D:/workspace/docs/note.md");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, Some(file_path.clone())));

    editor.read_with(cx, |editor, cx| {
        let block = editor
            .document
            .first_root()
            .expect("task list item root")
            .clone();
        let runtime = block.read(cx).image_runtime().expect("image runtime");
        assert_eq!(runtime.alt, "diagram");
        assert_eq!(runtime.src, "./assets/diagram.png");
        assert_eq!(runtime.title.as_deref(), Some("Cover"));
        assert_eq!(
            runtime.resolved_source,
            ImageResolvedSource::Local(
                file_path
                    .parent()
                    .expect("file parent")
                    .join("assets/diagram.png")
            )
        );
    });
}

#[gpui::test]
async fn mixed_list_item_title_does_not_activate_image_runtime(cx: &mut TestAppContext) {
    let markdown = "- text ![diagram](./assets/diagram.png)".to_string();
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.read_with(cx, |editor, cx| {
        let block = editor
            .document
            .first_root()
            .expect("list item root")
            .clone();
        assert!(block.read(cx).image_runtime().is_none());
    });
}

#[gpui::test]
async fn list_child_reference_style_image_installs_runtime(cx: &mut TestAppContext) {
    let markdown = [
        "- item",
        "  ![diagram][cover]",
        "",
        "[cover]: ./assets/diagram.png \"Cover\"",
    ]
    .join("\n");
    let file_path = PathBuf::from("D:/workspace/docs/note.md");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, Some(file_path.clone())));

    editor.read_with(cx, |editor, cx| {
        let list_item = editor
            .document
            .first_root()
            .expect("list item root")
            .clone();
        let image_block = list_item
            .read(cx)
            .children
            .first()
            .expect("list child image")
            .clone();
        let runtime = image_block.read(cx).image_runtime().expect("image runtime");
        assert_eq!(runtime.alt, "diagram");
        assert_eq!(runtime.src, "./assets/diagram.png");
        assert_eq!(runtime.title.as_deref(), Some("Cover"));
        assert_eq!(
            runtime.resolved_source,
            ImageResolvedSource::Local(
                file_path
                    .parent()
                    .expect("file parent")
                    .join("assets/diagram.png")
            )
        );
    });
}

#[gpui::test]
async fn list_scoped_reference_definition_supports_list_item_image_runtime(
    cx: &mut TestAppContext,
) {
    let markdown = [
        "- ![diagram][cover]",
        "  [cover]: ./assets/diagram.png \"Cover\"",
    ]
    .join("\n");
    let file_path = PathBuf::from("D:/workspace/docs/note.md");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown.clone(), Some(file_path.clone())));

    editor.read_with(cx, |editor, cx| {
        let list_item = editor
            .document
            .first_root()
            .expect("list item root")
            .clone();
        let runtime = list_item.read(cx).image_runtime().expect("image runtime");
        assert_eq!(runtime.alt, "diagram");
        assert_eq!(runtime.src, "./assets/diagram.png");
        assert_eq!(runtime.title.as_deref(), Some("Cover"));
        assert_eq!(
            runtime.resolved_source,
            ImageResolvedSource::Local(
                file_path
                    .parent()
                    .expect("file parent")
                    .join("assets/diagram.png")
            )
        );
        assert_eq!(
            list_item
                .read(cx)
                .children
                .first()
                .expect("reference definition child")
                .read(cx)
                .kind(),
            BlockKind::RawMarkdown
        );
    });
}

#[gpui::test]
async fn quote_list_item_standalone_image_installs_runtime(cx: &mut TestAppContext) {
    let markdown = "> - ![diagram](./assets/diagram.png)".to_string();
    let file_path = PathBuf::from("D:/workspace/docs/note.md");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, Some(file_path.clone())));

    editor.read_with(cx, |editor, cx| {
        let quote = editor.document.first_root().expect("quote root").clone();
        let list_item = quote
            .read(cx)
            .children
            .first()
            .expect("quote list child")
            .clone();
        let runtime = list_item.read(cx).image_runtime().expect("image runtime");
        assert_eq!(runtime.alt, "diagram");
        assert_eq!(
            runtime.resolved_source,
            ImageResolvedSource::Local(
                file_path
                    .parent()
                    .expect("file parent")
                    .join("assets/diagram.png")
            )
        );
    });
}

#[gpui::test]
async fn callout_task_list_reference_style_image_uses_container_scoped_definition(
    cx: &mut TestAppContext,
) {
    let markdown = [
        "> [!NOTE]",
        "> - [ ] ![diagram][cover]",
        ">",
        "> [cover]: ./assets/diagram.png \"Cover\"",
    ]
    .join("\n");
    let file_path = PathBuf::from("D:/workspace/docs/note.md");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, Some(file_path.clone())));

    editor.read_with(cx, |editor, cx| {
        let callout = editor.document.first_root().expect("callout root").clone();
        let list_item = callout
            .read(cx)
            .children
            .first()
            .expect("callout list child")
            .clone();
        let runtime = list_item.read(cx).image_runtime().expect("image runtime");
        assert_eq!(runtime.alt, "diagram");
        assert_eq!(runtime.src, "./assets/diagram.png");
        assert_eq!(runtime.title.as_deref(), Some("Cover"));
        assert_eq!(
            runtime.resolved_source,
            ImageResolvedSource::Local(
                file_path
                    .parent()
                    .expect("file parent")
                    .join("assets/diagram.png")
            )
        );
    });
}

#[gpui::test]
async fn callout_list_child_image_installs_runtime(cx: &mut TestAppContext) {
    let markdown = [
        "> [!NOTE]",
        "> - item",
        ">   ![diagram](./assets/diagram.png)",
    ]
    .join("\n");
    let file_path = PathBuf::from("D:/workspace/docs/note.md");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, Some(file_path.clone())));

    editor.read_with(cx, |editor, cx| {
        let callout = editor.document.first_root().expect("callout root").clone();
        let list_item = callout
            .read(cx)
            .children
            .first()
            .expect("callout list child")
            .clone();
        let image_block = list_item
            .read(cx)
            .children
            .first()
            .expect("list child image")
            .clone();
        let runtime = image_block.read(cx).image_runtime().expect("image runtime");
        assert_eq!(runtime.alt, "diagram");
        assert_eq!(
            runtime.resolved_source,
            ImageResolvedSource::Local(
                file_path
                    .parent()
                    .expect("file parent")
                    .join("assets/diagram.png")
            )
        );
    });
}

#[gpui::test]
async fn callout_child_reference_style_image_uses_container_scoped_definition(
    cx: &mut TestAppContext,
) {
    let markdown = [
        "> [!NOTE]",
        ">     ![diagram][anim]",
        ">",
        "> [anim]: ./assets/diagram.png \"Animated\"",
    ]
    .join("\n");
    let file_path = PathBuf::from("D:/workspace/docs/note.md");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, Some(file_path.clone())));

    editor.read_with(cx, |editor, cx| {
        let callout = editor.document.first_root().expect("callout root").clone();
        let image_block = callout
            .read(cx)
            .children
            .iter()
            .find(|child| {
                child.read(cx).kind() == BlockKind::Paragraph
                    && child.read(cx).image_runtime().is_some()
            })
            .expect("callout image child")
            .clone();
        let runtime = image_block.read(cx).image_runtime().expect("image runtime");
        assert_eq!(runtime.alt, "diagram");
        assert_eq!(runtime.src, "./assets/diagram.png");
        assert_eq!(runtime.title.as_deref(), Some("Animated"));
        assert_eq!(
            runtime.resolved_source,
            ImageResolvedSource::Local(
                file_path
                    .parent()
                    .expect("file parent")
                    .join("assets/diagram.png")
            )
        );
    });
}

#[gpui::test]
async fn table_cell_with_standalone_image_installs_runtime(cx: &mut TestAppContext) {
    let markdown = [
        "| Preview |",
        "| --- |",
        "|    ![diagram](https://example.com/diagram.gif \"Animated\") |",
    ]
    .join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.read_with(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        let runtime = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime");
        let cell_runtime = runtime.rows[0][0]
            .read(cx)
            .image_runtime()
            .expect("cell image runtime");
        assert_eq!(cell_runtime.alt, "diagram");
        assert_eq!(cell_runtime.title.as_deref(), Some("Animated"));
        match &cell_runtime.resolved_source {
            ImageResolvedSource::Remote(uri) => {
                assert_eq!(uri.to_string(), "https://example.com/diagram.gif");
            }
            other => panic!("expected remote source, got {other:?}"),
        }
    });
}

#[gpui::test]
async fn table_cell_with_mixed_inline_image_uses_inline_image_segments(cx: &mut TestAppContext) {
    let markdown = [
        "| Preview |",
        "| --- |",
        "| image ![alt](https://example.com/x.png) |",
    ]
    .join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.read_with(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        let runtime = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime");
        let cell = runtime.rows[0][0].read(cx);
        assert!(cell.image_runtime().is_none());

        let segments = parse_table_cell_inline_images(&cell.record.title_markdown());
        assert_eq!(segments.len(), 2);
        assert_eq!(
            segments[0],
            TableCellInlineImageSegment::Text("image ".to_string())
        );
        assert!(matches!(
            &segments[1],
            TableCellInlineImageSegment::Image { syntax, .. }
                if syntax.alt == "alt"
                    && syntax
                        .resolve_target(&ImageReferenceDefinitions::default())
                        .is_some_and(|target| target.src == "https://example.com/x.png")
        ));
    });
}

#[gpui::test]
async fn table_cell_with_reference_style_image_installs_runtime(cx: &mut TestAppContext) {
    let markdown = [
        "| Preview |",
        "| --- |",
        "| ![diagram][anim] |",
        "",
        "[anim]: https://example.com/diagram.gif \"Animated\"",
    ]
    .join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.read_with(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        let runtime = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime");
        let cell_runtime = runtime.rows[0][0]
            .read(cx)
            .image_runtime()
            .expect("cell image runtime");
        assert_eq!(cell_runtime.alt, "diagram");
        assert_eq!(cell_runtime.title.as_deref(), Some("Animated"));
        match &cell_runtime.resolved_source {
            ImageResolvedSource::Remote(uri) => {
                assert_eq!(uri.to_string(), "https://example.com/diagram.gif");
            }
            other => panic!("expected remote source, got {other:?}"),
        }
    });
}

#[gpui::test]
async fn reference_style_link_in_root_paragraph_resolves_document_wide(cx: &mut TestAppContext) {
    let markdown = [
        "[reference link][ref-link]",
        "",
        "[ref-link]: https://example.com",
    ]
    .join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.read_with(cx, |editor, cx| {
        let block = editor.document.first_root().expect("root block").clone();
        assert_eq!(block.read(cx).display_text(), "reference link");
        assert_eq!(
            block.read(cx).inline_link_at(0),
            Some("https://example.com")
        );
    });
}

#[gpui::test]
async fn reference_style_link_in_table_cell_resolves_document_wide(cx: &mut TestAppContext) {
    let markdown = [
        "| Link |",
        "| --- |",
        "| [reference link][ref-link] |",
        "",
        "[ref-link]: https://example.com",
    ]
    .join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.read_with(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        let runtime = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime");
        let cell = runtime.rows[0][0].clone();
        assert_eq!(cell.read(cx).display_text(), "reference link");
        assert_eq!(cell.read(cx).inline_link_at(0), Some("https://example.com"));
    });
}

#[gpui::test]
async fn root_level_footnotes_number_by_first_reference_and_render_in_place(
    cx: &mut TestAppContext,
) {
    let markdown = [
        "Here is a footnote reference.[^1]",
        "",
        "Here is another footnote reference.[^longnote]",
        "",
        "A footnote can appear after multiple paragraphs, lists, and code blocks.",
        "",
        "[^1]: Footnote text.",
        "",
        "[^longnote]: Footnote text with **bold**, `code`, and a nested list:",
        "    - item 1",
        "    - item 2",
        "    ",
        "    Second paragraph in the footnote.",
    ]
    .join("\n");
    let canonical_markdown = [
        "Here is a footnote reference.[^1]",
        "",
        "Here is another footnote reference.[^longnote]",
        "",
        "A footnote can appear after multiple paragraphs, lists, and code blocks.",
        "",
        "[^1]: Footnote text.",
        "",
        "[^longnote]: Footnote text with **bold**, `code`, and a nested list:",
        "",
        "    - item 1",
        "    - item 2",
        "",
        "    Second paragraph in the footnote.",
    ]
    .join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown.clone(), None));

    editor.read_with(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();

        let first_ref = visible
            .iter()
            .find(|visible| {
                visible
                    .entity
                    .read(cx)
                    .display_text()
                    .contains("Here is a footnote reference.")
            })
            .expect("first footnote reference")
            .entity
            .clone();
        assert_eq!(
            first_ref.read(cx).display_text(),
            format!("Here is a footnote reference.{}", superscript_ordinal(1))
        );

        let second_ref = visible
            .iter()
            .find(|visible| {
                visible
                    .entity
                    .read(cx)
                    .display_text()
                    .contains("Here is another footnote reference.")
            })
            .expect("second footnote reference")
            .entity
            .clone();
        assert_eq!(
            second_ref.read(cx).display_text(),
            format!(
                "Here is another footnote reference.{}",
                superscript_ordinal(2)
            )
        );

        let footnote_defs = visible
            .iter()
            .filter_map(|visible| {
                let block = visible.entity.read(cx);
                (block.kind() == BlockKind::FootnoteDefinition).then_some(visible.entity.clone())
            })
            .collect::<Vec<_>>();
        assert_eq!(footnote_defs.len(), 2);
        assert_eq!(footnote_defs[0].read(cx).display_text(), "1");
        assert_eq!(
            footnote_defs[0].read(cx).footnote_definition_ordinal(),
            Some(1)
        );
        assert_eq!(footnote_defs[1].read(cx).display_text(), "longnote");
        assert_eq!(
            footnote_defs[1].read(cx).footnote_definition_ordinal(),
            Some(2)
        );

        assert_eq!(editor.document.markdown_text(cx), canonical_markdown);
    });
}

#[gpui::test]
async fn callout_footnotes_number_and_render_in_place(cx: &mut TestAppContext) {
    let markdown = [
        "> [!WARNING]",
        "> Callout footnote reference.[^final]",
        "> ",
        "> [^final]: Nested footnote text.",
        "> Tail paragraph.",
    ]
    .join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown.clone(), None));

    editor.read_with(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();

        let reference_block = visible
            .iter()
            .find(|visible| {
                visible
                    .entity
                    .read(cx)
                    .display_text()
                    .contains("Callout footnote reference.")
            })
            .expect("callout footnote reference")
            .entity
            .clone();
        assert_eq!(
            reference_block.read(cx).display_text(),
            format!("Callout footnote reference.{}", superscript_ordinal(1))
        );

        let definition = visible
            .iter()
            .find(|visible| visible.entity.read(cx).kind() == BlockKind::FootnoteDefinition)
            .expect("callout footnote definition")
            .entity
            .clone();
        assert_eq!(definition.read(cx).display_text(), "final");
        assert_eq!(definition.read(cx).quote_depth, 1);
        assert_eq!(definition.read(cx).footnote_definition_ordinal(), Some(1));
        assert_eq!(editor.document.markdown_text(cx), markdown);
    });
}

#[gpui::test]
async fn root_reference_binds_to_nested_quote_footnote_definition(cx: &mut TestAppContext) {
    let markdown = "Root reference.[^note]\n\n> [^note]: Nested quote footnote".to_string();
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown.clone(), None));

    editor.read_with(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();

        let root_reference = visible
            .iter()
            .find(|visible| visible.entity.read(cx).quote_depth == 0)
            .expect("root reference block")
            .entity
            .clone();
        assert_eq!(
            root_reference.read(cx).display_text(),
            format!("Root reference.{}", superscript_ordinal(1))
        );

        let definition = visible
            .iter()
            .find(|visible| visible.entity.read(cx).kind() == BlockKind::FootnoteDefinition)
            .expect("nested quote footnote definition")
            .entity
            .clone();
        assert_eq!(definition.read(cx).display_text(), "note");
        assert_eq!(definition.read(cx).quote_depth, 1);
        assert_eq!(definition.read(cx).footnote_definition_ordinal(), Some(1));
        assert_eq!(editor.document.markdown_text(cx), markdown);
    });
}

#[gpui::test]
async fn unresolved_footnote_reference_stays_literal_and_unlinked(cx: &mut TestAppContext) {
    let markdown = "Missing footnote[^missing].".to_string();
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown.clone(), None));

    editor.read_with(cx, |editor, cx| {
        let block = editor
            .document
            .first_root()
            .expect("root paragraph")
            .clone();
        assert_eq!(block.read(cx).display_text(), markdown);
        assert!(
            block
                .read(cx)
                .inline_footnote_hit_at("Missing footnote".len())
                .is_none()
        );
        assert!(editor.footnote_registry.binding("missing").is_none());
        assert_eq!(editor.document.markdown_text(cx), markdown);
    });
}

#[gpui::test]
async fn toggling_source_mode_preserves_root_image_runtime(cx: &mut TestAppContext) {
    let markdown = "![diagram](./assets/diagram.png)".to_string();
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Rendered));
    });

    editor.read_with(cx, |editor, cx| {
        let block = editor.document.first_root().expect("root block").clone();
        assert!(block.read(cx).image_runtime().is_some());
    });
}

#[gpui::test]
async fn toggling_source_mode_preserves_reference_style_root_image_runtime(
    cx: &mut TestAppContext,
) {
    let markdown = "![diagram][ref]\n\n[ref]: ./assets/diagram.png".to_string();
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Rendered));
    });

    editor.read_with(cx, |editor, cx| {
        let block = editor.document.first_root().expect("root block").clone();
        let runtime = block.read(cx).image_runtime().expect("image runtime");
        assert_eq!(runtime.src, "./assets/diagram.png");
    });
}

#[gpui::test]
async fn toggling_source_mode_preserves_quote_child_image_runtime(cx: &mut TestAppContext) {
    let markdown = "> ![diagram](./assets/diagram.png)".to_string();
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Rendered));
    });

    editor.read_with(cx, |editor, cx| {
        let quote = editor.document.first_root().expect("quote root").clone();
        let image_block = quote
            .read(cx)
            .children
            .first()
            .expect("quote image child")
            .clone();
        assert!(image_block.read(cx).image_runtime().is_some());
    });
}

#[gpui::test]
async fn toggling_source_mode_preserves_list_item_image_runtime(cx: &mut TestAppContext) {
    let markdown = "- ![diagram](./assets/diagram.png)".to_string();
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Rendered));
    });

    editor.read_with(cx, |editor, cx| {
        let block = editor
            .document
            .first_root()
            .expect("list item root")
            .clone();
        assert!(block.read(cx).image_runtime().is_some());
    });
}

#[gpui::test]
async fn toggling_source_mode_preserves_list_child_image_runtime(cx: &mut TestAppContext) {
    let markdown = "- item\n  ![diagram](./assets/diagram.png)".to_string();
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Rendered));
    });

    editor.read_with(cx, |editor, cx| {
        let list_item = editor
            .document
            .first_root()
            .expect("list item root")
            .clone();
        let image_block = list_item
            .read(cx)
            .children
            .first()
            .expect("list child image")
            .clone();
        assert!(image_block.read(cx).image_runtime().is_some());
    });
}

#[gpui::test]
async fn undo_reverts_recent_rendered_typing(cx: &mut TestAppContext) {
    let editor = cx.new(|cx| Editor::from_markdown(cx, "alpha".to_string(), None));

    editor.update(cx, |editor, cx| {
        let block = editor.document.first_root().expect("root").clone();
        editor.active_entity_id = Some(block.entity_id());
        block.update(cx, |block, cx| {
            block.prepare_undo_capture(crate::components::UndoCaptureKind::CoalescibleText, cx);
            block.replace_text_in_visible_range(5..5, " beta", None, false, cx);
        });
    });

    editor.update(cx, |editor, cx| {
        assert_eq!(editor.document.markdown_text(cx), "alpha beta");
        assert_eq!(editor.undo_history.len(), 1);
        editor.undo_document(cx);
        assert_eq!(editor.document.markdown_text(cx), "alpha");
    });
}

#[gpui::test]
async fn undo_back_to_saved_text_clears_dirty_window_state(cx: &mut TestAppContext) {
    init_editor_test_app(cx);

    let path = temp_markdown_path("undo-restores-saved-text");
    fs::write(&path, "alpha").expect("write initial markdown");
    let cleanup_path = path.clone();
    cx.on_quit(move || {
        let _ = fs::remove_file(&cleanup_path);
    });

    // `from_markdown` records the on-disk text, so editing then undoing back to
    // it must clear the dirty marker rather than leaving the window flagged.
    let editor = cx.new(|cx| Editor::from_markdown(cx, "alpha".to_string(), Some(path)));
    editor.update(cx, |editor, cx| {
        let block = editor.document.first_root().expect("root").clone();
        editor.active_entity_id = Some(block.entity_id());
        block.update(cx, |block, cx| {
            block.prepare_undo_capture(crate::components::UndoCaptureKind::CoalescibleText, cx);
            block.replace_text_in_visible_range(5..5, " beta", None, false, cx);
        });
        editor.mark_dirty(cx);
    });
    editor.read_with(cx, |editor, cx| {
        assert_eq!(editor.document.markdown_text(cx), "alpha beta");
        assert!(editor.document_dirty);
    });

    // Undoing back to the saved text clears the dirty marker and the pending
    // window-edited flag.
    editor.update(cx, |editor, cx| {
        editor.undo_document(cx);
        assert_eq!(editor.document.markdown_text(cx), "alpha");
        assert!(!editor.document_dirty);
        assert_eq!(editor.pending_window_edited_state, Some(false));
    });

    // Redoing diverges from disk again, restoring the dirty marker.
    editor.update(cx, |editor, cx| {
        editor.redo_document(cx);
        assert_eq!(editor.document.markdown_text(cx), "alpha beta");
        assert!(editor.document_dirty);
    });

    // Undoing once more clears the marker again.
    editor.update(cx, |editor, cx| {
        editor.undo_document(cx);
        assert_eq!(editor.document.markdown_text(cx), "alpha");
        assert!(!editor.document_dirty);
    });
}

#[gpui::test]
async fn undo_back_to_saved_text_clears_dirty_window_state_in_source_mode(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);

    let path = temp_markdown_path("undo-restores-saved-text-source");
    fs::write(&path, "alpha").expect("write initial markdown");
    let cleanup_path = path.clone();
    cx.on_quit(move || {
        let _ = fs::remove_file(&cleanup_path);
    });

    // Same fixture as the display-mode test, but the edit happens while the
    // document is in source mode, so undo must still reconcile against the
    // on-disk text in that mode.
    let editor = cx.new(|cx| Editor::from_markdown(cx, "alpha".to_string(), Some(path)));
    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(editor.view_mode == ViewMode::Source);
        let block = editor.document.first_root().expect("root").clone();
        editor.active_entity_id = Some(block.entity_id());
        block.update(cx, |block, cx| {
            block.prepare_undo_capture(crate::components::UndoCaptureKind::CoalescibleText, cx);
            block.replace_text_in_visible_range(5..5, " beta", None, false, cx);
        });
        editor.mark_dirty(cx);
    });
    editor.read_with(cx, |editor, cx| {
        assert_eq!(editor.document.markdown_text(cx), "alpha beta");
        assert!(editor.document_dirty);
    });

    // Undoing in source mode clears the dirty marker and the pending window-
    // edited flag when the buffer returns to the saved text.
    editor.update(cx, |editor, cx| {
        editor.undo_document(cx);
        assert_eq!(editor.document.markdown_text(cx), "alpha");
        assert!(!editor.document_dirty);
        assert_eq!(editor.pending_window_edited_state, Some(false));
    });
}

#[gpui::test]
async fn undo_to_original_text_keeps_untitled_buffer_dirty(cx: &mut TestAppContext) {
    init_editor_test_app(cx);

    // An untitled buffer has no disk text to compare against, so history
    // navigation never clears the dirty marker even when the text returns to
    // the original.
    let editor = cx.new(|cx| Editor::from_markdown(cx, "alpha".to_string(), None));
    editor.update(cx, |editor, cx| {
        let block = editor.document.first_root().expect("root").clone();
        editor.active_entity_id = Some(block.entity_id());
        block.update(cx, |block, cx| {
            block.prepare_undo_capture(crate::components::UndoCaptureKind::CoalescibleText, cx);
            block.replace_text_in_visible_range(5..5, " beta", None, false, cx);
        });
        editor.mark_dirty(cx);
    });

    editor.update(cx, |editor, cx| {
        editor.undo_document(cx);
        assert_eq!(editor.document.markdown_text(cx), "alpha");
        assert!(editor.document_dirty);
    });
}

#[gpui::test]
async fn non_canonical_file_dirty_cycle_returns_to_clean(cx: &mut TestAppContext) {
    init_editor_test_app(cx);

    // The disk marker `1)` canonicalizes to `1.` in the clean baseline, so
    // this fixture exercises the normalized-vs-raw serialization gap.
    let path = temp_markdown_path("non-canonical-dirty-cycle");
    fs::write(&path, "1) one\n").expect("write fixture");
    let cleanup_path = path.clone();
    cx.on_quit(move || {
        let _ = fs::remove_file(&cleanup_path);
    });

    let source = fs::read_to_string(&path).expect("read fixture");
    let editor = cx.new(|cx| Editor::from_markdown(cx, source, Some(path.clone())));

    // A backed file opens clean against the canonical baseline.
    editor.update(cx, |editor, cx| {
        assert!(!editor.document_dirty);
        assert!(editor.clean_baseline_text.is_some());
        assert_eq!(editor.document.markdown_text(cx), "1. one");
    });

    // Typing dirties the buffer.
    editor.update(cx, |editor, cx| {
        let block = editor.document.first_root().expect("root").clone();
        editor.active_entity_id = Some(block.entity_id());
        block.update(cx, |block, cx| {
            block.prepare_undo_capture(crate::components::UndoCaptureKind::CoalescibleText, cx);
            block.replace_text_in_visible_range(3..3, " beta", None, false, cx);
        });
        editor.mark_dirty(cx);
    });
    editor.update(cx, |editor, cx| {
        assert!(editor.document_dirty);
        assert_eq!(editor.document.markdown_text(cx), "1. one beta");
        assert_eq!(editor.pending_window_edited_state, Some(true));
    });

    // Undoing back to the canonical baseline demotes dirty automatically.
    editor.update(cx, |editor, cx| {
        editor.undo_document(cx);
        assert_eq!(editor.document.markdown_text(cx), "1. one");
        assert!(!editor.document_dirty);
        assert_eq!(editor.pending_window_edited_state, Some(false));
    });

    // Retype, then manually reverse by deleting the typed text (no undo):
    // the production finalizer's baseline sync demotes dirty back to clean.
    editor.update(cx, |editor, cx| {
        let block = editor.document.first_root().expect("root").clone();
        editor.active_entity_id = Some(block.entity_id());
        block.update(cx, |block, cx| {
            block.prepare_undo_capture(crate::components::UndoCaptureKind::CoalescibleText, cx);
            block.replace_text_in_visible_range(3..3, " beta", None, false, cx);
        });
        editor.mark_dirty(cx);
        assert!(editor.document_dirty);
    });
    editor.update(cx, |editor, cx| {
        let block = editor.document.first_root().expect("root").clone();
        editor.active_entity_id = Some(block.entity_id());
        block.update(cx, |block, cx| {
            block.prepare_undo_capture(crate::components::UndoCaptureKind::CoalescibleText, cx);
            block.replace_text_in_visible_range(3..8, "", None, false, cx);
        });
        editor.mark_dirty(cx);
        editor.finalize_pending_undo_capture(cx);
        assert_eq!(editor.document.markdown_text(cx), "1. one");
        assert!(!editor.document_dirty);
        assert_eq!(editor.pending_window_edited_state, Some(false));
    });
}

#[gpui::test]
async fn manual_reversal_of_canonical_type_returns_to_clean(cx: &mut TestAppContext) {
    init_editor_test_app(cx);

    let path = temp_markdown_path("manual-reversal-canonical");
    fs::write(&path, "alpha\n").expect("write fixture");
    let cleanup_path = path.clone();
    cx.on_quit(move || {
        let _ = fs::remove_file(&cleanup_path);
    });

    let source = fs::read_to_string(&path).expect("read fixture");
    let editor = cx.new(|cx| Editor::from_markdown(cx, source, Some(path)));

    editor.update(cx, |editor, _cx| {
        assert!(!editor.document_dirty);
    });

    // Type a character: dirty, with no undo involved yet.
    editor.update(cx, |editor, cx| {
        let block = editor.document.first_root().expect("root").clone();
        editor.active_entity_id = Some(block.entity_id());
        block.update(cx, |block, cx| {
            block.prepare_undo_capture(crate::components::UndoCaptureKind::CoalescibleText, cx);
            block.replace_text_in_visible_range(5..5, " beta", None, false, cx);
        });
        editor.mark_dirty(cx);
    });
    editor.update(cx, |editor, cx| {
        assert!(editor.document_dirty);
        assert_eq!(editor.document.markdown_text(cx), "alpha beta");
    });

    // Delete the typed characters without undoing: the text matches the
    // clean baseline again, so the finalizer's sync must demote dirty.
    editor.update(cx, |editor, cx| {
        let block = editor.document.first_root().expect("root").clone();
        editor.active_entity_id = Some(block.entity_id());
        block.update(cx, |block, cx| {
            block.prepare_undo_capture(crate::components::UndoCaptureKind::CoalescibleText, cx);
            block.replace_text_in_visible_range(5..10, "", None, false, cx);
        });
        editor.mark_dirty(cx);
        editor.finalize_pending_undo_capture(cx);
        assert_eq!(editor.document.markdown_text(cx), "alpha");
        assert!(!editor.document_dirty);
        assert_eq!(editor.pending_window_edited_state, Some(false));
    });
}

#[gpui::test]
async fn external_change_keep_stays_dirty_after_undo(cx: &mut TestAppContext) {
    init_editor_test_app(cx);

    let path = temp_markdown_path("external-change-keep-stays-dirty");
    fs::write(&path, "alpha\n").expect("write fixture");
    let cleanup_path = path.clone();
    cx.on_quit(move || {
        let _ = fs::remove_file(&cleanup_path);
    });

    let source = fs::read_to_string(&path).expect("read fixture");
    let editor = cx.new(|cx| Editor::from_markdown(cx, source, Some(path.clone())));

    // First poll records the current disk signature without reloading.
    editor.update(cx, |editor, cx| {
        editor.poll_open_document_external_change(cx);
        assert!(!editor.document_dirty);
        assert!(editor.clean_baseline_text.is_some());
        assert!(editor.pending_external_reload.is_none());
    });

    // A local edit dirties the buffer.
    editor.update(cx, |editor, cx| {
        let block = editor.document.first_root().expect("root").clone();
        editor.active_entity_id = Some(block.entity_id());
        block.update(cx, |block, cx| {
            block.prepare_undo_capture(crate::components::UndoCaptureKind::CoalescibleText, cx);
            block.replace_text_in_visible_range(5..5, " beta", None, false, cx);
        });
        editor.mark_dirty(cx);
        assert!(editor.document_dirty);
    });

    // External write with a different length guarantees a signature change.
    std::thread::sleep(Duration::from_millis(20));
    fs::write(&path, "omega changed externally\n").expect("rewrite fixture");
    editor.update(cx, |editor, cx| {
        editor.poll_open_document_external_change(cx);
        // The dirty branch abandons the baseline and queues a reload prompt.
        assert!(editor.document_dirty);
        assert!(editor.clean_baseline_text.is_none());
        assert!(editor.pending_external_reload.is_some());
    });

    // Simulate choosing "Keep": the queued reload is dropped, but the
    // baseline stays abandoned.
    editor.update(cx, |editor, _cx| {
        editor.pending_external_reload = None;
    });

    // With no clean baseline, undoing the local edit must not demote dirty.
    editor.update(cx, |editor, cx| {
        editor.undo_document(cx);
        assert_eq!(editor.document.markdown_text(cx), "alpha");
        assert!(editor.document_dirty);
        assert!(editor.clean_baseline_text.is_none());
    });
}

#[gpui::test]
async fn external_reload_resets_baseline_and_clears_dirty(cx: &mut TestAppContext) {
    init_editor_test_app(cx);

    let path = temp_markdown_path("external-reload-resets-baseline");
    fs::write(&path, "alpha\n").expect("write fixture");
    let cleanup_path = path.clone();
    cx.on_quit(move || {
        let _ = fs::remove_file(&cleanup_path);
    });

    let source = fs::read_to_string(&path).expect("read fixture");
    let editor = cx.new(|cx| Editor::from_markdown(cx, source, Some(path.clone())));

    // Prime the watcher signature so the next poll sees a real change.
    editor.update(cx, |editor, cx| {
        editor.poll_open_document_external_change(cx);
        assert!(!editor.document_dirty);
    });

    std::thread::sleep(Duration::from_millis(20));
    fs::write(&path, "omega\n").expect("rewrite fixture");
    editor.update(cx, |editor, cx| {
        editor.poll_open_document_external_change(cx);
    });

    // A clean buffer reloads automatically: the reloaded file becomes the
    // canonical baseline and the buffer stays clean.
    editor.update(cx, |editor, cx| {
        assert_eq!(editor.document.markdown_text(cx), "omega");
        assert!(!editor.document_dirty);
        // The buffer was already clean, so no edited-state transition is
        // queued; render sync may also have consumed any earlier value.
        assert!(editor.pending_window_edited_state != Some(true));
        assert!(editor.pending_external_reload.is_none());
        assert_eq!(editor.clean_baseline_text, Some(editor.last_stable_source_text.clone()));
        assert_eq!(
            editor.document_disk_text.as_deref().map(str::trim_end),
            Some("omega")
        );
    });

    // A later edit + undo returns to the new baseline, not the old one.
    editor.update(cx, |editor, cx| {
        editor.prepare_undo_capture_from_stable_snapshot(crate::components::UndoCaptureKind::CoalescibleText);
        let block = editor.document.first_root().expect("root").clone();
        editor.active_entity_id = Some(block.entity_id());
        block.update(cx, |block, cx| {
            block.replace_text_in_visible_range(5..5, " beta", None, false, cx);
        });
        editor.mark_dirty(cx);
        assert!(editor.document_dirty);
        editor.finalize_pending_undo_capture(cx);
        editor.undo_document(cx);
        assert_eq!(editor.document.markdown_text(cx), "omega");
        assert!(!editor.document_dirty);
    });
}

#[gpui::test]
async fn save_in_source_mode_keeps_toggle_clean(cx: &mut TestAppContext) {
    init_editor_test_app(cx);

    let path = temp_markdown_path("save-source-mode-toggle-clean");
    fs::write(&path, "1) one\n").expect("write fixture");
    let cleanup_path = path.clone();
    cx.on_quit(move || {
        let _ = fs::remove_file(&cleanup_path);
    });

    let source = fs::read_to_string(&path).expect("read fixture");
    let (editor, cx) = cx.add_window_view(|_, cx| {
        Editor::from_markdown(cx, source.clone(), Some(path.clone()))
    });

    editor.update(cx, |editor, cx| {
        assert!(!editor.document_dirty);
        let block = editor.document.first_root().expect("root").clone();
        editor.active_entity_id = Some(block.entity_id());
        block.update(cx, |block, cx| {
            block.prepare_undo_capture(crate::components::UndoCaptureKind::CoalescibleText, cx);
            block.replace_text_in_visible_range(3..3, " beta", None, false, cx);
        });
        editor.mark_dirty(cx);
        assert!(editor.document_dirty);
    });

    // Save from source mode: the written text becomes the new baseline.
    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(editor.view_mode == ViewMode::Source);
    });
    let saved = cx.update(|window, app_cx| {
        editor.update(app_cx, |editor, cx| {
            editor.save_to_existing_path(&path, window, cx)
        })
    });
    assert!(saved);
    editor.read_with(cx, |editor, _cx| {
        assert!(!editor.document_dirty);
        // Render sync consumes the pending edited flag on the next frame, so
        // only the derived state is asserted here.
        assert!(editor.pending_window_edited_state != Some(true));
        assert_eq!(editor.clean_baseline_text, Some(editor.last_stable_source_text.clone()));
    });
    let written = fs::read_to_string(&path).expect("read saved file");
    assert!(written.contains("one beta"), "saved text: {written:?}");

    // Toggling back on a clean buffer adopts the new serialization as the
    // baseline instead of resurrecting dirty state.
    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(!editor.document_dirty);
        assert_eq!(editor.clean_baseline_text, Some(editor.last_stable_source_text.clone()));
        assert!(editor.document.markdown_text(cx).contains("one beta"));
    });
}

#[gpui::test]
async fn source_selection_snapshot_clips_partial_unicode_offsets(cx: &mut TestAppContext) {
    let editor = cx.new(|cx| Editor::from_markdown(cx, "*测试".to_string(), None));

    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(editor.view_mode == ViewMode::Source);
        editor.apply_selection_snapshot_in_current_mode(
            &UndoSelectionSnapshot {
                range: 3..6,
                reversed: false,
            },
            cx,
        );
        let block = editor.document.first_root().expect("source block");
        let block = block.read(cx);
        assert_eq!(block.display_text(), "\\*测试");
        assert_eq!(block.selected_range, 2..8);
    });
}

#[gpui::test]
async fn consecutive_text_edits_within_window_coalesce_into_one_undo(cx: &mut TestAppContext) {
    let editor = cx.new(|cx| Editor::from_markdown(cx, "a".to_string(), None));

    editor.update(cx, |editor, cx| {
        let block = editor.document.first_root().expect("root").clone();
        editor.active_entity_id = Some(block.entity_id());

        block.update(cx, |block, cx| {
            block.prepare_undo_capture(crate::components::UndoCaptureKind::CoalescibleText, cx);
            block.replace_text_in_visible_range(1..1, "b", None, false, cx);
        });
        block.update(cx, |block, cx| {
            block.prepare_undo_capture(crate::components::UndoCaptureKind::CoalescibleText, cx);
            block.replace_text_in_visible_range(2..2, "c", None, false, cx);
        });
    });

    editor.update(cx, |editor, cx| {
        assert_eq!(editor.document.markdown_text(cx), "abc");
        assert_eq!(editor.undo_history.len(), 1);

        editor.undo_document(cx);
        assert_eq!(editor.document.markdown_text(cx), "a");
    });
}

#[gpui::test]
async fn redo_restores_text_reverted_by_undo(cx: &mut TestAppContext) {
    let editor = cx.new(|cx| Editor::from_markdown(cx, "alpha".to_string(), None));

    editor.update(cx, |editor, cx| {
        let block = editor.document.first_root().expect("root").clone();
        editor.active_entity_id = Some(block.entity_id());
        block.update(cx, |block, cx| {
            block.prepare_undo_capture(crate::components::UndoCaptureKind::CoalescibleText, cx);
            block.replace_text_in_visible_range(5..5, " beta", None, false, cx);
        });
    });

    editor.update(cx, |editor, cx| {
        editor.undo_document(cx);
        assert_eq!(editor.document.markdown_text(cx), "alpha");
        assert_eq!(editor.redo_history.len(), 1);

        editor.redo_document(cx);
        assert_eq!(editor.document.markdown_text(cx), "alpha beta");
        assert!(editor.redo_history.is_empty());
    });
}

#[gpui::test]
async fn fresh_edit_clears_pending_redo_history(cx: &mut TestAppContext) {
    let editor = cx.new(|cx| Editor::from_markdown(cx, "alpha".to_string(), None));

    editor.update(cx, |editor, cx| {
        let block = editor.document.first_root().expect("root").clone();
        editor.active_entity_id = Some(block.entity_id());
        block.update(cx, |block, cx| {
            block.prepare_undo_capture(crate::components::UndoCaptureKind::CoalescibleText, cx);
            block.replace_text_in_visible_range(5..5, " beta", None, false, cx);
        });
    });

    editor.update(cx, |editor, cx| {
        editor.undo_document(cx);
        assert_eq!(editor.redo_history.len(), 1);

        // A new edit invalidates the redo stack so it cannot revive stale text.
        let block = editor.document.first_root().expect("root").clone();
        block.update(cx, |block, cx| {
            block.prepare_undo_capture(crate::components::UndoCaptureKind::CoalescibleText, cx);
            block.replace_text_in_visible_range(5..5, " gamma", None, false, cx);
        });
    });

    editor.update(cx, |editor, cx| {
        editor.finalize_pending_undo_capture(cx);
        assert!(editor.redo_history.is_empty());

        editor.redo_document(cx);
        assert_eq!(editor.document.markdown_text(cx), "alpha gamma");
    });
}

/// End-to-end acceptance path for the reported bug: open a real file from
/// disk, press ctrl-tab into source mode, press ctrl-s, and compare the bytes
/// written back. Uses the repository's own Markdown files as fixtures.
#[gpui::test]
async fn source_mode_save_adds_no_underscore_escapes_to_repo_markdown(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    // Tracked repository files: always present, so a missing one is a real error.
    let fixtures = [
        "README.md",
        "docs/README.zh-CN.md",
        "test.md",
        "assets/showcase/showcase.md",
    ];
    // Gitignored local files: exercised when present, skipped on a fresh clone
    // or in CI where they do not exist.
    let local_only_fixtures = ["CLAUDE.md"];
    let mut report = Vec::new();
    // The repo docs keep identifiers inside code spans, which never hit the
    // escaping path, so include prose mirroring the reported file shape too.
    let prose = "# Notes on my_module\n\nThe snake_case_name config lives in user_settings.toml.\n\n- set max_retries to 3\n- see typera_picgo/img_01.png\n\n> quote with some_value\n\n1. step_one\n2. step_two\n\n| col_a | col_b |\n| --- | --- |\n| val_1 | val_2 |\n";
    let mut inputs = fixtures
        .iter()
        .map(|fixture| {
            (
                fixture.to_string(),
                fs::read_to_string(repo.join(fixture)).expect("read fixture"),
            )
        })
        .collect::<Vec<_>>();
    inputs.extend(local_only_fixtures.iter().filter_map(|fixture| {
        fs::read_to_string(repo.join(fixture))
            .ok()
            .map(|content| (fixture.to_string(), content))
    }));
    inputs.push(("<prose>".to_string(), prose.to_string()));
    for (fixture, original) in inputs {
        let path = temp_markdown_path("acceptance-source-save");
        fs::write(&path, &original).expect("write fixture copy");

        let (editor, vcx) = cx.add_window_view({
            let path = path.clone();
            let original = original.clone();
            move |_window, cx| Editor::from_markdown(cx, original, Some(path))
        });
        redraw(vcx);
        vcx.simulate_keystrokes("ctrl-tab");
        redraw(vcx);
        editor.read_with(vcx, |editor, _cx| {
            assert!(matches!(editor.view_mode, ViewMode::Source));
        });
        vcx.simulate_keystrokes("ctrl-s");
        redraw(vcx);
        editor.read_with(vcx, |editor, _cx| {
            assert!(!editor.document_dirty, "{fixture}: save did not complete");
        });

        let saved = fs::read_to_string(&path).expect("read saved file");
        let _ = fs::remove_file(&path);
        let before = original.matches("\\_").count();
        let after = saved.matches("\\_").count();
        report.push(format!("{fixture}: \\_ {before} -> {after}"));
        assert!(
            after <= before,
            "{fixture}: source-mode save added {} underscore escapes",
            after.saturating_sub(before)
        );
        if fixture == "<prose>" {
            // Known, separate normalization: the serializer drops the final
            // newline. Everything else, including every underscore, must match.
            assert_eq!(
                saved,
                original.trim_end_matches('\n'),
                "prose fixture must save unchanged apart from the final newline"
            );
        }
    }
    println!("acceptance report:\n{}", report.join("\n"));
}

#[gpui::test]
async fn typing_identifiers_with_underscores_stays_literal(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // This test validates underscore/italic normalization, which depends on the
    // inline projection. The projection is opt-in (`reveal_source_on_focus`,
    // default off), so enable it explicitly to keep this normalization under
    // test independent of the default.
    cx.update(|cx| crate::config::EditorSettings::init(cx, true, false, true, false, false));
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, String::new(), None));
    redraw(cx);

    // Typed one keystroke at a time, so every intermediate state (`my_`,
    // `my_var_`, ...) is reparsed: none may turn `_var_` into italics.
    for ch in "my_var_name and _private_ x".chars() {
        cx.simulate_input(&ch.to_string());
        redraw(cx);
    }

    editor.read_with(cx, |editor, cx| {
        let markdown = editor.document.markdown_text(cx);
        assert_eq!(markdown, "my_var_name and *private* x");
        let block = editor.document.visible_blocks()[0].entity.read(cx);
        assert_eq!(block.display_text(), "my_var_name and private x");
    });
}

#[gpui::test]
async fn source_mode_round_trip_does_not_escape_intraword_underscores(cx: &mut TestAppContext) {
    let markdown =
        "# my_module\n\nCall `do_it` via my_fn_v2 in snake_case_file.rs\n\n- list_item".to_string();
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown.clone(), None));

    editor.update(cx, |editor, cx| {
        assert_eq!(editor.document.markdown_text(cx), markdown);
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
        assert_eq!(editor.document.raw_source_text(cx), markdown);
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Rendered));
        assert_eq!(editor.document.markdown_text(cx), markdown);
    });
}

#[gpui::test]
async fn toggle_view_mode_preserves_paragraph_caret_position(cx: &mut TestAppContext) {
    let editor = cx.new(|cx| Editor::from_markdown(cx, "alpha\n\nbeta".to_string(), None));

    editor.update(cx, |editor, cx| {
        let target = editor.document.visible_blocks()[1].entity.clone();
        target.update(cx, |block, _cx| {
            block.selected_range = 2..2;
        });
        editor.active_entity_id = Some(target.entity_id());

        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
        let source = editor.document.first_root().expect("source root").clone();
        assert_eq!(source.read(cx).selected_range, 9..9);
        assert!(source.read(cx).show_source_line_numbers());

        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Rendered));
        let visible = editor.document.visible_blocks();
        assert_eq!(visible.len(), 2);
        assert!(
            visible
                .iter()
                .all(|visible| !visible.entity.read(cx).show_source_line_numbers())
        );
        assert_eq!(visible[1].entity.read(cx).display_text(), "beta");
        assert_eq!(visible[1].entity.read(cx).selected_range, 2..2);
        assert_eq!(editor.pending_focus, Some(visible[1].entity.entity_id()));
    });
}

#[gpui::test]
async fn toggle_view_mode_ends_stale_code_block_pointer_selection(cx: &mut TestAppContext) {
    let editor =
        cx.new(|cx| Editor::from_markdown(cx, "```rust\nfn main() {}\n```".to_string(), None));

    editor.update(cx, |editor, cx| {
        let target = editor.document.visible_blocks()[0].entity.clone();
        target.update(cx, |block, _cx| {
            block.selected_range = 3..7;
            block.is_selecting = true;
            block.code_language_is_selecting = true;
        });
        editor.active_entity_id = Some(target.entity_id());

        editor.toggle_view_mode(cx);

        assert!(matches!(editor.view_mode, ViewMode::Source));
        target.read_with(cx, |block, _cx| {
            assert!(!block.is_selecting);
            assert!(!block.code_language_is_selecting);
            assert_eq!(block.selected_range, 3..7);
        });
    });
}

#[gpui::test]
async fn ctrl_tab_toggles_view_mode(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, "alpha".to_string(), None));

    redraw(cx);
    cx.simulate_keystrokes("ctrl-tab");
    redraw(cx);

    editor.update(cx, |editor, _cx| {
        assert!(matches!(editor.view_mode, ViewMode::Source));
    });

    cx.simulate_keystrokes("ctrl-tab");
    redraw(cx);

    editor.update(cx, |editor, _cx| {
        assert!(matches!(editor.view_mode, ViewMode::Rendered));
    });
}

#[gpui::test]
async fn ctrl_a_selects_entire_source_document_in_source_mode(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "alpha\n\nbeta".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
        let source = editor.document.visible_blocks()[0].entity.clone();
        editor.focus_block(source.entity_id());
        source.update(cx, |block, _cx| {
            block.selected_range = 1..3;
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&select_all_keystroke());
    redraw(cx);

    editor.read_with(cx, |editor, cx| {
        let source = editor.document.visible_blocks()[0].entity.read(cx);
        assert_eq!(source.selected_range, 0..source.visible_len());
        assert!(editor.cross_block_selection.is_none());
    });
}

#[gpui::test]
async fn ctrl_a_in_source_mode_does_not_oscillate_scroll(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // Regression guard: in source mode Ctrl+A selects the whole single tall
    // block, whose union bounds are taller than the viewport. `ensure_block_visible`
    // used to alternate between aligning the selection's top and bottom edges,
    // making the scrollbars oscillate without settling.
    let markdown = (0..150)
        .map(|index| format!("paragraph number {index}\n"))
        .collect::<Vec<_>>()
        .join("\n");
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None));
    for _ in 0..3 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
        let source = editor.document.visible_blocks()[0].entity.clone();
        editor.focus_block(source.entity_id());
    });
    for _ in 0..8 {
        redraw(cx);
    }

    // Park the viewport mid-document so the full selection spans it, exposing
    // any top/bottom oscillation.
    editor.update(cx, |editor, _cx| {
        editor
            .scroll_handle
            .set_offset(gpui::point(gpui::px(0.0), gpui::px(800.0)));
    });
    redraw(cx);

    cx.simulate_keystrokes(&select_all_keystroke());
    for _ in 0..8 {
        redraw(cx);
    }

    let settled = editor.update(cx, |editor, cx| {
        let source = editor.document.visible_blocks()[0].entity.read(cx);
        assert_eq!(source.selected_range, 0..source.visible_len());
        editor.scroll_handle.offset().y
    });

    // The offset must settle: further frames must not keep moving the viewport.
    for _ in 0..3 {
        redraw(cx);
    }
    let after = editor.update(cx, |editor, _cx| editor.scroll_handle.offset().y);
    assert!(
        (f32::from(after) - f32::from(settled)).abs() < 1.0,
        "viewport kept moving after Ctrl+A: settled {settled:?}, after {after:?}"
    );

    // The caret (document end) should be visible, not stuck oscillating between edges.
    editor.update(cx, |editor, cx| {
        let source = editor.document.visible_blocks()[0].entity.clone();
        let bounds = source
            .read(cx)
            .active_range_or_cursor_bounds()
            .expect("caret bounds");
        let viewport = editor.scroll_handle.bounds();
        assert!(
            bounds.top() >= viewport.top() && bounds.bottom() <= viewport.bottom(),
            "caret should be visible after Ctrl+A, at {bounds:?} in viewport {viewport:?}"
        );
    });
}

#[gpui::test]
async fn ctrl_a_selects_only_focused_block_text_in_rendered_mode(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "alpha\n\nbeta".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[1].entity.clone();
        editor.focus_block(block.entity_id());
        block.update(cx, |block, _cx| {
            block.selected_range = 1..1;
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&select_all_keystroke());
    redraw(cx);

    editor.read_with(cx, |editor, cx| {
        let first = editor.document.visible_blocks()[0].entity.read(cx);
        let second = editor.document.visible_blocks()[1].entity.read(cx);
        assert_eq!(first.selected_range, 0..0);
        assert_eq!(second.selected_range, 0..second.visible_len());
        assert!(editor.cross_block_selection.is_none());
    });
}

#[gpui::test]
async fn repeated_ctrl_a_selects_all_rendered_blocks(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown =
        "alpha\n\n| a | b |\n| --- | --- |\n| 1 | 2 |\n\n```rust\nfn main() {}\n```\n\ngamma";
    let (editor, cx) = cx.add_window_view({
        let markdown = markdown.to_string();
        move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None)
    });

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        editor.focus_block(block.entity_id());
        block.update(cx, |block, block_cx| {
            block.move_to(0, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&select_all_keystroke());
    redraw(cx);

    editor.read_with(cx, |editor, cx| {
        let first = editor.document.visible_blocks()[0].entity.read(cx);
        assert_eq!(first.selected_range, 0..first.visible_len());
        assert!(editor.cross_block_selection.is_none());
    });

    cx.simulate_keystrokes(&select_all_keystroke());
    redraw(cx);

    editor.read_with(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        let first_id = visible[0].entity.entity_id();
        let last = visible.last().expect("visible blocks");
        let last_id = last.entity.entity_id();
        let last_len = last.entity.read(cx).visible_len();
        let selection = editor
            .cross_block_selection
            .expect("second Ctrl+A should select the rendered document");
        assert_eq!(selection.anchor.entity_id, first_id);
        assert_eq!(selection.anchor.offset, 0);
        assert_eq!(selection.focus.entity_id, last_id);
        assert_eq!(selection.focus.offset, last_len);
        for visible in visible {
            let block = visible.entity.read(cx);
            let len = block.visible_len();
            if len > 0 {
                assert_eq!(block.editor_selection_range, Some(0..len));
            }
        }
    });

    let selected_after_second = editor.read_with(cx, |editor, _cx| editor.cross_block_selection);
    cx.simulate_keystrokes(&select_all_keystroke());
    redraw(cx);

    editor.read_with(cx, |editor, cx| {
        assert_eq!(
            editor.cross_block_selection, selected_after_second,
            "third Ctrl+A should keep the full rendered document selected"
        );
        for visible in editor.document.visible_blocks() {
            let block = visible.entity.read(cx);
            let len = block.visible_len();
            if len > 0 {
                assert_eq!(block.editor_selection_range, Some(0..len));
            }
        }
    });
}

#[gpui::test]
async fn rendered_ctrl_a_cycle_expires_before_second_press(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "alpha\n\nbeta".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[1].entity.clone();
        editor.focus_block(block.entity_id());
        block.update(cx, |block, block_cx| {
            block.move_to(1, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&select_all_keystroke());
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[1].entity.clone();
        block.update(cx, |block, _cx| {
            block.selected_range = 1..1;
        });
        let cycle = editor
            .rendered_select_all_cycle
            .as_mut()
            .expect("first Ctrl+A should arm the rendered select-all cycle");
        cycle.last_pressed_at =
            Instant::now() - (Editor::RENDERED_SELECT_ALL_CYCLE_WINDOW + Duration::from_millis(1));
    });

    cx.simulate_keystrokes(&select_all_keystroke());
    redraw(cx);

    editor.read_with(cx, |editor, cx| {
        let second = editor.document.visible_blocks()[1].entity.read(cx);
        assert_eq!(second.selected_range, 0..second.visible_len());
        assert!(editor.cross_block_selection.is_none());
        assert_eq!(
            editor
                .rendered_select_all_cycle
                .expect("cycle should be reset by expired second press")
                .count,
            1
        );
    });
}

#[gpui::test]
async fn tab_key_inserts_tab_in_focused_paragraph(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, "ab".to_string(), None));

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        editor.focus_block(block.entity_id());
        block.update(cx, |block, block_cx| {
            block.move_to(1, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes("tab");
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        assert_eq!(block.read(cx).display_text(), "a    b");
        assert_eq!(editor.document.markdown_text(cx), "a    b");
    });
}

#[gpui::test]
async fn tab_key_inserts_tab_in_focused_code_block(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "```rust\nab\n```".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        editor.focus_block(block.entity_id());
        block.update(cx, |block, block_cx| {
            block.move_to(1, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes("tab");
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        assert_eq!(block.read(cx).display_text(), "a    b");
        assert_eq!(editor.document.markdown_text(cx), "```rust\na    b\n```");
    });
}

#[gpui::test]
async fn home_and_end_use_visual_line_in_multiline_code_block(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "```rust\none\ntwo\nthree\n```".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        editor.focus_block(block.entity_id());
        block.update(cx, |block, block_cx| {
            block.move_to(6, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::Home));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.read(cx);
        // Caret moves to the start of "two", not the start of the block.
        assert_eq!(block.selected_range, 4..4);
        assert_ne!(block.selected_range.start, 0);
    });

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::End));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        let visible_len = block.read(cx).visible_len();
        // Caret moves to the end of "two", not the end of the block.
        assert_eq!(block.read(cx).selected_range, 7..7);
        assert_ne!(visible_len, 7);
    });

    // From the last hard line, End still reaches the block end.
    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        block.update(cx, |block, block_cx| {
            block.move_to(9, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::End));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.read(cx);
        assert_eq!(block.selected_range, block.visible_len()..block.visible_len());
    });
}

#[gpui::test]
async fn select_home_and_select_end_use_visual_line_in_multiline_code_block(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "```rust\none\ntwo\nthree\n```".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        editor.focus_block(block.entity_id());
        block.update(cx, |block, block_cx| {
            block.move_to(6, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::SelectHome));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.read(cx);
        assert_eq!(block.selected_range, 4..6);
    });

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        block.update(cx, |block, block_cx| {
            block.move_to(6, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::SelectEnd));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.read(cx);
        assert_eq!(block.selected_range, 6..7);
    });
}

#[gpui::test]
async fn home_and_end_in_single_line_block_span_block_bounds(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "hello".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        editor.focus_block(block.entity_id());
        block.update(cx, |block, block_cx| {
            block.move_to(3, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::Home));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.read(cx);
        assert_eq!(block.selected_range, 0..0);
    });

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::End));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.read(cx);
        assert_eq!(block.selected_range, 5..5);
        assert_eq!(block.selected_range.start, block.visible_len());
    });
}

#[gpui::test]
async fn jump_to_top_moves_caret_to_document_start(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "one\n\ntwo two\n\nthree three three".to_string(), None)
    });

    let prior_active = editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        assert_eq!(visible.len(), 3);
        let first_id = visible[0].entity.entity_id();
        let last = visible[2].entity.clone();
        editor.focus_block(last.entity_id());
        last.update(cx, |block, block_cx| {
            block.move_to(5, block_cx);
        });
        let active = editor.active_entity_id.expect("active block after focus");
        // The caret block before the jump is the last block, never the first.
        assert_ne!(active, first_id);
        active
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::JumpToTop));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        let block0 = visible[0].entity.clone();
        assert_eq!(editor.active_entity_id, Some(block0.entity_id()));
        assert_ne!(editor.active_entity_id, Some(prior_active));
        assert_eq!(block0.read(cx).selected_range, 0..0);
    });
}

#[gpui::test]
async fn jump_to_bottom_moves_caret_to_document_end(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "one\n\ntwo two\n\nthree three three".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        assert_eq!(visible.len(), 3);
        let first = visible[0].entity.clone();
        editor.focus_block(first.entity_id());
        first.update(cx, |block, block_cx| {
            block.move_to(0, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::JumpToBottom));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        let last = visible[2].entity.clone();
        let len = last.read(cx).visible_len();
        assert_ne!(len, 0);
        assert_eq!(editor.active_entity_id, Some(last.entity_id()));
        assert_eq!(last.read(cx).selected_range, len..len);
    });
}

/// A scrollable document whose final root is a native table, not a paragraph.
fn document_end_table_markdown() -> String {
    let mut markdown = (0..45)
        .map(|i| format!("Lead paragraph {i} with some text.\n\n"))
        .collect::<String>();
    markdown.push_str("```rust\nlet lead = 1;\n```\n\n| First | Second |\n| --- | --- |\n| alpha | beta |\n| gamma | final cell |");
    markdown
}

fn document_end_table_last_row(editor: &Editor, cx: &gpui::App) -> Vec<Entity<crate::components::Block>> {
    let table = editor.document.visible_blocks().last().expect("table root").entity.clone();
    let table = table.read(cx);
    assert_eq!(table.kind(), BlockKind::Table);
    table.table_runtime.as_ref().expect("native table runtime")
        .rows.last().expect("body row").clone()
}

fn document_end_table_prepare(editor: &Entity<Editor>, cx: &mut VisualTestContext) {
    for _ in 0..3 {
        redraw(cx);
    }
    editor.update(cx, |editor, cx| {
        let first = editor.document.visible_blocks()[0].entity.clone();
        editor.focus_block(first.entity_id());
        first.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);
}

fn document_end_table_jump(cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::JumpToBottom));
    for _ in 0..8 {
        redraw(cx);
    }
}

#[gpui::test]
async fn document_end_table_jump_to_bottom_lands_in_last_cell(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_, cx| Editor::from_markdown(cx, document_end_table_markdown(), None));
    document_end_table_prepare(&editor, cx);
    document_end_table_jump(cx);

    editor.read_with(cx, |editor, cx| {
        let row = document_end_table_last_row(editor, cx);
        let cell = row.last().expect("last cell");
        assert_eq!(editor.active_entity_id, Some(cell.entity_id()));
        let cell = cell.read(cx);
        assert!(cell.is_table_cell());
        let len = cell.visible_len();
        assert!(len > 0);
        assert_eq!(cell.cursor_offset(), len);
        assert_eq!(cell.selected_range, len..len);
        assert!(cell.selected_range.end <= len);
    });
}

#[gpui::test]
async fn document_end_table_jump_to_bottom_scrolls_to_full_end(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_, cx| Editor::from_markdown(cx, document_end_table_markdown(), None));
    document_end_table_prepare(&editor, cx);
    document_end_table_jump(cx);

    editor.read_with(cx, |editor, cx| {
        let max = editor.scroll_handle.max_offset().y;
        let offset = editor.scroll_handle.offset().y;
        assert!(max > gpui::px(0.0), "fixture must scroll");
        assert!((f32::from(offset + max)).abs() < 1.0, "offset {offset:?}, max {max:?}");
        let viewport = editor.scroll_handle.bounds();
        for cell in document_end_table_last_row(editor, cx) {
            let bounds = cell.read(cx).last_bounds.expect("last row cell painted");
            assert!(bounds.size.height > gpui::px(0.0));
            assert!(bounds.top() >= viewport.top() && bounds.bottom() <= viewport.bottom(),
                "last row cell {bounds:?} must be inside viewport {viewport:?}");
        }
    });
}

#[gpui::test]
async fn document_end_table_typing_after_jump_to_bottom_edits_last_cell(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_, cx| Editor::from_markdown(cx, document_end_table_markdown(), None));
    document_end_table_prepare(&editor, cx);
    document_end_table_jump(cx);
    let before = editor.read_with(cx, |editor, cx| editor.document.markdown_text(cx));
    cx.simulate_input("X");
    for _ in 0..3 { redraw(cx); }
    editor.read_with(cx, |editor, cx| {
        let after = editor.document.markdown_text(cx);
        assert_ne!(after, before);
        assert!(after.contains("final cellX"), "last cell must receive input: {after}");
        let row = document_end_table_last_row(editor, cx);
        assert_eq!(row.last().unwrap().read(cx).display_text(), "final cellX");
    });
}

#[gpui::test]
async fn document_end_table_select_document_end_extends_into_last_cell(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_, cx| Editor::from_markdown(cx, document_end_table_markdown(), None));
    document_end_table_prepare(&editor, cx);
    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::SelectDocumentEnd));
    for _ in 0..3 { redraw(cx); }
    editor.read_with(cx, |editor, cx| {
        let first = editor.document.visible_blocks()[0].entity.entity_id();
        let row = document_end_table_last_row(editor, cx);
        let cell = row.last().unwrap();
        let selection = editor.cross_block_selection.expect("cross-block selection");
        assert_eq!(selection.anchor.entity_id, first);
        assert_eq!(selection.anchor.offset, 0);
        assert_ne!(selection.anchor.entity_id, cell.entity_id());
        assert_eq!(selection.focus.entity_id, cell.entity_id());
        assert_eq!(selection.focus.offset, cell.read(cx).visible_len());
    });
}

#[gpui::test]
async fn document_end_table_trailing_paragraph_remains_jump_target(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = format!("{}\n\nTrailing paragraph", document_end_table_markdown());
    let (editor, cx) = cx.add_window_view(|_, cx| Editor::from_markdown(cx, markdown, None));
    document_end_table_prepare(&editor, cx);
    document_end_table_jump(cx);
    editor.read_with(cx, |editor, cx| {
        let last = editor.document.visible_blocks().last().unwrap().entity.clone();
        let block = last.read(cx);
        assert_eq!(block.kind(), BlockKind::Paragraph);
        assert_eq!(block.display_text(), "Trailing paragraph");
        assert_eq!(editor.active_entity_id, Some(last.entity_id()));
        assert_eq!(block.selected_range, block.visible_len()..block.visible_len());
        assert_eq!(block.cursor_offset(), block.visible_len());
    });
}

#[gpui::test]
async fn document_end_table_markdown_mode_jump_to_bottom_focuses_table_block(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    cx.update(|cx| crate::config::EditorSettings::init(cx, true, true, false, false, false));
    let (editor, cx) = cx.add_window_view(|_, cx| {
        Editor::from_markdown(cx, document_end_table_markdown(), None)
    });
    document_end_table_prepare(&editor, cx);

    let cell_texts_before = editor.read_with(cx, |editor, cx| {
        let table = editor
            .document
            .visible_blocks()
            .last()
            .expect("table root")
            .entity
            .read(cx);
        table.table_runtime.as_ref().map(|runtime| {
            runtime
                .rows
                .iter()
                .flat_map(|row| row.iter())
                .map(|cell| (cell.entity_id(), cell.read(cx).display_text().to_string()))
                .collect::<Vec<_>>()
        })
    });

    document_end_table_jump(cx);

    editor.read_with(cx, |editor, cx| {
        let last = editor
            .document
            .visible_blocks()
            .last()
            .expect("table root")
            .entity
            .clone();
        let table = last.read(cx);
        assert_eq!(table.kind(), BlockKind::Table);
        assert_eq!(editor.active_entity_id, Some(last.entity_id()));
        assert!(table.is_table_markdown_editing());
        let len = table.visible_len();
        assert!(len > 0);
        assert_eq!(table.selected_range, len..len);
        assert_eq!(table.cursor_offset(), len);
        if let (Some(before), Some(runtime)) = (cell_texts_before, table.table_runtime.as_ref()) {
            let after: Vec<_> = runtime
                .rows
                .iter()
                .flat_map(|row| row.iter())
                .map(|cell| (cell.entity_id(), cell.read(cx).display_text().to_string()))
                .collect();
            assert_eq!(after, before, "runtime cell entities must not be mutated");
        }
    });
}

#[gpui::test]
async fn document_end_table_markdown_mode_typing_after_jump_edits_raw_table(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    cx.update(|cx| crate::config::EditorSettings::init(cx, true, true, false, false, false));
    let (editor, cx) = cx.add_window_view(|_, cx| {
        Editor::from_markdown(cx, document_end_table_markdown(), None)
    });
    document_end_table_prepare(&editor, cx);
    document_end_table_jump(cx);

    let before = editor.read_with(cx, |editor, cx| editor.document.markdown_text(cx));
    cx.simulate_input("X");
    for _ in 0..3 {
        redraw(cx);
    }

    editor.read_with(cx, |editor, cx| {
        let after = editor.document.markdown_text(cx);
        assert_ne!(after, before);
        let last = editor
            .document
            .visible_blocks()
            .last()
            .expect("table root")
            .entity
            .read(cx);
        assert!(last.is_table_markdown_editing());
        assert!(
            last.record.title.visible_text().ends_with("X"),
            "raw table text must end with typed input, got: {:?}",
            last.record.title.visible_text()
        );
    });
}

#[gpui::test]
async fn document_end_table_markdown_mode_jump_scrolls_to_document_end(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    cx.update(|cx| crate::config::EditorSettings::init(cx, true, true, false, false, false));
    let (editor, cx) = cx.add_window_view(|_, cx| {
        Editor::from_markdown(cx, document_end_table_markdown(), None)
    });
    document_end_table_prepare(&editor, cx);
    document_end_table_jump(cx);

    editor.read_with(cx, |editor, _cx| {
        let max = editor.scroll_handle.max_offset().y;
        let offset = editor.scroll_handle.offset().y;
        assert!(max > gpui::px(0.0), "fixture must scroll");
        assert!(
            (f32::from(offset + max)).abs() < 1.0,
            "offset {offset:?}, max {max:?}"
        );
    });
}

#[gpui::test]
async fn document_end_table_markdown_mode_source_view_jump_to_bottom_is_safe(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_, cx| {
        Editor::from_markdown(cx, document_end_table_markdown(), None)
    });
    editor.update(cx, |editor, _cx| {
        editor.view_mode = crate::editor::ViewMode::Source;
    });
    document_end_table_prepare(&editor, cx);
    document_end_table_jump(cx);

    editor.read_with(cx, |editor, cx| {
        let last = editor
            .document
            .visible_blocks()
            .last()
            .expect("final block")
            .entity
            .clone();
        assert_eq!(editor.active_entity_id, Some(last.entity_id()));
        let block = last.read(cx);
        assert_eq!(block.selected_range.start, block.selected_range.end);
        assert!(block.selected_range.end <= block.visible_len());
        assert!(!block.is_table_markdown_editing());
    });
}

#[gpui::test]
async fn document_end_table_markdown_mode_disabled_still_focuses_last_cell(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_, cx| {
        Editor::from_markdown(cx, document_end_table_markdown(), None)
    });
    document_end_table_prepare(&editor, cx);
    document_end_table_jump(cx);

    editor.read_with(cx, |editor, cx| {
        let row = document_end_table_last_row(editor, cx);
        let cell = row.last().expect("last cell");
        assert_eq!(editor.active_entity_id, Some(cell.entity_id()));
        let cell = cell.read(cx);
        assert!(cell.is_table_cell());
        let len = cell.visible_len();
        assert!(len > 0);
        assert_eq!(cell.cursor_offset(), len);
        assert_eq!(cell.selected_range, len..len);
    });
}

#[gpui::test]
async fn document_end_table_page_down_reaches_final_cell(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_, cx| {
        Editor::from_markdown(cx, document_end_table_markdown(), None)
    });
    document_end_table_prepare(&editor, cx);
    editor.update(cx, |editor, cx| {
        editor.set_vertical_scroll_offset(gpui::px(-1_000_000.0), cx);
    });
    for _ in 0..3 {
        redraw(cx);
    }

    let (_origin_id, _origin_row, _origin_scroll) =
        page_key_focus_table_cell_at(&editor, 0, 0, cx);

    editor.update(cx, |editor, cx| editor.page_step(1, cx));
    redraw(cx);

    let last_cell_id = editor.read_with(cx, |editor, cx| {
        let row = document_end_table_last_row(editor, cx);
        let cell = row.last().expect("last cell");
        assert_eq!(editor.active_entity_id, Some(cell.entity_id()));
        let block = cell.read(cx);
        assert!(block.is_table_cell());
        let len = block.visible_len();
        assert!(len > 0);
        assert_eq!(block.cursor_offset(), len);
        assert_eq!(block.selected_range, len..len);
        assert!(block.selected_range.end <= len);
        cell.entity_id()
    });

    // A second Page Down at the resolved endpoint must not move back to
    // column 0 or anywhere else.
    editor.update(cx, |editor, cx| editor.page_step(1, cx));
    redraw(cx);

    editor.read_with(cx, |editor, cx| {
        let row = document_end_table_last_row(editor, cx);
        let cell = row.last().expect("last cell");
        assert_eq!(cell.entity_id(), last_cell_id);
        assert_eq!(editor.active_entity_id, Some(last_cell_id));
        let block = cell.read(cx);
        let len = block.visible_len();
        assert_eq!(block.cursor_offset(), len);
        assert_eq!(block.selected_range, len..len);
        assert!(block.selected_range.end <= len);
    });
}

#[gpui::test]
async fn document_end_table_shift_page_down_reaches_final_cell(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_, cx| {
        Editor::from_markdown(cx, document_end_table_markdown(), None)
    });
    document_end_table_prepare(&editor, cx);
    editor.update(cx, |editor, cx| {
        editor.set_vertical_scroll_offset(gpui::px(-1_000_000.0), cx);
    });
    for _ in 0..3 {
        redraw(cx);
    }

    let (origin_id, _origin_row, _origin_scroll) =
        page_key_focus_table_cell_at(&editor, 0, 0, cx);

    editor.update(cx, |editor, cx| editor.page_step_extending(1, cx));
    redraw(cx);

    editor.read_with(cx, |editor, cx| {
        let row = document_end_table_last_row(editor, cx);
        let cell = row.last().expect("last cell");
        let len = cell.read(cx).visible_len();
        assert!(len > 0);
        assert_ne!(origin_id, cell.entity_id());
        let selection = editor
            .cross_block_selection
            .expect("cross-block selection across table rows");
        assert_eq!(selection.anchor.entity_id, origin_id);
        assert_eq!(selection.anchor.offset, 0);
        assert_eq!(selection.focus.entity_id, cell.entity_id());
        assert_eq!(selection.focus.offset, len);
        assert!(selection.focus.offset <= len);
        assert_eq!(editor.active_entity_id, Some(cell.entity_id()));
    });
}

fn document_end_table_cell_ids(editor: &Editor, cx: &gpui::App) -> Vec<EntityId> {
    let table = editor
        .document
        .visible_blocks()
        .last()
        .expect("table root")
        .entity
        .read(cx);
    assert_eq!(table.kind(), BlockKind::Table);
    let runtime = table.table_runtime.as_ref().expect("native table runtime");
    runtime
        .header
        .iter()
        .chain(runtime.rows.iter().flat_map(|row| row.iter()))
        .map(Entity::entity_id)
        .collect()
}

fn document_end_table_paint_then_cull(
    editor: &Entity<Editor>,
    cx: &mut VisualTestContext,
) -> (usize, EntityId, Vec<EntityId>, f32) {
    document_end_table_prepare(editor, cx);

    // Scroll to the bottom so the trailing table paints and caches fresh
    // `last_bounds` near the viewport bottom.
    editor.update(cx, |editor, cx| {
        editor.set_vertical_scroll_offset(gpui::px(-1_000_000.0), cx);
    });
    for _ in 0..4 {
        redraw(cx);
    }

    let (table_outer_index, last_cell_id, table_cell_ids, max_offset_y) =
        editor.read_with(cx, |editor, cx| {
            let visible = editor.document.visible_blocks();
            let table_outer_index = visible.len() - 1;
            let last_cell = document_end_table_last_row(editor, cx)
                .last()
                .expect("last cell")
                .clone();
            let painted_bounds = last_cell
                .read(cx)
                .last_bounds
                .expect("trailing table cell must paint at the bottom");
            assert!(
                painted_bounds.size.height > gpui::px(0.0),
                "trailing table cell must have positive painted height"
            );
            let max_offset_y = page_key_px(editor.scroll_handle.max_offset().y);
            assert!(max_offset_y > 0.0, "fixture must scroll");
            (
                table_outer_index,
                last_cell.entity_id(),
                document_end_table_cell_ids(editor, cx),
                max_offset_y,
            )
        });

    // Scroll back to the top so the trailing table container is culled from
    // the rendered window while keeping its stale `last_bounds`.
    editor.update(cx, |editor, cx| {
        editor.set_vertical_scroll_offset(gpui::px(0.0), cx);
    });
    for _ in 0..4 {
        redraw(cx);
    }
    focus_page_key_caret(editor, cx);

    // Sanity check: the table must now be culled yet retain stale bounds.
    editor.read_with(cx, |editor, cx| {
        let table_still_painted = editor
            .prev_painted_visible
            .iter()
            .any(|&(start, end)| table_outer_index >= start && table_outer_index < end);
        assert!(
            !table_still_painted,
            "trailing table outer_index {table_outer_index} must be culled at top scroll; prev_painted_visible={:?}",
            editor.prev_painted_visible
        );
        let last_cell = document_end_table_last_row(editor, cx)
            .last()
            .expect("last cell")
            .clone();
        assert!(
            last_cell.read(cx).last_bounds.is_some(),
            "culled trailing table cell must retain stale last_bounds for this regression"
        );
    });

    (table_outer_index, last_cell_id, table_cell_ids, max_offset_y)
}

#[gpui::test]
async fn page_key_document_end_table_ignores_culled_end_bounds(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) =
        cx.add_window_view(|_, cx| Editor::from_markdown(cx, document_end_table_markdown(), None));
    let (table_outer_index, last_cell_id, table_cell_ids, max_offset_y) =
        document_end_table_paint_then_cull(&editor, cx);

    let (start_offset, start_row, start_scroll, viewport) =
        editor.read_with(cx, page_key_snapshot);
    assert_eq!(start_offset, Some(0));
    let start_row = start_row.expect("origin row must be measured");
    assert!(viewport > 0.0, "viewport height must be measured");
    let full_doc_height = max_offset_y + viewport;

    editor.update(cx, |editor, cx| editor.page_step(1, cx));
    redraw(cx);

    let (first_id, first_outer, first_row, first_scroll) =
        page_key_landing_after_step(&editor, cx);
    assert_ne!(
        first_id, last_cell_id,
        "Page Down must not jump to the culled trailing table's final cell"
    );
    assert!(
        !table_cell_ids.contains(&first_id),
        "Page Down must not jump into any cell of the culled trailing table"
    );
    assert!(
        first_outer.is_some_and(|index| index < table_outer_index),
        "Page Down must land on an early block above the trailing table ({table_outer_index}), got {first_outer:?}"
    );
    let first_doc_y = first_row - first_scroll;
    let start_doc_y = start_row - start_scroll;
    assert!(
        first_doc_y > start_doc_y,
        "Page Down must advance downward in document space: start={start_doc_y}, first={first_doc_y}"
    );
    assert!(
        first_doc_y < full_doc_height * 0.5,
        "Page Down from top must land in the first half of the document (doc_y={first_doc_y}, full={full_doc_height})"
    );
    assert!(
        first_scroll < start_scroll,
        "scroll must travel downward: start={start_scroll}, first={first_scroll}"
    );
    assert!(
        first_scroll > -max_offset_y + 1.0,
        "scroll must not jump to document end (-{max_offset_y}): first={first_scroll}"
    );

    editor.read_with(cx, |editor, cx| {
        assert_eq!(editor.active_entity_id, Some(first_id));
        let block = editor
            .focusable_entity_by_id(first_id)
            .expect("landing block must be focusable");
        let block = block.read(cx);
        let len = block.visible_len();
        assert_eq!(
            block.selected_range.start, block.selected_range.end,
            "Page Down caret must be collapsed, got {:?}",
            block.selected_range
        );
        assert!(
            block.selected_range.end <= len,
            "Page Down caret {:?} must be within 0..={len}",
            block.selected_range
        );
        assert!(editor.cross_block_selection.is_none());
    });

    // A second Page Down must continue paging downward rather than stalling.
    // On a document only ~2 pages tall, the first step may bring the trailing
    // table into the painted window; if it is still culled, the second step
    // must likewise ignore its stale bounds.
    let table_painted_after_first = editor.read_with(cx, |editor, _cx| {
        editor
            .prev_painted_visible
            .iter()
            .any(|&(start, end)| table_outer_index >= start && table_outer_index < end)
    });
    editor.update(cx, |editor, cx| editor.page_step(1, cx));
    redraw(cx);

    let (second_id, second_outer, second_row, second_scroll) =
        page_key_landing_after_step(&editor, cx);
    let second_doc_y = second_row - second_scroll;
    assert!(
        second_doc_y > first_doc_y,
        "second Page Down must continue advancing downward: first={first_doc_y}, second={second_doc_y}"
    );
    if !table_painted_after_first {
        assert_ne!(
            second_id, last_cell_id,
            "second Page Down must not jump to the culled trailing table's final cell"
        );
        assert!(
            !table_cell_ids.contains(&second_id),
            "second Page Down must not jump into any cell of the culled trailing table"
        );
        assert!(
            second_outer.is_some_and(|index| index < table_outer_index),
            "second Page Down must still stay above the trailing table ({table_outer_index}), got {second_outer:?}"
        );
    }
}

#[gpui::test]
async fn page_key_document_end_table_shift_ignores_culled_end_bounds(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) =
        cx.add_window_view(|_, cx| Editor::from_markdown(cx, document_end_table_markdown(), None));
    let (table_outer_index, last_cell_id, table_cell_ids, max_offset_y) =
        document_end_table_paint_then_cull(&editor, cx);

    let origin_id = editor.read_with(cx, |editor, _cx| {
        editor.document.visible_blocks()[0].entity.entity_id()
    });
    let (start_offset, start_row, start_scroll, viewport) =
        editor.read_with(cx, page_key_snapshot);
    assert_eq!(start_offset, Some(0));
    let start_row = start_row.expect("origin row must be measured");
    assert!(viewport > 0.0, "viewport height must be measured");
    let full_doc_height = max_offset_y + viewport;

    editor.update(cx, |editor, cx| editor.page_step_extending(1, cx));
    redraw(cx);

    let (landing_id, landing_outer, landing_row, landing_scroll) =
        page_key_landing_after_step(&editor, cx);
    assert_ne!(
        landing_id, last_cell_id,
        "Shift+Page Down must not extend to the culled trailing table's final cell"
    );
    assert!(
        !table_cell_ids.contains(&landing_id),
        "Shift+Page Down must not extend into any cell of the culled trailing table"
    );
    assert!(
        landing_outer.is_some_and(|index| index < table_outer_index),
        "Shift+Page Down must land on an early block above the trailing table ({table_outer_index}), got {landing_outer:?}"
    );
    let landing_doc_y = landing_row - landing_scroll;
    let start_doc_y = start_row - start_scroll;
    assert!(
        landing_doc_y > start_doc_y,
        "Shift+Page Down must advance downward in document space: start={start_doc_y}, landing={landing_doc_y}"
    );
    assert!(
        landing_doc_y < full_doc_height * 0.5,
        "Shift+Page Down from top must land in the first half of the document (doc_y={landing_doc_y}, full={full_doc_height})"
    );
    assert!(
        landing_scroll < start_scroll,
        "scroll must travel downward: start={start_scroll}, landing={landing_scroll}"
    );
    assert!(
        landing_scroll > -max_offset_y + 1.0,
        "scroll must not jump to document end (-{max_offset_y}): landing={landing_scroll}"
    );

    editor.read_with(cx, |editor, cx| {
        let selection = editor
            .cross_block_selection
            .expect("Shift+Page Down across paragraphs must create a cross-block selection");
        assert_eq!(selection.anchor.entity_id, origin_id);
        assert_eq!(selection.anchor.offset, 0);
        assert_ne!(selection.focus.entity_id, last_cell_id);
        assert!(!table_cell_ids.contains(&selection.focus.entity_id));
        assert_eq!(selection.focus.entity_id, landing_id);
        assert_eq!(editor.active_entity_id, Some(selection.focus.entity_id));

        let anchor_block = editor
            .focusable_entity_by_id(selection.anchor.entity_id)
            .expect("anchor block must be focusable");
        assert!(selection.anchor.offset <= anchor_block.read(cx).visible_len());

        let focus_block = editor
            .focusable_entity_by_id(selection.focus.entity_id)
            .expect("focus block must be focusable");
        let focus_len = focus_block.read(cx).visible_len();
        assert!(
            selection.focus.offset <= focus_len,
            "focus offset {} must be within 0..={focus_len}",
            selection.focus.offset
        );
    });
}

#[gpui::test]
async fn document_end_table_page_down_non_table_tail_unchanged(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = format!("{}\n\nTrailing paragraph", document_end_table_markdown());
    let (editor, cx) = cx.add_window_view(|_, cx| Editor::from_markdown(cx, markdown, None));
    document_end_table_prepare(&editor, cx);
    editor.update(cx, |editor, cx| {
        editor.set_vertical_scroll_offset(gpui::px(-1_000_000.0), cx);
    });
    for _ in 0..3 {
        redraw(cx);
    }

    let (_origin_id, _origin_row, _origin_scroll) =
        page_key_focus_table_cell_at(&editor, 0, 0, cx);

    editor.update(cx, |editor, cx| editor.page_step(1, cx));
    redraw(cx);

    editor.read_with(cx, |editor, cx| {
        let last = editor.document.visible_blocks().last().unwrap().entity.clone();
        let block = last.read(cx);
        assert_eq!(block.kind(), BlockKind::Paragraph);
        assert_eq!(block.display_text(), "Trailing paragraph");
        assert_eq!(editor.active_entity_id, Some(last.entity_id()));
        assert!(!block.is_table_cell());
        assert_eq!(block.cursor_offset(), 0);
        assert_eq!(block.selected_range, 0..0);
    });
}

#[gpui::test]
async fn document_end_table_page_down_tall_table_paging_preserved(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // Keep the tall table as the document's trailing element so the redirect
    // target exists and the guard proves it does not fire before the final row.
    let mut lines: Vec<String> = Vec::new();
    lines.push("Intro paragraph before the tall table.".to_string());
    lines.push(String::new());
    lines.push("| Header | Column |".to_string());
    lines.push("| --- | --- |".to_string());
    for index in 0..40 {
        lines.push(format!("| cell {index} | data {index} |"));
    }
    let markdown = lines.join("\n");
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }

    let table_outer_index = page_key_table_outer_index(&editor, cx);
    let last_cell_id = editor.read_with(cx, |editor, cx| {
        document_end_table_last_row(editor, cx)
            .last()
            .expect("last cell")
            .entity_id()
    });
    let (origin_id, origin_row, origin_scroll) =
        page_key_focus_table_cell_at(&editor, 0, 0, cx);

    editor.update(cx, |editor, cx| editor.page_step(1, cx));
    redraw(cx);

    let (landing_id, landing_outer, landing_row, landing_scroll) =
        page_key_landing_after_step(&editor, cx);
    assert_ne!(landing_id, origin_id, "Page Down must advance past the origin cell");
    assert_eq!(
        landing_outer,
        Some(table_outer_index),
        "Page Down inside a tall trailing table must stay inside the table"
    );
    assert_ne!(
        landing_id, last_cell_id,
        "Page Down above the end of a tall trailing table must not jump to the final cell"
    );
    let travelled = (landing_row - landing_scroll) - (origin_row - origin_scroll);
    assert!(
        travelled > 0.0,
        "Page Down must travel downward in document space, travelled {travelled}"
    );
}

#[gpui::test]
async fn select_document_start_extends_selection_to_document_start(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "one\n\ntwo two\n\nthree three three".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        assert_eq!(visible.len(), 3);
        let middle = visible[1].entity.clone();
        editor.focus_block(middle.entity_id());
        middle.update(cx, |block, block_cx| {
            block.move_to(2, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::SelectDocumentStart));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        let block0 = visible[0].entity.clone();
        let block1 = visible[1].entity.clone();
        let selection = editor
            .cross_block_selection
            .expect("cross-block selection after SelectDocumentStart");
        assert_eq!(selection.anchor.entity_id, block1.entity_id());
        assert_eq!(selection.anchor.offset, 2);
        assert_eq!(selection.focus.entity_id, block0.entity_id());
        assert_eq!(selection.focus.offset, 0);
        // A no-op would leave focus on the caret's own block at offset 2.
        assert_ne!(selection.focus.offset, selection.anchor.offset);
        assert_ne!(selection.focus.entity_id, selection.anchor.entity_id);
        // The anchor block's local selection collapses to the anchor offset.
        assert_eq!(block1.read(cx).selected_range, 2..2);
        // The boundary block's highlight covers its full text from offset 0.
        let highlight = block0
            .read(cx)
            .editor_selection_range
            .clone()
            .expect("block 0 highlight range");
        assert_eq!(highlight.start, 0);
        assert_eq!(highlight.end, block0.read(cx).visible_len());
    });
}

#[gpui::test]
async fn select_document_end_extends_selection_to_document_end(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "one\n\ntwo two\n\nthree three three".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        assert_eq!(visible.len(), 3);
        let middle = visible[1].entity.clone();
        editor.focus_block(middle.entity_id());
        middle.update(cx, |block, block_cx| {
            block.move_to(1, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::SelectDocumentEnd));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        let block0 = visible[0].entity.clone();
        let block1 = visible[1].entity.clone();
        let last = visible[2].entity.clone();
        let last_len = last.read(cx).visible_len();
        assert_ne!(last_len, 0);
        let selection = editor
            .cross_block_selection
            .expect("cross-block selection after SelectDocumentEnd");
        assert_eq!(selection.anchor.entity_id, block1.entity_id());
        assert_eq!(selection.anchor.offset, 1);
        assert_eq!(selection.focus.entity_id, last.entity_id());
        assert_eq!(selection.focus.offset, last_len);
        assert_ne!(selection.focus.offset, selection.anchor.offset);
        assert_ne!(selection.focus.entity_id, selection.anchor.entity_id);
        // The boundary block is the last one, so the first block gets no
        // projected highlight.
        assert_eq!(block0.read(cx).editor_selection_range, None);
    });
}

#[gpui::test]
async fn select_block_up_extends_selection_to_block_start(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "one\n\ntwo two\n\nthree three three".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        assert_eq!(visible.len(), 3);
        let middle = visible[1].entity.clone();
        editor.focus_block(middle.entity_id());
        middle.update(cx, |block, block_cx| {
            block.move_to(4, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::SelectBlockUp));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let middle = editor.document.visible_blocks()[1].entity.read(cx);
        // The middle paragraph is "two two", seven characters long; ending
        // at 4 (not the length) rules out a whole-block selection, and the
        // start collapsing to 0 rules out a wrong-edge selection.
        assert_ne!(middle.visible_len(), 4);
        assert_eq!(middle.selected_range, 0..4);
        assert_eq!(middle.selection_reversed, true);
    });
}

#[gpui::test]
async fn select_block_down_extends_selection_to_block_end(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "one\n\ntwo two\n\nthree three three".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        assert_eq!(visible.len(), 3);
        let middle = visible[1].entity.clone();
        editor.focus_block(middle.entity_id());
        middle.update(cx, |block, block_cx| {
            block.move_to(2, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::SelectBlockDown));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let middle = editor.document.visible_blocks()[1].entity.read(cx);
        let len = middle.visible_len();
        // Starting at 2 and ending at the full length rules out a no-op or
        // a start-edge selection.
        assert_ne!(len, 2);
        assert_eq!(middle.selected_range, 2..len);
        assert_eq!(middle.selection_reversed, false);
    });
}

#[gpui::test]
async fn select_block_up_at_block_start_selects_previous_paragraph(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "one\n\ntwo two\n\nthree three three".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        assert_eq!(visible.len(), 3);
        let middle = visible[1].entity.clone();
        editor.focus_block(middle.entity_id());
        middle.update(cx, |block, block_cx| {
            block.move_to(0, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::SelectBlockUp));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        let block0 = visible[0].entity.clone();
        let block1 = visible[1].entity.clone();
        let block2 = visible[2].entity.clone();
        let selection = editor
            .cross_block_selection
            .expect("cross-block selection after SelectBlockUp hop");
        assert_eq!(selection.anchor.entity_id, block1.entity_id());
        assert_eq!(selection.anchor.offset, 0);
        assert_eq!(selection.focus.entity_id, block0.entity_id());
        assert_eq!(selection.focus.offset, 0);
        // A block-local selection or a wrong-direction hop would keep the
        // focus inside the origin block.
        assert_ne!(selection.focus.entity_id, selection.anchor.entity_id);
        // The previous paragraph highlights in full from offset 0.
        let len0 = block0.read(cx).visible_len();
        assert_ne!(len0, 0);
        let highlight = block0
            .read(cx)
            .editor_selection_range
            .clone()
            .expect("block 0 highlight range");
        assert_eq!(highlight, 0..len0);
        // Neither the origin nor the following block gets a highlight.
        assert_eq!(block1.read(cx).editor_selection_range, None);
        assert_eq!(block2.read(cx).editor_selection_range, None);
    });
}

#[gpui::test]
async fn select_block_down_at_block_end_selects_next_paragraph(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "one\n\ntwo two\n\nthree three three".to_string(), None)
    });

    let (middle_id, middle_len) = editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        assert_eq!(visible.len(), 3);
        let middle = visible[1].entity.clone();
        let len = middle.read(cx).visible_len();
        editor.focus_block(middle.entity_id());
        middle.update(cx, |block, block_cx| {
            block.move_to(len, block_cx);
        });
        (middle.entity_id(), len)
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::SelectBlockDown));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        let block0 = visible[0].entity.clone();
        let block1 = visible[1].entity.clone();
        let block2 = visible[2].entity.clone();
        let len2 = block2.read(cx).visible_len();
        assert_ne!(len2, 0);
        let selection = editor
            .cross_block_selection
            .expect("cross-block selection after SelectBlockDown hop");
        assert_eq!(selection.anchor.entity_id, middle_id);
        assert_eq!(selection.anchor.offset, middle_len);
        assert_eq!(selection.focus.entity_id, block2.entity_id());
        assert_eq!(selection.focus.offset, len2);
        // The following paragraph highlights in full; earlier blocks do not.
        let highlight = block2
            .read(cx)
            .editor_selection_range
            .clone()
            .expect("block 2 highlight range");
        assert_eq!(highlight, 0..len2);
        assert_eq!(block0.read(cx).editor_selection_range, None);
        assert_eq!(block1.read(cx).editor_selection_range, None);
    });
}

#[gpui::test]
async fn select_block_up_at_document_start_is_noop(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "one\n\ntwo two\n\nthree three three".to_string(), None)
    });

    let first_id = editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        assert_eq!(visible.len(), 3);
        let first = visible[0].entity.clone();
        editor.focus_block(first.entity_id());
        first.update(cx, |block, block_cx| {
            block.move_to(0, block_cx);
        });
        first.entity_id()
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::SelectBlockUp));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let first = editor.document.visible_blocks()[0].entity.read(cx);
        // No neighbour exists above the first block, so nothing moves.
        assert_eq!(first.selected_range, 0..0);
        assert_eq!(editor.active_entity_id, Some(first_id));
        assert_eq!(editor.cross_block_selection, None);
    });
}

#[gpui::test]
async fn delete_to_line_end_removes_text_to_visual_line_end(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "hello world".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        editor.focus_block(block.entity_id());
        block.update(cx, |block, block_cx| {
            block.move_to(5, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::DeleteToLineEnd));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.read(cx);
        // Only " world" is removed; the caret stays at offset 5, which
        // rules out a delete-all-and-collapse-to-start implementation.
        assert_eq!(block.display_text(), "hello");
        assert_eq!(block.selected_range, 5..5);
        assert_ne!(block.selected_range.start, 0);
        assert_ne!(block.visible_len(), 11);
    });
}

#[gpui::test]
async fn delete_to_line_start_removes_text_to_visual_line_start(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "hello world".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        editor.focus_block(block.entity_id());
        block.update(cx, |block, block_cx| {
            block.move_to(6, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::DeleteToLineStart));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.read(cx);
        // Only "hello " is removed; the caret collapses to 0 and the
        // remaining length proves the tail was kept.
        assert_eq!(block.display_text(), "world");
        assert_eq!(block.selected_range, 0..0);
        assert_ne!(block.visible_len(), 11);
    });
}

#[gpui::test]
async fn delete_to_line_start_with_selection_deletes_only_selection(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "hello world".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        editor.focus_block(block.entity_id());
        block.update(cx, |block, block_cx| {
            block.move_to(2, block_cx);
            block.select_to(7, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::DeleteToLineStart));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.read(cx);
        // The selection 2..7 ("llo w") is deleted as-is; extending to the
        // line start would have removed "he" as well.
        assert_eq!(block.display_text(), "heorld");
        assert_eq!(block.selected_range, 2..2);
        assert_ne!(block.visible_len(), 11);
    });
}

#[gpui::test]
async fn delete_to_line_start_at_block_start_merges_with_previous_block(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "abc\n\ndef".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        assert_eq!(visible.len(), 2);
        let second = visible[1].entity.clone();
        editor.focus_block(second.entity_id());
        second.update(cx, |block, block_cx| {
            block.move_to(0, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::DeleteToLineStart));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        // The caret at offset 0 defers to grapheme backspace, which merges
        // this block into the previous paragraph.
        assert_eq!(visible.len(), 1);
        assert_ne!(visible.len(), 2);
        let merged = visible[0].entity.read(cx);
        assert_eq!(merged.display_text(), "abcdef");
        assert_eq!(merged.selected_range, 3..3);
    });
}

#[gpui::test]
async fn delete_to_line_end_at_block_end_merges_with_next_block(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "abc\n\ndef".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        assert_eq!(visible.len(), 2);
        let first = visible[0].entity.clone();
        editor.focus_block(first.entity_id());
        first.update(cx, |block, block_cx| {
            block.move_to(3, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::DeleteToLineEnd));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        // The deferred delete hits block end with an empty selection, which
        // emits RequestMergeIntoNext; the next block's content is appended.
        assert_eq!(visible.len(), 1);
        assert_ne!(visible.len(), 2);
        let merged = visible[0].entity.read(cx);
        assert_eq!(merged.display_text(), "abcdef");
        assert_eq!(merged.selected_range, 3..3);
    });
}

#[gpui::test]
async fn delete_at_block_end_merges_with_next_block(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "abc\n\ndef".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        assert_eq!(visible.len(), 2);
        let first = visible[0].entity.clone();
        editor.focus_block(first.entity_id());
        first.update(cx, |block, block_cx| {
            block.move_to(3, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::Delete));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        assert_eq!(visible.len(), 1);
        assert_ne!(visible.len(), 2);
        let merged = visible[0].entity.read(cx);
        assert_eq!(merged.display_text(), "abcdef");
        assert_eq!(merged.selected_range, 3..3);
    });
}

#[gpui::test]
async fn word_delete_forward_at_block_end_merges_with_next_block(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "abc\n\ndef".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        assert_eq!(visible.len(), 2);
        let first = visible[0].entity.clone();
        editor.focus_block(first.entity_id());
        first.update(cx, |block, block_cx| {
            block.move_to(3, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::WordDeleteForward));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        // on_word_delete_forward defers end-of-block cases to on_delete, so
        // the merge flows through the same RequestMergeIntoNext choke point.
        assert_eq!(visible.len(), 1);
        assert_ne!(visible.len(), 2);
        let merged = visible[0].entity.read(cx);
        assert_eq!(merged.display_text(), "abcdef");
        assert_eq!(merged.selected_range, 3..3);
    });
}

#[gpui::test]
async fn delete_at_block_end_before_structural_block_is_noop(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "abc\n\n```rust\ncode\n```".to_string(), None)
    });

    let visible_len_before =
        editor.read_with(cx, |editor, _cx| editor.document.visible_blocks().len());
    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        let first = visible[0].entity.clone();
        editor.focus_block(first.entity_id());
        first.update(cx, |block, block_cx| {
            block.move_to(3, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::Delete));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        // The next block is an atomic structural code fence, so the merge is
        // refused and nothing changes.
        assert_eq!(visible.len(), visible_len_before);
        assert_ne!(visible.len(), visible_len_before - 1);
        let first = visible[0].entity.read(cx);
        assert_eq!(first.display_text(), "abc");
        assert_eq!(first.selected_range, 3..3);
    });
}

#[gpui::test]
async fn delete_at_end_of_last_block_is_noop(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "abc".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        assert_eq!(visible.len(), 1);
        let only = visible[0].entity.clone();
        editor.focus_block(only.entity_id());
        only.update(cx, |block, block_cx| {
            block.move_to(3, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::Delete));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        // No next block: the merge is a silent no-op.
        assert_eq!(visible.len(), 1);
        let only = visible[0].entity.read(cx);
        assert_eq!(only.display_text(), "abc");
        assert_eq!(only.selected_range, 3..3);
        assert_ne!(only.display_text(), "abcdef");
    });
}

#[gpui::test]
async fn delete_uses_visual_line_in_multiline_code_block(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "```rust\none\ntwo\nthree\n```".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        editor.focus_block(block.entity_id());
        block.update(cx, |block, block_cx| {
            block.move_to(6, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::DeleteToLineStart));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.read(cx);
        // Caret 6 sits on the "two" row (display offsets 4..7); only the
        // "tw" before the caret is removed, not the earlier "one" row.
        assert_eq!(block.display_text(), "one\no\nthree");
        assert_eq!(block.selected_range, 4..4);
        assert_ne!(block.display_text(), "one\nthree");
    });

    // A second editor keeps the original document for the forward case.
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "```rust\none\ntwo\nthree\n```".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        editor.focus_block(block.entity_id());
        block.update(cx, |block, block_cx| {
            block.move_to(6, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::DeleteToLineEnd));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.read(cx);
        // The caret at 6 sits before the "o" in "two"; only that grapheme
        // is removed because the range stops at the visual line end (7).
        // A block-end delete would have collapsed to "one\ntw".
        assert_eq!(block.display_text(), "one\ntw\nthree");
        assert_eq!(block.selected_range, 6..6);
        assert_ne!(block.display_text(), "one\ntw");
    });
}

#[gpui::test]
async fn block_up_moves_to_paragraph_start_before_leaving_block(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "one\n\ntwo two two\n\nthree three three".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        assert_eq!(visible.len(), 3);
        let middle = visible[1].entity.clone();
        editor.focus_block(middle.entity_id());
        middle.update(cx, |block, block_cx| {
            block.move_to(4, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::BlockUp));
    redraw(cx);

    editor.update(cx, |editor, _cx| {
        let visible = editor.document.visible_blocks();
        let middle_id = visible[1].entity.entity_id();
        let first_id = visible[0].entity.entity_id();
        // The caret started mid-paragraph (offset 4), so the first press
        // only moves to the paragraph start and keeps this block focused.
        assert_eq!(editor.active_entity_id, Some(middle_id));
        assert_eq!(visible[1].entity.read(_cx).selected_range, 0..0);
        // A one-hop implementation would have jumped into the previous
        // block on the first press.
        assert_ne!(editor.active_entity_id, Some(first_id));
    });
}

#[gpui::test]
async fn block_up_at_paragraph_start_moves_to_previous_paragraph(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "one\n\ntwo two two\n\nthree three three".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        assert_eq!(visible.len(), 3);
        let middle = visible[1].entity.clone();
        editor.focus_block(middle.entity_id());
        middle.update(cx, |block, block_cx| {
            block.move_to(0, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::BlockUp));
    redraw(cx);

    editor.update(cx, |editor, _cx| {
        let visible = editor.document.visible_blocks();
        let first_id = visible[0].entity.entity_id();
        // Already at the paragraph start, so the press leaves the paragraph
        // and focuses the previous block with a collapsed caret at 0.
        assert_eq!(editor.active_entity_id, Some(first_id));
        assert_eq!(visible[0].entity.read(_cx).selected_range, 0..0);
    });
}

#[gpui::test]
async fn block_down_moves_to_paragraph_end_before_leaving_block(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "one\n\ntwo two two\n\nthree three three".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        assert_eq!(visible.len(), 3);
        let middle = visible[1].entity.clone();
        editor.focus_block(middle.entity_id());
        middle.update(cx, |block, block_cx| {
            block.move_to(4, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::BlockDown));
    redraw(cx);

    editor.update(cx, |editor, _cx| {
        let visible = editor.document.visible_blocks();
        let middle = visible[1].entity.read(_cx);
        let middle_id = visible[1].entity.entity_id();
        let last_id = visible[2].entity.entity_id();
        let len = middle.visible_len();
        // The caret started mid-paragraph (offset 4), so the first press
        // only moves to the paragraph end and keeps this block focused.
        assert_ne!(len, 4);
        assert_eq!(editor.active_entity_id, Some(middle_id));
        assert_eq!(middle.selected_range, len..len);
        // A one-hop implementation would have jumped into the next block.
        assert_ne!(editor.active_entity_id, Some(last_id));
    });
}

#[gpui::test]
async fn block_down_at_paragraph_end_moves_to_next_paragraph(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "one\n\ntwo two two\n\nthree three three".to_string(), None)
    });

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        assert_eq!(visible.len(), 3);
        let middle = visible[1].entity.clone();
        let len = middle.read(cx).visible_len();
        editor.focus_block(middle.entity_id());
        middle.update(cx, |block, block_cx| {
            block.move_to(len, block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes(&primary_shortcut_keystroke(ShortcutCommand::BlockDown));
    redraw(cx);

    editor.update(cx, |editor, _cx| {
        let visible = editor.document.visible_blocks();
        let last_id = visible[2].entity.entity_id();
        // Already at the paragraph end, so the press leaves the paragraph
        // and focuses the next block with a collapsed caret at 0.
        assert_eq!(editor.active_entity_id, Some(last_id));
        assert_eq!(visible[2].entity.read(_cx).selected_range, 0..0);
    });
}

#[gpui::test]
async fn captured_tab_key_inserts_visible_indent_in_paragraph(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, "ab".to_string(), None));

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        editor.focus_block(block.entity_id());
        block.update(cx, |block, block_cx| {
            block.move_to(1, block_cx);
        });
    });
    redraw(cx);

    let event = KeyDownEvent {
        keystroke: Keystroke::parse("tab").expect("valid tab keystroke"),
        is_held: false,
        prefer_character_input: false,
    };
    editor.update_in(cx, |editor, window, cx| {
        editor.on_editor_key_down_capture(&event, window, cx);
    });
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        assert_eq!(block.read(cx).display_text(), "a    b");
    });
}

#[gpui::test]
async fn down_from_code_content_focuses_language_input(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "```rust\nab\n```".to_string(), None)
    });

    // Settle focus on the code content first (and clear any pending focus that a
    // later redraw would otherwise re-apply and steal back).
    editor.update_in(cx, |editor, _window, _cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        editor.focus_block(block.entity_id());
    });
    redraw(cx);

    editor.update_in(cx, |editor, window, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        block.update(cx, |block, block_cx| {
            block.move_to(block.visible_len(), block_cx);
            block.on_focus_next(&FocusNext, window, block_cx);
        });
        assert!(
            block.read(cx).code_language_focus_handle.is_focused(window),
            "Down from the last code line should focus the language field"
        );
    });
}

#[gpui::test]
async fn down_from_code_language_at_document_end_creates_trailing_paragraph(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "```rust\nab\n```".to_string(), None)
    });

    editor.update_in(cx, |editor, window, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        editor.focus_block(block.entity_id());
        block.update(cx, |block, block_cx| {
            block.code_language_focus_handle.focus(window, block_cx);
            block.on_code_language_focus_next(&FocusNext, window, block_cx);
        });
    });
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let roots = editor.document.root_blocks();
        assert_eq!(roots.len(), 2, "a trailing paragraph should be created");
        assert_eq!(roots[1].read(cx).kind(), BlockKind::Paragraph);
        assert_eq!(roots[1].read(cx).display_text(), "");
    });
}

#[gpui::test]
async fn enter_in_code_language_does_not_exit_block(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "```rust\nab\n```".to_string(), None)
    });

    editor.update_in(cx, |editor, window, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        editor.focus_block(block.entity_id());
        block.update(cx, |block, block_cx| {
            block.code_language_focus_handle.focus(window, block_cx);
            block.on_code_language_newline(&Newline, window, block_cx);
        });
    });
    redraw(cx);

    editor.update(cx, |editor, _cx| {
        // Enter must not leave the block, so no trailing paragraph appears.
        assert_eq!(editor.document.root_count(), 1);
    });
}

#[gpui::test]
async fn captured_tab_key_does_not_modify_code_language_input(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "```rust\nab\n```".to_string(), None)
    });

    editor.update_in(cx, |editor, window, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        editor.focus_block(block.entity_id());
        block.update(cx, |block, block_cx| {
            block.move_to(1, block_cx);
        });
        block.update(cx, |block, block_cx| {
            block.code_language_focus_handle.focus(window, block_cx);
        });
    });
    redraw(cx);

    editor.update_in(cx, |editor, window, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        block.update(cx, |block, block_cx| {
            block.code_language_focus_handle.focus(window, block_cx);
        });
    });

    let event = KeyDownEvent {
        keystroke: Keystroke::parse("tab").expect("valid tab keystroke"),
        is_held: false,
        prefer_character_input: false,
    };
    editor.update_in(cx, |editor, window, cx| {
        editor.on_editor_key_down_capture(&event, window, cx);
    });
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        let block = block.read(cx);
        assert_eq!(block.code_language_text(), "rust");
        assert_eq!(block.display_text(), "ab");
    });
}

#[gpui::test]
async fn tab_key_keeps_list_indent_semantics(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, "- a\n- b".to_string(), None));

    editor.update(cx, |editor, cx| {
        let second = editor.document.visible_blocks()[1].entity.clone();
        editor.focus_block(second.entity_id());
        second.update(cx, |block, block_cx| {
            block.move_to(block.visible_len(), block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes("tab");
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        assert_eq!(visible.len(), 2);
        assert_eq!(visible[1].entity.read(cx).render_depth, 1);
        assert_eq!(editor.document.markdown_text(cx), "- a\n  - b");
    });
}

#[gpui::test]
async fn tab_key_keeps_table_cell_navigation(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = ["| A | B |", "| --- | --- |", "| 1 | 2 |"].join("\n");
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown, None));

    let second_cell_id = editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        let runtime = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .clone();
        let first = runtime.rows[0][0].clone();
        let second = runtime.rows[0][1].clone();
        editor.focus_block(first.entity_id());
        first.update(cx, |block, block_cx| {
            block.move_to(block.visible_len(), block_cx);
        });
        second.entity_id()
    });
    redraw(cx);

    cx.simulate_keystrokes("tab");
    redraw(cx);

    editor.update(cx, |editor, _cx| {
        assert_eq!(editor.active_entity_id, Some(second_cell_id));
    });
}

#[gpui::test]
async fn right_arrow_at_cell_end_moves_to_next_cell(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = ["| A | B |", "| --- | --- |", "| 1 | 2 |"].join("\n");
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown, None));

    let second_cell_id = editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        let runtime = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .clone();
        let first = runtime.rows[0][0].clone();
        let second = runtime.rows[0][1].clone();
        editor.focus_block(first.entity_id());
        first.update(cx, |block, block_cx| {
            block.move_to(block.visible_len(), block_cx);
        });
        second.entity_id()
    });
    redraw(cx);

    cx.simulate_keystrokes("right");
    redraw(cx);

    editor.update(cx, |editor, _cx| {
        assert_eq!(editor.active_entity_id, Some(second_cell_id));
    });
}

#[gpui::test]
async fn left_arrow_at_cell_start_moves_to_previous_cell(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = ["| A | B |", "| --- | --- |", "| 1 | 2 |"].join("\n");
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown, None));

    let first_cell_id = editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        let runtime = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .clone();
        let first = runtime.rows[0][0].clone();
        let second = runtime.rows[0][1].clone();
        editor.focus_block(second.entity_id());
        second.update(cx, |block, block_cx| {
            block.move_to(0, block_cx);
        });
        first.entity_id()
    });
    redraw(cx);

    cx.simulate_keystrokes("left");
    redraw(cx);

    editor.update(cx, |editor, _cx| {
        assert_eq!(editor.active_entity_id, Some(first_cell_id));
    });
}

#[gpui::test]
async fn inserting_table_at_document_end_adds_trailing_paragraph(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let editor = cx.new(|cx| Editor::from_markdown(cx, String::new(), None));

    cx.update(|window, cx| {
        editor.update(cx, |editor, cx| {
            editor.table_insert_dialog = Some(super::context_menu::TableInsertDialogState {
                target: super::context_menu::TableInsertTarget::Append,
                body_rows: 2,
                columns: 2,
            });
            editor.on_confirm_table_insert_dialog(&ClickEvent::default(), window, cx);
        });
    });

    editor.update(cx, |editor, cx| {
        let roots = editor.document.visible_blocks();
        let kinds = roots
            .iter()
            .map(|visible| visible.entity.read(cx).kind())
            .collect::<Vec<_>>();
        let table_index = kinds
            .iter()
            .position(|kind| *kind == BlockKind::Table)
            .expect("table inserted");
        // The table is the last meaningful block, so an empty paragraph is
        // appended after it to give the caret somewhere to land.
        assert_eq!(kinds.get(table_index + 1), Some(&BlockKind::Paragraph));
        assert_eq!(table_index + 1, kinds.len() - 1);
        assert_eq!(roots[table_index + 1].entity.read(cx).display_text(), "");
    });
}

#[gpui::test]
async fn ctrl_enter_exits_focused_math_block(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, "$$n^2$$".to_string(), None));

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        editor.focus_block(block.entity_id());
        block.update(cx, |block, block_cx| {
            block.move_to(block.visible_len(), block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes("ctrl-enter");
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        assert_eq!(visible.len(), 2);
        assert_eq!(visible[0].entity.read(cx).kind(), BlockKind::MathBlock);
        assert_eq!(visible[0].entity.read(cx).display_text(), "$$n^2$$");
        assert_eq!(visible[1].entity.read(cx).kind(), BlockKind::Paragraph);
        assert_eq!(visible[1].entity.read(cx).display_text(), "");
        assert_eq!(editor.document.markdown_text(cx), "$$n^2$$\n\n");
    });
}

#[gpui::test]
async fn ctrl_enter_exits_focused_table_cell(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = ["| A | B |", "| --- | --- |", "| 1 | 2 |"].join("\n");
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[0][0]
            .clone();
        editor.focus_block(cell.entity_id());
        cell.update(cx, |block, block_cx| {
            block.move_to(block.visible_len(), block_cx);
        });
    });
    redraw(cx);

    cx.simulate_keystrokes("ctrl-enter");
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        assert_eq!(visible.len(), 2);
        assert_eq!(visible[0].entity.read(cx).kind(), BlockKind::Table);
        assert_eq!(visible[1].entity.read(cx).kind(), BlockKind::Paragraph);
        assert_eq!(visible[1].entity.read(cx).display_text(), "");
        assert_eq!(editor.active_entity_id, Some(visible[1].entity.entity_id()));
    });
}

#[gpui::test]
async fn focusing_table_cell_with_markdown_editing_enabled_switches_to_raw_markdown(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    cx.update(|cx| crate::config::EditorSettings::init(cx, true, true, false, false, false));
    let markdown = ["| A | B |", "| --- | --- |", "| 1 | 2 |"].join("\n");
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[0][0]
            .clone();
        editor.focus_block(cell.entity_id());
    });
    redraw(cx);

    editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        assert!(table.read(cx).is_table_markdown_editing());
    });

    // A second paint must not reparse back to the grid: focus detection has
    // to survive the grid being torn down in favour of the Markdown editor.
    redraw(cx);
    editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        assert!(table.read(cx).is_table_markdown_editing());
    });

    // The caret must land in the Markdown text so typing edits the raw table.
    cx.simulate_input("X");
    redraw(cx);
    editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        assert!(table.read(cx).is_table_markdown_editing());
        assert!(table.read(cx).record.title.visible_text().starts_with("X"));
    });
}

#[gpui::test]
async fn column_operation_does_not_switch_table_to_raw_markdown(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    cx.update(|cx| crate::config::EditorSettings::init(cx, true, true, false, false, false));
    let markdown = ["| A | B |", "| --- | --- |", "| 1 | 2 |"].join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        // A column operation is reached by right-clicking the grid without
        // focusing a cell first, so clear the initial focus that `from_markdown`
        // assigned to the first block.
        editor.pending_focus = None;
        let table = editor.document.first_root().expect("table root").clone();
        editor.move_table_column(&table, 0, 1, cx);

        // The column move happened...
        assert_eq!(
            table.read(cx).record.table.as_ref().expect("table").header[0].serialize_markdown(),
            "B"
        );
        // ...but with Markdown editing enabled the operation must not focus a
        // cell: that focus would be redirected to the table container and
        // switch it into raw Markdown editing.
        assert_eq!(editor.pending_focus, None);
    });
}

#[gpui::test]
async fn ending_editor_pointer_selection_sessions_keeps_normal_selection(cx: &mut TestAppContext) {
    let editor =
        cx.new(|cx| Editor::from_markdown(cx, "```rust\nfn main() {}\n```".to_string(), None));

    editor.update(cx, |editor, cx| {
        let target = editor.document.visible_blocks()[0].entity.clone();
        target.update(cx, |block, _cx| {
            block.selected_range = 3..7;
            block.marked_range = Some(4..6);
            block.is_selecting = true;
        });
        editor.active_entity_id = Some(target.entity_id());

        assert!(editor.end_block_pointer_selection_sessions(cx));
        target.read_with(cx, |block, _cx| {
            assert!(!block.is_selecting);
            assert_eq!(block.selected_range, 3..7);
            assert_eq!(block.marked_range, Some(4..6));
        });

        assert!(!editor.end_block_pointer_selection_sessions(cx));
    });
}

#[gpui::test]
async fn toggle_view_mode_preserves_table_cell_position(cx: &mut TestAppContext) {
    let markdown = ["| Name | Value |", "| --- | --- |", "| alpha | beta |"].join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[0][1]
            .clone();
        cell.update(cx, |block, _cx| {
            block.selected_range = 2..2;
        });
        editor.active_entity_id = Some(cell.entity_id());

        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));

        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Rendered));
        let restored_table = editor
            .document
            .first_root()
            .expect("restored table")
            .clone();
        let restored_cell = restored_table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored runtime")
            .rows[0][1]
            .clone();
        assert_eq!(restored_cell.read(cx).display_text(), "beta");
        assert_eq!(restored_cell.read(cx).selected_range, 2..2);
        assert_eq!(editor.pending_focus, Some(restored_cell.entity_id()));
    });
}

#[gpui::test]
async fn toggle_view_mode_preserves_callout_table_cell_position(cx: &mut TestAppContext) {
    let markdown = [
        "> [!NOTE]",
        "> | Name | Value |",
        "> | --- | --- |",
        "> | alpha | beta |",
    ]
    .join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        let callout = editor.document.first_root().expect("callout root").clone();
        let table = callout
            .read(cx)
            .children
            .iter()
            .find(|child| child.read(cx).kind() == BlockKind::Table)
            .expect("nested table child")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[0][1]
            .clone();
        cell.update(cx, |block, _cx| {
            block.selected_range = 2..2;
        });
        editor.active_entity_id = Some(cell.entity_id());

        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));

        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Rendered));
        let restored_callout = editor
            .document
            .first_root()
            .expect("restored callout")
            .clone();
        let restored_table = restored_callout
            .read(cx)
            .children
            .iter()
            .find(|child| child.read(cx).kind() == BlockKind::Table)
            .expect("restored nested table")
            .clone();
        let restored_cell = restored_table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored runtime")
            .rows[0][1]
            .clone();
        assert_eq!(restored_cell.read(cx).display_text(), "beta");
        assert_eq!(restored_cell.read(cx).selected_range, 2..2);
        assert_eq!(editor.pending_focus, Some(restored_cell.entity_id()));
    });
}

#[gpui::test]
async fn search_finds_matches_across_paragraphs_and_table_cells(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = [
        "Alpha bravo",
        "",
        "charlie alpha delta",
        "",
        "| A | B |",
        "| --- | --- |",
        "| alpha | zeta |",
    ]
    .join("\n");
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    redraw(cx);

    editor.update_in(cx, |editor, window, cx| {
        editor.on_find(&Find, window, cx);
        editor.search_bar.as_mut().expect("search bar open").query = "alpha".to_string();
        editor.recompute_search_matches(cx);
    });

    editor.update(cx, |editor, _cx| {
        let search = editor.search_bar.as_ref().expect("search bar open");
        // One in "Alpha bravo" (case-insensitive), one in "charlie alpha
        // delta", and one in the table cell "alpha" — the header row and
        // "zeta" cell don't match.
        assert_eq!(search.matches.len(), 3);
        // Typing alone never jumps to a match; navigation is explicit.
        assert_eq!(search.active_index, None);
    });
}

#[gpui::test]
async fn find_next_and_previous_cycle_through_matches_with_wraparound(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = ["alpha one", "", "alpha two", "", "alpha three"].join("\n");
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    redraw(cx);

    let visible = editor.update(cx, |editor, _cx| editor.document.visible_blocks().to_vec());
    assert_eq!(visible.len(), 3);

    editor.update_in(cx, |editor, window, cx| {
        editor.on_find(&Find, window, cx);
        editor.search_bar.as_mut().expect("search bar open").query = "alpha".to_string();
        editor.recompute_search_matches(cx);
        editor.on_find_next(&FindNext, window, cx);
    });
    editor.update(cx, |editor, cx| {
        assert_eq!(editor.search_bar.as_ref().unwrap().active_index, Some(0));
        assert_eq!(visible[0].entity.read(cx).selected_range, 0..5);
    });

    editor.update_in(cx, |editor, window, cx| {
        editor.on_find_next(&FindNext, window, cx);
    });
    editor.update(cx, |editor, cx| {
        assert_eq!(editor.search_bar.as_ref().unwrap().active_index, Some(1));
        assert_eq!(visible[1].entity.read(cx).selected_range, 0..5);
    });

    // One more step past the last match wraps back to the first.
    editor.update_in(cx, |editor, window, cx| {
        editor.on_find_next(&FindNext, window, cx);
        editor.on_find_next(&FindNext, window, cx);
    });
    editor.update(cx, |editor, cx| {
        assert_eq!(editor.search_bar.as_ref().unwrap().active_index, Some(0));
        assert_eq!(visible[0].entity.read(cx).selected_range, 0..5);
    });

    // Stepping backward from the first match wraps to the last.
    editor.update_in(cx, |editor, window, cx| {
        editor.on_find_previous(&FindPrevious, window, cx);
    });
    editor.update(cx, |editor, cx| {
        assert_eq!(editor.search_bar.as_ref().unwrap().active_index, Some(2));
        assert_eq!(visible[2].entity.read(cx).selected_range, 0..5);
    });
}

#[gpui::test]
async fn closing_search_bar_restores_focus_only_when_no_jump_happened(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = ["alpha one", "", "alpha two"].join("\n");
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    redraw(cx);

    let visible = editor.update(cx, |editor, _cx| editor.document.visible_blocks().to_vec());
    let first_block_id = visible[0].entity.entity_id();

    // `from_markdown` already focused the first block; opening and closing
    // the bar without ever jumping to a match should restore that focus.
    editor.update_in(cx, |editor, window, cx| {
        editor.on_find(&Find, window, cx);
    });
    editor.update(cx, |editor, cx| {
        editor.dismiss_contextual_overlays(cx);
    });
    editor.update(cx, |editor, _cx| {
        assert!(editor.search_bar.is_none());
        assert_eq!(editor.active_entity_id, Some(first_block_id));
    });

    // Stepping to the second match keeps focus in the bar, so closing is what
    // has to move the caret there instead of snapping back to where it was
    // before the bar opened.
    editor.update_in(cx, |editor, window, cx| {
        editor.on_find(&Find, window, cx);
        editor.search_bar.as_mut().unwrap().query = "alpha".to_string();
        editor.recompute_search_matches(cx);
        editor.on_find_next(&FindNext, window, cx);
        editor.on_find_next(&FindNext, window, cx);
    });
    editor.update(cx, |editor, cx| {
        editor.dismiss_contextual_overlays(cx);
    });
    redraw(cx);
    editor.update_in(cx, |editor, window, cx| {
        assert!(editor.search_bar.is_none());
        assert_eq!(editor.active_entity_id, Some(visible[1].entity.entity_id()));
        let block = visible[1].entity.read(cx);
        assert_eq!(block.selected_range, 0..5);
        assert!(
            block.focus_handle.is_focused(window),
            "closing the bar should hand keyboard focus to the active match"
        );
    });
}

#[gpui::test]
async fn search_jump_far_down_a_long_document_scrolls_the_match_into_view(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // A row many pages away from the current scroll position sits on a
    // virtualization "island" positioned from estimated, not-yet-measured
    // row heights, so a single scroll nudge can undershoot. This document is
    // long enough to exercise that: the match sits in the very last section.
    let markdown = (0..200)
        .map(|index| format!("## Section {index}\n\nNeedle paragraph body for section {index}.\n"))
        .collect::<Vec<_>>()
        .join("\n");
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }

    editor.update_in(cx, |editor, window, cx| {
        editor.on_find(&Find, window, cx);
        editor.search_bar.as_mut().unwrap().query =
            "Needle paragraph body for section 199".to_string();
        editor.recompute_search_matches(cx);
        editor.on_find_next(&FindNext, window, cx);
    });

    // Give the estimate-based island position a few frames to converge, the
    // same way the real app's 16ms scroll-recheck timer does automatically
    // with no further clicks needed.
    for _ in 0..5 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| {
        assert!(
            !editor.pending_scroll_active_block_into_view,
            "scroll-into-view never settled"
        );
        let target = editor.search_bar.as_ref().unwrap().matches[0].entity_id;
        let block = editor.focusable_entity_by_id(target).expect("match block");
        let bounds = block.read(cx).last_bounds.expect("match block is mounted");
        let viewport = editor.scroll_handle.bounds();
        assert!(
            bounds.top() >= viewport.top() && bounds.bottom() <= viewport.bottom(),
            "match at {bounds:?} is not inside the viewport {viewport:?}"
        );
    });
}

#[gpui::test]
async fn replace_active_match_rewrites_only_the_active_match(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = ["alpha one", "", "alpha two"].join("\n");
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    redraw(cx);

    editor.update_in(cx, |editor, window, cx| {
        editor.on_replace(&Replace, window, cx);
        assert!(
            editor
                .search_bar
                .as_ref()
                .expect("search bar open")
                .show_replace_row
        );
        let search = editor.search_bar.as_mut().unwrap();
        search.query = "alpha".to_string();
        search.replacement = "beta".to_string();
        editor.recompute_search_matches(cx);
        editor.on_find_next(&FindNext, window, cx);
        editor.replace_active_search_match(cx);
    });

    editor.update(cx, |editor, cx| {
        // Only the active (first) occurrence changed; the second is intact.
        assert_eq!(editor.document.markdown_text(cx), "beta one\n\nalpha two");
        // The bar stays open and the next match becomes active so a second
        // press would replace the next occurrence.
        assert!(editor.search_bar.is_some());
        let search = editor.search_bar.as_ref().unwrap();
        assert_eq!(search.matches.len(), 1);
        assert_eq!(search.active_index, Some(0));
        assert_eq!(search.last_replaced, None);
    });
}

#[gpui::test]
async fn replace_active_match_advances_to_next_match_in_next_block(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = ["alpha one", "", "alpha two", "", "alpha three"].join("\n");
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    redraw(cx);

    let visible = editor.update(cx, |editor, _cx| editor.document.visible_blocks().to_vec());
    assert_eq!(visible.len(), 3);

    editor.update_in(cx, |editor, window, cx| {
        editor.on_replace(&Replace, window, cx);
        let search = editor.search_bar.as_mut().expect("search bar open");
        search.query = "alpha".to_string();
        search.replacement = "beta".to_string();
        editor.recompute_search_matches(cx);
        // Step to the MIDDLE match (index 1).
        editor.on_find_next(&FindNext, window, cx);
        editor.on_find_next(&FindNext, window, cx);
        editor.replace_active_search_match(cx);
    });

    editor.update(cx, |editor, cx| {
        assert_eq!(editor.document.markdown_text(cx), "alpha one\n\nbeta two\n\nalpha three");
        let search = editor.search_bar.as_ref().expect("search bar stays open");
        assert_eq!(search.matches.len(), 2);
        // The active match is the one that used to be at index 2, now shifted
        // down to index 1 — NOT a wrap back to the first block.
        assert_eq!(search.active_index, Some(1));
        assert_eq!(search.matches[1].entity_id, visible[2].entity.entity_id());
        assert_eq!(search.matches[1].range, 0..5);
        assert_eq!(search.last_replaced, None);
    });
}

#[gpui::test]
async fn replace_active_match_wraps_to_first_when_replacing_last(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = ["alpha one", "", "alpha two", "", "alpha three"].join("\n");
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    redraw(cx);

    let visible = editor.update(cx, |editor, _cx| editor.document.visible_blocks().to_vec());
    assert_eq!(visible.len(), 3);

    editor.update_in(cx, |editor, window, cx| {
        editor.on_replace(&Replace, window, cx);
        let search = editor.search_bar.as_mut().expect("search bar open");
        search.query = "alpha".to_string();
        search.replacement = "beta".to_string();
        editor.recompute_search_matches(cx);
        // Step to the LAST match (index 2).
        editor.on_find_next(&FindNext, window, cx);
        editor.on_find_next(&FindNext, window, cx);
        editor.on_find_next(&FindNext, window, cx);
        editor.replace_active_search_match(cx);
    });

    editor.update(cx, |editor, cx| {
        assert_eq!(editor.document.markdown_text(cx), "alpha one\n\nalpha two\n\nbeta three");
        let search = editor.search_bar.as_ref().expect("search bar stays open");
        assert_eq!(search.matches.len(), 2);
        // The replaced match was the last one, so the active index wraps to
        // the first match in the document.
        assert_eq!(search.active_index, Some(0));
        assert_eq!(search.matches[0].entity_id, visible[0].entity.entity_id());
    });
}

#[gpui::test]
async fn replace_active_match_clears_active_index_when_no_matches_remain(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = ["alpha one", "", "bravo two"].join("\n");
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    redraw(cx);

    editor.update_in(cx, |editor, window, cx| {
        editor.on_replace(&Replace, window, cx);
        let search = editor.search_bar.as_mut().expect("search bar open");
        search.query = "alpha".to_string();
        search.replacement = "beta".to_string();
        editor.recompute_search_matches(cx);
        editor.on_find_next(&FindNext, window, cx);
        editor.replace_active_search_match(cx);
    });

    editor.update(cx, |editor, cx| {
        assert_eq!(editor.document.markdown_text(cx), "beta one\n\nbravo two");
        let search = editor.search_bar.as_ref().expect("search bar stays open");
        assert!(search.matches.is_empty());
        assert_eq!(search.active_index, None);
        assert_eq!(search.last_replaced, None);
    });
}

#[gpui::test]
async fn replace_all_rewrites_every_match_in_one_undo_step(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // Two matches in the first paragraph exercises back-to-front offset
    // handling within a single block.
    let markdown = ["alpha alpha alpha", "", "an alpha elsewhere"].join("\n");
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    redraw(cx);

    editor.update_in(cx, |editor, window, cx| {
        editor.on_replace(&Replace, window, cx);
        let search = editor.search_bar.as_mut().unwrap();
        search.query = "alpha".to_string();
        search.replacement = "gamma".to_string();
        editor.recompute_search_matches(cx);
        assert_eq!(editor.search_bar.as_ref().unwrap().matches.len(), 4);
        editor.replace_all_search_matches(cx);
    });

    editor.update(cx, |editor, cx| {
        assert_eq!(
            editor.document.markdown_text(cx),
            "gamma gamma gamma\n\nan gamma elsewhere"
        );
        let search = editor.search_bar.as_ref().expect("bar still open");
        assert_eq!(search.last_replaced, Some(4));
        assert!(search.matches.is_empty());
        assert_eq!(search.active_index, None);
    });

    // One undo restores the whole batch.
    editor.update(cx, |editor, cx| {
        editor.undo_document(cx);
    });
    editor.update(cx, |editor, cx| {
        assert_eq!(
            editor.document.markdown_text(cx),
            "alpha alpha alpha\n\nan alpha elsewhere"
        );
    });
}

#[gpui::test]
async fn replace_all_status_label_clears_itself_after_a_short_delay(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = ["alpha one", "", "alpha two"].join("\n");
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    redraw(cx);

    editor.update_in(cx, |editor, window, cx| {
        editor.on_replace(&Replace, window, cx);
        let search = editor.search_bar.as_mut().unwrap();
        search.query = "alpha".to_string();
        search.replacement = "beta".to_string();
        editor.recompute_search_matches(cx);
        editor.replace_all_search_matches(cx);
    });
    editor.update(cx, |editor, _cx| {
        assert_eq!(editor.search_bar.as_ref().unwrap().last_replaced, Some(2));
    });

    // The count is transient: it clears on its own instead of lingering until
    // the next keystroke.
    cx.background_executor.advance_clock(Duration::from_secs(3));
    cx.run_until_parked();
    editor.update(cx, |editor, _cx| {
        assert_eq!(editor.search_bar.as_ref().unwrap().last_replaced, None);
    });
}

#[gpui::test]
async fn replace_all_status_label_timer_keeps_the_newest_count(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = ["alpha one", "", "alpha two"].join("\n");
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    redraw(cx);

    editor.update_in(cx, |editor, window, cx| {
        editor.on_replace(&Replace, window, cx);
        let search = editor.search_bar.as_mut().unwrap();
        search.query = "alpha".to_string();
        search.replacement = "beta".to_string();
        editor.recompute_search_matches(cx);
        editor.replace_all_search_matches(cx);
    });

    // A second Replace All one second later pushes the clear deadline back; the
    // first timer must not wipe the newer count when it fires.
    cx.background_executor.advance_clock(Duration::from_secs(1));
    editor.update_in(cx, |editor, _window, cx| {
        let search = editor.search_bar.as_mut().unwrap();
        search.query = "beta".to_string();
        search.replacement = "gamma".to_string();
        editor.recompute_search_matches(cx);
        editor.replace_all_search_matches(cx);
    });
    editor.update(cx, |editor, _cx| {
        assert_eq!(editor.search_bar.as_ref().unwrap().last_replaced, Some(2));
    });

    // 1.5s after the second replace: the first timer has expired but must be
    // ignored because a newer replace bumped the token.
    cx.background_executor
        .advance_clock(Duration::from_millis(1500));
    cx.run_until_parked();
    editor.update(cx, |editor, _cx| {
        assert_eq!(editor.search_bar.as_ref().unwrap().last_replaced, Some(2));
    });

    // Past the 2s deadline of the second replace: now it clears.
    cx.background_executor
        .advance_clock(Duration::from_millis(1500));
    cx.run_until_parked();
    editor.update(cx, |editor, _cx| {
        assert_eq!(editor.search_bar.as_ref().unwrap().last_replaced, None);
    });
}

#[gpui::test]
async fn replace_all_expands_regex_capture_groups(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = ["name: ada lovelace", "", "name: alan turing"].join("\n");
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    redraw(cx);

    editor.update_in(cx, |editor, window, cx| {
        editor.on_replace(&Replace, window, cx);
        let search = editor.search_bar.as_mut().unwrap();
        search.query = r"name: (\w+) (\w+)".to_string();
        search.replacement = "$2, $1".to_string();
        search.options.regex = true;
        editor.recompute_search_matches(cx);
        assert_eq!(editor.search_bar.as_ref().unwrap().matches.len(), 2);
        editor.replace_all_search_matches(cx);
    });

    editor.update(cx, |editor, cx| {
        assert_eq!(
            editor.document.markdown_text(cx),
            "lovelace, ada\n\nturing, alan"
        );
    });
}

#[gpui::test]
async fn replace_all_works_in_source_mode(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = ["snake_case alpha", "", "- emph alpha"].join("\n");
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    redraw(cx);

    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
    });
    redraw(cx);

    editor.update_in(cx, |editor, window, cx| {
        editor.on_replace(&Replace, window, cx);
        let search = editor.search_bar.as_mut().unwrap();
        search.query = "alpha".to_string();
        search.replacement = "beta".to_string();
        editor.recompute_search_matches(cx);
        assert_eq!(editor.search_bar.as_ref().unwrap().matches.len(), 2);
        editor.replace_all_search_matches(cx);
    });

    editor.update(cx, |editor, cx| {
        assert_eq!(
            editor.document.markdown_text(cx),
            "snake_case beta\n\n- emph beta"
        );
    });
}

#[gpui::test]
async fn replace_all_updates_table_cells(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = [
        "lead alpha",
        "",
        "| A | B |",
        "| --- | --- |",
        "| alpha | zeta |",
    ]
    .join("\n");
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    redraw(cx);

    editor.update_in(cx, |editor, window, cx| {
        editor.on_replace(&Replace, window, cx);
        let search = editor.search_bar.as_mut().unwrap();
        search.query = "alpha".to_string();
        search.replacement = "omega".to_string();
        editor.recompute_search_matches(cx);
        editor.replace_all_search_matches(cx);
    });

    editor.update(cx, |editor, cx| {
        let text = editor.document.markdown_text(cx);
        assert!(text.contains("lead omega"), "text: {text}");
        assert!(text.contains("| omega | zeta |"), "text: {text}");
        assert!(!text.contains("alpha"), "text: {text}");
    });
}

#[gpui::test]
async fn open_workspace_drawer_draws_resize_handle_and_applies_dragged_width(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, "# Doc".to_string(), None));
    redraw(cx);

    // Opening the drawer mounts the resize handle and its canvas child; a
    // malformed element tree would panic during draw rather than fail an
    // assertion, so the redraw itself is the assertion here.
    editor.update_in(cx, |editor, window, cx| {
        editor.toggle_workspace_drawer(window, cx);
    });
    redraw(cx);

    editor.update(cx, |editor, _cx| {
        assert!(editor.workspace.is_open);
        // Never dragged yet, so the width still tracks the viewport.
        assert_eq!(
            editor.workspace_panel_width(2000.0),
            super::workspace::workspace_panel_width_for_viewport(2000.0)
        );
    });

    // Drag the handle 240px to the right from a 240px-wide panel.
    editor.update(cx, |editor, cx| {
        editor.start_workspace_resize(100.0, 240.0, 720.0, cx);
        editor.update_workspace_resize(340.0, cx);
    });
    redraw(cx);

    editor.update(cx, |editor, cx| {
        assert_eq!(editor.workspace_panel_width(2000.0), 480.0);
        editor.end_workspace_resize(cx);
    });
    redraw(cx);

    // The width survives the drag ending, and the drag session is cleared so
    // later stray mouse-moves cannot keep resizing.
    editor.update(cx, |editor, _cx| {
        assert_eq!(editor.workspace_panel_width(2000.0), 480.0);
        assert!(editor.workspace_resize_drag.is_none());
    });
}

#[gpui::test]
async fn clicking_an_outline_heading_navigates_the_editor_to_it(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let source = "# One\n\nAlpha\n\n## Two\n\nBravo\n\n## Three\n\nCharlie";
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, source.to_string(), None));
    redraw(cx);

    // Computed from the fixture rather than hardcoded, so the test survives
    // edits to the source string above.
    let (last_heading_line, last_heading_title) = source
        .lines()
        .enumerate()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .find_map(|(index, line)| {
            BlockKind::parse_atx_heading_line(line).map(|(_, title)| (index, title))
        })
        .expect("fixture has a heading");

    let expected_entity_id = editor.update(cx, |editor, cx| {
        editor
            .document
            .visible_blocks()
            .iter()
            .find(|block| block.entity.read(cx).record.title.visible_text() == last_heading_title)
            .map(|block| block.entity.entity_id())
            .expect("heading block is mounted")
    });

    editor.update(cx, |editor, cx| {
        assert!(editor.jump_to_outline_heading(last_heading_line, cx));
        assert_eq!(editor.active_entity_id, Some(expected_entity_id));
        assert!(editor.pending_scroll_active_block_into_view);
    });
}

#[gpui::test]
async fn outline_jump_lands_on_the_matching_block_for_every_heading(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // Several headings at mixed levels with body text between them: a
    // nearest-mapping or off-by-one error would land on a neighbouring
    // paragraph rather than the heading itself.
    let markdown = "# One\n\nAlpha\n\n## Two\n\nBravo\n\n### Three\n\nCharlie\n\n# Four\n\nDelta";
    let (editor, cx) = cx.add_window_view({
        let markdown = markdown.to_string();
        move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None)
    });
    redraw(cx);

    let headings: Vec<(usize, String)> = markdown
        .lines()
        .enumerate()
        .filter_map(|(index, line)| {
            BlockKind::parse_atx_heading_line(line).map(|(_level, title)| (index, title))
        })
        .collect();
    assert_eq!(headings.len(), 4, "fixture should have four headings");

    for (line, title) in headings {
        // The jump and the assertion share one update: a redraw in between
        // consumes the pending-scroll flag.
        editor.update(cx, |editor, cx| {
            assert!(
                editor.jump_to_outline_heading(line, cx),
                "jump reported failure for line {line} ({title})"
            );
            assert!(
                editor.pending_scroll_active_block_into_view,
                "line {line} ({title}) did not request a scroll"
            );

            let focused = editor
                .active_entity_id
                .and_then(|id| editor.focusable_entity_by_id(id))
                .expect("a block should be focused");
            assert_eq!(
                focused.read(cx).display_text(),
                title,
                "line {line} jumped to the wrong block"
            );
        });
    }
}

#[gpui::test]
async fn outline_jump_places_the_caret_at_the_heading_in_source_mode(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // Source mode collapses the document into one raw buffer, so block
    // identity proves nothing here; the within-block caret offset is the
    // whole result.
    let markdown = "# One\n\nAlpha\n\n## Two\n\nBravo";
    let (editor, cx) = cx.add_window_view({
        let markdown = markdown.to_string();
        move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None)
    });
    redraw(cx);

    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
    });
    redraw(cx);

    let heading_line = markdown
        .lines()
        .position(|line| line.starts_with("## Two"))
        .expect("fixture has a second-level heading");

    editor.update(cx, |editor, cx| {
        assert!(editor.jump_to_outline_heading(heading_line, cx));

        let focused = editor
            .active_entity_id
            .and_then(|id| editor.focusable_entity_by_id(id))
            .expect("the source buffer block should be focused");
        let block = focused.read(cx);
        let caret = block.selected_range.start;
        assert!(
            block.display_text()[caret..].starts_with("## Two"),
            "caret landed at {caret}, which is not the heading line"
        );
    });
}

#[gpui::test]
async fn outline_jump_back_toward_the_top_scrolls_despite_stale_bounds(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // Reproduces clicking an outline child far down, then a higher-level entry
    // near the top. The second target was culled while the document sat at a
    // large scroll offset, so its cached bounds are left over from an earlier
    // frame at offset 0. Those stale coordinates fall inside the current
    // viewport, which used to make scroll-into-view report "already visible"
    // and clear the pending scroll, leaving the jump undone until a repeat.
    let markdown = (0..120)
        .map(|index| format!("## Section {index}\n\nBody text for section {index}.\n"))
        .collect::<Vec<_>>()
        .join("\n");
    let (editor, cx) = cx.add_window_view({
        let markdown = markdown.clone();
        move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    let line_of = |needle: &str| {
        markdown
            .lines()
            .position(|line| line.starts_with(needle))
            .expect("fixture heading")
    };

    // Jump deep, so the scroll offset moves far from zero.
    editor.update(cx, |editor, cx| {
        assert!(editor.jump_to_outline_heading(line_of("## Section 110"), cx));
    });
    for _ in 0..6 {
        redraw(cx);
    }
    let deep_offset = editor.update(cx, |editor, _cx| editor.scroll_handle.offset().y);
    assert!(
        f32::from(deep_offset) < -1000.0,
        "expected a large scroll offset after the deep jump, got {deep_offset:?}"
    );

    // Now back to a heading near the top.
    editor.update(cx, |editor, cx| {
        assert!(editor.jump_to_outline_heading(line_of("## Section 2"), cx));
    });
    for _ in 0..8 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| {
        let target = editor
            .active_entity_id
            .and_then(|id| editor.focusable_entity_by_id(id))
            .expect("target block");
        let bounds = target
            .read(cx)
            .last_bounds
            .expect("target should be mounted after scrolling to it");
        let viewport = editor.scroll_handle.bounds();
        assert!(
            bounds.top() >= viewport.top() && bounds.bottom() <= viewport.bottom(),
            "jump back to the top left the target at {bounds:?}, outside viewport {viewport:?} \
             (scroll offset {:?})",
            editor.scroll_handle.offset().y
        );
    });
}

#[gpui::test]
async fn outline_jump_puts_the_heading_near_the_top_of_the_viewport(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // Long bodies under each heading so a "minimal scroll" would park the
    // heading at the BOTTOM of the viewport when jumping downward -- the
    // behavior this alignment replaces.
    let mut markdown = String::new();
    for section in 0..12 {
        markdown.push_str(&format!("## Section {section}\n\n"));
        for line in 0..25 {
            markdown.push_str(&format!("body line {line} of section {section}\n\n"));
        }
    }
    let (editor, cx) = cx.add_window_view({
        let markdown = markdown.clone();
        move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    let heading_line = markdown
        .lines()
        .position(|line| line.starts_with("## Section 9"))
        .expect("fixture heading");

    editor.update(cx, |editor, cx| {
        assert!(editor.jump_to_outline_heading(heading_line, cx));
    });
    for _ in 0..8 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| {
        let target = editor
            .active_entity_id
            .and_then(|id| editor.focusable_entity_by_id(id))
            .expect("target block");
        let bounds = target.read(cx).last_bounds.expect("target mounted");
        let viewport = editor.scroll_handle.bounds();
        let from_top = f32::from(bounds.top() - viewport.top());
        let viewport_height = f32::from(viewport.bottom() - viewport.top());

        // Near the top, not merely "somewhere on screen". Generous bound so the
        // test asserts intent rather than the exact padding constant.
        assert!(
            from_top >= 0.0 && from_top < viewport_height * 0.25,
            "heading sat {from_top}px below the viewport top (viewport {viewport_height}px); \
             expected it pulled to the top"
        );
    });
}

#[gpui::test]
async fn caret_movement_still_scrolls_minimally_not_to_the_top(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // Regression guard: Top alignment must apply only to outline jumps. If it
    // leaked into ordinary focus changes, the view would yank the caret to the
    // top of the screen on every arrow keypress.
    let markdown = (0..80)
        .map(|index| format!("paragraph number {index}\n"))
        .collect::<Vec<_>>()
        .join("\n");
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None));
    for _ in 0..3 {
        redraw(cx);
    }

    // Focus a block a little below the fold via the ordinary focus path.
    let target_id = editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks().to_vec();
        let target = visible[8].entity.clone();
        target.update(cx, |block, cx| {
            block.selected_range = 0..0;
            cx.notify();
        });
        editor.focus_block(target.entity_id());
        target.entity_id()
    });
    for _ in 0..6 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| {
        assert_eq!(
            editor.pending_scroll_align,
            super::ScrollAlign::Nearest,
            "focus_block must leave alignment at Nearest"
        );
        let bounds = editor
            .focusable_entity_by_id(target_id)
            .expect("target block")
            .read(cx)
            .last_bounds
            .expect("target mounted");
        let viewport = editor.scroll_handle.bounds();
        assert!(
            bounds.top() >= viewport.top() && bounds.bottom() <= viewport.bottom(),
            "caret target should be visible, at {bounds:?} in viewport {viewport:?}"
        );
    });
}

#[gpui::test]
async fn switching_view_mode_does_not_scroll_to_the_caret(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // Long enough that a caret far down the document would force a large
    // scroll if the mode switch chased it.
    let markdown = (0..150)
        .map(|index| format!("paragraph number {index}\n"))
        .collect::<Vec<_>>()
        .join("\n");
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None));
    for _ in 0..3 {
        redraw(cx);
    }

    // Put the caret far down the document, then scroll back to the top so the
    // caret is off screen -- the situation where chasing it is most visible.
    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks().to_vec();
        let target = visible[120].entity.clone();
        target.update(cx, |block, cx| {
            block.selected_range = 0..0;
            cx.notify();
        });
        editor.active_entity_id = Some(target.entity_id());
    });
    for _ in 0..6 {
        redraw(cx);
    }
    editor.update(cx, |editor, _cx| {
        editor
            .scroll_handle
            .set_offset(gpui::point(gpui::px(0.0), gpui::px(0.0)));
    });
    redraw(cx);

    let before_anchor = editor.update(cx, |editor, cx| editor.top_of_viewport_source_offset(cx));
    assert_eq!(
        before_anchor, 0,
        "test starts with the viewport at the very top of the document"
    );

    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
    });
    for _ in 0..6 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| {
        let after_anchor = editor.top_of_viewport_source_offset(cx);
        assert_eq!(
            after_anchor, before_anchor,
            "the same source text must sit at the top of the viewport after the switch"
        );
        let after = editor.scroll_handle.offset().y;
        assert!(
            f32::from(after).abs() < 1.0,
            "a switch that started at the top must keep the viewport at the top, got {after:?}"
        );
    });
}

#[gpui::test]
async fn view_mode_toggle_preserves_anchor_without_chasing_an_offscreen_caret(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);

    // ---- Part (a): the anchor survives both toggle directions when the caret
    // is parked far outside the viewport. An unconditional post-toggle reveal
    // would chase it and break the anchor; a strict pre-toggle-visibility gate
    // must not fire here because the outgoing view never framed the caret.
    let markdown = (0..150)
        .map(|index| format!("paragraph number {index}\n"))
        .collect::<Vec<_>>()
        .join("\n");
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None));
    for _ in 0..3 {
        redraw(cx);
    }

    // Put the caret far down the document, then scroll back to the top so the
    // caret is off screen in both directions of the round trip.
    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks().to_vec();
        let target = visible[120].entity.clone();
        target.update(cx, |block, cx| {
            block.selected_range = 0..0;
            cx.notify();
        });
        editor.active_entity_id = Some(target.entity_id());
    });
    for _ in 0..6 {
        redraw(cx);
    }
    editor.update(cx, |editor, _cx| {
        editor
            .scroll_handle
            .set_offset(gpui::point(gpui::px(0.0), gpui::px(0.0)));
    });
    redraw(cx);

    let before_anchor = editor.update(cx, |editor, cx| editor.top_of_viewport_source_offset(cx));
    assert_eq!(
        before_anchor, 0,
        "test starts with the viewport at the very top of the document"
    );
    let before_scroll_y = editor.update(cx, |editor, _cx| editor.scroll_handle.offset().y);

    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
    });
    for _ in 0..6 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| {
        let after_anchor = editor.top_of_viewport_source_offset(cx);
        assert_eq!(
            after_anchor, before_anchor,
            "Rendered->Source must keep the same source text at the top of the viewport even \
             though the caret sits far down the document"
        );
        let after = editor.scroll_handle.offset().y;
        assert!(
            (f32::from(after) - f32::from(before_scroll_y)).abs() <= 0.5,
            "Rendered->Source must not chase the off-screen caret: scroll moved from \
             {before_scroll_y:?} to {after:?}"
        );
    });

    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Rendered));
    });
    for _ in 0..6 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| {
        let after_anchor = editor.top_of_viewport_source_offset(cx);
        assert_eq!(
            after_anchor, before_anchor,
            "Source->Rendered must keep the same source text at the top of the viewport even \
             though the caret sits far down the document"
        );
        let after = editor.scroll_handle.offset().y;
        assert!(
            (f32::from(after) - f32::from(before_scroll_y)).abs() <= 0.5,
            "Source->Rendered must not chase the off-screen caret: scroll moved from \
             {before_scroll_y:?} to {after:?}"
        );
    });

    // ---- Part (b): a tall table whose top is framed while the caret sits in a
    // cell far below the fold. Toggling to Source must reveal the restored caret
    // line inside the viewport, judged from real painted geometry rather than
    // stored offsets.
    let mut lines: Vec<String> = Vec::new();
    for i in 0..6 {
        lines.push(format!("intro paragraph {i}"));
    }
    lines.push("| Name | Value |".to_string());
    lines.push("| --- | --- |".to_string());
    for i in 0..60 {
        lines.push(format!("| alpha {i} | beta {i} |"));
    }
    let table_markdown = lines.join("\n");
    let (editor, cx) = cx.add_window_view(move |_window, cx| {
        Editor::from_markdown(cx, table_markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[59][1]
            .clone();
        cell.update(cx, |block, _cx| {
            block.selected_range = 3..3;
        });
        editor.active_entity_id = Some(cell.entity_id());
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Frame the top of the table at the viewport top so the caret cell sits far
    // below and off screen.
    editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let first_cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[0][0]
            .clone();
        let bounds = first_cell
            .read(cx)
            .last_bounds
            .expect("first row must be painted");
        let viewport = editor.scroll_handle.bounds();
        let desired = editor.scroll_handle.offset().y + (viewport.top() - bounds.top());
        editor.set_vertical_scroll_offset(desired, cx);
    });
    for _ in 0..3 {
        redraw(cx);
    }

    let caret_offscreen = editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[59][1]
            .clone();
        let viewport = editor.scroll_handle.bounds();
        match cell.read(cx).last_bounds {
            None => true,
            Some(bounds) => f32::from(bounds.top()) > f32::from(viewport.bottom()),
        }
    });
    assert!(
        caret_offscreen,
        "the caret cell must start outside the viewport before the toggle"
    );

    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    assert!(
        matches!(
            editor.read_with(cx, |editor, _| editor.view_mode),
            ViewMode::Source
        ),
        "the toggle must switch to source mode"
    );

    editor.update(cx, |editor, cx| {
        let source = editor
            .document
            .first_root()
            .expect("source block")
            .clone();
        let block = source.read(cx);
        let last_bounds = block.last_bounds.expect("source block must be painted");
        let last_layout = block
            .last_layout
            .as_ref()
            .expect("source mode populates last_layout");
        let last_line_height = block.last_line_height;
        let display_text = block.display_text().to_string();
        let selected_range = block.selected_range.clone();
        let selection_reversed = block.selection_reversed;
        let head = if selection_reversed {
            selected_range.start
        } else {
            selected_range.end
        };
        let line_index = display_text[..head.min(display_text.len())]
            .match_indices('\n')
            .count();
        let line_top = last_layout
            .iter()
            .take(line_index)
            .map(|line| line.size(last_line_height).height)
            .fold(gpui::px(0.0), |acc, height| acc + height);
        let line_height_total = last_layout[line_index].size(last_line_height).height;
        let row_top = last_bounds.top() + line_top;
        let row_bottom = row_top + line_height_total;
        let viewport = editor.scroll_handle.bounds();
        assert!(
            f32::from(row_top) >= f32::from(viewport.top()) - 1.0,
            "restored Source caret line must be inside the viewport: row top {:?}, viewport \
             top {:?}",
            row_top,
            viewport.top()
        );
        assert!(
            f32::from(row_bottom) <= f32::from(viewport.bottom()) + 1.0,
            "restored Source caret line must be inside the viewport: row bottom {:?}, viewport \
             bottom {:?}",
            row_bottom,
            viewport.bottom()
        );
    });
}

#[gpui::test]
async fn source_mode_caret_movement_scrolls_the_viewport(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // Regression guard: in source mode the whole document is ONE block, so an
    // ordinary arrow-key/Home/End caret move never fires `focus_block` or a
    // `BlockEvent` -- the only thing that can notice it moved is the
    // caret-follow poll in `Editor::follow_caret_movement`.
    let markdown = (0..150)
        .map(|index| format!("paragraph number {index}\n"))
        .collect::<Vec<_>>()
        .join("\n");
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None));
    for _ in 0..3 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
    });
    for _ in 0..8 {
        redraw(cx);
    }

    let before = editor.update(cx, |editor, _cx| editor.scroll_handle.offset().y);

    // Source mode collapses the whole document into a single block, so this
    // caret move is entirely intra-block.
    let block = editor.update(cx, |editor, _cx| {
        editor.document.visible_blocks().to_vec()[0].entity.clone()
    });
    let far_offset = block.update(cx, |block, _cx| block.visible_len().saturating_sub(5));
    block.update(cx, |block, cx| {
        block.move_to(far_offset, cx);
    });
    for _ in 0..8 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| {
        let after = editor.scroll_handle.offset().y;
        assert!(
            f32::from(after) < f32::from(before) - 50.0,
            "caret move deep in the single source block did not scroll the viewport \
             (before {before:?}, after {after:?})"
        );
        let bounds = block
            .read(cx)
            .active_range_or_cursor_bounds()
            .expect("caret bounds");
        let viewport = editor.scroll_handle.bounds();
        assert!(
            bounds.top() >= viewport.top() && bounds.bottom() <= viewport.bottom(),
            "caret should be visible after scrolling, at {bounds:?} in viewport {viewport:?}"
        );
    });
}

#[gpui::test]
async fn source_mode_selection_drag_scrolls_the_viewport(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // Same regression as above, but through `Block::select_to` -- the exact
    // method `Block::on_mouse_move` calls while dragging a selection.
    let markdown = (0..150)
        .map(|index| format!("paragraph number {index}\n"))
        .collect::<Vec<_>>()
        .join("\n");
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None));
    for _ in 0..3 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
    });
    for _ in 0..8 {
        redraw(cx);
    }

    let block = editor.update(cx, |editor, _cx| {
        editor.document.visible_blocks().to_vec()[0].entity.clone()
    });
    // Anchor the selection a few characters before the end of the document,
    // deep off screen. Keeping the anchor-to-focus span short means the
    // union of the selection's bounds stays a compact box near the document's
    // end rather than one spanning the whole document, so "is it inside the
    // viewport" is a meaningful check after the drag.
    let end_len = block.update(cx, |block, _cx| block.visible_len());
    let anchor_offset = end_len.saturating_sub(10);
    let far_offset = end_len.saturating_sub(5);
    block.update(cx, |block, cx| {
        block.move_to(anchor_offset, cx);
    });
    for _ in 0..6 {
        redraw(cx);
    }

    // Scroll back to the top so the selection anchor is off screen, mirroring
    // a drag that starts from a spot the user just scrolled away from.
    editor.update(cx, |editor, _cx| {
        editor
            .scroll_handle
            .set_offset(gpui::point(gpui::px(0.0), gpui::px(0.0)));
    });
    redraw(cx);
    let before = editor.update(cx, |editor, _cx| editor.scroll_handle.offset().y);

    block.update(cx, |block, cx| {
        block.select_to(far_offset, cx);
    });
    for _ in 0..8 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| {
        let after = editor.scroll_handle.offset().y;
        assert!(
            f32::from(after) < f32::from(before) - 50.0,
            "extending a selection deep into the single source block did not scroll \
             the viewport (before {before:?}, after {after:?})"
        );
        let bounds = block
            .read(cx)
            .active_range_or_cursor_bounds()
            .expect("selection bounds");
        let viewport = editor.scroll_handle.bounds();
        assert!(
            bounds.top() >= viewport.top() && bounds.bottom() <= viewport.bottom(),
            "selection end should be visible after scrolling, at {bounds:?} in viewport {viewport:?}"
        );
    });
}

#[gpui::test]
async fn rendered_mode_intra_block_caret_movement_scrolls_the_viewport(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // Regression guard: the active block does NOT change here -- only the
    // caret moves within an already-focused block -- which is exactly the
    // case `focus_block`'s own scroll-into-view request cannot cover.
    let markdown = (0..150)
        .map(|index| format!("paragraph number {index}\n"))
        .collect::<Vec<_>>()
        .join("\n");
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None));
    for _ in 0..3 {
        redraw(cx);
    }

    // Focus a block far down the document directly through its focus handle --
    // deliberately NOT `Editor::focus_block`, which would itself request the
    // very scroll-into-view this test exists to prove happens without it.
    let target = editor.update_in(cx, |editor, window, cx| {
        let target = editor.document.visible_blocks().to_vec()[120]
            .entity
            .clone();
        target.update(cx, |block, cx| {
            block.selected_range = 0..0;
            cx.notify();
        });
        let focus_handle = target.read(cx).focus_handle.clone();
        focus_handle.focus(window, cx);
        editor.active_entity_id = Some(target.entity_id());
        target
    });
    for _ in 0..6 {
        redraw(cx);
    }

    // Scroll back to the top so the focused block is off screen, then note the
    // flat baseline offset before moving the caret again.
    editor.update(cx, |editor, _cx| {
        editor
            .scroll_handle
            .set_offset(gpui::point(gpui::px(0.0), gpui::px(0.0)));
    });
    redraw(cx);
    let before = editor.update(cx, |editor, _cx| editor.scroll_handle.offset().y);

    target.update(cx, |block, cx| {
        let far = block.visible_len().saturating_sub(1);
        block.move_to(far, cx);
    });
    for _ in 0..8 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| {
        let after = editor.scroll_handle.offset().y;
        assert!(
            f32::from(after) < f32::from(before) - 50.0,
            "intra-block caret move on an already-focused block did not scroll the \
             viewport (before {before:?}, after {after:?})"
        );
        let bounds = target
            .read(cx)
            .active_range_or_cursor_bounds()
            .expect("caret bounds");
        let viewport = editor.scroll_handle.bounds();
        assert!(
            bounds.top() >= viewport.top() && bounds.bottom() <= viewport.bottom(),
            "caret should be visible after scrolling, at {bounds:?} in viewport {viewport:?}"
        );
    });
}

#[gpui::test]
async fn view_mode_switch_suppression_does_not_outlive_the_switch(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // The suppression set by `toggle_view_mode` must be scoped to exactly the
    // restore it performs -- it must not silently disable caret-follow for
    // every subsequent move.
    let markdown = (0..150)
        .map(|index| format!("paragraph number {index}\n"))
        .collect::<Vec<_>>()
        .join("\n");
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None));
    for _ in 0..3 {
        redraw(cx);
    }

    // Same far-down-caret setup as `switching_view_mode_does_not_scroll_to_the_caret`.
    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks().to_vec();
        let target = visible[120].entity.clone();
        target.update(cx, |block, cx| {
            block.selected_range = 0..0;
            cx.notify();
        });
        editor.active_entity_id = Some(target.entity_id());
    });
    for _ in 0..6 {
        redraw(cx);
    }
    editor.update(cx, |editor, _cx| {
        editor
            .scroll_handle
            .set_offset(gpui::point(gpui::px(0.0), gpui::px(0.0)));
    });
    redraw(cx);

    let anchor_before_switch =
        editor.update(cx, |editor, cx| editor.top_of_viewport_source_offset(cx));
    assert_eq!(
        anchor_before_switch, 0,
        "test starts with the viewport at the very top of the document"
    );

    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
    });
    for _ in 0..6 {
        redraw(cx);
    }

    let after_switch = editor.update(cx, |editor, cx| {
        let anchor = editor.top_of_viewport_source_offset(cx);
        assert_eq!(
            anchor, anchor_before_switch,
            "the source text at the top of the viewport must be preserved by the switch"
        );
        let offset = editor.scroll_handle.offset().y;
        assert!(
            f32::from(offset).abs() < 1.0,
            "a switch that started at the top must keep the viewport at the top, \
             got {offset:?}"
        );
        offset
    });

    // The suppression must be one-shot: a caret move AFTER the switch should
    // scroll normally, not stay silently disabled.
    let block = editor.update(cx, |editor, _cx| {
        editor.document.visible_blocks().to_vec()[0].entity.clone()
    });
    let far_offset = block.update(cx, |block, _cx| block.visible_len().saturating_sub(5));
    block.update(cx, |block, cx| {
        block.move_to(far_offset, cx);
    });
    for _ in 0..8 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| {
        let after_move = editor.scroll_handle.offset().y;
        assert!(
            f32::from(after_move) < f32::from(after_switch) - 50.0,
            "caret move after a view-mode switch should scroll the viewport \
             (after switch {after_switch:?}, after move {after_move:?})"
        );
        let bounds = block
            .read(cx)
            .active_range_or_cursor_bounds()
            .expect("caret bounds");
        let viewport = editor.scroll_handle.bounds();
        assert!(
            bounds.top() >= viewport.top() && bounds.bottom() <= viewport.bottom(),
            "caret should be visible after scrolling, at {bounds:?} in viewport {viewport:?}"
        );
    });
}

/// Puts the caret in the first visible block and gives it real window focus,
/// mirroring the state a user is in before pressing the search shortcut.
fn focus_first_block(cx: &mut VisualTestContext, editor: &Entity<Editor>) -> EntityId {
    let first_block_id = editor.update_in(cx, |editor, window, cx| {
        let first = editor.document.visible_blocks().to_vec()[0].entity.clone();
        first.update(cx, |block, cx| {
            block.selected_range = 0..0;
            cx.notify();
        });
        let focus_handle = first.read(cx).focus_handle.clone();
        focus_handle.focus(window, cx);
        editor.active_entity_id = Some(first.entity_id());
        first.entity_id()
    });
    redraw(cx);
    first_block_id
}
#[gpui::test]
async fn view_mode_switch_preserves_top_of_viewport_anchor(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // Long enough that the rendered and source layouts have very different
    // heights, so a stale raw scroll offset shows the wrong part of the text.
    let markdown = (0..200)
        .map(|index| format!("paragraph number {index}\n"))
        .collect::<Vec<_>>()
        .join("\n");
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None));
    for _ in 0..3 {
        redraw(cx);
    }

    // Scroll a mounted block that sits below the fold up to the viewport top.
    let target_id = editor.update(cx, |editor, cx| {
        let viewport = editor.scroll_handle.bounds();
        let target = editor
            .document
            .visible_blocks()
            .iter()
            .find(|visible| {
                visible
                    .entity
                    .read(cx)
                    .last_bounds
                    .is_some_and(|bounds| {
                        bounds.top() > viewport.top() + viewport.size.height * 0.5
                            && bounds.top() < viewport.top() + viewport.size.height
                    })
            })
            .map(|visible| visible.entity.clone())
            .expect("a mounted block below the fold");
        let bounds = target.read(cx).last_bounds.expect("target is mounted");
        let current_y = editor.scroll_handle.offset().y;
        editor.scroll_handle.set_offset(gpui::point(
            gpui::px(0.0),
            current_y + (viewport.top() - bounds.top()),
        ));
        target.entity_id()
    });
    for _ in 0..4 {
        redraw(cx);
    }

    let target_source_start = editor.update(cx, |editor, cx| {
        editor
            .build_source_target_mappings(cx)
            .into_iter()
            .find(|mapping| mapping.entity.entity_id() == target_id)
            .expect("target block has a source mapping")
            .full_source_range
            .start
    });

    let rendered_anchor =
        editor.update(cx, |editor, cx| editor.top_of_viewport_source_offset(cx));
    assert_eq!(
        rendered_anchor, target_source_start,
        "precondition: the target paragraph starts at the viewport top"
    );

    // Rendered -> Source.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    let source_anchor = editor.update(cx, |editor, cx| {
        assert!(matches!(editor.view_mode, ViewMode::Source));
        editor.top_of_viewport_source_offset(cx)
    });
    assert_eq!(
        source_anchor, target_source_start,
        "source mode must keep the same paragraph at the top of the viewport"
    );

    // Source -> Rendered round trip.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..10 {
        redraw(cx);
    }
    let round_trip_anchor =
        editor.update(cx, |editor, cx| editor.top_of_viewport_source_offset(cx));
    assert!(matches!(
        editor.update(cx, |editor, _cx| editor.view_mode),
        ViewMode::Rendered
    ));
    assert_eq!(
        round_trip_anchor, target_source_start,
        "the round trip must land on the same paragraph again"
    );
}

#[gpui::test]
async fn outline_jump_then_view_mode_switch_keeps_the_heading_at_the_top(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    // Same fixture as `outline_jump_puts_the_heading_near_the_top_of_the_viewport`:
    // long bodies under each heading so the jump parks a heading far down the
    // document near the top of the viewport.
    let mut markdown = String::new();
    for section in 0..12 {
        markdown.push_str(&format!("## Section {section}\n\n"));
        for line in 0..25 {
            markdown.push_str(&format!("body line {line} of section {section}\n\n"));
        }
    }
    let markdown = markdown;
    let (editor, cx) = cx.add_window_view({
        let markdown = markdown.clone();
        move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    let heading_line = markdown
        .lines()
        .position(|line| line.starts_with("## Section 9"))
        .expect("fixture heading");
    let heading_source_start: usize = markdown
        .split_inclusive('\n')
        .take(heading_line)
        .map(str::len)
        .sum();

    // Screen-space distance from the viewport top to the chosen heading, in
    // each mode's own layout. The heading must stay put across the switch; a
    // stale-bounds anchor instead sent the viewport to another part of the
    // document entirely.
    let heading_distance_from_top_rendered = |editor: &Editor, cx: &gpui::App| -> f32 {
        let heading_entity = editor
            .build_source_target_mappings(cx)
            .into_iter()
            .find(|mapping| mapping.full_source_range.start == heading_source_start)
            .map(|mapping| mapping.entity)
            .expect("heading block");
        let bounds = heading_entity
            .read(cx)
            .last_bounds
            .expect("heading block mounted");
        f32::from(bounds.top() - editor.scroll_handle.bounds().top())
    };
    let heading_distance_from_top_source = |editor: &Editor, cx: &gpui::App| -> f32 {
        let block = editor
            .document
            .first_root()
            .expect("source block")
            .read(cx);
        let bounds = block.last_bounds.expect("source block mounted");
        let lines = block.last_layout.as_ref().expect("source layout");
        let line_top = lines
            .iter()
            .take(heading_line)
            .fold(gpui::px(0.0), |height, line| {
                height + line.size(block.last_line_height).height
            });
        f32::from(bounds.top() + line_top - editor.scroll_handle.bounds().top())
    };
    let viewport_height = |editor: &Editor| f32::from(editor.scroll_handle.bounds().size.height);
    let assert_near_top = |distance: f32, viewport_height: f32, context: &str| {
        assert!(
            distance >= 0.0 && distance < viewport_height * 0.25,
            "{context}: heading sat {distance}px below the viewport top \
             (viewport {viewport_height}px)"
        );
    };

    editor.update(cx, |editor, cx| {
        assert!(editor.jump_to_outline_heading(heading_line, cx));
    });
    for _ in 0..8 {
        redraw(cx);
    }

    // Precondition: the jump put the heading near the top of the viewport.
    let after_jump = editor.update(cx, |editor, cx| {
        let distance = heading_distance_from_top_rendered(&*editor, cx);
        assert_near_top(distance, viewport_height(&*editor), "after jump");
        distance
    });

    // Rendered -> Source.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..10 {
        redraw(cx);
    }
    let after_rendered_to_source = editor.update(cx, |editor, cx| {
        assert!(matches!(editor.view_mode, ViewMode::Source));
        let distance = heading_distance_from_top_source(&*editor, cx);
        assert_near_top(distance, viewport_height(&*editor), "rendered->source");
        assert!(
            (distance - after_jump).abs() < 60.0,
            "heading moved {distance}px from the viewport top after rendered->source \
             (was {after_jump}px)"
        );
        distance
    });

    // Source -> Rendered: the round trip must put the same heading back near
    // the top of the viewport.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..10 {
        redraw(cx);
    }
    editor.update(cx, |editor, cx| {
        assert!(matches!(editor.view_mode, ViewMode::Rendered));
        let distance = heading_distance_from_top_rendered(&*editor, cx);
        assert_near_top(distance, viewport_height(&*editor), "source->rendered");
        assert!(
            (distance - after_rendered_to_source).abs() < 60.0,
            "heading moved {distance}px from the viewport top after source->rendered \
             (was {after_rendered_to_source}px)"
        );
    });
}

#[gpui::test]
async fn outline_jump_then_repeated_view_mode_switches_keep_the_heading_at_the_top(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    // Same fixture as `outline_jump_then_view_mode_switch_keeps_the_heading_at_the_top`:
    // long bodies under each heading so the jump parks a heading far down the
    // document near the top of the viewport.
    let mut markdown = String::new();
    for section in 0..12 {
        markdown.push_str(&format!("## Section {section}\n\n"));
        for line in 0..25 {
            markdown.push_str(&format!("body line {line} of section {section}\n\n"));
        }
    }
    let (editor, cx) = cx.add_window_view({
        let markdown = markdown.clone();
        move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    let heading_line = markdown
        .lines()
        .position(|line| line.starts_with("## Section 9"))
        .expect("fixture heading");
    let heading_source_start: usize = markdown
        .split_inclusive('\n')
        .take(heading_line)
        .map(str::len)
        .sum();

    // Screen-space distance from the viewport top to the chosen heading, in
    // each mode's own layout. The heading must stay put across EVERY switch.
    let heading_distance_from_top_rendered = |editor: &Editor, cx: &gpui::App| -> f32 {
        let heading_entity = editor
            .build_source_target_mappings(cx)
            .into_iter()
            .find(|mapping| mapping.full_source_range.start == heading_source_start)
            .map(|mapping| mapping.entity)
            .expect("heading block");
        let bounds = heading_entity
            .read(cx)
            .last_bounds
            .expect("heading block mounted");
        f32::from(bounds.top() - editor.scroll_handle.bounds().top())
    };
    let heading_distance_from_top_source = |editor: &Editor, cx: &gpui::App| -> f32 {
        let block = editor
            .document
            .first_root()
            .expect("source block")
            .read(cx);
        let bounds = block.last_bounds.expect("source block mounted");
        let lines = block.last_layout.as_ref().expect("source layout");
        let line_top = lines
            .iter()
            .take(heading_line)
            .fold(gpui::px(0.0), |height, line| {
                height + line.size(block.last_line_height).height
            });
        f32::from(bounds.top() + line_top - editor.scroll_handle.bounds().top())
    };
    let viewport_height = |editor: &Editor| f32::from(editor.scroll_handle.bounds().size.height);
    let assert_near_top = |distance: f32, viewport_height: f32, context: &str| {
        assert!(
            distance >= 0.0 && distance < viewport_height * 0.25,
            "{context}: heading sat {distance}px below the viewport top \
             (viewport {viewport_height}px)"
        );
    };

    editor.update(cx, |editor, cx| {
        assert!(editor.jump_to_outline_heading(heading_line, cx));
    });
    for _ in 0..8 {
        redraw(cx);
    }
    let after_jump = editor.update(cx, |editor, cx| {
        let distance = heading_distance_from_top_rendered(&*editor, cx);
        assert_near_top(distance, viewport_height(&*editor), "after jump");
        distance
    });

    // Toggle back and forth several times. Every restore must get a fresh
    // convergence budget: `pending_viewport_restore_passes` is only reset in
    // `from_markdown`, so once it reaches 4, later restores force-settle after
    // a single pass and the estimated heights of the blocks above the target
    // leave the heading far from the top (the Source->Rendered return trip).
    let mut expected = ViewMode::Source;
    for switch in 1..=6 {
        editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
        for _ in 0..10 {
            redraw(cx);
        }
        let context = format!("switch {switch}");
        if expected == ViewMode::Source {
            editor.update(cx, |editor, cx| {
                assert!(matches!(editor.view_mode, ViewMode::Source));
                let distance = heading_distance_from_top_source(&*editor, cx);
                assert_near_top(distance, viewport_height(&*editor), &context);
            });
        } else {
            editor.update(cx, |editor, cx| {
                assert!(matches!(editor.view_mode, ViewMode::Rendered));
                let distance = heading_distance_from_top_rendered(&*editor, cx);
                assert_near_top(distance, viewport_height(&*editor), &context);
            });
        }
        expected = match expected {
            ViewMode::Source => ViewMode::Rendered,
            ViewMode::Rendered => ViewMode::Source,
        };
    }
    let _ = after_jump;
}

#[gpui::test]
async fn view_mode_switch_at_top_does_not_move_the_viewport(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = (0..150)
        .map(|index| format!("paragraph number {index}\n"))
        .collect::<Vec<_>>()
        .join("\n");
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None));
    for _ in 0..3 {
        redraw(cx);
    }

    let offset_before = editor.update(cx, |editor, cx| {
        assert_eq!(editor.top_of_viewport_source_offset(cx), 0);
        editor.scroll_handle.offset().y
    });
    assert!(
        f32::from(offset_before).abs() < 1.0,
        "test starts at the very top, got {offset_before:?}"
    );

    for view_mode in [ViewMode::Source, ViewMode::Rendered] {
        editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
        for _ in 0..8 {
            redraw(cx);
        }
        editor.update(cx, |editor, cx| {
            assert!(
                editor.view_mode == view_mode,
                "unexpected view mode after the switch"
            );
            let offset = editor.scroll_handle.offset().y;
            assert!(
                f32::from(offset).abs() < 0.5,
                "a switch at the document top must not move the viewport, got {offset:?}"
            );
            assert_eq!(
                editor.top_of_viewport_source_offset(cx),
                0,
                "the document head must stay at the top of the viewport"
            );
        });
    }
}

#[gpui::test]
async fn find_shortcut_reveals_replace_row_via_replace_action(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, "alpha one".to_string(), None));
    redraw(cx);

    editor.update_in(cx, |editor, window, cx| {
        editor.on_find(&Find, window, cx);
    });
    editor.update(cx, |editor, _cx| {
        let search = editor.search_bar.as_ref().expect("search bar open");
        // Find alone must not force the replace row open; the persisted
        // preference is allowed to keep it visible.
        assert_eq!(
            search.show_replace_row,
            load_search_preferences().show_replace_row,
            "Find should not reveal the replace row on its own"
        );
        assert_eq!(search.focused_field, SearchField::Query);
    });

    editor.update_in(cx, |editor, window, cx| {
        editor.on_replace(&Replace, window, cx);
    });
    redraw(cx);

    editor.update(cx, |editor, _cx| {
        let search = editor.search_bar.as_ref().expect("search bar open");
        assert!(
            search.show_replace_row,
            "Replace must reveal the replace row"
        );
        assert_eq!(search.focused_field, SearchField::Replacement);
    });
}

#[gpui::test]
async fn escape_closes_bar_and_restores_previous_block_focus(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = ["alpha one", "", "alpha two"].join("\n");
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    redraw(cx);

    // Give a real block the caret first: closing the bar has to hand focus back
    // to whatever owned it before the bar opened.
    let first_block_id = focus_first_block(cx, &editor);

    editor.update_in(cx, |editor, window, cx| {
        editor.on_find(&Find, window, cx);
    });
    redraw(cx);
    editor.update(cx, |editor, _cx| {
        assert!(editor.search_bar.is_some(), "Find should open the bar");
    });

    let event = KeyDownEvent {
        keystroke: Keystroke::parse("escape").expect("valid escape keystroke"),
        is_held: false,
        prefer_character_input: false,
    };
    editor.update_in(cx, |editor, window, cx| {
        editor.on_search_query_key_down(&event, window, cx);
    });
    for _ in 0..2 {
        redraw(cx);
    }

    editor.update_in(cx, |editor, window, cx| {
        assert!(editor.search_bar.is_none(), "Escape should close the bar");
        assert_eq!(editor.active_entity_id, Some(first_block_id));
        let block = editor
            .focusable_entity_by_id(first_block_id)
            .expect("first block still mounted");
        assert!(
            block.read(cx).focus_handle.is_focused(window),
            "Escape should return focus to the block that owned it"
        );
    });
}

#[gpui::test]
async fn escape_from_replace_field_restores_focus_too(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = ["alpha one", "", "alpha two"].join("\n");
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    redraw(cx);

    let first_block_id = focus_first_block(cx, &editor);

    editor.update_in(cx, |editor, window, cx| {
        editor.on_replace(&Replace, window, cx);
        assert_eq!(
            editor
                .search_bar
                .as_ref()
                .expect("search bar open")
                .focused_field,
            SearchField::Replacement,
            "Replace should focus the replacement field"
        );
    });
    redraw(cx);

    let event = KeyDownEvent {
        keystroke: Keystroke::parse("escape").expect("valid escape keystroke"),
        is_held: false,
        prefer_character_input: false,
    };
    editor.update_in(cx, |editor, window, cx| {
        editor.on_search_query_key_down(&event, window, cx);
    });
    for _ in 0..2 {
        redraw(cx);
    }

    editor.update_in(cx, |editor, window, cx| {
        assert!(editor.search_bar.is_none(), "Escape should close the bar");
        assert_eq!(editor.active_entity_id, Some(first_block_id));
        let block = editor
            .focusable_entity_by_id(first_block_id)
            .expect("first block still mounted");
        assert!(
            block.read(cx).focus_handle.is_focused(window),
            "Escape from the replace field should return focus to the block"
        );
    });
}

#[gpui::test]
async fn unsaved_changes_dialog_owns_focus_and_escape_cancels(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = ["alpha one", "", "alpha two"].join("\n");
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    let window_handle = activate_visual_window(cx);
    redraw(cx);

    // Give a real block the caret first: dismissing the dialog has to hand
    // focus back to whatever owned it before the dialog opened.
    let first_block_id = focus_first_block(cx, &editor);

    editor.update(cx, |editor, cx| editor.mark_dirty(cx));

    // Route through the real quit walk so the dialog opens with the same
    // paused-quit state a physical Cmd-Q produces.
    cx.cx.update(|cx| crate::app_menu::dispatch_menu_action(&QuitApplication, cx));
    cx.run_until_parked();
    redraw(cx);

    editor.update_in(cx, |editor, window, _cx| {
        assert!(editor.show_unsaved_changes_dialog);
        assert!(
            editor.unsaved_changes_focus_handle.is_focused(window),
            "the dialog should own focus while it is visible"
        );
    });

    // A non-Escape key must not cancel the dialog.
    let other = KeyDownEvent {
        keystroke: Keystroke::parse("a").expect("valid keystroke"),
        is_held: false,
        prefer_character_input: false,
    };
    editor.update_in(cx, |editor, window, cx| {
        editor.on_unsaved_changes_dialog_key_down(&other, window, cx);
        assert!(
            editor.show_unsaved_changes_dialog,
            "non-Escape keys should leave the dialog open"
        );
    });

    // A physical Escape must cancel the dialog through the real dispatch
    // path. The global Escape binding resolves to DismissTransientUi, whose
    // editor handler cancels the close flow when the dialog is visible.
    cx.dispatch_keystroke(window_handle, Keystroke::parse("escape").unwrap());
    redraw(cx);

    editor.update_in(cx, |editor, _window, _cx| {
        assert!(
            !editor.show_unsaved_changes_dialog,
            "Escape should cancel the close dialog"
        );
    });
    assert!(
        cx.cx
            .update(|cx| crate::app_menu::pending_quit_prompt_window(cx))
            .is_none(),
        "cancelling should release the paused quit flow"
    );
    assert_eq!(cx.cx.windows().len(), 1, "cancelling should not close the window");

    editor.update_in(cx, |editor, window, cx| {
        assert_eq!(editor.active_entity_id, Some(first_block_id));
        let block = editor
            .focusable_entity_by_id(first_block_id)
            .expect("first block still mounted");
        assert!(
            block.read(cx).focus_handle.is_focused(window),
            "Escape should return focus to the block that owned it"
        );
    });
}

#[gpui::test]
async fn search_field_cursor_edits_and_navigates(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = "hello world";
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown.to_string(), None));
    redraw(cx);

    let press = |key: &str| KeyDownEvent {
        keystroke: Keystroke::parse(key).expect("valid keystroke"),
        is_held: false,
        prefer_character_input: false,
    };

    editor.update_in(cx, |editor, window, cx| {
        editor.on_find(&Find, window, cx);
        // Make the starting state deterministic regardless of the saved
        // show_replace_row preference (tests read the real config).
        let search = editor.search_bar.as_mut().expect("search bar open");
        search.focused_field = SearchField::Query;
        search.query.clear();
        search.query_cursor = 0;
        search.replacement.clear();
        search.replacement_cursor = 0;

        // Type "abc" at the caret (end of the empty query).
        for key in ["a->a", "b->b", "c->c"] {
            editor.on_search_query_key_down(&press(key), window, cx);
        }
        let search = editor.search_bar.as_ref().unwrap();
        assert_eq!(search.query, "abc");
        assert_eq!(search.query_cursor, 3);

        // home, right, then delete removes the grapheme to the right of the caret.
        editor.on_search_query_key_down(&press("home"), window, cx);
        editor.on_search_query_key_down(&press("right"), window, cx);
        editor.on_search_query_key_down(&press("delete"), window, cx);
        let search = editor.search_bar.as_ref().unwrap();
        assert_eq!(search.query, "ac");
        assert_eq!(search.query_cursor, 1);

        // backspace removes the grapheme to the left of the caret.
        editor.on_search_query_key_down(&press("backspace"), window, cx);
        let search = editor.search_bar.as_ref().unwrap();
        assert_eq!(search.query, "c");
        assert_eq!(search.query_cursor, 0);

        // Type "z" at the caret (start of the field).
        editor.on_search_query_key_down(&press("z->z"), window, cx);
        let search = editor.search_bar.as_ref().unwrap();
        assert_eq!(search.query, "zc");
        assert_eq!(search.query_cursor, 1);

        // Word jumps: alt-right to the end of the word, alt-left to its start.
        editor.on_search_query_key_down(&press("alt-right"), window, cx);
        let search = editor.search_bar.as_ref().unwrap();
        assert_eq!(search.query_cursor, 2);
        editor.on_search_query_key_down(&press("alt-left"), window, cx);
        let search = editor.search_bar.as_ref().unwrap();
        assert_eq!(search.query_cursor, 0);

        // end and home.
        editor.on_search_query_key_down(&press("end"), window, cx);
        let search = editor.search_bar.as_ref().unwrap();
        assert_eq!(search.query_cursor, 2);
        editor.on_search_query_key_down(&press("home"), window, cx);
        let search = editor.search_bar.as_ref().unwrap();
        assert_eq!(search.query_cursor, 0);

        // The replacement field tracks its own cursor.
        let search = editor.search_bar.as_mut().unwrap();
        search.focused_field = SearchField::Replacement;
        editor.on_search_query_key_down(&press("r->r"), window, cx);
        editor.on_search_query_key_down(&press("r->r"), window, cx);
        let search = editor.search_bar.as_ref().unwrap();
        assert_eq!(search.replacement, "rr");
        assert_eq!(search.replacement_cursor, 2);
    });
}

#[gpui::test]
async fn enter_in_query_steps_matches_without_moving_focus(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = ["alpha one", "", "alpha two", "", "alpha three"].join("\n");
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    redraw(cx);

    let visible = editor.update(cx, |editor, _cx| editor.document.visible_blocks().to_vec());
    let origin_block_id = focus_first_block(cx, &editor);

    editor.update_in(cx, |editor, window, cx| {
        editor.on_find(&Find, window, cx);
        editor.search_bar.as_mut().expect("search bar open").query = "alpha".to_string();
        editor.recompute_search_matches(cx);
        assert!(
            editor
                .search_bar
                .as_ref()
                .expect("search bar open")
                .focus_handle
                .is_focused(window),
            "opening the bar focuses the query field"
        );
    });
    redraw(cx);

    let event = KeyDownEvent {
        keystroke: Keystroke::parse("enter").expect("valid enter keystroke"),
        is_held: false,
        prefer_character_input: false,
    };

    // Each Enter steps to the next match (wrapping at the end) while the query
    // field keeps the keyboard, so the next Enter steps again instead of
    // typing into a block.
    for expected in [0usize, 1, 2, 0] {
        editor.update_in(cx, |editor, window, cx| {
            editor.on_search_query_key_down(&event, window, cx);
            assert_eq!(
                editor
                    .search_bar
                    .as_ref()
                    .expect("bar stays open")
                    .active_index,
                Some(expected)
            );
            assert!(
                editor
                    .search_bar
                    .as_ref()
                    .expect("bar stays open")
                    .focus_handle
                    .is_focused(window),
                "Enter must leave keyboard focus in the search field"
            );
            assert_eq!(
                editor.active_entity_id,
                Some(origin_block_id),
                "stepping must not steal the editor's active block"
            );
        });
        redraw(cx);
        editor.update(cx, |editor, cx| {
            let found =
                editor.search_bar.as_ref().expect("bar stays open").matches[expected].clone();
            assert_eq!(found.entity_id, visible[expected].entity.entity_id());
            let block = visible[expected].entity.read(cx);
            assert_eq!(block.selected_range, 0..5);
            assert_eq!(block.search_active_highlight, Some(0..5));
        });
    }
}

/// Regression test: in source mode a click on the query or replace field used
/// to let the mouse-down fall through to the source text block underneath, which
/// stole keyboard focus (so the next keystroke landed in the document instead of
/// the field). The field must now swallow the mouse-down and keep focus in the
/// bar.
#[gpui::test]
async fn clicking_a_search_field_keeps_focus_in_the_bar(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = ["alpha one", "", "alpha two", "", "alpha three"].join("\n");
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    redraw(cx);

    // Give the first block keyboard focus so a stray mouse-down would have a
    // real focus to steal, and switch to source mode where the single source
    // text block sits directly under the bar and can steal focus.
    focus_first_block(cx, &editor);
    editor.update_in(cx, |editor, _window, cx| {
        editor.toggle_view_mode(cx);
    });
    redraw(cx);

    // Open the search bar; it takes keyboard focus on open.
    editor.update_in(cx, |editor, window, cx| {
        editor.on_find(&Find, window, cx);
    });
    redraw(cx);

    // The query field must be laid out so we can find its on-screen bounds.
    let bounds = cx
        .debug_bounds("search-query-field")
        .expect("query field should be rendered with a debug selector");
    let center = Point {
        x: bounds.origin.x + bounds.size.width / 2.0,
        y: bounds.origin.y + bounds.size.height / 2.0,
    };

    // Click the middle of the query field. The mouse-down must be swallowed by
    // the field so it never reaches the source text block underneath.
    cx.simulate_click(center, Modifiers::default());
    redraw(cx);

    // Focus must remain in the search bar, not the block underneath, and the
    // click must land in the query field.
    editor.update_in(cx, |editor, window, _cx| {
        let search = editor.search_bar.as_ref().expect("search bar open");
        assert!(
            search.focus_handle.is_focused(window),
            "clicking the query field must keep keyboard focus in the search bar"
        );
        assert_eq!(
            search.focused_field,
            SearchField::Query,
            "the click must land in the query field"
        );
    });
}

#[gpui::test]
async fn scroll_recheck_budget_is_enforced(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(
            cx,
            (0..1000)
                .map(|i| format!("line {}", i))
                .collect::<Vec<_>>()
                .join("\n"),
            None,
        )
    });

    cx.update(|_window, cx| {
        editor.update(cx, |editor, _cx| {
            // Bounds resolve immediately in headless tests, so the budget logic is
            // exercised directly on the helper instead of via a live retry loop.
            assert!(super::render::MAX_SCROLL_RECHECK_ATTEMPTS > 0);
            editor.scroll_recheck_attempts = 0;

            for attempt in 1..=super::render::MAX_SCROLL_RECHECK_ATTEMPTS {
                assert!(editor.consume_scroll_recheck_attempt());
                assert_eq!(editor.scroll_recheck_attempts, attempt);
            }

            // Budget spent: the next call refuses and resets the counter.
            assert!(!editor.consume_scroll_recheck_attempt());
            assert_eq!(editor.scroll_recheck_attempts, 0);

            // A fresh request starts with a full budget again.
            assert!(editor.consume_scroll_recheck_attempt());
            assert_eq!(editor.scroll_recheck_attempts, 1);
        });
    });
}

#[gpui::test]
async fn content_fingerprint_cached_matches_uncached_and_reuses(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "alpha\n\nbeta".to_string(), None)
    });

    let (uncached, first, first_cached, second) = editor.update(cx, |editor, cx| {
        let uncached = editor.document.content_fingerprint(cx);
        let first = editor.content_fingerprint_cached(cx);
        let first_cached = editor.cached_content_fingerprint;
        let second = editor.content_fingerprint_cached(cx);
        (uncached, first, first_cached, second)
    });

    assert_eq!(first, uncached, "cached fingerprint must match the uncached walk");
    assert_eq!(second, first, "second call should reuse the memoized hash");
    assert_eq!(
        first_cached,
        Some((editor.read_with(cx, |editor, _cx| editor.document_revision), uncached)),
        "cache should record the revision it was built for"
    );
}

#[gpui::test]
async fn document_revision_bumps_on_edit_and_invalidates_cache(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "alpha".to_string(), None)
    });

    let (revision_before, fingerprint_before, words_before) = editor.update(cx, |editor, cx| {
        let fingerprint = editor.content_fingerprint_cached(cx);
        let words = editor.status_bar_metrics(cx).1;
        (editor.document_revision, fingerprint, words)
    });
    assert_eq!(words_before, 1);

    cx.simulate_input("beta gamma");
    redraw(cx);

    let (revision_after, fingerprint_after, cached_revision, words_after) =
        editor.update(cx, |editor, cx| {
            let fingerprint = editor.content_fingerprint_cached(cx);
            let words = editor.status_bar_metrics(cx).1;
            (
                editor.document_revision,
                fingerprint,
                editor.cached_content_fingerprint.map(|(rev, _)| rev),
                words,
            )
        });

    assert!(revision_after > revision_before, "editing must bump the revision");
    assert_eq!(cached_revision, Some(revision_after), "fingerprint cache must be re-keyed");
    assert_ne!(fingerprint_after, fingerprint_before, "edited document must hash differently");
    let text_after = editor.read_with(cx, |editor, cx| editor.document.markdown_text(cx));
    assert_ne!(text_after, "alpha", "the edit must actually change the document text");
    assert_eq!(words_after, 2, "cached word count must refresh after the edit");
    assert_ne!(words_after, words_before, "an edit that adds words must change the cached count");
    assert_eq!(words_after, count_words(&text_after), "cached count must match the live document text");
}

#[gpui::test]
async fn status_bar_metrics_cache_hits_until_selection_changes(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "alpha beta\n\ngamma delta".to_string(), None)
    });

    let (first, first_key, second, second_key, revision) = editor.update(cx, |editor, cx| {
        let first = editor.status_bar_metrics(cx);
        let first_key = editor
            .status_bar_cache
            .as_ref()
            .map(|cache| (cache.revision, cache.range_start, cache.range_end, cache.reversed));
        let second = editor.status_bar_metrics(cx);
        let second_key = editor
            .status_bar_cache
            .as_ref()
            .map(|cache| (cache.revision, cache.range_start, cache.range_end, cache.reversed));
        (first, first_key, second, second_key, editor.document_revision)
    });

    assert_eq!(first, second, "unchanged revision and selection must reuse memoized values");
    assert_eq!(first_key, second_key);
    assert_eq!(first_key.map(|key| key.0), Some(revision));
    assert_eq!(first.1, 4, "total word count comes from the whole document");

    editor.update(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.clone();
        block.update(cx, |block, _cx| {
            block.selected_range = 2..2;
        });
        cx.notify();
    });
    redraw(cx);

    let (third, third_key, revision_after) = editor.update(cx, |editor, cx| {
        let third = editor.status_bar_metrics(cx);
        let third_key = editor
            .status_bar_cache
            .as_ref()
            .map(|cache| (cache.revision, cache.range_start, cache.range_end, cache.reversed));
        (third, third_key, editor.document_revision)
    });

    assert_eq!(revision_after, revision, "moving the caret must not bump the document revision");
    assert_ne!(third_key, first_key, "a moved caret must re-key the status bar cache");
    assert_ne!(third, first, "cursor position must refresh after the caret moves");
    assert_eq!(third.1, first.1, "total word count must survive a caret move");
}

#[gpui::test]
async fn status_bar_metrics_never_slices_inside_multibyte_chars(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = concat!(
        "# **Bold heading** with é, — and 🎉\n",
        "\n",
        "| **Col** | Café |\n",
        "| --- | --- |\n",
        "| *it* | naïve — ok |\n",
        "\n",
        "Trailing **paragraph** with *emphasis*, é, — and 🚀.\n",
    );
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, markdown.to_string(), None)
    });

    let block_count = editor.read_with(cx, |editor, _cx| editor.document.visible_blocks().len());
    assert!(
        block_count >= 3,
        "fixture must yield heading, table, and paragraph blocks"
    );

    for block_index in 0..block_count {
        let (entity, display_len) = editor.update(cx, |editor, _cx| {
            let entity = editor.document.visible_blocks()[block_index].entity.clone();
            let len = entity.read(_cx).display_text().len();
            (entity, len)
        });
        for offset in 0..=display_len {
            let (line, col) = editor.update(cx, |editor, cx| {
                entity.update(cx, |block, _cx| {
                    block.selected_range = offset..offset;
                });
                editor.active_entity_id = Some(entity.entity_id());
                cx.notify();
                let ((line, col), _, _) = editor.status_bar_metrics(cx);
                (line, col)
            });
            assert!(
                line > 0,
                "line must stay 1-based in block {block_index} at byte offset {offset}"
            );
            assert!(
                col > 0,
                "column must stay 1-based in block {block_index} at byte offset {offset}"
            );
        }
    }
}

/// Regression for the release-build SIGABRT seen when holding Shift+Down until
/// the selection reached the last row of a heterogeneous tail (paragraph ->
/// fenced code block -> native table) on a document with multi-byte
/// characters. The status bar slices `raw_source_text` (a display-text
/// reconstruction) with a canonical selection offset; when display and
/// canonical byte lengths disagree the raw slice landed inside a multi-byte
/// character and panicked. Walking down and back up must keep every
/// status-bar recomputation boundary-safe.
#[gpui::test]
async fn shift_down_walk_multibyte_heterogeneous_tail_stays_sane(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = concat!(
        "première paragraph with é, — and 🎉\n",
        "\n",
        "```rust\n",
        "let café = \"naïve — ok 🚀\";\n",
        "```\n",
        "\n",
        "| tête | café |\n",
        "| --- | --- |\n",
        "| naïve | 🚀 |\n",
    )
    .to_string();
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, markdown, None)
    });
    redraw(cx);
    redraw(cx);
    redraw(cx);

    let first_block_id = editor.read_with(cx, |editor, _| {
        editor
            .document
            .visible_blocks()
            .first()
            .map(|v| v.entity.entity_id())
    });
    let first_block_id = first_block_id.expect("fixture must have visible blocks");
    editor.update(cx, |editor, cx| {
        editor.focus_block(first_block_id);
        let block = editor.document.block_entity_by_id(first_block_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    // Walk the caret with held Shift+Down, recomputing the status bar at every
    // step the way the app's caret-blink re-render does.
    for step in 0..40 {
        cx.simulate_keystrokes("shift-down");
        redraw(cx);
        let (line, col) = editor.update(cx, |editor, cx| {
            let ((line, col), _, _) = editor.status_bar_metrics(cx);
            (line, col)
        });
        assert!(line > 0, "line must stay 1-based at down-step {step}");
        assert!(col > 0, "column must stay 1-based at down-step {step}");
    }

    // Then walk back with held Shift+Up until the caret is home again.
    for step in 0..80 {
        cx.simulate_keystrokes("shift-up");
        redraw(cx);
        let (line, col) = editor.update(cx, |editor, cx| {
            let ((line, col), _, _) = editor.status_bar_metrics(cx);
            (line, col)
        });
        assert!(line > 0, "line must stay 1-based at up-step {step}");
        assert!(col > 0, "column must stay 1-based at up-step {step}");
    }

    editor.read_with(cx, |editor, cx| {
        assert!(
            !editor.document.visible_blocks().is_empty(),
            "the walk must not destroy the document view"
        );
        assert_eq!(
            editor.active_entity_id,
            Some(first_block_id),
            "the up-walk must return the active entity to the first block"
        );
        let range = editor
            .document
            .block_entity_by_id(first_block_id)
            .expect("first block still exists")
            .read(cx)
            .selected_range
            .clone();
        assert_eq!(range, 0..0, "the up-walk must collapse the selection back at the start");
        assert!(
            editor.cross_block_selection.is_none(),
            "cross-block selection must clear after walking back to the anchor"
        );
    });
}

#[gpui::test]
async fn view_mode_round_trip_keeps_measured_row_footprints(cx: &mut TestAppContext) {
    init_editor_test_app(cx);

    let lines: Vec<String> = (0..60).map(|index| format!("diagram line {index}")).collect();
    let mut markdown = format!("## Above\n\n{}\n\n", lines.join("  \n")); // hard line breaks => ONE tall paragraph block
    for index in 0..40 { markdown.push_str(&format!("Paragraph below {index}.\n\n")); }
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));

    // The reader's caret sits below the diagram, which is what makes the round
    // trip need the carried footprints: the scroll target is deep in the column.
    editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        let target = visible[visible.len() - 1].entity.clone();
        target.update(cx, |block, _cx| block.selected_range = 1..1);
        editor.active_entity_id = Some(target.entity_id());
    });

    // Redraw a few times to get things settled
    for _ in 0..4 { redraw(cx); }

    // Scroll well past the tall row so it sits above the viewport.
    for _ in 0..6 {
        editor.update(cx, |editor, _cx| {
            let max = editor.scroll_handle.max_offset().y;
            editor
                .scroll_handle
                .set_offset(gpui::point(gpui::px(0.0), -(max * 0.95)));
        });
        redraw(cx);
        redraw(cx);
    }

    // Snapshot the pre-toggle state
    let (before_start, tall_stride_before, max_scroll_before) = editor.read_with(cx, |editor, cx| {
        let run = editor.prev_mounted_run.expect("run after scrolling past the tall row");
        let tall_id = editor.document.visible_blocks()[1].entity.entity_id();
        (
            run.row_start,
            editor.row_stride_cache.get(&tall_id).copied(),
            editor.scroll_handle.max_offset().y,
        )
    });
    assert!(tall_stride_before.is_some_and(|stride| stride > 200.0), "the tall row must be cached with its real height, got {tall_stride_before:?}");
    assert!(before_start >= 2, "the tall row must be above the viewport, run started at {before_start}");

    // Toggle twice and redraw
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    redraw(cx);
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..4 { redraw(cx); }

    // Assert the reader's position and the measurement survived
    let (tall_stride_after, max_scroll_after, after_start) = editor.read_with(cx, |editor, _cx| {
        let tall_id = editor.document.visible_blocks()[1].entity.entity_id();
        (
            editor.row_stride_cache.get(&tall_id).copied(),
            editor.scroll_handle.max_offset().y,
            editor.prev_mounted_run.map(|run| run.row_start),
        )
    });
    assert!(
        tall_stride_after.is_some_and(|stride| stride > 200.0),
        "the tall row's measured footprint must survive the round trip, was {tall_stride_before:?} now {tall_stride_after:?}"
    );
    assert!(
        max_scroll_after >= max_scroll_before * 0.95,
        "the document must not collapse to minimum-height estimates after the round trip; max scroll was {max_scroll_before} now {max_scroll_after}"
    );
    assert!(
        after_start.is_some_and(|start| start + 2 >= before_start),
        "the reader must stay below the diagram across the round trip; run started at {before_start}, came back at {after_start:?}"
    );
}

/// Hard-line start offsets for the vertical selection tests, mirroring how
/// `hard_line_ranges` splits a block's display text.
fn vertical_selection_line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    for (index, _) in text.match_indices('\n') {
        starts.push(index + 1);
    }
    starts
}

#[gpui::test]
async fn shift_down_steps_head_through_intra_block_rows(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(
            cx,
            "alpha\n\n```\nl1\nl2\nl3\n```\n\nbeta".to_string(),
            None,
        )
    });

    let (alpha_id, code_id, beta_id) = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert!(blocks.len() >= 3, "the fixture must render three blocks");
        (
            blocks[0].entity.entity_id(),
            blocks[1].entity.entity_id(),
            blocks[2].entity.entity_id(),
        )
    });

    let line_starts = editor.read_with(cx, |editor, _| {
        let block = editor.document.block_entity_by_id(code_id).unwrap();
        block.read_with(cx, |block, _| vertical_selection_line_starts(block.display_text()))
    });
    assert!(
        line_starts.len() >= 3,
        "the code block must render at least three rows, got {line_starts:?}"
    );

    editor.update(cx, |editor, cx| {
        editor.focus_block(alpha_id);
        let block = editor.document.block_entity_by_id(alpha_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    // alpha is single-line, so the first press hops straight onto the code
    // block's first row with no intermediate step.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);

    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("the first Shift+Down must hop into the code block");
    assert_eq!(cross.anchor.entity_id, alpha_id);
    assert_eq!(
        cross.anchor.offset, 0,
        "the anchor must stay where the selection started"
    );
    assert_eq!(
        cross.focus.entity_id, code_id,
        "the hop must land inside the code block"
    );
    assert_eq!(
        cross.focus.offset,
        line_starts[0],
        "the hop must land on the code block's first row"
    );

    // Every further press must step the head one visual row inside the block
    // while the anchor stays put and the head strictly increases.
    let mut head = cross.focus.offset;
    for index in 1..line_starts.len() {
        cx.simulate_keystrokes("shift-down");
        redraw(cx);
        let cross = editor
            .read_with(cx, |editor, _| editor.cross_block_selection)
            .expect("the cross-block selection must survive every press");
        assert_eq!(cross.anchor.entity_id, alpha_id, "the anchor must never move");
        assert_eq!(cross.anchor.offset, 0, "the anchor must never move");
        assert_eq!(
            cross.focus.entity_id, code_id,
            "press {index} must stay inside the code block"
        );
        assert_eq!(
            cross.focus.offset, line_starts[index],
            "press {index} must land on the next visual row, lines {line_starts:?}"
        );
        assert!(
            cross.focus.offset > head,
            "the head must strictly increase across presses"
        );
        head = cross.focus.offset;
    }

    // The press after the last row must hop into beta instead of stalling, and
    // it must land on beta's first row rather than past it.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("the leaving press must keep the cross-block selection");
    assert_eq!(cross.anchor.entity_id, alpha_id, "the anchor must never move");
    assert_eq!(cross.anchor.offset, 0, "the anchor must never move");
    assert_eq!(
        cross.focus.entity_id, beta_id,
        "the press after the last row must hop into beta"
    );
    assert_eq!(
        cross.focus.offset, 0,
        "the leaving hop must land on beta's first row, not past it"
    );

    let block =
        editor.read_with(cx, |editor, _| editor.document.block_entity_by_id(code_id).unwrap());
    let caret = block.read_with(cx, |block, _| block.cursor_offset());
    assert_eq!(
        caret,
        line_starts[line_starts.len() - 1],
        "the code block caret must ride the last stepped row"
    );
}

#[gpui::test]
async fn shift_up_steps_head_through_intra_block_rows(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(
            cx,
            "alpha\n\n```\nl1\nl2\nl3\n```\n\nbeta".to_string(),
            None,
        )
    });

    let (alpha_id, code_id, beta_id) = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert!(blocks.len() >= 3, "the fixture must render three blocks");
        (
            blocks[0].entity.entity_id(),
            blocks[1].entity.entity_id(),
            blocks[2].entity.entity_id(),
        )
    });

    let line_starts = editor.read_with(cx, |editor, _| {
        let block = editor.document.block_entity_by_id(code_id).unwrap();
        block.read_with(cx, |block, _| vertical_selection_line_starts(block.display_text()))
    });
    assert!(
        line_starts.len() >= 3,
        "the code block must render at least three rows, got {line_starts:?}"
    );

    editor.update(cx, |editor, cx| {
        editor.focus_block(beta_id);
        let block = editor.document.block_entity_by_id(beta_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    // beta is single-line, so the first press hops onto the code block's last
    // row with no intermediate step.
    cx.simulate_keystrokes("shift-up");
    redraw(cx);

    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("the first Shift+Up must hop into the code block");
    assert_eq!(cross.anchor.entity_id, beta_id);
    assert_eq!(
        cross.anchor.offset, 0,
        "the anchor must stay where the selection started"
    );
    assert_eq!(
        cross.focus.entity_id, code_id,
        "the hop must land inside the code block"
    );
    assert_eq!(
        cross.focus.offset,
        line_starts[line_starts.len() - 1],
        "the upward hop must land on the code block's last row"
    );

    // Every further press must step the head one visual row up inside the block
    // while the anchor stays put and the head strictly decreases.
    let mut head = cross.focus.offset;
    for index in (0..line_starts.len() - 1).rev() {
        cx.simulate_keystrokes("shift-up");
        redraw(cx);
        let cross = editor
            .read_with(cx, |editor, _| editor.cross_block_selection)
            .expect("the cross-block selection must survive every press");
        assert_eq!(cross.anchor.entity_id, beta_id, "the anchor must never move");
        assert_eq!(cross.anchor.offset, 0, "the anchor must never move");
        assert_eq!(
            cross.focus.entity_id, code_id,
            "the press must stay inside the code block while rows remain above"
        );
        assert_eq!(
            cross.focus.offset, line_starts[index],
            "the press must land on the next visual row up, lines {line_starts:?}"
        );
        assert!(
            cross.focus.offset < head,
            "the head must strictly decrease across presses"
        );
        head = cross.focus.offset;
    }

    // The press past the first row must hop into alpha instead of stalling.
    cx.simulate_keystrokes("shift-up");
    redraw(cx);
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("the leaving press must keep the cross-block selection");
    assert_eq!(cross.anchor.entity_id, beta_id, "the anchor must never move");
    assert_eq!(cross.anchor.offset, 0, "the anchor must never move");
    assert_eq!(
        cross.focus.entity_id, alpha_id,
        "the press past the first row must hop into alpha"
    );
    assert_eq!(
        cross.focus.offset, 0,
        "the leaving hop must land on alpha's only row"
    );

    let block =
        editor.read_with(cx, |editor, _| editor.document.block_entity_by_id(code_id).unwrap());
    let caret = block.read_with(cx, |block, _| block.cursor_offset());
    assert_eq!(
        caret,
        line_starts[0],
        "the code block caret must ride the first stepped row"
    );
}

#[gpui::test]
async fn shift_vertical_single_line_block_has_no_intra_step(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "alpha\n\nbeta".to_string(), None)
    });

    let (alpha_id, beta_id) = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert!(blocks.len() == 2, "the fixture must render exactly two blocks");
        (
            blocks[0].entity.entity_id(),
            blocks[1].entity.entity_id(),
        )
    });

    editor.update(cx, |editor, cx| {
        editor.focus_block(alpha_id);
        let block = editor.document.block_entity_by_id(alpha_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    // Single-line blocks have no second visual row, so the intra-block head
    // step must never fire: one press each way hops straight across with no
    // intermediate stop, at the same offsets as before the fix.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);

    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("one Shift+Down must hop from alpha to beta");
    assert_eq!(cross.anchor.entity_id, alpha_id);
    assert_eq!(cross.anchor.offset, 0);
    assert_eq!(
        cross.focus.entity_id, beta_id,
        "the downward hop must not stall inside the single-line block"
    );
    assert_eq!(
        cross.focus.offset, 0,
        "the hop must land on beta's only row"
    );

    cx.simulate_keystrokes("shift-up");
    redraw(cx);

    // The upward hop returns the head to the anchor in a single press, and
    // with head and anchor coincident the cross-block selection collapses.
    let cross = editor.read_with(cx, |editor, _| editor.cross_block_selection);
    assert!(
        cross.is_none(),
        "one Shift+Up must return the head to the anchor, collapsing the selection, got {cross:?}"
    );
    let block =
        editor.read_with(cx, |editor, _| editor.document.block_entity_by_id(alpha_id).unwrap());
    let caret = block.read_with(cx, |block, _| block.cursor_offset());
    assert_eq!(
        caret, 0,
        "the single upward press must land the head on alpha's only row"
    );
}

#[gpui::test]
async fn select_down_extends_within_block(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "```\nalpha\nbeta\ngamma\n```".to_string(), None)
    });

    let block_id = editor.read_with(cx, |editor, _| {
        editor.document.visible_blocks()[0].entity.entity_id()
    });
    editor.update(cx, |editor, cx| {
        editor.focus_block(block_id);
        let block = editor.document.block_entity_by_id(block_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    cx.simulate_keystrokes("shift-down");
    redraw(cx);

    let block =
        editor.read_with(cx, |editor, _| editor.document.block_entity_by_id(block_id).unwrap());
    let (selected_range, reversed, line_starts, caret) = block.read_with(cx, |block, _| {
        (
            block.selected_range.clone(),
            block.selection_reversed,
            vertical_selection_line_starts(block.display_text()),
            block.cursor_offset(),
        )
    });
    assert_eq!(
        selected_range,
        0..line_starts[2],
        "two Shift+Down presses from the first line must select through the third line, got {selected_range:?} with lines {line_starts:?}"
    );
    assert!(!reversed, "downward extension must stay forward");
    assert_eq!(caret, line_starts[2], "the caret must ride the selection end");

    editor.read_with(cx, |editor, _| {
        assert!(
            editor.cross_block_selection.is_none(),
            "in-block extension must not create a cross-block selection"
        );
        let block = editor.document.block_entity_by_id(block_id).unwrap();
        block.read_with(cx, |block, _| {
            assert!(block.editor_selection_range.is_none());
            assert!(!block.cross_block_selection_active);
        });
    });
}

#[gpui::test]
async fn select_up_extends_within_block_reversed(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "```\nalpha\nbeta\ngamma\n```".to_string(), None)
    });

    let block_id = editor.read_with(cx, |editor, _| {
        editor.document.visible_blocks()[0].entity.entity_id()
    });
    editor.update(cx, |editor, _| {
        editor.focus_block(block_id);
    });
    redraw(cx);

    let line_starts = editor.read_with(cx, |editor, _| {
        let block = editor.document.block_entity_by_id(block_id).unwrap();
        block.read_with(cx, |block, _| vertical_selection_line_starts(block.display_text()))
    });
    assert!(
        line_starts.len() >= 2,
        "the code block must render multiple lines, got {line_starts:?}"
    );

    editor.update(cx, |editor, cx| {
        let block = editor.document.block_entity_by_id(block_id).unwrap();
        block.update(cx, |block, cx| block.move_to(line_starts[1], cx));
    });
    redraw(cx);

    cx.simulate_keystrokes("shift-up");
    redraw(cx);

    let block =
        editor.read_with(cx, |editor, _| editor.document.block_entity_by_id(block_id).unwrap());
    let (selected_range, reversed, caret) = block.read_with(cx, |block, _| {
        (
            block.selected_range.clone(),
            block.selection_reversed,
            block.cursor_offset(),
        )
    });
    assert_eq!(
        selected_range,
        0..line_starts[1],
        "Shift+Up from the second line must select up to the first line, got {selected_range:?} with lines {line_starts:?}"
    );
    assert!(
        reversed,
        "upward extension must reverse the selection away from the anchor"
    );
    assert_eq!(caret, 0, "the caret must ride the upper endpoint");

    editor.read_with(cx, |editor, _| {
        assert!(
            editor.cross_block_selection.is_none(),
            "in-block extension must not create a cross-block selection"
        );
    });
}

#[gpui::test]
async fn select_down_extends_across_blocks(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(
            cx,
            "```\nalpha\nbeta\n```\n\nsecond".to_string(),
            None,
        )
    });

    let (block_id, next_id) = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert!(blocks.len() >= 2, "the fixture must render two blocks");
        (
            blocks[0].entity.entity_id(),
            blocks[1].entity.entity_id(),
        )
    });
    editor.update(cx, |editor, cx| {
        editor.focus_block(block_id);
        let block = editor.document.block_entity_by_id(block_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    // The first press extends inside the block; the second hands off at its
    // last line because the in-block extension has nowhere left to go.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    cx.simulate_keystrokes("shift-down");
    redraw(cx);

    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("the second Shift+Down must establish a cross-block selection");
    assert_eq!(cross.anchor.entity_id, block_id);
    assert_eq!(
        cross.anchor.offset, 0,
        "the anchor must stay where the selection started"
    );
    assert_eq!(
        cross.focus.entity_id, next_id,
        "focus must hop into the adjacent visible block"
    );

    let block =
        editor.read_with(cx, |editor, _| editor.document.block_entity_by_id(block_id).unwrap());
    let (visible_len, selected_range, editor_range, active) =
        block.read_with(cx, |block, _| {
            (
                block.visible_len(),
                block.selected_range.clone(),
                block.editor_selection_range.clone(),
                block.cross_block_selection_active,
            )
        });
    assert_eq!(
        editor_range,
        Some(0..visible_len),
        "the anchor block must carry the whole-block editor projection, visible length {visible_len}"
    );
    assert!(
        selected_range.start == selected_range.end,
        "the anchor block's local selection must collapse so the two never double up, got {selected_range:?}"
    );
    assert!(
        active,
        "the anchor block must report the editor-owned selection"
    );
}

#[gpui::test]
async fn select_up_extends_across_blocks(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "alpha\n\nbeta\n\ngamma".to_string(), None)
    });

    let (first_id, block_id, last_id) = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert!(blocks.len() == 3, "the fixture must render three blocks");
        (
            blocks[0].entity.entity_id(),
            blocks[1].entity.entity_id(),
            blocks[2].entity.entity_id(),
        )
    });
    editor.update(cx, |editor, cx| {
        editor.focus_block(block_id);
        let block = editor.document.block_entity_by_id(block_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    // The single-line focus block has no visual line above it, so the very
    // first Shift+Up hands off into the previous block.
    cx.simulate_keystrokes("shift-up");
    redraw(cx);

    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("the upward handoff must establish a cross-block selection");
    assert_eq!(cross.anchor.entity_id, block_id);
    assert_eq!(
        cross.anchor.offset, 0,
        "the anchor must stay where the selection started"
    );
    assert_eq!(
        cross.focus.entity_id, first_id,
        "focus must hop into the adjacent visible block"
    );
    assert_eq!(
        cross.focus.offset, 0,
        "the single-line previous block must focus at offset 0"
    );

    let block =
        editor.read_with(cx, |editor, _| editor.document.block_entity_by_id(block_id).unwrap());
    let (caret, selected_range, active) = block.read_with(cx, |block, _| {
        (
            block.cursor_offset(),
            block.selected_range.clone(),
            block.cross_block_selection_active,
        )
    });
    assert_eq!(
        caret, 0,
        "the anchor block's caret must stay at offset 0"
    );
    assert!(
        selected_range.start == selected_range.end,
        "the anchor block's local selection must stay collapsed, got {selected_range:?}"
    );
    assert!(
        active,
        "the anchor block must report the editor-owned selection"
    );

    let first_block =
        editor.read_with(cx, |editor, _| editor.document.block_entity_by_id(first_id).unwrap());
    let (caret, editor_range, active) = first_block.read_with(cx, |block, _| {
        (
            block.cursor_offset(),
            block.editor_selection_range.clone(),
            block.cross_block_selection_active,
        )
    });
    assert_eq!(
        caret, 0,
        "the focus block's caret must land at offset 0"
    );
    assert_eq!(
        editor_range,
        Some(0..5),
        "the focus block must project the whole single-line block"
    );
    assert!(
        active,
        "the focus block must report the editor-owned selection"
    );

    let focused = editor.read_with(cx, |editor, _| editor.active_entity_id);
    assert_eq!(
        focused,
        Some(first_id),
        "window focus must move to the focused block"
    );

    // A second Shift+Up from the document's first block must clamp: the
    // handler returns early when no candidate block exists, leaving the
    // selection untouched.
    cx.simulate_keystrokes("shift-up");
    redraw(cx);

    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("the clamped press must leave the cross-block selection intact");
    assert_eq!(cross.anchor.entity_id, block_id);
    assert_eq!(cross.anchor.offset, 0);
    assert_eq!(cross.focus.entity_id, first_id);
    assert_eq!(cross.focus.offset, 0);

    let first_block =
        editor.read_with(cx, |editor, _| editor.document.block_entity_by_id(first_id).unwrap());
    let (caret, editor_range, active) = first_block.read_with(cx, |block, _| {
        (
            block.cursor_offset(),
            block.editor_selection_range.clone(),
            block.cross_block_selection_active,
        )
    });
    assert_eq!(
        caret, 0,
        "the clamped press must not move the focus block's caret"
    );
    assert_eq!(
        editor_range,
        Some(0..5),
        "the clamped press must not alter the editor projection"
    );
    assert!(
        active,
        "the clamped press must keep the focus block's editor flag"
    );
    let block =
        editor.read_with(cx, |editor, _| editor.document.block_entity_by_id(block_id).unwrap());
    let active = block.read_with(cx, |block, _| block.cross_block_selection_active);
    assert!(
        active,
        "the clamped press must keep the anchor block's editor flag"
    );

    // Stepping back down lands on the anchor block, which must dissolve the
    // editor-wide selection into a plain block-local one.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);

    assert!(
        editor
            .read_with(cx, |editor, _| editor.cross_block_selection)
            .is_none(),
        "landing back on the anchor block must dissolve the selection"
    );
    let block =
        editor.read_with(cx, |editor, _| editor.document.block_entity_by_id(block_id).unwrap());
    let (selected_range, reversed, active) = block.read_with(cx, |block, _| {
        (
            block.selected_range.clone(),
            block.selection_reversed,
            block.cross_block_selection_active,
        )
    });
    assert!(
        selected_range.start == selected_range.end,
        "the dissolved selection must collapse to an empty block-local range, got {selected_range:?}"
    );
    assert!(
        !reversed,
        "the dissolved selection must stay forward from the anchor"
    );
    assert!(
        !active,
        "the anchor block must release the editor-owned selection flag"
    );
    let first_block =
        editor.read_with(cx, |editor, _| editor.document.block_entity_by_id(first_id).unwrap());
    let (editor_range, active) = first_block.read_with(cx, |block, _| {
        (
            block.editor_selection_range.clone(),
            block.cross_block_selection_active,
        )
    });
    assert!(
        editor_range.is_none(),
        "no editor-owned projection may survive the dissolve"
    );
    assert!(
        !active,
        "the first block must release the editor-owned selection flag"
    );

    // A further Shift+Down hands off again: the editor re-establishes a fresh
    // cross-block selection with the anchor in the middle block.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);

    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("the second Shift+Down must re-establish a cross-block selection");
    assert_eq!(cross.anchor.entity_id, block_id);
    assert_eq!(cross.anchor.offset, 0);
    assert_eq!(
        cross.focus.entity_id, last_id,
        "the fresh handoff must target the next visible block"
    );
    assert_eq!(
        cross.focus.offset, 0,
        "the single-line next block must focus at offset 0"
    );
    let block =
        editor.read_with(cx, |editor, _| editor.document.block_entity_by_id(block_id).unwrap());
    let active = block.read_with(cx, |block, _| block.cross_block_selection_active);
    assert!(
        active,
        "the new anchor block must report the editor-owned selection"
    );
    let last_block =
        editor.read_with(cx, |editor, _| editor.document.block_entity_by_id(last_id).unwrap());
    let (caret, editor_range, active) = last_block.read_with(cx, |block, _| {
        (
            block.cursor_offset(),
            block.editor_selection_range.clone(),
            block.cross_block_selection_active,
        )
    });
    assert_eq!(
        caret, 0,
        "the fresh focus block's caret must land at offset 0"
    );
    assert!(
        editor_range.is_none(),
        "a caret-0 focus projection is empty, got {editor_range:?}"
    );
    assert!(
        active,
        "the fresh focus block must still report the editor-owned selection"
    );
}

// ---------------------------------------------------------------------------
// Cross-block caret coherence (coordinator clusters A + B) and Source-mode
// Home/End semantics. These lock the contract: every block-local caret or
// selection mutation either clears the editor-wide projection or is reflected
// into it in the same dispatch, and Source-mode Home/End target hard lines.
// ---------------------------------------------------------------------------

#[gpui::test]
async fn plain_right_after_cross_block_selection_clears_stale_highlights(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(
            cx,
            "```\nalpha\nbeta\n```\n\nmiddle\n\nsecond".to_string(),
            None,
        )
    });
    let (code_id, middle_id, second_id) = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert_eq!(blocks.len(), 3, "the fixture must render three blocks");
        (
            blocks[0].entity.entity_id(),
            blocks[1].entity.entity_id(),
            blocks[2].entity.entity_id(),
        )
    });
    editor.update(cx, |editor, cx| {
        editor.focus_block(second_id);
        let block = editor.document.block_entity_by_id(second_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    for _ in 0..4 {
        redraw(cx);
    }

    cx.simulate_keystrokes("shift-up");
    for _ in 0..4 {
        redraw(cx);
    }

    // Baseline: the hop lifts the caret into the middle paragraph while the
    // anchor stays at second:0 - an active editor-owned selection.
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("shift-up must establish a cross-block selection");
    assert_eq!(cross.anchor.entity_id, second_id);
    assert_eq!(cross.anchor.offset, 0);
    assert_eq!(cross.focus.entity_id, middle_id);
    let middle =
        editor.read_with(cx, |editor, _| editor.document.block_entity_by_id(middle_id).unwrap());
    let (active, editor_range, local) = middle.read_with(cx, |block, _cx| {
        (
            block.cross_block_selection_active,
            block.editor_selection_range.clone(),
            block.selected_range.clone(),
        )
    });
    assert!(active);
    assert_eq!(
        editor_range,
        Some(0..6),
        "baseline: whole middle paragraph highlighted"
    );
    assert_eq!(local, 0..0);

    // A plain caret move must never leave the editor-wide highlight behind.
    cx.simulate_keystrokes("right");
    for _ in 0..4 {
        redraw(cx);
    }

    let (active, editor_range, local) = middle.read_with(cx, |block, _cx| {
        (
            block.cross_block_selection_active,
            block.editor_selection_range.clone(),
            block.selected_range.clone(),
        )
    });
    assert!(!active, "plain right must end the editor-owned selection state");
    assert_eq!(
        editor_range, None,
        "a plain caret move must clear the stale editor-wide highlight"
    );
    assert_eq!(local, 1..1, "caret advances exactly one character");
    assert!(
        editor
            .read_with(cx, |editor, _| editor.cross_block_selection.is_none()),
        "the editor-wide selection must be dissolved by the caret move"
    );
    assert_eq!(
        editor.read_with(cx, |editor, _| editor.active_entity_id),
        Some(middle_id),
        "the caret stays in the block it moved within"
    );
    let code_block = editor.read_with(cx, |editor, _| {
        editor.document.block_entity_by_id(code_id).unwrap()
    });
    let code_range = code_block.read_with(cx, |block, _| block.editor_selection_range.clone());
    assert_eq!(code_range, None, "uncovered blocks keep no highlight");
}

#[gpui::test]
async fn plain_down_focus_hop_after_cross_block_selection_clears_stale_highlights(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(
            cx,
            "```\nalpha\nbeta\n```\n\nmiddle\n\nsecond".to_string(),
            None,
        )
    });
    let (middle_id, second_id) = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert_eq!(blocks.len(), 3, "the fixture must render three blocks");
        (blocks[1].entity.entity_id(), blocks[2].entity.entity_id())
    });
    editor.update(cx, |editor, cx| {
        editor.focus_block(second_id);
        let block = editor.document.block_entity_by_id(second_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    for _ in 0..4 {
        redraw(cx);
    }

    cx.simulate_keystrokes("shift-up");
    for _ in 0..4 {
        redraw(cx);
    }

    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("shift-up must establish a cross-block selection");
    assert_eq!(cross.focus.entity_id, middle_id);
    let middle =
        editor.read_with(cx, |editor, _| editor.document.block_entity_by_id(middle_id).unwrap());
    let (active, editor_range) = middle.read_with(cx, |block, _cx| {
        (
            block.cross_block_selection_active,
            block.editor_selection_range.clone(),
        )
    });
    assert!(active);
    assert_eq!(
        editor_range,
        Some(0..6),
        "baseline: whole middle paragraph highlighted"
    );

    // Plain down at the block's only line hops focus; the stale highlight must
    // die with the hop.
    cx.simulate_keystrokes("down");
    for _ in 0..4 {
        redraw(cx);
    }

    let (active, editor_range, local) = middle.read_with(cx, |block, _cx| {
        (
            block.cross_block_selection_active,
            block.editor_selection_range.clone(),
            block.selected_range.clone(),
        )
    });
    assert!(!active);
    assert_eq!(
        editor_range, None,
        "a plain focus hop must clear the stale editor-wide highlight"
    );
    assert_eq!(local, 0..0);
    assert!(
        editor
            .read_with(cx, |editor, _| editor.cross_block_selection.is_none()),
        "the editor-wide selection must be dissolved by the focus hop"
    );
    assert_eq!(
        editor.read_with(cx, |editor, _| editor.active_entity_id),
        Some(second_id),
        "plain down hops to the next block when the caret cannot move further"
    );
}

#[gpui::test]
async fn cross_block_shift_down_return_to_anchor_dissolves_selection(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(
            cx,
            "```\nalpha\nbeta\n```\n\nmiddle\n\nsecond".to_string(),
            None,
        )
    });
    let (middle_id, second_id) = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert_eq!(blocks.len(), 3, "the fixture must render three blocks");
        (blocks[1].entity.entity_id(), blocks[2].entity.entity_id())
    });
    editor.update(cx, |editor, cx| {
        editor.focus_block(second_id);
        let block = editor.document.block_entity_by_id(second_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    for _ in 0..4 {
        redraw(cx);
    }

    cx.simulate_keystrokes("shift-up");
    for _ in 0..4 {
        redraw(cx);
    }

    // After the hop the caret sits on the middle paragraph and the anchor is
    // still second:0, an active editor-owned selection.
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("shift-up must establish a cross-block selection");
    assert_eq!(cross.anchor.entity_id, second_id);
    assert_eq!(cross.focus.entity_id, middle_id);
    let middle =
        editor.read_with(cx, |editor, _| editor.document.block_entity_by_id(middle_id).unwrap());
    let (active, editor_range) = middle.read_with(cx, |block, _cx| {
        (
            block.cross_block_selection_active,
            block.editor_selection_range.clone(),
        )
    });
    assert!(active);
    assert_eq!(editor_range, Some(0..6));

    // Shifting back down lands on the anchor's block: the selection must
    // dissolve into a plain collapsed caret instead of surviving as an
    // editor-wide projection.
    cx.simulate_keystrokes("shift-down");
    for _ in 0..4 {
        redraw(cx);
    }

    assert!(
        editor
            .read_with(cx, |editor, _| editor.cross_block_selection.is_none()),
        "returning to the anchor block must dissolve the editor-wide selection"
    );
    let blocks = editor.read_with(cx, |editor, _| {
        editor
            .document
            .visible_blocks()
            .iter()
            .map(|visible| visible.entity.clone())
            .collect::<Vec<_>>()
    });
    for block in blocks {
        let (active, editor_range, local) = block.read_with(cx, |block, _cx| {
            (
                block.cross_block_selection_active,
                block.editor_selection_range.clone(),
                block.selected_range.clone(),
            )
        });
        assert!(
            !active,
            "dissolve must clear the editor-owned selection state"
        );
        assert_eq!(editor_range, None, "dissolve must clear the highlight");
        assert_eq!(local, 0..0, "caret stays collapsed at the same offset");
    }
    assert_eq!(
        editor.read_with(cx, |editor, _| editor.active_entity_id),
        Some(second_id),
        "the dissolved caret returns to the anchor block"
    );
}

#[gpui::test]
async fn cross_block_projection_matches_paint_across_distinct_styles(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(
            cx,
            "# Title\n\nparagraph text\n\n```\ncode\n```".to_string(),
            None,
        )
    });
    let (heading_id, paragraph_id, code_id) = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert_eq!(blocks.len(), 3, "the fixture must render three blocks");
        (
            blocks[0].entity.entity_id(),
            blocks[1].entity.entity_id(),
            blocks[2].entity.entity_id(),
        )
    });
    editor.update(cx, |editor, cx| {
        editor.focus_block(code_id);
        let block = editor.document.block_entity_by_id(code_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    for _ in 0..4 {
        redraw(cx);
    }

    cx.simulate_keystrokes("shift-up");
    for _ in 0..4 {
        redraw(cx);
    }

    // The caret hopped into the paragraph while the anchor stays at code:0.
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("shift-up must establish a cross-block selection");
    assert_eq!(cross.anchor.entity_id, code_id);
    assert_eq!(cross.focus.entity_id, paragraph_id);

    // Paint reads editor_selection_range: the paragraph must be covered from
    // its start through the caret, the anchor block stays empty, and the
    // heading - outside the span - keeps no highlight at all.
    let states: Vec<(Option<std::ops::Range<usize>>, bool)> =
        [heading_id, paragraph_id, code_id]
            .iter()
            .map(|id| {
                let block = editor.read_with(cx, |editor, _| {
                    editor.document.block_entity_by_id(*id).unwrap()
                });
                block.read_with(cx, |block, _cx| {
                    (
                        block.editor_selection_range.clone(),
                        block.cross_block_selection_active,
                    )
                })
            })
            .collect();
    assert_eq!(states[0], (None, false), "heading is outside the span");
    assert_eq!(
        states[1],
        (Some(0..14), true),
        "paragraph covered from its start to the caret"
    );
    assert_eq!(states[2], (None, true), "anchor block stays empty at offset 0");

    // Shift-up again: the caret lands on the heading, so the heading becomes
    // the focus block: covered from its start while the paragraph keeps full
    // coverage and the anchor block stays empty.
    cx.simulate_keystrokes("shift-up");
    for _ in 0..4 {
        redraw(cx);
    }

    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("the span must survive the second hop");
    assert_eq!(cross.anchor.entity_id, code_id);
    assert_eq!(cross.focus.entity_id, heading_id);
    assert_eq!(cross.focus.offset, 0);

    let states: Vec<(Option<std::ops::Range<usize>>, bool)> =
        [heading_id, paragraph_id, code_id]
            .iter()
            .map(|id| {
                let block = editor.read_with(cx, |editor, _| {
                    editor.document.block_entity_by_id(*id).unwrap()
                });
                block.read_with(cx, |block, _cx| {
                    (
                        block.editor_selection_range.clone(),
                        block.cross_block_selection_active,
                    )
                })
            })
            .collect();
    assert_eq!(
        states[0],
        (Some(0..5), true),
        "heading is the focus block: caret at its top edge with the span below, so the whole heading is covered"
    );
    assert_eq!(states[1], (Some(0..14), true), "paragraph stays covered");
    assert_eq!(states[2], (None, true), "anchor block stays empty");
}

// ---------------------------------------------------------------------------
// Multi-run repro coverage: the user's original stale-highlight repro involved
// blocks with several inline styles. These tests pin that a multi-run
// paragraph behaves exactly like the plain-text fixtures above: plain caret
// moves dissolve every projection, shift steps track visual rows one at a
// time, and a relinquished span can re-engage cleanly.
// ---------------------------------------------------------------------------

#[gpui::test]
async fn multi_run_styled_block_clears_stale_highlight_on_plain_moves(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let styled = "**bold** and *italic* with `code` and [link](https://x.y)".to_string();
    let source = format!("```\nalpha\nbeta\n```\n\n{styled}\n\nplain tail");
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, source, None)
    });
    let (styled_id, tail_id) = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert_eq!(blocks.len(), 3, "the fixture must render three blocks");
        (
            blocks[1].entity.entity_id(),
            blocks[2].entity.entity_id(),
        )
    });
    editor.update(cx, |editor, cx| {
        editor.focus_block(tail_id);
        let block = editor.document.block_entity_by_id(tail_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    for _ in 0..4 {
        redraw(cx);
    }

    let styled_block = editor
        .read_with(cx, |editor, _| editor.document.block_entity_by_id(styled_id).unwrap());

    // The fixture must genuinely be multi-style; if the markdown pipeline
    // degraded the styling this test would silently become a plain-text repro
    // and prove nothing about styled blocks. The guard reads the block's
    // styled spans rather than shaped glyph runs because the test font system
    // collapses every weight into a single font_id.
    let (span_count, has_bold, has_code) = styled_block.read_with(cx, |block, _cx| {
        let spans = block.inline_spans();
        (
            spans.len(),
            spans.iter().any(|s| s.style.bold),
            spans.iter().any(|s| s.style.code),
        )
    });
    assert!(
        span_count >= 2,
        "fixture degraded: the styled paragraph has {span_count} inline span(s); \
         this repro requires a multi-style block"
    );
    assert!(has_bold, "fixture degraded: the styled paragraph has no bold span");
    assert!(has_code, "fixture degraded: the styled paragraph has no code span");

    for key in ["right", "left", "home", "end"] {
        // Re-establish the cross-block span from tail:0 before each case.
        editor.update(cx, |editor, cx| {
            editor.focus_block(tail_id);
            let block = editor.document.block_entity_by_id(tail_id).unwrap();
            block.update(cx, |block, cx| block.move_to(0, cx));
        });
        for _ in 0..4 {
            redraw(cx);
        }
        cx.simulate_keystrokes("shift-up");
        for _ in 0..4 {
            redraw(cx);
        }

        let cross = editor
            .read_with(cx, |editor, _| editor.cross_block_selection)
            .unwrap_or_else(|| panic!("{key}: shift-up must establish a cross-block selection"));
        assert_eq!(
            cross.anchor.entity_id, tail_id,
            "{key}: the anchor stays in the tail block"
        );
        assert_eq!(
            cross.focus.entity_id, styled_id,
            "{key}: the caret hopped into the multi-run block"
        );
        let (active, editor_range) = styled_block.read_with(cx, |block, _cx| {
            (
                block.cross_block_selection_active,
                block.editor_selection_range.clone(),
            )
        });
        assert!(
            active,
            "{key}: the multi-run block must report the editor-owned selection"
        );
        assert!(
            editor_range.is_some(),
            "{key}: the multi-run block must project the span before the plain move, \
             got {editor_range:?}"
        );

        cx.simulate_keystrokes(key);
        for _ in 0..4 {
            redraw(cx);
        }

        assert!(
            editor
                .read_with(cx, |editor, _| editor.cross_block_selection.is_none()),
            "{key}: the editor-wide selection must dissolve on a plain move"
        );
        let (active, editor_range, local) = styled_block.read_with(cx, |block, _cx| {
            (
                block.cross_block_selection_active,
                block.editor_selection_range.clone(),
                block.selected_range.clone(),
            )
        });
        assert!(
            !active,
            "{key}: the multi-run block must end the editor-owned selection state"
        );
        assert_eq!(
            editor_range, None,
            "{key}: a plain move must clear the stale multi-run highlight"
        );
        assert_eq!(
            local.start, local.end,
            "{key}: selected_range must collapse to a caret, got {local:?}"
        );
        assert_eq!(
            editor.read_with(cx, |editor, _| editor.active_entity_id),
            Some(styled_id),
            "{key}: the caret stays inside the block it moved within"
        );

        let blocks: Vec<_> = editor.read_with(cx, |editor, _| {
            editor
                .document
                .visible_blocks()
                .iter()
                .map(|visible| visible.entity.clone())
                .collect()
        });
        for block in blocks {
            let editor_range =
                block.read_with(cx, |block, _| block.editor_selection_range.clone());
            assert_eq!(
                editor_range, None,
                "{key}: no visible block may keep a projection after the clear"
            );
        }
    }
}

#[gpui::test]
async fn shift_steps_on_soft_wrapped_multi_run_paragraph_track_visual_rows(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let unit = "**bold** and *italic* with `code` and [link](https://x.y). ";
    let paragraph = unit.repeat(12);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, paragraph, None)
    });
    let block = editor.read_with(cx, |editor, _| editor.document.visible_blocks()[0].entity.clone());
    let block_id = block.entity_id();
    editor.update(cx, |editor, cx| {
        editor.focus_block(block_id);
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    for _ in 0..4 {
        redraw(cx);
    }

    // The fixture must be multi-style and soft-wrapped. The guard is
    // span-based (not shaped-run-based) because the test font system
    // collapses every weight into one font_id; the wrap guard stays
    // row-based because wrapping is width-driven.
    let (span_count, has_bold, has_code, row_offsets) = block.read_with(cx, |block, _cx| {
        let spans = block.inline_spans();
        let lines = block
            .last_layout
            .as_ref()
            .expect("the wrapped paragraph must be laid out after redraw");
        assert_eq!(lines.len(), 1, "a single soft-wrapped paragraph");
        (
            spans.len(),
            spans.iter().any(|s| s.style.bold),
            spans.iter().any(|s| s.style.code),
            shaped_row_offsets(&lines[0]),
        )
    });
    assert!(
        span_count >= 2,
        "fixture degraded: paragraph has {span_count} inline span(s); this repro requires a multi-style block"
    );
    assert!(
        has_bold,
        "fixture degraded: the styled paragraph has no bold span"
    );
    assert!(
        has_code,
        "fixture degraded: the styled paragraph has no code span"
    );
    assert!(
        row_offsets.len() >= 4,
        "fixture must soft-wrap into at least three visual rows, got {}",
        row_offsets.len() - 1
    );

    // Caret mid-row-0, not at a row boundary.
    let caret = row_offsets[0] + 3;
    block.update(cx, |block, cx| block.move_to(caret, cx));
    for _ in 0..4 {
        redraw(cx);
    }

    // Each Shift+Down extends the selection by exactly one visual row, with
    // `.end` growing monotonically and the anchor pinned at the caret.
    cx.simulate_keystrokes("shift-down");
    for _ in 0..4 {
        redraw(cx);
    }
    let (range, reversed) = block.read_with(cx, |block, _cx| {
        (block.selected_range.clone(), block.selection_reversed)
    });
    assert!(!reversed, "a downward extension must not reverse the selection");
    assert_eq!(
        range.start, caret,
        "the anchor stays at the caret in row 0, got {range:?}"
    );
    assert!(
        range.end >= row_offsets[1] && range.end < row_offsets[2],
        "first Shift+Down must land within row 1, got {:?} (rows {row_offsets:?})",
        range
    );
    let end1 = range.end;

    cx.simulate_keystrokes("shift-down");
    for _ in 0..4 {
        redraw(cx);
    }
    let range = block.read_with(cx, |block, _cx| block.selected_range.clone());
    assert_eq!(
        range.start, caret,
        "the anchor must not move while extending, got {range:?}"
    );
    assert!(
        range.end > end1,
        "second Shift+Down must extend past the first step (end1 {end1}, range {range:?})"
    );
    assert!(
        range.end >= row_offsets[2] && range.end < row_offsets[3],
        "second Shift+Down must land within row 2, got {:?} (rows {row_offsets:?})",
        range
    );
    let end2 = range.end;

    // Each Shift+Up shrinks the selection by exactly one visual row. For a
    // downward selection the moving head is `.end`, so the -1 row step shows
    // as the far end stepping back up one row with `.start` pinned.
    cx.simulate_keystrokes("shift-up");
    for _ in 0..4 {
        redraw(cx);
    }
    let range = block.read_with(cx, |block, _cx| block.selected_range.clone());
    assert_eq!(
        range.start, caret,
        "the anchor stays pinned while stepping up, got {range:?}"
    );
    assert!(
        range.end < end2,
        "Shift+Up must shrink the selection by a row (end2 {end2}, range {range:?})"
    );
    assert!(
        range.end >= row_offsets[1] && range.end < row_offsets[2],
        "Shift+Up must step the head back onto row 1, got {:?} (rows {row_offsets:?})",
        range
    );

    // A plain Down collapses the selection and steps the caret one visual
    // row from the head (row 1 -> row 2).
    cx.simulate_keystrokes("down");
    for _ in 0..4 {
        redraw(cx);
    }
    let (selected, reversed) = block.read_with(cx, |block, _cx| {
        (block.selected_range.clone(), block.selection_reversed)
    });
    assert!(!reversed);
    assert_eq!(
        selected.start, selected.end,
        "a plain Down must collapse the selection, got {selected:?}"
    );
    assert!(
        selected.start >= row_offsets[2] && selected.start < row_offsets[3],
        "a plain Down from row 1 must land the caret within row 2, got {:?} (rows {row_offsets:?})",
        selected
    );
}

#[gpui::test]
async fn plain_up_and_down_step_one_visual_row_from_a_middle_row(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let unit = "**bold** and *italic* with `code` and [link](https://x.y). ";
    let paragraph = unit.repeat(12);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, paragraph, None)
    });
    let block = editor.read_with(cx, |editor, _| editor.document.visible_blocks()[0].entity.clone());
    let block_id = block.entity_id();
    editor.update(cx, |editor, cx| {
        editor.focus_block(block_id);
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    for _ in 0..4 {
        redraw(cx);
    }

    let row_offsets = block.read_with(cx, |block, _cx| {
        let lines = block
            .last_layout
            .as_ref()
            .expect("the wrapped paragraph must be laid out after redraw");
        assert_eq!(lines.len(), 1, "a single soft-wrapped paragraph");
        shaped_row_offsets(&lines[0])
    });
    assert!(
        row_offsets.len() >= 3,
        "fixture must soft-wrap into at least two visual rows, got {}",
        row_offsets.len() - 1
    );

    // Caret mid-row-1, not at a row boundary.
    let caret = row_offsets[1] + 3;
    block.update(cx, |block, cx| block.move_to(caret, cx));
    for _ in 0..4 {
        redraw(cx);
    }

    // A plain Down steps exactly one visual row, collapsing the selection.
    cx.simulate_keystrokes("down");
    for _ in 0..4 {
        redraw(cx);
    }
    let (offset, selected) = block.read_with(cx, |block, _cx| {
        (block.cursor_offset(), block.selected_range.clone())
    });
    assert_eq!(
        selected.start, selected.end,
        "a plain Down must collapse the selection, got {selected:?}"
    );
    assert!(
        offset >= row_offsets[2] && offset < row_offsets[3],
        "Down from mid-row-1 must land the caret within row 2, got {offset} (rows {row_offsets:?})"
    );

    // A plain Up steps exactly one visual row back and restores the exact
    // column the caret started from.
    cx.simulate_keystrokes("up");
    for _ in 0..4 {
        redraw(cx);
    }
    let offset = block.read_with(cx, |block, _cx| block.cursor_offset());
    assert!(
        offset >= row_offsets[1] && offset < row_offsets[2],
        "Up from row 2 must land the caret within row 1, got {offset} (rows {row_offsets:?})"
    );
    assert_eq!(
        offset, caret,
        "Up must restore the exact column the caret started from"
    );

    // A second Up continues one visual row further up.
    cx.simulate_keystrokes("up");
    for _ in 0..4 {
        redraw(cx);
    }
    let offset = block.read_with(cx, |block, _cx| block.cursor_offset());
    assert!(
        offset < row_offsets[1],
        "a second Up must step the caret onto row 0, got {offset} (rows {row_offsets:?})"
    );
}

#[gpui::test]
async fn relinquished_cross_block_span_re_engages_on_next_shift_down(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let styled = "**bold** and *italic* with `code` and [link](https://x.y)".to_string();
    let source = format!("```\nalpha\nbeta\n```\n\n{styled}\n\nplain tail");
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, source, None)
    });
    let (styled_id, tail_id) = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert_eq!(blocks.len(), 3, "the fixture must render three blocks");
        (
            blocks[1].entity.entity_id(),
            blocks[2].entity.entity_id(),
        )
    });
    editor.update(cx, |editor, cx| {
        editor.focus_block(tail_id);
        let block = editor.document.block_entity_by_id(tail_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    for _ in 0..4 {
        redraw(cx);
    }
    let styled_block = editor
        .read_with(cx, |editor, _| editor.document.block_entity_by_id(styled_id).unwrap());

    // Establish a span from the tail, then dissolve it with a plain move,
    // exactly like the M1 repro does per key.
    cx.simulate_keystrokes("shift-up");
    for _ in 0..4 {
        redraw(cx);
    }
    assert!(
        editor
            .read_with(cx, |editor, _| editor.cross_block_selection.is_some()),
        "shift-up must establish the initial cross-block selection"
    );
    cx.simulate_keystrokes("right");
    for _ in 0..4 {
        redraw(cx);
    }
    assert!(
        editor
            .read_with(cx, |editor, _| editor.cross_block_selection.is_none()),
        "the plain move must dissolve the first span"
    );

    // The repro requires a single-row styled block. The guard is span-based
    // because the test font system collapses every weight into one font_id.
    let (span_count, has_bold, row_offsets) = styled_block.read_with(cx, |block, _cx| {
        let spans = block.inline_spans();
        let lines = block
            .last_layout
            .as_ref()
            .expect("the styled paragraph must be laid out after the redraw");
        assert_eq!(lines.len(), 1, "the styled paragraph must stay a single hard line");
        (
            spans.len(),
            spans.iter().any(|s| s.style.bold),
            shaped_row_offsets(&lines[0]),
        )
    });
    assert!(
        span_count >= 2,
        "fixture degraded: paragraph has {span_count} inline span(s); this repro requires a multi-style block"
    );
    assert!(
        has_bold,
        "fixture degraded: the styled paragraph has no bold span"
    );
    assert_eq!(
        row_offsets.len(),
        2,
        "the styled block must be single-row, got row offsets {row_offsets:?}"
    );

    // Caret now sits inside the styled block after the plain move; a
    // Shift+Down from there must re-engage a fresh cross-block span.
    let caret = styled_block.read_with(cx, |block, _cx| block.cursor_offset());
    cx.simulate_keystrokes("shift-down");
    for _ in 0..4 {
        redraw(cx);
    }
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("shift-down from the styled block must re-engage a cross-block span");
    assert_eq!(
        cross.anchor.entity_id, styled_id,
        "the anchor must be the styled block, not the tail block"
    );
    assert_eq!(
        cross.anchor.offset, caret,
        "the anchor must sit at the styled block's caret ({caret}), got {}",
        cross.anchor.offset
    );
    assert_eq!(
        cross.focus.entity_id, tail_id,
        "the focus must hop into the tail block"
    );

    let (styled_active, tail_active) = editor.read_with(cx, |editor, _| {
        let styled = editor.document.block_entity_by_id(styled_id).unwrap();
        let tail = editor.document.block_entity_by_id(tail_id).unwrap();
        (
            styled.read_with(cx, |b, _| b.cross_block_selection_active),
            tail.read_with(cx, |b, _| b.cross_block_selection_active),
        )
    });
    assert!(
        styled_active,
        "the styled block must report the editor-owned selection after re-engagement"
    );
    assert!(
        tail_active,
        "the tail block must report the editor-owned selection after re-engagement"
    );
}

#[gpui::test]
async fn source_mode_home_moves_to_visual_row_start(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "first paragraph\nsecond line here\n\nthird".to_string(), None)
    });
    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
    });
    let block = editor.read_with(cx, |editor, _| editor.document.visible_blocks()[0].entity.clone());
    let block_id = block.entity_id();
    editor.update(cx, |editor, _| editor.focus_block(block_id));
    for _ in 0..4 {
        redraw(cx);
    }

    block.update(cx, |block, cx| block.move_to(21, cx));
    for _ in 0..4 {
        redraw(cx);
    }
    cx.simulate_keystrokes("home");
    for _ in 0..4 {
        redraw(cx);
    }

    let selected = block.read_with(cx, |block, _cx| block.selected_range.clone());
    assert_eq!(
        selected, 16..16,
        "source-mode Home targets the start of the visual row owning the caret (the line fits one row, so the row start is the line start)"
    );

    // Discriminating assertion: the visual-row resolver fired on a freshly
    // stamped layout, not the stale-layout hard-line fallback.
    block.read_with(cx, |block, _cx| {
        assert_eq!(
            block.last_layout_source_len,
            Some(block.display_text().len()),
            "source mode must stamp the shaped layout for the visual-row resolver"
        );
    });
}

#[gpui::test]
async fn source_mode_end_moves_to_visual_row_end(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "first paragraph\nsecond line here\n\nthird".to_string(), None)
    });
    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
    });
    let block = editor.read_with(cx, |editor, _| editor.document.visible_blocks()[0].entity.clone());
    let block_id = block.entity_id();
    editor.update(cx, |editor, _| editor.focus_block(block_id));
    for _ in 0..4 {
        redraw(cx);
    }

    block.update(cx, |block, cx| block.move_to(21, cx));
    for _ in 0..4 {
        redraw(cx);
    }
    cx.simulate_keystrokes("end");
    for _ in 0..4 {
        redraw(cx);
    }

    let selected = block.read_with(cx, |block, _cx| block.selected_range.clone());
    assert_eq!(
        selected, 32..32,
        "source-mode End targets the end of the visual row owning the caret (the line fits one row, so the row end is the line end)"
    );

    // Discriminating assertion: the visual-row resolver fired on a freshly
    // stamped layout, not the stale-layout hard-line fallback.
    block.read_with(cx, |block, _cx| {
        assert_eq!(
            block.last_layout_source_len,
            Some(block.display_text().len()),
            "source mode must stamp the shaped layout for the visual-row resolver"
        );
    });
}

#[gpui::test]
async fn source_mode_select_home_extends_to_visual_row_start(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "first paragraph\nsecond line here\n\nthird".to_string(), None)
    });
    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
    });
    let block = editor.read_with(cx, |editor, _| editor.document.visible_blocks()[0].entity.clone());
    let block_id = block.entity_id();
    editor.update(cx, |editor, _| editor.focus_block(block_id));
    for _ in 0..4 {
        redraw(cx);
    }

    block.update(cx, |block, cx| block.move_to(21, cx));
    for _ in 0..4 {
        redraw(cx);
    }
    cx.simulate_keystrokes("shift-home");
    for _ in 0..4 {
        redraw(cx);
    }

    let (selected, offset) = block.read_with(cx, |block, _cx| {
        (block.selected_range.clone(), block.cursor_offset())
    });
    assert_eq!(selected, 16..21, "shift-Home selects back to the start of the visual row owning the caret");
    assert_eq!(offset, 16);
}

#[gpui::test]
async fn source_mode_home_and_end_are_idempotent_at_targets(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "first paragraph\nsecond line here\n\nthird".to_string(), None)
    });
    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
    });
    let block = editor.read_with(cx, |editor, _| editor.document.visible_blocks()[0].entity.clone());
    let block_id = block.entity_id();
    editor.update(cx, |editor, _| editor.focus_block(block_id));
    for _ in 0..4 {
        redraw(cx);
    }

    block.update(cx, |block, cx| block.move_to(16, cx));
    for _ in 0..4 {
        redraw(cx);
    }
    cx.simulate_keystrokes("home home");
    for _ in 0..4 {
        redraw(cx);
    }
    let selected = block.read_with(cx, |block, _cx| block.selected_range.clone());
    assert_eq!(selected, 16..16, "repeated Home at the visual row start is a no-op");

    block.update(cx, |block, cx| block.move_to(32, cx));
    for _ in 0..4 {
        redraw(cx);
    }
    cx.simulate_keystrokes("end end");
    for _ in 0..4 {
        redraw(cx);
    }
    let selected = block.read_with(cx, |block, _cx| block.selected_range.clone());
    assert_eq!(selected, 32..32, "repeated End at the visual row end is a no-op");
}

#[gpui::test]
async fn source_mode_home_targets_visual_row_start_of_wrapped_raw_line(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let long_line = "wrap target line ".repeat(12);
    let source = format!("# h\n\n{long_line}");
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, source.clone(), None)
    });
    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
    });
    let block = editor.read_with(cx, |editor, _| editor.document.visible_blocks()[0].entity.clone());
    let block_id = block.entity_id();
    editor.update(cx, |editor, _| editor.focus_block(block_id));
    for _ in 0..4 {
        redraw(cx);
    }

    // This assertion is the discriminator: without a populated layout the
    // visual-row path silently falls back to hard-line targets and the test
    // cannot tell whether the painted path or the fallback fired.
    assert!(
        block.read_with(cx, |b, _| b.last_layout.is_some()),
        "source mode must populate last_layout, else the visual-row path is never exercised"
    );

    // Offset 105 sits inside the long line. Home must target the start of the
    // soft-wrapped row that owns the caret under the default Upstream
    // affinity, in row coordinates rather than hard-line coordinates.
    block.update(cx, |block, cx| block.move_to(105, cx));
    for _ in 0..4 {
        redraw(cx);
    }

    let expected = block.read_with(cx, |block, _cx| {
        let lines = block
            .last_layout
            .as_ref()
            .expect("source mode populates last_layout");
        assert_eq!(lines.len(), 3, "one layout line per hard line");
        let offsets = shaped_row_offsets(&lines[2]);
        let offset_in_line = 105 - 5;
        let row = offsets
            .windows(2)
            .find(|window| offset_in_line <= window[1])
            .expect("caret offset must fall inside a wrapped row");
        5 + row[0]
    });

    cx.simulate_keystrokes("home");
    for _ in 0..4 {
        redraw(cx);
    }

    let selected = block.read_with(cx, |block, _cx| block.selected_range.clone());
    assert_eq!(
        selected, expected..expected,
        "Home inside a wrapped source line lands on the start of the row owning the caret, not the hard line start"
    );
}

/// Soft-wrap row byte offsets (relative to the hard line) of a shaped
/// layout line, mirroring the row partition used by the paint path.
fn shaped_row_offsets(line: &gpui::WrappedLine) -> Vec<usize> {
    let mut offsets = vec![0];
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
    offsets
}

#[gpui::test]
async fn source_mode_home_from_second_wrapped_row_targets_visual_row_start(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let long_line = "wrap target line ".repeat(24);
    let source = format!("# h\n\n{long_line}");
    let hard_start = 5;
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, source.clone(), None)
    });
    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
    });
    let block = editor.read_with(cx, |editor, _| editor.document.visible_blocks()[0].entity.clone());
    let block_id = block.entity_id();
    editor.update(cx, |editor, _| editor.focus_block(block_id));
    for _ in 0..4 {
        redraw(cx);
    }

    // The long raw line must wrap into at least three visual rows, or the
    // second-row premise of this test silently degrades to a first-row case
    // that cannot distinguish hard-line targeting from visual-row targeting.
    let row_offsets = block.read_with(cx, |b, _| {
        let lines = b
            .last_layout
            .as_ref()
            .expect("source mode populates last_layout");
        assert_eq!(lines.len(), 3, "one layout line per hard line");
        let offsets = shaped_row_offsets(&lines[2]);
        assert!(
            offsets.len() >= 4,
            "fixture must wrap the raw line into at least three rows, got {}",
            offsets.len() - 1
        );
        offsets
    });

    // Caret three bytes into the SECOND wrapped row.
    let caret = hard_start + row_offsets[1] + 3;
    block.update(cx, |block, cx| block.move_to(caret, cx));
    for _ in 0..4 {
        redraw(cx);
    }

    cx.simulate_keystrokes("home");
    for _ in 0..4 {
        redraw(cx);
    }

    let selected = block.read_with(cx, |block, _cx| block.selected_range.clone());
    assert_eq!(
        selected,
        (hard_start + row_offsets[1])..(hard_start + row_offsets[1]),
        "Home from the second wrapped row lands on that row's start, not the hard line start (row offsets {row_offsets:?})"
    );

    // A second Home stays on that row: the caret landed on the row start with
    // Downstream affinity, so it keeps painting there instead of crossing the
    // boundary again.
    cx.simulate_keystrokes("home");
    for _ in 0..4 {
        redraw(cx);
    }
    let selected = block.read_with(cx, |block, _cx| block.selected_range.clone());
    assert_eq!(
        selected,
        (hard_start + row_offsets[1])..(hard_start + row_offsets[1]),
        "second Home is a no-op at the visual row start"
    );
}

#[gpui::test]
async fn source_mode_end_targets_visual_row_end_and_advances_to_next_row(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let long_line = "wrap target line ".repeat(24);
    let source = format!("# h\n\n{long_line}");
    let hard_start = 5;
    let hard_end = source.len();
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, source.clone(), None)
    });
    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
    });
    let block = editor.read_with(cx, |editor, _| editor.document.visible_blocks()[0].entity.clone());
    let block_id = block.entity_id();
    editor.update(cx, |editor, _| editor.focus_block(block_id));
    for _ in 0..4 {
        redraw(cx);
    }

    let row_offsets = block.read_with(cx, |b, _| {
        let lines = b
            .last_layout
            .as_ref()
            .expect("source mode populates last_layout");
        assert_eq!(lines.len(), 3, "one layout line per hard line");
        let offsets = shaped_row_offsets(&lines[2]);
        assert!(
            offsets.len() >= 4,
            "fixture must wrap the raw line into at least three rows, got {}",
            offsets.len() - 1
        );
        offsets
    });

    // Caret three bytes into the SECOND wrapped row.
    let caret = hard_start + row_offsets[1] + 3;
    block.update(cx, |block, cx| block.move_to(caret, cx));
    for _ in 0..4 {
        redraw(cx);
    }

    // The row targets must stay strictly inside the hard line, or the test
    // cannot discriminate row targeting from hard-line targeting.
    assert!(
        hard_start + row_offsets[2] < hard_end,
        "fixture must wrap the raw line into more than two rows"
    );

    cx.simulate_keystrokes("end");
    for _ in 0..4 {
        redraw(cx);
    }
    let selected = block.read_with(cx, |block, _cx| block.selected_range.clone());
    assert_eq!(
        selected,
        (hard_start + row_offsets[2])..(hard_start + row_offsets[2]),
        "End from the second wrapped row lands on that row's end, not the hard line end (row offsets {row_offsets:?})"
    );

    // A second End advances to the end of the NEXT wrapped row.
    cx.simulate_keystrokes("end");
    for _ in 0..4 {
        redraw(cx);
    }
    let selected = block.read_with(cx, |block, _cx| block.selected_range.clone());
    assert_eq!(
        selected,
        (hard_start + row_offsets[3])..(hard_start + row_offsets[3]),
        "a second End advances to the end of the next wrapped row"
    );
}

/// The gpui test harness draws invalidated windows inside the
/// `finish_update -> flush_effects` flush at the end of every `cx.update`,
/// which reshapes the block and re-stamps a fresh `last_layout`, so Home and
/// End share one update and both handlers run while the stale fixture is
/// still in place.
#[gpui::test]
async fn source_mode_home_and_end_ignore_stale_layout(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let long_line = "wrap target line ".repeat(24);
    let source = format!("# h\n\n{long_line}");
    let hard_start = 5;
    let hard_end = source.len();
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, source.clone(), None)
    });
    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
    });
    let block = editor.read_with(cx, |editor, _| editor.document.visible_blocks()[0].entity.clone());
    let block_id = block.entity_id();
    editor.update(cx, |editor, _| editor.focus_block(block_id));
    for _ in 0..4 {
        redraw(cx);
    }

    block.update(cx, |block, cx| block.move_to(150, cx));
    for _ in 0..4 {
        redraw(cx);
    }

    // Install a stale layout: shape unrelated text (different line lengths
    // and wrap positions) and pretend it belongs to this block. Source-mode
    // Home/End must never consult it.
    let stale_text = format!("aa\nbb\n{}", "W".repeat(120));
    let stale_lines: Vec<gpui::WrappedLine> = cx.update(|window, _app| {
        window
            .text_system()
            .shape_text(
                stale_text.to_string().into(),
                gpui::px(16.0),
                &[gpui::TextRun {
                    len: stale_text.len(),
                    font: gpui::font(".SystemUIFont"),
                    color: gpui::Hsla::from(gpui::rgba(0xffffffff)),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                }],
                Some(gpui::px(160.0)),
                None,
            )
            .expect("stale fixture must shape")
            .into_vec()
    });
    assert!(
        stale_lines.len() >= 3,
        "stale fixture must have three layout lines, got {}",
        stale_lines.len()
    );
    block.update(cx, |block, _| block.last_layout = Some(stale_lines));

    // Both handlers run inside ONE `cx.update`: the gpui test harness draws
    // invalidated windows inside `finish_update -> flush_effects ->
    // Window::draw` at the end of every update, and that draw would reshape
    // the block and re-stamp a fresh `last_layout` between the two
    // dispatches, silently un-staling the fixture before `on_end` ran.
    let (after_home, after_end) = cx.update(|window, app| {
        block.update(app, |block, cx| {
            block.on_home(&crate::components::Home, window, cx);
            let after_home = block.selected_range.clone();
            block.on_end(&crate::components::End, window, cx);
            let after_end = block.selected_range.clone();
            (after_home, after_end)
        })
    });

    let selected = after_home;
    assert_eq!(
        selected,
        hard_start..hard_start,
        "a stale layout must not redirect source-mode Home"
    );

    let selected = after_end;
    assert_eq!(
        selected,
        hard_end..hard_end,
        "a stale layout must not redirect source-mode End"
    );
}

#[gpui::test]
async fn source_mode_shift_home_and_shift_end_target_visual_row_bounds(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let long_line = "wrap target line ".repeat(24);
    let source = format!("# h\n\n{long_line}");
    let hard_start = 5;
    let hard_end = source.len();
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, source.clone(), None)
    });
    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
    });
    let block = editor.read_with(cx, |editor, _| editor.document.visible_blocks()[0].entity.clone());
    let block_id = block.entity_id();
    editor.update(cx, |editor, _| editor.focus_block(block_id));
    for _ in 0..4 {
        redraw(cx);
    }

    let row_offsets = block.read_with(cx, |b, _| {
        let lines = b
            .last_layout
            .as_ref()
            .expect("source mode populates last_layout");
        assert_eq!(lines.len(), 3, "one layout line per hard line");
        let offsets = shaped_row_offsets(&lines[2]);
        assert!(
            offsets.len() >= 4,
            "fixture must wrap the raw line into at least three rows, got {}",
            offsets.len() - 1
        );
        offsets
    });

    // Caret three bytes into the SECOND wrapped row.
    let caret = hard_start + row_offsets[1] + 3;
    block.update(cx, |block, cx| block.move_to(caret, cx));
    for _ in 0..4 {
        redraw(cx);
    }

    // The row targets must stay strictly inside the hard line, or the test
    // cannot discriminate row targeting from hard-line targeting.
    assert!(
        hard_start + row_offsets[2] < hard_end,
        "fixture must wrap the raw line into more than two rows"
    );

    cx.simulate_keystrokes("shift-end");
    for _ in 0..4 {
        redraw(cx);
    }
    let selected = block.read_with(cx, |block, _cx| block.selected_range.clone());
    assert_eq!(
        selected,
        caret..(hard_start + row_offsets[2]),
        "Shift+End extends to the end of the row owning the caret, not the hard line end (row offsets {row_offsets:?})"
    );

    // A second Shift+End advances to the end of the NEXT wrapped row.
    cx.simulate_keystrokes("shift-end");
    for _ in 0..4 {
        redraw(cx);
    }
    let selected = block.read_with(cx, |block, _cx| block.selected_range.clone());
    assert_eq!(
        selected,
        caret..(hard_start + row_offsets[3]),
        "a second Shift+End advances to the end of the next wrapped row"
    );

    // Reset the caret into the second wrapped row for the Shift+Home half.
    block.update(cx, |block, cx| block.move_to(caret, cx));
    for _ in 0..4 {
        redraw(cx);
    }

    cx.simulate_keystrokes("shift-home");
    for _ in 0..4 {
        redraw(cx);
    }
    let selected = block.read_with(cx, |block, _cx| block.selected_range.clone());
    assert_eq!(
        selected,
        (hard_start + row_offsets[1])..caret,
        "Shift+Home extends to the start of the row owning the caret, not the hard line start"
    );

    // A second Shift+Home stays on that row: the focus landed on the row
    // start with Downstream affinity, so it keeps painting there instead of
    // crossing the boundary again.
    cx.simulate_keystrokes("shift-home");
    for _ in 0..4 {
        redraw(cx);
    }
    let selected = block.read_with(cx, |block, _cx| block.selected_range.clone());
    assert_eq!(
        selected,
        (hard_start + row_offsets[1])..caret,
        "second Shift+Home is a no-op at the visual row start"
    );
}

#[gpui::test]
async fn select_down_continues_from_empty_range_focus_block(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(
            cx,
            "```\nalpha\nbeta\n```\n\n```\none\ntwo\nthree\n```\n\nthird".to_string(),
            None,
        )
    });

    let (block_id, focus_id, next_id) = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert!(blocks.len() >= 3, "the fixture must render three blocks");
        (
            blocks[0].entity.entity_id(),
            blocks[1].entity.entity_id(),
            blocks[2].entity.entity_id(),
        )
    });
    editor.update(cx, |editor, cx| {
        editor.focus_block(block_id);
        let block = editor.document.block_entity_by_id(block_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    // Extend within the first block, then hand off into the multi-line focus
    // block.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    cx.simulate_keystrokes("shift-down");
    redraw(cx);

    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("the handoff must establish a cross-block selection");
    assert_eq!(cross.anchor.entity_id, block_id);
    assert_eq!(cross.anchor.offset, 0);
    assert_eq!(cross.focus.entity_id, focus_id);

    // The focus block's caret sits at offset 0, so its projected range is
    // empty while it still owns the editor-side selection. The focus block is
    // multi-line, so it CAN extend in-block: only the span-derived ownership
    // flag keeps it an owner and forces the next press through the editor.
    // Under the old range-emptiness rule this flag would drop to false and the
    // press would get stuck inside the focus block.
    let focus_block =
        editor.read_with(cx, |editor, _| editor.document.block_entity_by_id(focus_id).unwrap());
    let (caret, local_range, active) = focus_block.read_with(cx, |block, _| {
        (
            block.cursor_offset(),
            block.selected_range.clone(),
            block.cross_block_selection_active,
        )
    });
    assert_eq!(caret, 0, "the hopped caret must land at the block start");
    assert!(
        local_range.start == local_range.end,
        "the focus block's local range must be empty at the caret, got {local_range:?}"
    );
    assert!(
        active,
        "a caret-0 focus block must still report the editor-owned selection"
    );

    // The discriminator: an empty-range focus block must keep making forward
    // progress instead of stalling. Each further Shift+Down advances the head
    // by exactly one visual row inside the multi-line focus block, and only
    // once the focus block's last row is reached does the selection hop into
    // the third block. The head must never stall at offset 0.

    // Presses 3 and 4 step the head through the focus block's visual rows.
    for expected in [4usize, 8] {
        cx.simulate_keystrokes("shift-down");
        redraw(cx);

        let cross = editor
            .read_with(cx, |editor, _| editor.cross_block_selection)
            .expect("each in-block press must keep the cross-block selection alive");
        assert_eq!(cross.anchor.entity_id, block_id);
        assert_eq!(cross.anchor.offset, 0);
        assert_eq!(cross.focus.entity_id, focus_id);
        assert_eq!(
            cross.focus.offset, expected,
            "each press must advance the head by exactly one visual row and never stall at offset 0"
        );

        let focus_block = editor.read_with(cx, |editor, _| {
            editor.document.block_entity_by_id(focus_id).unwrap()
        });
        let (caret, local_range, editor_range, reversed, active) =
            focus_block.read_with(cx, |block, _| {
                (
                    block.cursor_offset(),
                    block.selected_range.clone(),
                    block.editor_selection_range.clone(),
                    block.selection_reversed,
                    block.cross_block_selection_active,
                )
            });
        assert_eq!(
            caret, expected,
            "the focus block's caret must follow the stepped head"
        );
        assert_eq!(
            local_range, expected..expected,
            "the focus block's local range must stay collapsed at the caret so it never doubles up with the editor-side projection, got {local_range:?}"
        );
        assert_eq!(
            editor_range,
            Some(0..expected),
            "the editor-side projection must cover exactly the stepped span"
        );
        assert!(
            !reversed,
            "the selection must stay forwards while stepping through the focus block"
        );
        assert!(
            active,
            "the focus block must still report the editor-owned selection"
        );
    }

    // Press 5: the head sits on the focus block's last row, so this press hops
    // into the third block; the focus block keeps the range the head passed
    // through.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);

    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("the hop press must keep the cross-block selection alive");
    assert_eq!(cross.anchor.entity_id, block_id);
    assert_eq!(cross.anchor.offset, 0);
    assert_eq!(
        cross.focus.entity_id, next_id,
        "the hop must advance into the third block instead of stalling"
    );
    assert_eq!(
        cross.focus.offset, 0,
        "the hop must land on the third block's only row"
    );

    let focus_block =
        editor.read_with(cx, |editor, _| editor.document.block_entity_by_id(focus_id).unwrap());
    let (visible_len, caret, editor_range) = focus_block.read_with(cx, |block, _| {
        (
            block.visible_len(),
            block.cursor_offset(),
            block.editor_selection_range.clone(),
        )
    });
    assert_eq!(
        caret, 8,
        "the focus block's caret must remain where the head left it"
    );
    assert_eq!(
        editor_range,
        Some(0..visible_len),
        "the passed-through focus block must keep the whole-block editor projection, visible length {visible_len}"
    );
}

#[gpui::test]
async fn select_up_clamps_to_first_line_of_single_block(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "alpha beta gamma".to_string(), None)
    });

    let block_id = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert_eq!(blocks.len(), 1, "the fixture must render a single block");
        blocks[0].entity.entity_id()
    });
    let block = editor
        .read_with(cx, |editor, _| editor.document.block_entity_by_id(block_id).unwrap());
    editor.update(cx, |editor, cx| {
        editor.focus_block(block_id);
        editor
            .document
            .block_entity_by_id(block_id)
            .unwrap()
            .update(cx, |block, cx| block.move_to(5, cx));
    });
    redraw(cx);

    cx.simulate_keystrokes("shift-up");
    redraw(cx);

    editor.read_with(cx, |editor, _| {
        assert!(
            editor.cross_block_selection.is_none(),
            "a single block clamp must stay block-local"
        );
    });
    block.read_with(cx, |block, _| {
        assert_eq!(
            block.selected_range, 0..5,
            "shift-Up mid-line must clamp the head onto the first line start"
        );
        assert!(
            block.selection_reversed,
            "the clamped span must run backwards from the clamp target"
        );
        assert_eq!(
            block.cursor_offset(), 0,
            "the caret must ride the clamped head"
        );
    });

    cx.simulate_keystrokes("shift-up");
    redraw(cx);

    block.read_with(cx, |block, _| {
        assert_eq!(
            block.selected_range, 0..5,
            "a repeat press on the clamp target must leave the selection untouched"
        );
        assert!(block.selection_reversed);
        assert_eq!(block.cursor_offset(), 0);
    });
}

#[gpui::test]
async fn select_down_clamps_to_last_line_of_final_block(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "alpha\n\nbeta".to_string(), None)
    });

    let (first_id, last_id) = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert_eq!(blocks.len(), 2, "the fixture must render two blocks");
        (
            blocks[0].entity.entity_id(),
            blocks[1].entity.entity_id(),
        )
    });
    let last = editor
        .read_with(cx, |editor, _| editor.document.block_entity_by_id(last_id).unwrap());
    let visible_len = last.read_with(cx, |block, _| block.visible_len());
    assert_eq!(visible_len, 4, "beta must render as a four character line");
    editor.update(cx, |editor, cx| {
        editor.focus_block(last_id);
        editor
            .document
            .block_entity_by_id(last_id)
            .unwrap()
            .update(cx, |block, cx| block.move_to(2, cx));
    });
    redraw(cx);

    cx.simulate_keystrokes("shift-down");
    redraw(cx);

    editor.read_with(cx, |editor, _| {
        assert!(
            editor.cross_block_selection.is_none(),
            "the final block clamp must stay block-local"
        );
    });
    let first = editor
        .read_with(cx, |editor, _| editor.document.block_entity_by_id(first_id).unwrap());
    first.read_with(cx, |block, _| {
        assert!(
            block.editor_selection_range.is_none(),
            "the clamp must not project a highlight into the untouched block"
        );
    });
    last.read_with(cx, |block, _| {
        assert_eq!(
            block.selected_range, 2..4,
            "shift-Down mid-line must clamp the head onto the last line end"
        );
        assert!(
            !block.selection_reversed,
            "the clamped span must run forwards from the anchor"
        );
        assert_eq!(
            block.cursor_offset(), 4,
            "the caret must ride the clamped head"
        );
    });

    cx.simulate_keystrokes("shift-down");
    redraw(cx);

    last.read_with(cx, |block, _| {
        assert_eq!(
            block.selected_range, 2..4,
            "a repeat press on the clamp target must leave the selection untouched"
        );
        assert!(!block.selection_reversed);
        assert_eq!(block.cursor_offset(), 4);
    });
}

#[gpui::test]
async fn select_down_steps_one_row_then_clamps_at_code_block_last_row(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "```\nl1\nl2\nl3\n```".to_string(), None)
    });

    let block_id = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert_eq!(
            blocks.len(),
            1,
            "the fenced block must render as a single block"
        );
        blocks[0].entity.entity_id()
    });
    let block = editor
        .read_with(cx, |editor, _| editor.document.block_entity_by_id(block_id).unwrap());
    let visible_len = block.read_with(cx, |block, _| block.visible_len());
    assert_eq!(
        visible_len, 8,
        "the code block must paint three two character rows"
    );
    editor.update(cx, |editor, cx| {
        editor.focus_block(block_id);
        editor
            .document
            .block_entity_by_id(block_id)
            .unwrap()
            .update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    block.read_with(cx, |block, _| {
        assert_eq!(
            block.cursor_offset(), 3,
            "the first press must advance exactly one visual row"
        );
    });

    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    block.read_with(cx, |block, _| {
        assert_eq!(
            block.cursor_offset(), 6,
            "the second press must advance exactly one more visual row"
        );
    });

    // No row exists below the last one, so the extra press clamps instead.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    block.read_with(cx, |block, _| {
        assert_eq!(
            block.selected_range, 0..8,
            "the extra press must clamp the head onto the last row end"
        );
        assert!(!block.selection_reversed);
        assert_eq!(
            block.cursor_offset(), 8,
            "the caret must ride the clamped head"
        );
    });

    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    block.read_with(cx, |block, _| {
        assert_eq!(
            block.selected_range, 0..8,
            "a repeat press on the clamp target must be inert"
        );
        assert_eq!(block.cursor_offset(), 8);
    });
}

#[gpui::test]
async fn select_up_steps_one_row_then_clamps_at_code_block_first_row(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "```\nl1\nl2\nl3\n```".to_string(), None)
    });

    let block_id = editor.read_with(cx, |editor, _| {
        editor.document.visible_blocks()[0].entity.entity_id()
    });
    let block = editor
        .read_with(cx, |editor, _| editor.document.block_entity_by_id(block_id).unwrap());
    let visible_len = block.read_with(cx, |block, _| block.visible_len());
    editor.update(cx, |editor, cx| {
        editor.focus_block(block_id);
        editor
            .document
            .block_entity_by_id(block_id)
            .unwrap()
            .update(cx, |block, cx| block.move_to(visible_len, cx));
    });
    redraw(cx);

    cx.simulate_keystrokes("shift-up");
    redraw(cx);
    block.read_with(cx, |block, _| {
        assert_eq!(
            block.cursor_offset(), 5,
            "the first press must step back one visual row while keeping the caret column, landing on l2's end"
        );
    });

    cx.simulate_keystrokes("shift-up");
    redraw(cx);
    block.read_with(cx, |block, _| {
        assert_eq!(
            block.cursor_offset(), 2,
            "the second press must step back one more visual row, landing on l1's end"
        );
    });

    // Park explicitly at the first row's end so the next press has nowhere left
    // to step and must clamp instead.
    editor.update(cx, |editor, cx| {
        editor
            .document
            .block_entity_by_id(block_id)
            .unwrap()
            .update(cx, |block, cx| block.move_to(2, cx));
    });
    redraw(cx);

    cx.simulate_keystrokes("shift-up");
    redraw(cx);
    block.read_with(cx, |block, _| {
        assert_eq!(
            block.selected_range, 0..2,
            "the mirrored press must clamp the head onto the first row start"
        );
        assert!(
            block.selection_reversed,
            "an upward clamp must run backwards from the anchor"
        );
        assert_eq!(
            block.cursor_offset(), 0,
            "the caret must ride the clamped head"
        );
    });

    cx.simulate_keystrokes("shift-up");
    redraw(cx);
    block.read_with(cx, |block, _| {
        assert_eq!(
            block.selected_range, 0..2,
            "a repeat press on the clamp target must be inert"
        );
        assert!(block.selection_reversed);
        assert_eq!(block.cursor_offset(), 0);
    });
}

#[gpui::test]
async fn select_up_clamps_at_first_line_in_source_mode(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(
            cx,
            "first paragraph\nsecond line here\n\nthird".to_string(),
            None,
        )
    });
    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the fixture must enter source mode"
        );
    });

    let block_id = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert!(
            !blocks.is_empty(),
            "source mode must render at least one block"
        );
        blocks[0].entity.entity_id()
    });
    let block = editor
        .read_with(cx, |editor, _| editor.document.block_entity_by_id(block_id).unwrap());
    editor.update(cx, |editor, cx| {
        editor.focus_block(block_id);
        editor
            .document
            .block_entity_by_id(block_id)
            .unwrap()
            .update(cx, |block, cx| block.move_to(5, cx));
    });
    redraw(cx);

    cx.simulate_keystrokes("shift-up");
    redraw(cx);
    block.read_with(cx, |block, _| {
        assert_eq!(
            block.selected_range, 0..5,
            "source mode shift-Up must clamp onto the first line start"
        );
        assert!(block.selection_reversed);
        assert_eq!(
            block.cursor_offset(), 0,
            "the caret must ride the clamped head"
        );
    });

    cx.simulate_keystrokes("shift-up");
    redraw(cx);
    block.read_with(cx, |block, _| {
        assert_eq!(
            block.selected_range, 0..5,
            "a repeat press on the clamp target must be inert"
        );
        assert_eq!(block.cursor_offset(), 0);
    });
}

#[gpui::test]
async fn select_down_clamps_focus_endpoint_and_preserves_anchor(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(
            cx,
            "alpha\n\n```\nl1\nl2\nl3\n```\n\nbeta gamma delta epsilon".to_string(),
            None,
        )
    });

    let (alpha_id, code_id, beta_id) = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert!(
            blocks.len() >= 3,
            "the fixture must render three blocks, got {}",
            blocks.len()
        );
        (
            blocks[0].entity.entity_id(),
            blocks[1].entity.entity_id(),
            blocks[2].entity.entity_id(),
        )
    });
    let beta = editor
        .read_with(cx, |editor, _| editor.document.block_entity_by_id(beta_id).unwrap());
    let beta_len = beta.read_with(cx, |block, _| block.visible_len());
    editor.update(cx, |editor, cx| {
        editor.focus_block(alpha_id);
        editor
            .document
            .block_entity_by_id(alpha_id)
            .unwrap()
            .update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    // Hop out of the anchor block, then step the head down the two inner rows.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    editor.read_with(cx, |editor, _| {
        let selection = editor
            .cross_block_selection
            .expect("the presses must establish and keep a cross-block selection");
        assert_eq!(
            selection.focus.entity_id, code_id,
            "the head must still be inside the code block"
        );
        assert_eq!(
            selection.focus.offset, 6,
            "two presses must step the head to the code block's last row"
        );
        assert_eq!(selection.anchor.entity_id, alpha_id);
        assert_eq!(selection.anchor.offset, 0);
    });

    // Step out of the code block into the final block.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    let (before_selection, before_caret) = editor.read_with(cx, |editor, _| {
        let selection = editor
            .cross_block_selection
            .expect("the hop must preserve the cross-block selection");
        let caret = editor
            .document
            .block_entity_by_id(selection.focus.entity_id)
            .unwrap()
            .read_with(cx, |block, _| block.cursor_offset());
        (selection, caret)
    });
    assert_eq!(
        before_selection.focus.entity_id, beta_id,
        "the head must hop into the final block"
    );
    assert!(
        before_caret < beta_len,
        "the head must enter the final block short of its end so the next press clamps, got {before_caret} of {beta_len}"
    );

    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    editor.read_with(cx, |editor, _| {
        let selection = editor
            .cross_block_selection
            .expect("the clamp must preserve the cross-block selection");
        assert_eq!(
            selection.anchor.entity_id, alpha_id,
            "the anchor block must not move during a clamp"
        );
        assert_eq!(
            selection.anchor.offset, 0,
            "the anchor offset must not move during a clamp"
        );
        assert_eq!(selection.focus.entity_id, beta_id);
        assert_eq!(
            selection.focus.offset, beta_len,
            "the focus endpoint must clamp onto the final block's last row end"
        );
        editor
            .document
            .block_entity_by_id(beta_id)
            .unwrap()
            .read_with(cx, |block, _| {
                assert_eq!(
                    block.cursor_offset(), beta_len,
                    "the caret must ride the clamped head"
                );
            });
        editor
            .document
            .block_entity_by_id(alpha_id)
            .unwrap()
            .read_with(cx, |block, _| {
                assert_eq!(
                    block.editor_selection_range,
                    Some(0..block.visible_len()),
                    "the anchor block must keep its whole-block editor projection"
                );
            });
    });

    let clamped = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("the clamp must preserve the cross-block selection");

    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    editor.read_with(cx, |editor, _| {
        let selection = editor
            .cross_block_selection
            .expect("a repeat press must not dissolve the selection");
        assert_eq!(
            selection, clamped,
            "a repeat press on the clamp target must leave the endpoints untouched"
        );
        editor
            .document
            .block_entity_by_id(beta_id)
            .unwrap()
            .read_with(cx, |block, _| {
                assert_eq!(
                    block.cursor_offset(), beta_len,
                    "a repeat press must not move the caret"
                );
            });
    });
}

#[gpui::test]
async fn select_down_hops_into_next_block_instead_of_clamping(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "one\n\ntwo\n\nthree".to_string(), None)
    });

    let (middle_id, last_id) = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert_eq!(blocks.len(), 3, "the fixture must render three blocks");
        (
            blocks[1].entity.entity_id(),
            blocks[2].entity.entity_id(),
        )
    });
    editor.update(cx, |editor, cx| {
        editor.focus_block(middle_id);
        editor
            .document
            .block_entity_by_id(middle_id)
            .unwrap()
            .update(cx, |block, cx| block.move_to(2, cx));
    });
    redraw(cx);

    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    editor.read_with(cx, |editor, _| {
        let selection = editor
            .cross_block_selection
            .expect("a live neighbour hop must still establish the selection");
        assert_eq!(
            selection.focus.entity_id, last_id,
            "the clamp must not swallow a hop into a block that still exists"
        );
        assert_eq!(
            selection.focus.offset, 2,
            "a downward hop keeps the caret column, so the head lands at the same column in the neighbour's first row"
        );
        assert_eq!(selection.anchor.entity_id, middle_id);
        assert_eq!(selection.anchor.offset, 2);
    });
}

#[gpui::test]
async fn select_vertical_clamps_at_document_edges(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "alpha\n\nbeta".to_string(), None)
    });

    let (block_id, next_id) = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert!(blocks.len() >= 2, "the fixture must render two blocks");
        (
            blocks[0].entity.entity_id(),
            blocks[1].entity.entity_id(),
        )
    });
    editor.update(cx, |editor, cx| {
        editor.focus_block(block_id);
        let block = editor.document.block_entity_by_id(block_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    // Above the first block there is nothing left to select, and no selection
    // may appear from the failed attempt.
    cx.simulate_keystrokes("shift-up");
    redraw(cx);

    editor.read_with(cx, |editor, _| {
        assert!(
            editor.cross_block_selection.is_none(),
            "stepping above the first block must not start a cross-block selection"
        );
        let block = editor.document.block_entity_by_id(block_id).unwrap();
        block.read_with(cx, |block, _| {
            assert!(
                block.selected_range.start == block.selected_range.end,
                "stepping above the first block must not select anything, got {:?}",
                block.selected_range
            );
            assert!(!block.selection_reversed);
        });
    });

    // Establish a downward selection, then try to step past the last block.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("Shift+Down from the first block must hop into the second");
    assert_eq!(cross.anchor.entity_id, block_id);
    assert_eq!(cross.focus.entity_id, next_id);

    // Past the last block there is no neighbour to hop into, so the press clamps
    // the focus endpoint onto the last block's final row instead of dissolving
    // the selection. The anchor endpoint must not move.
    let last_len = editor.read_with(cx, |editor, _| {
        editor
            .document
            .block_entity_by_id(next_id)
            .unwrap()
            .read_with(cx, |block, _| block.visible_len())
    });

    cx.simulate_keystrokes("shift-down");
    redraw(cx);

    let clamped = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("stepping past the last block must clamp, not dissolve");
    assert_eq!(clamped.anchor.entity_id, block_id);
    assert_eq!(
        clamped.anchor.offset, 0,
        "the anchor endpoint must not move during a clamp"
    );
    assert_eq!(clamped.focus.entity_id, next_id);
    assert_eq!(
        clamped.focus.offset, last_len,
        "the focus endpoint must clamp onto the last block's final row end"
    );
    editor.read_with(cx, |editor, _| {
        editor
            .document
            .block_entity_by_id(next_id)
            .unwrap()
            .read_with(cx, |block, _| {
                assert_eq!(
                    block.cursor_offset(), last_len,
                    "the caret must ride the clamped head"
                );
            })
    });

    // A second press lands on the same target and must be inert.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);

    assert_eq!(
        editor.read_with(cx, |editor, _| editor.cross_block_selection),
        Some(clamped),
        "a repeat press on the clamp target must leave the selection untouched"
    );
}

#[gpui::test]
async fn select_down_extends_across_rendered_table(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(
            cx,
            "alpha\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n\nafter".to_string(),
            None,
        )
    });

    // Step 1: pin the visible-block layout. Table cells are NOT visible blocks;
    // the table CONTAINER is. Every assertion message below prints this layout
    // so a failure identifies the block order that produced it.
    let (block0_id, _block1_id, block2_id, table_id, layout) =
        editor.read_with(cx, |editor, cx| {
            let blocks = editor.document.visible_blocks();
            let layout = blocks
                .iter()
                .map(|visible| {
                    let id = visible.entity.entity_id();
                    let block = visible.entity.read(cx);
                    format!(
                        "  id={id:?} kind={:?} display_text={:?} visible_len={}",
                        block.kind(),
                        block.display_text(),
                        block.visible_len()
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            assert_eq!(
                blocks.len(),
                3,
                "step 1: fixture must render exactly 3 visible blocks, got {}:\n{}",
                blocks.len(),
                layout
            );
            let mut table_id = None;
            for visible in blocks.iter() {
                if visible.entity.read(cx).kind() == BlockKind::Table {
                    table_id = Some(visible.entity.entity_id());
                }
            }
            (
                blocks[0].entity.entity_id(),
                blocks[1].entity.entity_id(),
                blocks[2].entity.entity_id(),
                table_id.expect("step 1: fixture must contain a table container block"),
                layout,
            )
        });

    // Resolve the table's cell ids from the runtime so the new cell-granular
    // contract can be asserted exactly: header cells h0/h1, then first body
    // row cells r0c0/r0c1. entity_id() takes no arguments.
    let (h0_id, _h1_id, r0c0_id, _r0c1_id) = editor.read_with(cx, |editor, cx| {
        editor
            .document
            .block_entity_by_id(table_id)
            .unwrap()
            .read_with(cx, |block, _| {
                let runtime = block
                    .table_runtime
                    .clone()
                    .expect("table runtime");
                (
                    runtime.header[0].entity_id(),
                    runtime.header[1].entity_id(),
                    runtime.rows[0][0].entity_id(),
                    runtime.rows[0][1].entity_id(),
                )
            })
    });

    // Step 2: focus the first paragraph and park the caret at offset 0.
    editor.update(cx, |editor, cx| {
        editor.focus_block(block0_id);
        let block = editor.document.block_entity_by_id(block0_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    // Step 3: first Shift+Down. Print the cross selection and the emitting
    // paragraph's local state.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    let cross = editor.read_with(cx, |editor, _| editor.cross_block_selection);
    let cross_desc = match cross {
        Some(c) => format!(
            "Some(anchor={:?}@{}, focus={:?}@{})",
            c.anchor.entity_id, c.anchor.offset, c.focus.entity_id, c.focus.offset
        ),
        None => "None".to_string(),
    };
    let paragraph0 =
        editor.read_with(cx, |editor, _| editor.document.block_entity_by_id(block0_id).unwrap());
    let (para_caret, para_range, para_active) =
        paragraph0.read_with(cx, |block, _| {
            (
                block.cursor_offset(),
                block.selected_range.clone(),
                block.cross_block_selection_active,
            )
        });
    assert!(
        cross.is_some(),
        "step 3: first Shift+Down must establish a cross-block selection; \
         cross={cross_desc}, layout=\n{layout}, paragraph caret={para_caret}, \
         selected_range={para_range:?}, cross_block_selection_active={para_active}"
    );

    // Step 4: after the first Shift+Down the head must have landed on the
    // first HEADER CELL, not on the table container. This block measures the
    // state after press #1.
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("step 4: the cross-block selection must exist after the first Shift+Down");
    assert_eq!(
        cross.anchor.entity_id, block0_id,
        "step 4: the anchor must stay on the first paragraph; layout=\n{layout}"
    );
    assert_eq!(
        cross.anchor.offset, 0,
        "step 4: the anchor offset must stay 0; layout=\n{layout}"
    );
    assert_eq!(
        (cross.focus.entity_id, cross.focus.offset),
        (h0_id, 0),
        "step 4: the first Shift+Down must land the head on the first header cell, not the table container; \
         measured focus={:?}@{}, first header cell={h0_id:?}@0, layout=\n{layout}",
        cross.focus.entity_id, cross.focus.offset
    );
    let table_block =
        editor.read_with(cx, |editor, _| editor.document.block_entity_by_id(table_id).unwrap());
    let (table_caret, table_range, table_editor_range, table_active, table_visible_len) =
        table_block.read_with(cx, |block, _| {
            (
                block.cursor_offset(),
                block.selected_range.clone(),
                block.editor_selection_range.clone(),
                block.cross_block_selection_active,
                block.visible_len(),
            )
        });
    // Surface the measured table-container state for the report.
    println!(
        "step 4 table container: cursor_offset={table_caret}, \
         selected_range={table_range:?}, editor_selection_range={table_editor_range:?}, \
         cross_block_selection_active={table_active}, visible_len={table_visible_len}"
    );

    // Step 4b: second Shift+Down. The head must advance exactly one row inside
    // the table, from the first header cell onto the first body row's first
    // cell. This block measures the state after press #2.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("step 4b: the cross-block selection must survive the second Shift+Down");
    println!(
        "step 4b measured focus after second Shift+Down: {:?}@{}",
        cross.focus.entity_id, cross.focus.offset
    );
    assert_eq!(
        (cross.anchor.entity_id, cross.anchor.offset),
        (block0_id, 0),
        "step 4b: the anchor must stay on the first paragraph; layout=\n{layout}"
    );
    assert_eq!(
        (cross.focus.entity_id, cross.focus.offset),
        (r0c0_id, 0),
        "step 4b: the second Shift+Down must advance exactly one row inside the table, onto the first body row's first cell; \
         measured focus={:?}@{}, first body row first cell={r0c0_id:?}@0, layout=\n{layout}",
        cross.focus.entity_id, cross.focus.offset
    );

    // Step 5: third Shift+Down. THE KEY DISCRIMINATOR: the head must advance
    // past the table onto the third visible block ("after") at offset 0.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("step 5: the cross-block selection must survive the third Shift+Down");
    println!(
        "step 5 cross selection after third Shift+Down: anchor={:?}@{}, focus={:?}@{}",
        cross.anchor.entity_id, cross.anchor.offset, cross.focus.entity_id, cross.focus.offset
    );
    assert_eq!(
        cross.anchor.entity_id, block0_id,
        "step 5: the anchor must stay on the first paragraph; layout=\n{layout}"
    );
    assert_eq!(
        cross.anchor.offset, 0,
        "step 5: the anchor offset must stay 0; layout=\n{layout}"
    );
    let focused_block = editor
        .read_with(cx, |editor, _| editor.document.block_entity_by_id(cross.focus.entity_id));
    let focused_display = focused_block
        .map(|block| block.read_with(cx, |block, _| block.display_text().to_string()))
        .unwrap_or_else(|| "<no such block>".to_string());
    assert_eq!(
        (cross.focus.entity_id, cross.focus.offset),
        (block2_id, 0),
        "step 5: the third Shift+Down must advance past the table onto the third visible block; \
         measured focus={:?}@{} (display_text={focused_display:?}), \
         expected third block={block2_id:?}@0, layout=\n{layout}",
        cross.focus.entity_id,
        cross.focus.offset
    );

    // Step 5b: fourth Shift+Down at the document end. There is no fifth visible
    // block to hop into, so the press clamps the focus endpoint onto the last
    // visible block's final row instead of being a no-op.
    let block2_len = editor.read_with(cx, |editor, _| {
        editor
            .document
            .block_entity_by_id(block2_id)
            .unwrap()
            .read_with(cx, |block, _| block.visible_len())
    });
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("step 5b: the cross-block selection must survive the document-end Shift+Down");
    assert_eq!(
        cross.anchor.entity_id, block0_id,
        "step 5b: the anchor must stay on the first paragraph; layout=\n{layout}"
    );
    assert_eq!(
        (cross.focus.entity_id, cross.focus.offset),
        (block2_id, block2_len),
        "step 5b: the fourth Shift+Down at the document end must clamp the focus endpoint onto the last visible block's final row end; measured focus={:?}@{} (visible_len={block2_len}), expected={block2_id:?}@{block2_len}, layout=\n{layout}",
        cross.focus.entity_id,
        cross.focus.offset
    );

    // Step 6: Shift+Up must pull the head back onto the TABLE CONTAINER
    // (container-granular pull-back of an existing cross-block selection).
    cx.simulate_keystrokes("shift-up");
    redraw(cx);
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("step 6: the cross-block selection must still exist after Shift+Up");
    println!(
        "step 6 measured focus after shift-up: {:?}@{}",
        cross.focus.entity_id, cross.focus.offset
    );
    assert_eq!(
        cross.focus.entity_id, table_id,
        "step 6: Shift+Up must return the focus endpoint to the table container; \
         measured focus={:?}@{}, table container={table_id:?}, layout=\n{layout}",
        cross.focus.entity_id, cross.focus.offset
    );
}

#[gpui::test]
async fn select_down_across_rendered_table_highlights_cells(cx: &mut TestAppContext) {
    use crate::components::TableAxisHighlight;

    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(
            cx,
            "alpha\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n\nafter".to_string(),
            None,
        )
    });

    // Pin the visible-block layout and the table container id, exactly like
    // select_down_extends_across_rendered_table. Every assertion message below
    // prints this layout so a failure identifies the block order that produced it.
    let (block0_id, block2_id, table_id, layout) =
        editor.read_with(cx, |editor, cx| {
            let blocks = editor.document.visible_blocks();
            let layout = blocks
                .iter()
                .map(|visible| {
                    let id = visible.entity.entity_id();
                    let block = visible.entity.read(cx);
                    format!(
                        "  id={id:?} kind={:?} display_text={:?} visible_len={}",
                        block.kind(),
                        block.display_text(),
                        block.visible_len()
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            assert_eq!(
                blocks.len(),
                3,
                "setup: fixture must render exactly 3 visible blocks, got {}:\n{}",
                blocks.len(),
                layout
            );
            let mut table_id = None;
            for visible in blocks.iter() {
                if visible.entity.read(cx).kind() == BlockKind::Table {
                    table_id = Some(visible.entity.entity_id());
                }
            }
            (
                blocks[0].entity.entity_id(),
                blocks[2].entity.entity_id(),
                table_id.expect("setup: fixture must contain a table container block"),
                layout,
            )
        });

    // Resolve the table's cell ids from the runtime so the new cell-granular
    // contract can be asserted exactly: header cells h0/h1, then first body
    // row cells r0c0/r0c1. entity_id() takes no arguments.
    let (h0_id, _h1_id, r0c0_id, _r0c1_id) = editor.read_with(cx, |editor, cx| {
        editor
            .document
            .block_entity_by_id(table_id)
            .unwrap()
            .read_with(cx, |block, _| {
                let runtime = block
                    .table_runtime
                    .clone()
                    .expect("table runtime");
                (
                    runtime.header[0].entity_id(),
                    runtime.header[1].entity_id(),
                    runtime.rows[0][0].entity_id(),
                    runtime.rows[0][1].entity_id(),
                )
            })
    });

    // Focus the first paragraph and park the caret at offset 0.
    editor.update(cx, |editor, cx| {
        editor.focus_block(block0_id);
        let block = editor.document.block_entity_by_id(block0_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    // Local collector: walks the table runtime's header cells ("h0", "h1", ...)
    // then body rows ("r0c0", "r0c1", ...) in visual order, returning each
    // cell's axis highlight alongside its address so failures name the cell.
    let collect_highlights = |cx: &mut TestAppContext| -> (Vec<TableAxisHighlight>, Vec<String>) {
        editor
            .read_with(cx, |editor, _| {
                editor.document.block_entity_by_id(table_id).unwrap()
            })
            .read_with(cx, |block, cx| {
                let runtime = block
                    .table_runtime
                    .clone()
                    .expect("collector: table container must expose a table runtime");
                let mut highlights = Vec::new();
                let mut addresses = Vec::new();
                for (column, cell) in runtime.header.iter().enumerate() {
                    addresses.push(format!("h{column}"));
                    highlights.push(cell.read(cx).table_axis_highlight);
                }
                for (row_index, row) in runtime.rows.iter().enumerate() {
                    for (column, cell) in row.iter().enumerate() {
                        addresses.push(format!("r{row_index}c{column}"));
                        highlights.push(cell.read(cx).table_axis_highlight);
                    }
                }
                (highlights, addresses)
            })
    };
    let describe = |highlights: &[TableAxisHighlight], addresses: &[String]| -> String {
        addresses
            .iter()
            .zip(highlights.iter())
            .map(|(address, highlight)| format!("{address}={highlight:?}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let describe_cross = |cross: Option<super::CrossBlockSelection>| -> String {
        match cross {
            Some(cross) => format!(
                "Some(anchor={:?}@{}, focus={:?}@{})",
                cross.anchor.entity_id,
                cross.anchor.offset,
                cross.focus.entity_id,
                cross.focus.offset
            ),
            None => "None".to_string(),
        }
    };

    // Phase 1: baseline. No cross-block selection exists yet, so every cell
    // highlight must read as None.
    let (highlights, addresses) = collect_highlights(cx);
    let measured = describe(&highlights, &addresses);
    println!("phase 1 baseline highlights: [{measured}]");
    assert_eq!(
        highlights.len(),
        4,
        "phase 1: fixture must expose 2 header + 2 body cells, got {} at {:?}",
        highlights.len(),
        addresses
    );
    assert!(
        highlights
            .iter()
            .all(|highlight| *highlight == TableAxisHighlight::None),
        "phase 1: baseline cell highlights must all be None; measured=[{measured}], layout=\n{layout}"
    );

    // Phase 2: press #1 of Shift+Down. The head must land on the FIRST HEADER
    // CELL at offset 0, and only the first header row is covered: exactly h0
    // highlights Selected while h1, r0c0, and r0c1 stay None.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    let cross = editor.read_with(cx, |editor, _| editor.cross_block_selection);
    let cross_desc = describe_cross(cross);
    let (highlights, addresses) = collect_highlights(cx);
    let measured = describe(&highlights, &addresses);
    println!("phase 2 highlights after first shift-down: [{measured}]");
    assert!(
        cross.is_some(),
        "phase 2: first shift-down must establish a cross-block selection; cross={cross_desc}, highlights=[{measured}], layout=\n{layout}"
    );
    let cross = cross.expect("phase 2: cross-block selection must exist (asserted above)");
    assert_eq!(
        (cross.focus.entity_id, cross.focus.offset),
        (h0_id, 0),
        "phase 2: focus must be the first header cell at offset 0; measured=({:?}, {}), expected=({h0_id:?}, 0), cross={cross_desc}, highlights=[{measured}], layout=\n{layout}",
        cross.focus.entity_id,
        cross.focus.offset
    );
    assert_eq!(
        highlights,
        vec![
            TableAxisHighlight::Selected,
            TableAxisHighlight::None,
            TableAxisHighlight::None,
            TableAxisHighlight::None,
        ],
        "phase 2: only the first header row is covered, so exactly h0 is Selected while h1, r0c0, and r0c1 stay None; measured=[{measured}], expected=[h0=Selected, h1=None, r0c0=None, r0c1=None], cross={cross_desc}, layout=\n{layout}"
    );

    // Phase 2b: press #2 of Shift+Down. The head must advance exactly one row
    // inside the table onto the first body row's first cell; the covered cell
    // set is now h0, h1, and r0c0 (row-major span), with r0c1 still None.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    let cross = editor.read_with(cx, |editor, _| editor.cross_block_selection);
    let cross_desc = describe_cross(cross);
    let (highlights, addresses) = collect_highlights(cx);
    let measured = describe(&highlights, &addresses);
    println!("phase 2b highlights after second shift-down: [{measured}]");
    assert!(
        cross.is_some(),
        "phase 2b: cross-block selection must survive the second shift-down; cross={cross_desc}, highlights=[{measured}], layout=\n{layout}"
    );
    let cross = cross.expect("phase 2b: cross-block selection must exist (asserted above)");
    assert_eq!(
        (cross.focus.entity_id, cross.focus.offset),
        (r0c0_id, 0),
        "phase 2b: focus must be the first body row's first cell at offset 0; measured=({:?}, {}), expected=({r0c0_id:?}, 0), cross={cross_desc}, highlights=[{measured}], layout=\n{layout}",
        cross.focus.entity_id,
        cross.focus.offset
    );
    assert_eq!(
        highlights,
        vec![
            TableAxisHighlight::Selected,
            TableAxisHighlight::Selected,
            TableAxisHighlight::Selected,
            TableAxisHighlight::None,
        ],
        "phase 2b: the covered cell set must be exactly h0, h1, and r0c0 Selected with r0c1 None; measured=[{measured}], expected=[h0=Selected, h1=Selected, r0c0=Selected, r0c1=None], cross={cross_desc}, layout=\n{layout}"
    );

    // Phase 3: press #3 of Shift+Down. The head must advance past the table
    // onto the third visible block ("after") at offset 0, and the whole table
    // (h0, h1, r0c0, r0c1) must STAY Selected because the selection covers it.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    let cross = editor.read_with(cx, |editor, _| editor.cross_block_selection);
    let cross_desc = describe_cross(cross);
    let (highlights, addresses) = collect_highlights(cx);
    let measured = describe(&highlights, &addresses);
    println!("phase 3 highlights after third shift-down: [{measured}]");
    assert!(
        cross.is_some(),
        "phase 3: cross-block selection must survive the third shift-down; cross={cross_desc}, highlights=[{measured}], layout=\n{layout}"
    );
    let cross = cross.expect("phase 3: cross-block selection must exist (asserted above)");
    assert_eq!(
        (cross.focus.entity_id, cross.focus.offset),
        (block2_id, 0),
        "phase 3: the third shift-down must leave focus on the third visible block at offset 0; measured=({:?}, {}), expected=({block2_id:?}, 0), cross={cross_desc}, highlights=[{measured}], layout=\n{layout}",
        cross.focus.entity_id,
        cross.focus.offset
    );
    assert!(
        highlights
            .iter()
            .all(|highlight| *highlight == TableAxisHighlight::Selected),
        "phase 3: cell highlights must stay Selected while the head is past the covered table; measured=[{measured}], cross={cross_desc}, layout=\n{layout}"
    );

    // Phase 4: Shift+Up (press #4 overall). The head must return to the table
    // container (container-granular pull-back), and the cells must stay
    // Selected because the table is still covered (h0, h1, r0c0, r0c1).
    cx.simulate_keystrokes("shift-up");
    redraw(cx);
    let cross = editor.read_with(cx, |editor, _| editor.cross_block_selection);
    let cross_desc = describe_cross(cross);
    let (highlights, addresses) = collect_highlights(cx);
    let measured = describe(&highlights, &addresses);
    println!("phase 4 highlights after shift-up: [{measured}]");
    assert!(
        cross.is_some(),
        "phase 4: cross-block selection must survive shift-up; cross={cross_desc}, highlights=[{measured}], layout=\n{layout}"
    );
    let cross = cross.expect("phase 4: cross-block selection must exist (asserted above)");
    assert_eq!(
        cross.focus.entity_id, table_id,
        "phase 4: shift-up must return the focus endpoint to the table container; measured focus=({:?}, {}), table container={table_id:?}, cross={cross_desc}, highlights=[{measured}], layout=\n{layout}",
        cross.focus.entity_id,
        cross.focus.offset
    );
    assert!(
        highlights
            .iter()
            .all(|highlight| *highlight == TableAxisHighlight::Selected),
        "phase 4: cell highlights must stay Selected while the head sits on the table; measured=[{measured}], cross={cross_desc}, layout=\n{layout}"
    );

    // Phase 5: final Shift+Up. The selection must dissolve and every cell
    // highlight (h0, h1, r0c0, r0c1) must return to None.
    cx.simulate_keystrokes("shift-up");
    redraw(cx);
    let cross = editor.read_with(cx, |editor, _| editor.cross_block_selection);
    let cross_desc = describe_cross(cross);
    let (highlights, addresses) = collect_highlights(cx);
    let measured = describe(&highlights, &addresses);
    println!("phase 5 highlights after final shift-up: [{measured}]");
    assert!(
        cross.is_none(),
        "phase 5: final shift-up must dissolve the cross-block selection; cross={cross_desc}, highlights=[{measured}], layout=\n{layout}"
    );
    assert!(
        highlights
            .iter()
            .all(|highlight| *highlight == TableAxisHighlight::None),
        "phase 5: cell highlights must all return to None; measured=[{measured}], cross={cross_desc}, layout=\n{layout}"
    );
}

#[gpui::test]
async fn select_up_dissolves_cross_block_selection(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(
            cx,
            "```\nalpha\nbeta\n```\n\nsecond".to_string(),
            None,
        )
    });

    let (block_id, focus_id) = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert!(blocks.len() >= 2, "the fixture must render two blocks");
        (
            blocks[0].entity.entity_id(),
            blocks[1].entity.entity_id(),
        )
    });
    editor.update(cx, |editor, cx| {
        editor.focus_block(block_id);
        let block = editor.document.block_entity_by_id(block_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    // Extend within the block, then hand off into the second block.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    cx.simulate_keystrokes("shift-down");
    redraw(cx);

    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("the handoff must establish a cross-block selection");
    assert_eq!(cross.anchor.entity_id, block_id);
    assert_eq!(cross.focus.entity_id, focus_id);

    // Stepping back up lands on the anchor block and must collapse the
    // editor-wide selection back to a plain block-local one.
    cx.simulate_keystrokes("shift-up");
    redraw(cx);

    assert!(
        editor
            .read_with(cx, |editor, _| editor.cross_block_selection)
            .is_none(),
        "returning to the anchor block must dissolve the cross-block selection"
    );

    let line_starts = editor.read_with(cx, |editor, _| {
        let block = editor.document.block_entity_by_id(block_id).unwrap();
        block.read_with(cx, |block, _| vertical_selection_line_starts(block.display_text()))
    });

    let block =
        editor.read_with(cx, |editor, _| editor.document.block_entity_by_id(block_id).unwrap());
    let (selected_range, reversed, editor_range, active) =
        block.read_with(cx, |block, _| {
            (
                block.selected_range.clone(),
                block.selection_reversed,
                block.editor_selection_range.clone(),
                block.cross_block_selection_active,
            )
        });
    assert_eq!(
        selected_range,
        0..line_starts[1],
        "the anchor block must keep a block-local selection from the anchor to the focus offset, lines {line_starts:?}"
    );
    assert!(
        !reversed,
        "the dissolved selection must stay forward from the anchor"
    );
    assert!(
        editor_range.is_none(),
        "no editor-owned projection may survive the dissolve"
    );
    assert!(
        !active,
        "the anchor block must release the editor-owned selection flag"
    );

    editor.read_with(cx, |editor, _| {
        let focus_block = editor.document.block_entity_by_id(focus_id).unwrap();
        focus_block.read_with(cx, |block, _| {
            assert!(
                !block.cross_block_selection_active,
                "the focus block must also release the editor-owned selection flag"
            );
        });
    });
}

#[gpui::test]
async fn rendered_heading_home_end_target_current_visual_row(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(
            cx,
            "# Alpha beta gamma delta\n\nSecond paragraph with enough words to be a separate block.\n".to_string(),
            None,
        )
    });

    let (heading_id, display_text) = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert_eq!(blocks.len(), 2, "the fixture must render two blocks");
        let heading = &blocks[0].entity;
        (
            heading.entity_id(),
            heading.read_with(cx, |block, _| {
                assert!(
                    matches!(block.kind(), BlockKind::Heading { level: 1 }),
                    "the first block must be the level-1 heading"
                );
                block.display_text().to_string()
            }),
        )
    });
    assert_eq!(
        display_text,
        "Alpha beta gamma delta",
        "the rendered heading must project its display text without the marker"
    );

    let heading = editor.read_with(cx, |editor, _| {
        editor.document.block_entity_by_id(heading_id).unwrap()
    });
    editor.update(cx, |editor, _| editor.focus_block(heading_id));
    heading.update(cx, |block, cx| block.move_to(6, cx));
    for _ in 0..4 {
        redraw(cx);
    }

    cx.simulate_keystrokes("home");
    for _ in 0..4 {
        redraw(cx);
    }
    let selected = heading.read_with(cx, |b, _| b.selected_range.clone());
    assert_eq!(
        selected,
        0..0,
        "Home in a rendered heading must target the current visual row start"
    );

    heading.update(cx, |block, cx| block.move_to(6, cx));
    for _ in 0..4 {
        redraw(cx);
    }
    cx.simulate_keystrokes("end");
    for _ in 0..4 {
        redraw(cx);
    }
    let selected = heading.read_with(cx, |b, _| b.selected_range.clone());
    assert_eq!(
        selected,
        display_text.len()..display_text.len(),
        "End in a rendered heading must target the current visual row end"
    );
}

#[gpui::test]
async fn source_mode_home_end_target_visible_row_not_block_bounds(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let source = format!("{}\n\nSecond line.", "word ".repeat(200));
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, source.clone(), None)
    });
    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
    });
    let block = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert!(
            !blocks.is_empty(),
            "source mode must keep the document visible"
        );
        blocks[0].entity.clone()
    });
    let block_id = block.entity_id();
    editor.update(cx, |editor, _| editor.focus_block(block_id));
    for _ in 0..4 {
        redraw(cx);
    }

    // The discriminator: without a populated layout the visual-row path falls
    // back to hard-line targets and this test cannot tell which path fired.
    let row_offsets = block.read_with(cx, |b, _| {
        let layout = b
            .last_layout
            .as_ref()
            .expect("source mode populates last_layout");
        assert!(
            !layout.is_empty(),
            "source mode must shape at least one layout line"
        );
        shaped_row_offsets(&layout[0])
    });
    assert!(
        row_offsets.len() >= 4,
        "the fixture must wrap into at least three visual rows, got {row_offsets:?}"
    );

    let caret = row_offsets[1] + 3;
    block.update(cx, |block, cx| block.move_to(caret, cx));
    for _ in 0..4 {
        redraw(cx);
    }

    cx.simulate_keystrokes("home");
    for _ in 0..4 {
        redraw(cx);
    }
    let selected = block.read_with(cx, |b, _| b.selected_range.clone());
    assert_eq!(
        selected,
        row_offsets[1]..row_offsets[1],
        "Home inside a wrapped source row must target the visual row start, not the hard line or block start (got {selected:?}, rows {row_offsets:?})"
    );

    block.update(cx, |block, cx| block.move_to(caret, cx));
    for _ in 0..4 {
        redraw(cx);
    }
    cx.simulate_keystrokes("end");
    for _ in 0..4 {
        redraw(cx);
    }
    let selected = block.read_with(cx, |b, _| b.selected_range.clone());
    assert_eq!(
        selected,
        row_offsets[2]..row_offsets[2],
        "End inside a wrapped source row must target the visual row end, not the hard line end (got {selected:?}, rows {row_offsets:?})"
    );
}

#[gpui::test]
async fn shift_arrows_extend_cross_block_selection_instead_of_resetting(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(
            cx,
            "First paragraph text.\n\nSecond paragraph text.\n".to_string(),
            None,
        )
    });

    let (first_id, second_id) = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert_eq!(blocks.len(), 2, "the fixture must render two blocks");
        (
            blocks[0].entity.entity_id(),
            blocks[1].entity.entity_id(),
        )
    });

    editor.update(cx, |editor, cx| {
        editor.focus_block(second_id);
        let second = editor.document.block_entity_by_id(second_id).unwrap();
        second.update(cx, |block, cx| block.move_to(0, cx));
    });
    for _ in 0..4 {
        redraw(cx);
    }

    cx.simulate_keystrokes("shift-up");
    for _ in 0..4 {
        redraw(cx);
    }

    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("shift-up from the block edge must establish a cross-block selection");
    assert_eq!(cross.anchor.entity_id, second_id);
    assert_eq!(cross.anchor.offset, 0);
    assert_eq!(cross.focus.entity_id, first_id);
    assert_eq!(cross.focus.offset, 0);

    cx.simulate_keystrokes("shift-right");
    for _ in 0..4 {
        redraw(cx);
    }
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("shift-right must extend the cross-block selection, not reset it (observed: cross_block_selection is None)");
    assert_eq!(
        cross.anchor.entity_id,
        second_id,
        "shift-right must not move the anchor"
    );
    assert_eq!(
        cross.anchor.offset, 0,
        "shift-right must not move the anchor offset"
    );
    assert_eq!(
        cross.focus.entity_id, first_id,
        "shift-right must keep the head in the focus block"
    );
    assert_eq!(
        cross.focus.offset, 1,
        "shift-right must grow the head by exactly one grapheme"
    );

    cx.simulate_keystrokes("shift-left");
    for _ in 0..4 {
        redraw(cx);
    }
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("shift-left must shrink the cross-block selection, not reset it");
    assert_eq!(
        cross.anchor.entity_id,
        second_id,
        "shift-left must not move the anchor"
    );
    assert_eq!(
        cross.focus.entity_id, first_id,
        "shift-left must keep the head in the focus block"
    );
    assert_eq!(
        cross.focus.offset, 0,
        "shift-left must shrink the head back to the anchor edge"
    );

    cx.simulate_keystrokes("right");
    for _ in 0..4 {
        redraw(cx);
    }
    assert!(
        editor
            .read_with(cx, |editor, _| editor.cross_block_selection)
            .is_none(),
        "a plain right arrow must collapse the cross-block selection"
    );
}

#[gpui::test]
async fn shift_home_at_block_edge_extends_cross_block_selection(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(
            cx,
            "First paragraph text.\n\nSecond paragraph text.\n".to_string(),
            None,
        )
    });

    let (first_id, second_id) = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert_eq!(blocks.len(), 2, "the fixture must render two blocks");
        (
            blocks[0].entity.entity_id(),
            blocks[1].entity.entity_id(),
        )
    });

    editor.update(cx, |editor, cx| {
        editor.focus_block(second_id);
        let second = editor.document.block_entity_by_id(second_id).unwrap();
        second.update(cx, |block, cx| block.move_to(0, cx));
    });
    for _ in 0..4 {
        redraw(cx);
    }

    cx.simulate_keystrokes("shift-up");
    for _ in 0..4 {
        redraw(cx);
    }

    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("shift-up from the block edge must establish a cross-block selection");
    assert_eq!(cross.anchor.entity_id, second_id);
    assert_eq!(cross.anchor.offset, 0);
    assert_eq!(cross.focus.entity_id, first_id);
    assert_eq!(cross.focus.offset, 0);

    // The head sits on the first visible block's start edge, so Shift+Home
    // has nowhere further to travel: the cross-block selection must survive
    // the keystroke untouched instead of being reset by the block-side
    // handler. Pre-fix this relinquished the selection (observed: None).
    cx.simulate_keystrokes("shift-home");
    for _ in 0..4 {
        redraw(cx);
    }
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect(
            "shift-home with the head on the first block's start edge must keep the cross-block selection (observed: None, the block handler reset it)",
        );
    assert_eq!(
        cross.anchor.entity_id,
        second_id,
        "shift-home must not move the anchor"
    );
    assert_eq!(
        cross.anchor.offset,
        0,
        "shift-home must not move the anchor offset"
    );
    assert_eq!(
        cross.focus.entity_id, first_id,
        "shift-home with no previous visible block must keep the head in the first block"
    );
    assert_eq!(
        cross.focus.offset,
        0,
        "shift-home with the head already at the start edge must not move the head"
    );
}

#[gpui::test]
async fn shift_end_at_block_edge_extends_cross_block_selection(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "One.\n\nTwo.\n".to_string(), None)
    });

    let (first_id, second_id) = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert_eq!(blocks.len(), 2, "the fixture must render two blocks");
        (
            blocks[0].entity.entity_id(),
            blocks[1].entity.entity_id(),
        )
    });

    editor.update(cx, |editor, cx| {
        editor.focus_block(second_id);
        let second = editor.document.block_entity_by_id(second_id).unwrap();
        second.update(cx, |block, cx| block.move_to(0, cx));
    });
    for _ in 0..4 {
        redraw(cx);
    }

    cx.simulate_keystrokes("shift-up");
    for _ in 0..4 {
        redraw(cx);
    }

    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("shift-up from the block edge must establish a cross-block selection");
    assert_eq!(cross.anchor.entity_id, second_id);
    assert_eq!(cross.anchor.offset, 0);
    assert_eq!(cross.focus.entity_id, first_id);
    assert_eq!(cross.focus.offset, 0);

    let first_len = editor
        .read_with(cx, |editor, cx| {
            editor
                .document
                .block_entity_by_id(first_id)
                .unwrap()
                .read(cx)
                .visible_len()
        });

    // Shift+End from the cross-selection head must extend to the first
    // visual row's end instead of resetting the selection. Pre-fix the
    // block-side handler relinquished the cross-block selection (observed:
    // None); post-fix the head grows to the row edge inside the same block.
    cx.simulate_keystrokes("shift-end");
    for _ in 0..4 {
        redraw(cx);
    }
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect(
            "shift-end must extend the cross-block selection, not reset it (observed: cross_block_selection is None)",
        );
    assert_eq!(
        cross.anchor.entity_id,
        second_id,
        "shift-end must not move the anchor"
    );
    assert_eq!(
        cross.anchor.offset,
        0,
        "shift-end must not move the anchor offset"
    );
    assert_eq!(
        cross.focus.entity_id, first_id,
        "shift-end must keep the head in the focus block"
    );
    assert_eq!(
        cross.focus.offset,
        first_len,
        "shift-end must extend the head to the end of the first visual row (row length {first_len})"
    );
}

#[gpui::test]
async fn first_load_down_arrow_moves_one_visual_row(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(
            cx,
            "# Title\n\nBody second paragraph here\n\nThird paragraph here\n".to_string(),
            None,
        )
    });

    let (first_id, second_id, third_id) = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert_eq!(blocks.len(), 3, "the fixture must render three blocks");
        (
            blocks[0].entity.entity_id(),
            blocks[1].entity.entity_id(),
            blocks[2].entity.entity_id(),
        )
    });

    // Real load path: no explicit focus_block or move_to. The first frames
    // must apply the queued focus and shape the layout before any key lands.
    for _ in 0..4 {
        redraw(cx);
    }

    let (active_id, heading_selected) = editor.read_with(cx, |editor, _| {
        let heading = editor.document.block_entity_by_id(first_id).unwrap();
        (
            editor.active_entity_id,
            heading.read_with(cx, |b, _| b.selected_range.clone()),
        )
    });
    assert_eq!(
        active_id,
        Some(first_id),
        "the load path must queue focus on the first block"
    );
    assert_eq!(
        heading_selected,
        0..0,
        "the load path must place the caret at the start of the first block"
    );

    cx.simulate_keystrokes("down");
    for _ in 0..4 {
        redraw(cx);
    }

    let (active_id, heading_selected, body_selected) = editor.read_with(cx, |editor, _| {
        let heading = editor.document.block_entity_by_id(first_id).unwrap();
        let body = editor.document.block_entity_by_id(second_id).unwrap();
        (
            editor.active_entity_id,
            heading.read_with(cx, |b, _| b.selected_range.clone()),
            body.read_with(cx, |b, _| b.selected_range.clone()),
        )
    });
    assert_ne!(
        heading_selected,
        5..5,
        "the first Down must not park the heading caret at the heading line end"
    );
    assert_eq!(
        heading_selected,
        0..0,
        "the heading caret must stay put once the first Down leaves it"
    );
    assert_eq!(
        active_id,
        Some(second_id),
        "the first Down must move one visual row down into the body paragraph"
    );
    assert_eq!(
        body_selected,
        0..0,
        "the landing caret must be on the first visual row of the body paragraph"
    );

    cx.simulate_keystrokes("down");
    for _ in 0..4 {
        redraw(cx);
    }

    let (active_id, _body_selected, third_selected) = editor.read_with(cx, |editor, _| {
        let body = editor.document.block_entity_by_id(second_id).unwrap();
        let third = editor.document.block_entity_by_id(third_id).unwrap();
        (
            editor.active_entity_id,
            body.read_with(cx, |b, _| b.selected_range.clone()),
            third.read_with(cx, |b, _| b.selected_range.clone()),
        )
    });
    assert_eq!(
        active_id,
        Some(third_id),
        "the second Down must move one visual row further into the third paragraph"
    );
    assert_eq!(
        third_selected,
        0..0,
        "the landing caret must be on the first visual row of the third paragraph"
    );
}

#[gpui::test]
async fn source_mode_selection_over_markup_stays_selected_in_rendered(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let markdown = "```rust\nalpha one\nbeta two\n```".to_string();
    // Content offsets derived from the fixture text, not hand arithmetic:
    // `content_start` is where `alpha one` begins in the source, and
    // `block_end` is past the closing fence.
    let content_start = markdown.find("alpha one").expect("fixture content");
    let content_end = content_start + "alpha one".len();
    let block_end = markdown.len();
    // A byte inside the opener fence's info string: markup the code-block
    // content mapping drops, so a selection starting here is non-exact.
    let info_inside = 2usize;

    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None));
    for _ in 0..3 {
        redraw(cx);
    }

    // Phase A: source selection from the opener fence through `alpha one`.
    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
        let source = editor.document.first_root().expect("source root").clone();
        source.update(cx, |block, _cx| {
            block.selected_range = 0..content_end;
            block.selection_reversed = false;
        });
        editor.active_entity_id = Some(source.entity_id());
    });
    for _ in 0..2 {
        redraw(cx);
    }
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.read(cx);
        let range = block.selected_range.clone();
        assert!(
            !range.is_empty(),
            "the source selection over the opener fence must stay selected in rendered mode, \
             but it collapsed to {range:?}"
        );
        let display = block.display_text();
        assert_eq!(
            &display[range.start..range.end],
            "alpha one",
            "the rendered selection for source span 0..{content_end} must cover exactly \
             `alpha one` (measured slice: {:?}, range {range:?})",
            &display[range.start.min(display.len())..range.end.min(display.len())]
        );
    });

    // Phase B: source selection from inside the info string through the
    // closing fence.
    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
        let source = editor.document.first_root().expect("source root").clone();
        source.update(cx, |block, _cx| {
            block.selected_range = info_inside..block_end;
            block.selection_reversed = false;
        });
        editor.active_entity_id = Some(source.entity_id());
    });
    for _ in 0..2 {
        redraw(cx);
    }
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.read(cx);
        let range = block.selected_range.clone();
        assert!(
            !range.is_empty(),
            "the source selection starting inside the info string must stay selected in \
             rendered mode, but it collapsed to {range:?}"
        );
        let display = block.display_text();
        assert_eq!(
            &display[range.start..range.end],
            "alpha one\nbeta two",
            "the rendered selection for source span {info_inside}..{block_end} must cover \
             both content lines (measured slice: {:?}, range {range:?})",
            &display[range.start.min(display.len())..range.end.min(display.len())]
        );
    });
}

#[gpui::test]
async fn rendered_selection_round_trip_is_stable_across_markup(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = "```rust\nalpha one\nbeta two\n```".to_string();
    let head_len = "alpha one".len();
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None));
    for _ in 0..3 {
        redraw(cx);
    }

    let captured = editor.update(cx, |editor, cx| {
        let target = editor.document.visible_blocks()[0].entity.clone();
        target.update(cx, |block, _cx| {
            block.selected_range = 0..head_len;
            block.selection_reversed = false;
        });
        editor.active_entity_id = Some(target.entity_id());
        let block = target.read(cx);
        (block.selected_range.clone(), block.selection_reversed)
    });
    assert_eq!(captured.0, 0..head_len);
    for _ in 0..2 {
        redraw(cx);
    }

    // Rendered -> Source -> Rendered round trip.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..10 {
        redraw(cx);
    }

    editor.read_with(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.read(cx);
        assert_eq!(
            block.selected_range,
            captured.0,
            "the rendered selection must survive the Source round trip byte-for-byte"
        );
        assert_eq!(
            block.selection_reversed, captured.1,
            "the selection direction must survive the Source round trip"
        );
        let range = block.selected_range.clone();
        let display = block.display_text();
        assert_eq!(
            &display[range.start..range.end],
            "alpha one",
            "the restored selection must still cover `alpha one`"
        );
    });
}

#[gpui::test]
async fn reversed_selection_direction_survives_both_directions(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = "```rust\nalpha one\nbeta two\n```".to_string();
    let block_end = markdown.len();
    // `alpha one` in rendered content coordinates: the code block's
    // `display_text()` carries neither the opener fence nor the info string,
    // so the phrase starts at content offset 0.
    let alpha_one_end = "alpha one".len();

    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None));
    for _ in 0..3 {
        redraw(cx);
    }

    // (a) Rendered -> Source with a reversed selection.
    editor.update(cx, |editor, cx| {
        let target = editor.document.visible_blocks()[0].entity.clone();
        target.update(cx, |block, _cx| {
            block.selected_range = 0..alpha_one_end;
            block.selection_reversed = true;
        });
        editor.active_entity_id = Some(target.entity_id());
    });
    for _ in 0..2 {
        redraw(cx);
    }
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        let source = editor.document.first_root().expect("source root").read(cx);
        let range = source.selected_range.clone();
        assert!(
            !range.is_empty(),
            "the reversed rendered selection must survive the toggle to Source, got {range:?}"
        );
        assert_eq!(
            &source.display_text()[range.start..range.end],
            "alpha one",
            "the source selection must cover `alpha one`"
        );
        assert!(
            source.selection_reversed,
            "the reversed direction must survive Rendered -> Source"
        );
    });

    // (b) Source -> Rendered with a reversed selection starting inside the
    // info string: the discriminating direction.
    editor.update(cx, |editor, cx| {
        let source = editor.document.first_root().expect("source root").clone();
        source.update(cx, |block, _cx| {
            block.selected_range = 2..block_end;
            block.selection_reversed = true;
        });
        editor.active_entity_id = Some(source.entity_id());
    });
    for _ in 0..2 {
        redraw(cx);
    }
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..10 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        let block = editor.document.visible_blocks()[0].entity.read(cx);
        let range = block.selected_range.clone();
        assert!(
            !range.is_empty(),
            "the reversed source selection over dropped markup must stay selected in \
             rendered mode, but it collapsed to {range:?}"
        );
        let display = block.display_text();
        assert_eq!(
            &display[range.start..range.end],
            "alpha one\nbeta two",
            "the rendered selection must cover both content lines (measured slice: {:?}, \
             range {range:?})",
            &display[range.start.min(display.len())..range.end.min(display.len())]
        );
        assert!(
            block.selection_reversed,
            "the reversed direction must survive the discriminating Source -> Rendered toggle"
        );
    });
}

#[gpui::test]
async fn caret_selection_and_scroll_sync_together(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // Same fixture as `view_mode_switch_preserves_top_of_viewport_anchor`: long
    // enough that rendered and source layouts have very different heights.
    let markdown = (0..200)
        .map(|index| format!("paragraph number {index}\n"))
        .collect::<Vec<_>>()
        .join("\n");
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None));
    for _ in 0..3 {
        redraw(cx);
    }

    // Scroll a mounted block below the fold up to the viewport top.
    let target_id = editor.update(cx, |editor, cx| {
        let viewport = editor.scroll_handle.bounds();
        let target = editor
            .document
            .visible_blocks()
            .iter()
            .find(|visible| {
                visible
                    .entity
                    .read(cx)
                    .last_bounds
                    .is_some_and(|bounds| {
                        bounds.top() > viewport.top() + viewport.size.height * 0.5
                            && bounds.top() < viewport.top() + viewport.size.height
                    })
            })
            .map(|visible| visible.entity.clone())
            .expect("a mounted block below the fold");
        let bounds = target.read(cx).last_bounds.expect("target is mounted");
        let current_y = editor.scroll_handle.offset().y;
        editor.scroll_handle.set_offset(gpui::point(
            gpui::px(0.0),
            current_y + (viewport.top() - bounds.top()),
        ));
        target.entity_id()
    });
    for _ in 0..4 {
        redraw(cx);
    }

    let target_source_start = editor.update(cx, |editor, cx| {
        editor
            .build_source_target_mappings(cx)
            .into_iter()
            .find(|mapping| mapping.entity.entity_id() == target_id)
            .expect("target block has a source mapping")
            .full_source_range
            .start
    });
    let rendered_anchor =
        editor.update(cx, |editor, cx| editor.top_of_viewport_source_offset(cx));
    assert_eq!(
        rendered_anchor, target_source_start,
        "precondition: the target paragraph starts at the viewport top"
    );

    // Caret at the end of the first three visible characters, then a reversed
    // non-empty selection over those same characters ("par").
    editor.update(cx, |editor, cx| {
        let target = editor
            .document
            .block_entity_by_id(target_id)
            .expect("target still mounted");
        editor.focus_block(target.entity_id());
        target.update(cx, |block, _cx| {
            block.selected_range = 3..3;
        });
        target.update(cx, |block, _cx| {
            block.selected_range = 0..3;
            block.selection_reversed = true;
        });
        editor.active_entity_id = Some(target.entity_id());
    });
    for _ in 0..4 {
        redraw(cx);
    }

    // `focus_block` arms `pending_scroll_active_block_into_view`, so the
    // caret-follow pass may legitimately reposition the viewport after the
    // precondition assert. Capture the anchor as it actually stands at toggle
    // time, together with the target block's bounds, and verify the target is
    // really visible so the captured anchor is legitimate rather than
    // off-screen.
    let (anchor_at_toggle, target_bounds, viewport) = editor.update(cx, |editor, cx| {
        let anchor_at_toggle = editor.top_of_viewport_source_offset(cx);
        let target = editor
            .document
            .block_entity_by_id(target_id)
            .expect("target still mounted at toggle time");
        let target_bounds = target.read(cx).last_bounds.expect("target is mounted");
        let viewport = editor.scroll_handle.bounds();
        (anchor_at_toggle, target_bounds, viewport)
    });
    assert!(
        viewport.top() <= target_bounds.top() && target_bounds.top() < viewport.bottom(),
        "the target paragraph must be visible at toggle time for the captured anchor to \
         be legitimate: target top {:?}, viewport {:?}",
        target_bounds.top(),
        viewport
    );
    assert!(
        target_bounds.bottom() > viewport.top(),
        "the target paragraph must not end above the viewport at toggle time: target \
         bottom {:?}, viewport {:?}",
        target_bounds.bottom(),
        viewport
    );

    // Rendered -> Source: anchor, selection bytes, and direction must sync.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.update(cx, |editor, cx| {
        assert!(matches!(editor.view_mode, ViewMode::Source));
        let anchor = editor.top_of_viewport_source_offset(cx);
        assert_eq!(
            anchor, anchor_at_toggle,
            "the top-of-viewport anchor must survive Rendered -> Source \
             (anchor_at_toggle: {anchor_at_toggle}, target_source_start: \
             {target_source_start}, measured after toggle: {anchor})"
        );
        let source = editor.document.first_root().expect("source root").read(cx);
        let range = source.selected_range.clone();
        assert!(
            !range.is_empty(),
            "the caret selection must survive the toggle to Source as a selection, got {range:?}"
        );
        assert_eq!(
            &source.display_text()[range.start..range.end],
            "par",
            "the source selection must cover the canonical mapped bytes of the first three \
             visible characters"
        );
        assert!(
            source.selection_reversed,
            "the reversed direction must survive the toggle to Source"
        );
    });

    // Source -> Rendered: anchor, selection, and direction all restored.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..10 {
        redraw(cx);
    }
    editor.update(cx, |editor, cx| {
        assert!(matches!(editor.view_mode, ViewMode::Rendered));
        let anchor = editor.top_of_viewport_source_offset(cx);
        assert_eq!(
            anchor, anchor_at_toggle,
            "the round trip must land on the same top-of-viewport anchor \
             (anchor_at_toggle: {anchor_at_toggle}, measured after round trip: {anchor})"
        );
        let active_id = editor.active_entity_id.expect("selection sets an active block");
        let target = editor
            .document
            .block_entity_by_id(active_id)
            .expect("active block exists");
        let range = target.read(cx).selected_range.clone();
        assert!(
            !range.is_empty(),
            "the selection must be restored as a selection after the round trip, got {range:?}"
        );
        let display = target.read(cx).display_text();
        assert_eq!(
            &display[range.start..range.end],
            "par",
            "the restored selection must cover the same visible characters"
        );
        assert!(
            target.read(cx).selection_reversed,
            "the reversed direction must survive the round trip"
        );
    });
}

/// Long enough that a single page step lands well inside the document rather
/// than clamping at either end.
fn page_key_markdown() -> String {
    (0..60)
        .map(|index| format!("## Section {index}\n\nParagraph body for section {index}.\n"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn page_key_px(value: gpui::Pixels) -> f32 {
    value.into()
}

/// Reads everything one page step has to move: the caret's block-local offset,
/// the painted top of the row the caret sits on, the vertical scroll offset, and
/// the measured viewport height.
///
/// The row is in window space (it comes from the block's own `last_bounds`), and
/// the scroll offset goes negative once the document has been scrolled down, so
/// the row's document-space position is `row - scroll_offset`.
fn page_key_snapshot(editor: &Editor, cx: &gpui::App) -> (Option<usize>, Option<f32>, f32, f32) {
    let scroll_y = page_key_px(editor.scroll_handle.offset().y);
    let viewport_height = page_key_px(editor.scroll_handle.bounds().size.height);
    let Some(block) = editor
        .active_entity_id
        .and_then(|entity_id| editor.focusable_entity_by_id(entity_id))
    else {
        return (None, None, scroll_y, viewport_height);
    };
    let block = block.read(cx);
    let Some(bounds) = block.last_bounds else {
        return (None, None, scroll_y, viewport_height);
    };
    let Some(layout) = block.last_layout.as_ref() else {
        return (None, None, scroll_y, viewport_height);
    };
    let ranges = super::events::page_hard_line_ranges(&block.display_text());
    let line_index =
        super::events::page_line_index_for_offset(&ranges, block.cursor_offset());
    let row_heights: f32 = layout
        .iter()
        .take(line_index)
        .map(|line| page_key_px(line.size(block.last_line_height).height))
        .sum();
    (
        Some(block.cursor_offset()),
        Some(page_key_px(bounds.top() + gpui::px(row_heights))),
        scroll_y,
        viewport_height,
    )
}

/// Parks the caret at the very start of the document so every page step in these
/// tests shares one measured origin.
fn focus_page_key_caret(editor: &Entity<Editor>, cx: &mut gpui::VisualTestContext) {
    editor.update(cx, |editor, cx| {
        let first = editor.document.visible_blocks()[0].entity.clone();
        first.update(cx, |block, block_cx| {
            block.move_to(0, block_cx);
        });
        editor.focus_block(first.entity_id());
    });
    for _ in 0..2 {
        redraw(cx);
    }
}

#[gpui::test]
async fn page_key_down_then_up_round_trips(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = page_key_markdown();
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }
    focus_page_key_caret(&editor, cx);

    let (start_offset, start_row, start_scroll, viewport) = editor.read_with(cx, page_key_snapshot);
    assert!(
        viewport > 0.0,
        "a page step needs a measured viewport, got height {viewport}"
    );
    let start_row = start_row.expect("the caret must start on a measured row");
    assert_eq!(
        start_offset,
        Some(0),
        "the caret must start at the document start, offset {start_offset:?}"
    );

    editor.update(cx, |editor, cx| editor.page_step(1, cx));
    redraw(cx);
    let (down_offset, down_row, down_scroll, _) = editor.read_with(cx, page_key_snapshot);

    // A scroll-only page would leave the caret on the block it started on. The
    // block-local offset is not comparable across blocks (a page lands on the
    // start of a row, which is offset 0), so the travel is measured in document
    // space: the window-space row minus the scroll offset.
    assert!(
        down_offset.is_some(),
        "PageDown must land the caret on a measured offset, got {down_offset:?}"
    );
    let down_row = down_row.expect("PageDown left the caret without a measured row");
    let scrolled = start_scroll - down_scroll;
    // The upper bound carries the same slack as the lower one: the frame after
    // the step also runs its caret-into-view pass, which settles the caret row
    // fully inside the viewport a few pixels past the page itself.
    assert!(
        scrolled > viewport - 80.0 && scrolled <= viewport + 80.0,
        "PageDown must scroll about one viewport, viewport {viewport} scrolled {scrolled}"
    );
    let travelled_row = (down_row - down_scroll) - (start_row - start_scroll);
    assert!(
        travelled_row > viewport - 80.0,
        "PageDown must move the caret about a page, document row {start_row} -> {down_row} travelled {travelled_row} vs viewport {viewport}"
    );
    // The row is already window space, so containment is a direct check.
    assert!(
        (0.0..=viewport).contains(&down_row),
        "the caret row must stay inside the viewport, row {down_row} vs viewport {viewport}"
    );

    editor.update(cx, |editor, cx| editor.page_step(-1, cx));
    redraw(cx);
    let (up_offset, up_row, up_scroll, _) = editor.read_with(cx, page_key_snapshot);

    assert_eq!(
        up_offset, start_offset,
        "PageUp must restore the caret offset, {down_offset:?} -> {up_offset:?}"
    );
    assert!(
        up_scroll.abs() <= 1.0,
        "PageUp must restore the scroll offset, {up_scroll} left after {scrolled} of PageDown"
    );
    let up_row = up_row.expect("PageUp left the caret without a measured row");
    assert!(
        (up_row - start_row).abs() <= 1.0,
        "the caret row must come back, {start_row} -> {up_row}"
    );
}

/// PageUp pressed mid-document must move the caret roughly one viewport up
/// instead of jumping to the document top. The block-local caret offset is not
/// compared across the two landings because every page step lands on a hard-line
/// start (offset 0), so the offset reads the same at the top and mid-document;
/// the scroll clamp and document-space travel are what discriminate the cases.
#[gpui::test]
async fn page_up_from_mid_document_moves_one_page_up(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = page_key_markdown();
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }
    focus_page_key_caret(&editor, cx);

    // Walk the caret three pages down so the PageUp press below starts
    // mid-document. Every existing page test steps from offset 0, where a clamped
    // step and a real one-page step are indistinguishable. The tests expose no
    // scroll setter, so the descent is built from three page_step(1) presses
    // rather than a direct viewport jump.
    for _ in 0..3 {
        editor.update(cx, |editor, cx| editor.page_step(1, cx));
        redraw(cx);
    }

    let (_mid_offset, mid_row, mid_scroll, viewport) = editor.read_with(cx, page_key_snapshot);
    assert!(
        viewport > 0.0,
        "a page step needs a measured viewport, got height {viewport}"
    );
    let mid_row = mid_row.expect("the caret must sit on a measured row mid-document");
    // The caret must be genuinely past the first page: the document is scrolled
    // away from the top and the caret's document-space row is more than one
    // viewport down.
    assert!(
        mid_scroll < 0.0,
        "the document must be scrolled away from the top before PageUp, scroll {mid_scroll}"
    );
    let mid_doc_row = mid_row - mid_scroll;
    assert!(
        mid_doc_row > viewport,
        "the caret must sit past the first page before PageUp, document row {mid_doc_row} vs viewport {viewport}"
    );

    editor.update(cx, |editor, cx| editor.page_step(-1, cx));
    redraw(cx);
    let (_up_offset, up_row, up_scroll, _) = editor.read_with(cx, page_key_snapshot);

    // Document-space travel is the window-space row minus the scroll offset. One
    // PageUp moves the caret toward the document start, but the travel band is
    // asymmetric: the step snaps to a row painted in the previous frame, so a
    // target above the painted window is bounded by the painted margin, and the
    // caret-into-view pass then re-scrolls the caret into view (the same
    // settling the round-trip test documents). The magnitude bound is therefore
    // the overshoot discriminator, while the lower bound only requires the
    // press to travel a substantial part of a page.
    let up_row = up_row.expect("PageUp must leave the caret on a measured row");
    let travelled = (up_row - up_scroll) - (mid_row - mid_scroll);
    assert!(
        travelled > -(viewport + 80.0),
        "PageUp must not travel more than about one viewport up, travelled {travelled} vs viewport {viewport}"
    );
    assert!(
        travelled < -0.5 * viewport,
        "PageUp must travel a substantial part of a page, travelled {travelled} vs half-viewport {}",
        -0.5 * viewport
    );
    // Overshoot guard: a press that jumps to the document top clamps the scroll
    // back to zero, while a correct one-page-up from mid-document leaves it
    // negative.
    assert!(
        up_scroll < 0.0,
        "PageUp must not overshoot to the document top, scroll {up_scroll} after starting at {mid_scroll}"
    );
    assert!(
        (0.0..=viewport).contains(&up_row),
        "the caret row must stay inside the viewport, row {up_row} vs viewport {viewport}"
    );
}

#[gpui::test]
async fn page_key_collapses_selection(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = page_key_markdown();
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }
    focus_page_key_caret(&editor, cx);

    let head_index = editor.update(cx, |editor, cx| {
        let visible = editor.document.visible_blocks();
        let anchor = visible[0].entity.clone();
        let head = visible[1].entity.clone();
        anchor.update(cx, |block, _cx| {
            block.selected_range = 0..0;
        });
        head.update(cx, |block, _cx| {
            block.selected_range = 0..4;
        });
        editor.cross_block_selection = Some(super::CrossBlockSelection {
            anchor: super::CrossBlockSelectionEndpoint {
                entity_id: anchor.entity_id(),
                offset: 0,
            },
            focus: super::CrossBlockSelectionEndpoint {
                entity_id: head.entity_id(),
                offset: 4,
            },
        });
        editor.active_entity_id = Some(head.entity_id());
        visible
            .iter()
            .position(|block| block.entity.entity_id() == head.entity_id())
            .expect("head block is visible")
    });
    redraw(cx);

    editor.update(cx, |editor, cx| editor.page_step(1, cx));
    redraw(cx);

    let (after, _, _, _) = editor.read_with(cx, page_key_snapshot);
    editor.read_with(cx, |editor, cx| {
        assert!(
            editor.cross_block_selection.is_none(),
            "PageDown must drop the range, still {:#?}",
            editor.cross_block_selection
        );
        let visible = editor.document.visible_blocks();
        let head_range = visible[head_index].entity.read(cx).selected_range.clone();
        assert_eq!(
            head_range, 4..4,
            "the old head's range must collapse, left as {head_range:?}"
        );
        let landed = editor
            .active_entity_id
            .and_then(|entity_id| editor.focusable_entity_by_id(entity_id))
            .map(|block| {
                visible
                    .iter()
                    .position(|candidate| candidate.entity.entity_id() == block.entity_id())
                    .expect("landed block is visible")
            });
        assert!(
            landed.is_some_and(|index| index > head_index),
            "the caret must move past the selected block, landed at block {landed:?} vs head block {head_index}"
        );
    });
    // A page lands on the start of a row, so offset 0 is a legal landing: the
    // check is that the caret landed on a hard-line start inside the block it
    // landed in, not on an arbitrary offset.
    let landed_offset = after.expect("the caret must land on a measured offset");
    editor.read_with(cx, |editor, cx| {
        let landed = editor
            .active_entity_id
            .and_then(|entity_id| editor.focusable_entity_by_id(entity_id))
            .expect("the landed block must resolve")
            .read(cx);
        let text = landed.display_text();
        assert!(
            landed_offset <= text.len(),
            "the landed offset {landed_offset} must sit inside the block's text"
        );
        let ranges = super::events::page_hard_line_ranges(&text);
        assert!(
            ranges.iter().any(|range| range.start == landed_offset),
            "a page lands on a row start, {landed_offset} is not one of {ranges:?}"
        );
    });
}

#[gpui::test]
async fn page_key_at_document_end_is_inert(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = page_key_markdown();
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }

    // Park the caret on the last row of the last block, which is where a
    // downward page has nowhere left to go.
    editor.update(cx, |editor, cx| {
        let last = editor.document.visible_blocks().last().unwrap().entity.clone();
        let end = last.read(cx).display_text().len();
        last.update(cx, |block, block_cx| {
            block.move_to(end, block_cx);
        });
        editor.focus_block(last.entity_id());
    });
    redraw(cx);
    // Scroll to the very end. The offset setter clamps a positive value to the
    // document top, so the push toward the end has to be negative.
    editor.update(cx, |editor, cx| {
        editor.set_vertical_scroll_offset(gpui::px(-1_000_000.0), cx);
    });
    redraw(cx);

    let (start_offset, start_row, start_scroll, _) = editor.read_with(cx, page_key_snapshot);
    let start_offset = start_offset.expect("the caret must be on the last block");
    assert!(
        start_scroll < 0.0,
        "the document must be scrolled to its end before paging, offset {start_scroll}"
    );
    for _ in 0..3 {
        editor.update(cx, |editor, cx| editor.page_step(1, cx));
        redraw(cx);
    }
    let (end_offset, end_row, end_scroll, _) = editor.read_with(cx, page_key_snapshot);

    assert_eq!(
        end_offset,
        Some(start_offset),
        "repeated PageDown at the end must not move the caret, {start_offset} -> {end_offset:?}"
    );
    assert!(
        (end_scroll - start_scroll).abs() <= 1.0,
        "repeated PageDown at the end must not scroll, {start_scroll} -> {end_scroll}"
    );
    let start_row = start_row.expect("the caret must start on a measured row");
    let end_row = end_row.expect("the caret must still have a measured row at the end");
    assert!(
        (end_row - start_row).abs() <= 1.0,
        "the caret row must not drift at the end, {start_row} -> {end_row}"
    );
}

/// Builds a document with a 2-row, 2-column table near the top and enough
/// outro paragraphs after it that one viewport of travel from any cell in the
/// table always lands on a measured row past the table.
fn page_key_table_markdown() -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push("Intro paragraph before the table.".to_string());
    lines.push(
        "A second intro paragraph so the table starts below the first two rows."
            .to_string(),
    );
    lines.push(String::new());
    lines.push("| Header | Column |".to_string());
    lines.push("| --- | --- |".to_string());
    lines.push("| one | two |".to_string());
    lines.push("| three | four |".to_string());
    lines.push(String::new());
    for index in 0..40 {
        lines.push(format!("Outro paragraph {index}."));
        lines.push(String::new());
    }
    lines.join("\n")
}

/// PageDown pressed from inside a focused table cell must move the caret out
/// of the cell: a cell is a painted row like any other block, and the decline
/// paths exist for unmeasured viewports and rows the caret already occupies,
/// not for the table itself.
#[gpui::test]
async fn page_key_from_table_cell_escapes_the_cell(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = page_key_table_markdown();
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }

    // Focus the first data cell of the table. At this scroll position the cell
    // is already visible, so the paint pass leaves the viewport alone and the
    // outro paragraphs below fill a full page underneath it.
    let cell_id = editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .visible_blocks()
            .iter()
            .map(|visible| visible.entity.clone())
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table in the document");
        let runtime = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .clone();
        let cell = runtime.rows[0][0].clone();
        editor.focus_block(cell.entity_id());
        cell.update(cx, |block, block_cx| {
            block.move_to(0, block_cx);
        });
        cell.entity_id()
    });
    for _ in 0..2 {
        redraw(cx);
    }

    let (cell_row, cell_scroll) = editor.read_with(cx, |editor, cx| {
        let scroll = page_key_px(editor.scroll_handle.offset().y);
        let cell = editor
            .focusable_entity_by_id(cell_id)
            .expect("the focused cell must be focusable");
        let bounds = cell
            .read(cx)
            .last_bounds
            .expect("the focused cell must have painted bounds");
        (page_key_px(bounds.top()), scroll)
    });

    editor.update(cx, |editor, cx| editor.page_step(1, cx));
    redraw(cx);

    let active_id = editor.update(cx, |editor, _| editor.active_entity_id);
    assert!(
        active_id.is_some() && active_id != Some(cell_id),
        "PageDown from a table cell must leave the cell, caret still in {active_id:?}"
    );
    let (active_row, active_scroll) = editor.read_with(cx, |editor, cx| {
        let scroll = page_key_px(editor.scroll_handle.offset().y);
        let active_id = active_id.expect("the editor must keep an active block");
        let block = editor
            .focusable_entity_by_id(active_id)
            .expect("the landing block must be focusable");
        let bounds = block
            .read(cx)
            .last_bounds
            .expect("the landing block must have painted bounds");
        (page_key_px(bounds.top()), scroll)
    });
    // Travel is measured in document space (window row minus scroll offset),
    // the same convention `page_key_snapshot` uses, so the assertion holds
    // regardless of where the viewport clamp settles the scroll.
    let travelled = (active_row - active_scroll) - (cell_row - cell_scroll);
    assert!(
        travelled > 0.0,
        "PageDown from a table cell must travel downward in document space, travelled {travelled}"
    );
}

/// Focuses the first data cell of the table in [`page_key_table_markdown`],
/// then records the cell's painted row together with the viewport scroll, so a
/// page test can measure document-space travel from inside the cell.
fn page_key_focus_table_cell(
    editor: &Entity<Editor>,
    cx: &mut gpui::VisualTestContext,
) -> (EntityId, f32, f32) {
    let cell_id = editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .visible_blocks()
            .iter()
            .map(|visible| visible.entity.clone())
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table in the document");
        let runtime = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .clone();
        let cell = runtime.rows[0][0].clone();
        editor.focus_block(cell.entity_id());
        cell.update(cx, |block, block_cx| {
            block.move_to(0, block_cx);
        });
        cell.entity_id()
    });
    for _ in 0..2 {
        redraw(cx);
    }
    let (cell_row, cell_scroll) = editor.read_with(cx, |editor, cx| {
        let scroll = page_key_px(editor.scroll_handle.offset().y);
        let cell = editor
            .focusable_entity_by_id(cell_id)
            .expect("the focused cell must be focusable");
        let bounds = cell
            .read(cx)
            .last_bounds
            .expect("the focused cell must have painted bounds");
        (page_key_px(bounds.top()), scroll)
    });
    (cell_id, cell_row, cell_scroll)
}

/// PageUp pressed from inside a focused table cell must move the caret out of
/// the cell toward the document start, the same escape PageDown gets: the
/// decline paths never single out the table.
#[gpui::test]
async fn page_key_from_table_cell_page_up_escapes_the_cell(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = page_key_table_markdown();
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }
    let (cell_id, cell_row, cell_scroll) = page_key_focus_table_cell(&editor, cx);

    editor.update(cx, |editor, cx| editor.page_step(-1, cx));
    redraw(cx);

    let active_id = editor.update(cx, |editor, _| editor.active_entity_id);
    assert!(
        active_id.is_some() && active_id != Some(cell_id),
        "PageUp from a table cell must leave the cell, caret still in {active_id:?}"
    );
    let (active_row, active_scroll) = editor.read_with(cx, |editor, cx| {
        let scroll = page_key_px(editor.scroll_handle.offset().y);
        let active_id = active_id.expect("the editor must keep an active block");
        let block = editor
            .focusable_entity_by_id(active_id)
            .expect("the landing block must be focusable");
        let bounds = block
            .read(cx)
            .last_bounds
            .expect("the landing block must have painted bounds");
        (page_key_px(bounds.top()), scroll)
    });
    // Travel is measured in document space (window row minus scroll offset),
    // upward for PageUp, so the assertion holds regardless of where the
    // viewport clamp settles the scroll.
    let travelled = (active_row - active_scroll) - (cell_row - cell_scroll);
    assert!(
        travelled < 0.0,
        "PageUp from a table cell must travel upward in document space, travelled {travelled}"
    );
}

/// Shift+arrow inside a table cell must select whole cells end to end: the
/// caret cell and its neighbour, with the editor-wide markdown selection
/// covering both, and the reverse press must shrink back to just the anchor
/// cell without ever collapsing to a caret.
#[gpui::test]
async fn shift_right_in_table_cell_selects_whole_cell_and_neighbour(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = page_key_table_markdown();
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }
    let (one_id, _, _) = page_key_focus_table_cell(&editor, cx);

    // The runtime's rows are body-only, so row 0 column 0 is the focused
    // "one" cell and row 0 column 1 is the "two" cell to its right. Table
    // cells live in the table runtime, not the document's visible block
    // tree, so they must be cloned straight from the runtime.
    let (one, two) = editor.read_with(cx, |editor, cx| {
        let table = editor
            .document
            .visible_blocks()
            .iter()
            .map(|visible| visible.entity.clone())
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table in the document");
        let runtime = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .clone();
        assert_eq!(
            runtime.rows[0][0].entity_id(),
            one_id,
            "the focused cell must be the first body row's first cell"
        );
        (runtime.rows[0][0].clone(), runtime.rows[0][1].clone())
    });
    let one_id = one.entity_id();
    let two_id = two.entity_id();
    let two_len = two.read_with(cx, |block, _| block.visible_len());

    cx.simulate_keystrokes("shift-right");
    for _ in 0..4 {
        redraw(cx);
    }

    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("shift-right inside a table cell must establish a cross-block selection");
    assert_eq!(
        cross.anchor.entity_id, one_id,
        "the anchor must stay the caret's own cell"
    );
    assert_eq!(
        cross.anchor.offset, 0,
        "the anchor must start at the beginning of the cell"
    );
    assert_eq!(
        cross.focus.entity_id, two_id,
        "shift-right must extend the run into the neighbouring cell"
    );
    assert_eq!(
        cross.focus.offset, two_len,
        "the focus must cover the neighbour cell whole"
    );

    let one_highlight = one.read_with(cx, |block, _| block.editor_selection_range.clone());
    assert_eq!(
        one_highlight, Some(0..3),
        "the anchor cell must be highlighted whole"
    );
    let two_highlight = two.read_with(cx, |block, _| block.editor_selection_range.clone());
    assert_eq!(
        two_highlight, Some(0..3),
        "the neighbour cell must be highlighted whole"
    );
    assert_eq!(
        two.read_with(cx, |block, _| block.cursor_offset()),
        3,
        "the neighbour cell caret must sit past the whole cell"
    );

    let text = editor.update(cx, |editor, cx| editor.selected_markdown_text(cx));
    assert_eq!(
        text,
        Some(String::from("| one | two |")),
        "the editor-wide markdown selection must cover the table chunk"
    );

    cx.simulate_keystrokes("shift-left");
    for _ in 0..4 {
        redraw(cx);
    }

    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("shift-left must shrink the whole-cell selection, not reset it");
    assert_eq!(
        cross.anchor.entity_id, one_id,
        "the anchor must still be the caret's own cell"
    );
    assert_eq!(
        cross.anchor.offset, 0,
        "the anchor offset must not move while shrinking"
    );
    assert_eq!(
        cross.focus.entity_id, one_id,
        "shift-left must shrink the run back to the anchor cell"
    );
    assert_eq!(
        cross.focus.offset, 3,
        "the anchor cell must stay selected whole"
    );
    let one_highlight = one.read_with(cx, |block, _| block.editor_selection_range.clone());
    assert_eq!(
        one_highlight, Some(0..3),
        "the anchor cell must stay highlighted whole instead of collapsing to a caret"
    );
}

/// Builds a document whose table is taller than one viewport: an intro
/// paragraph, a header plus 40 body rows, then enough short outro paragraphs
/// to fill a page below the table. Paging from inside the table must walk
/// the cell rows, not stall on the caret's own row.
fn page_key_tall_table_markdown() -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push("Intro paragraph before the tall table.".to_string());
    lines.push(String::new());
    lines.push("| Header | Column |".to_string());
    lines.push("| --- | --- |".to_string());
    for index in 0..40 {
        lines.push(format!("| cell {index} | data {index} |"));
    }
    lines.push(String::new());
    for index in 0..10 {
        lines.push(format!("Outro paragraph {index}."));
        lines.push(String::new());
    }
    lines.join("\n")
}

/// Focuses the cell at `row`/`column` of the document's first table, redraws
/// until it has painted bounds, and records its painted top together with the
/// viewport scroll, the same document-space convention
/// [`page_key_focus_table_cell`] uses.
fn page_key_focus_table_cell_at(
    editor: &Entity<Editor>,
    row: usize,
    column: usize,
    cx: &mut gpui::VisualTestContext,
) -> (EntityId, f32, f32) {
    let cell_id = editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .visible_blocks()
            .iter()
            .map(|visible| visible.entity.clone())
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table in the document");
        let runtime = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .clone();
        let cell = runtime.rows[row][column].clone();
        editor.focus_block(cell.entity_id());
        cell.update(cx, |block, block_cx| {
            block.move_to(0, block_cx);
        });
        cell.entity_id()
    });
    for _ in 0..3 {
        redraw(cx);
    }
    let (cell_row, cell_scroll) = editor.read_with(cx, |editor, cx| {
        let scroll = page_key_px(editor.scroll_handle.offset().y);
        let block = editor
            .focusable_entity_by_id(cell_id)
            .expect("the focused cell must be focusable");
        let bounds = block
            .read(cx)
            .last_bounds
            .expect("the focused cell must have painted bounds");
        (page_key_px(bounds.top()), scroll)
    });
    (cell_id, cell_row, cell_scroll)
}

/// Records the current landing after a page step: the active entity, the
/// `outer_index` of its selection row (`None` when it is not a selection row),
/// its painted row top, and the viewport scroll.
fn page_key_landing_after_step(
    editor: &Entity<Editor>,
    cx: &mut gpui::VisualTestContext,
) -> (EntityId, Option<usize>, f32, f32) {
    editor.read_with(cx, |editor, cx| {
        let active_id = editor
            .active_entity_id
            .expect("the editor must keep an active block");
        let rows = editor.selection_rows(cx);
        let outer_index = editor
            .selection_row_index_of(&rows, active_id)
            .map(|index| rows[index].outer_index);
        let scroll = page_key_px(editor.scroll_handle.offset().y);
        let block = editor
            .focusable_entity_by_id(active_id)
            .expect("the landing block must be focusable");
        let bounds = block
            .read(cx)
            .last_bounds
            .expect("the landing block must have painted bounds");
        (active_id, outer_index, page_key_px(bounds.top()), scroll)
    })
}

/// Index of the table block in the visible block order, the `outer_index`
/// every cell row of that table shares.
fn page_key_table_outer_index(editor: &Entity<Editor>, cx: &mut gpui::VisualTestContext) -> usize {
    editor.read_with(cx, |editor, cx| {
        editor
            .document
            .visible_blocks()
            .iter()
            .position(|visible| visible.entity.read(cx).kind() == BlockKind::Table)
            .expect("a table in the document")
    })
}

/// PageDown inside a table taller than one viewport must land on a later cell
/// of the same table, and a second press must keep walking instead of stalling
/// on the row the caret already occupies.
#[gpui::test]
async fn page_key_down_inside_tall_table_lands_on_a_later_cell(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = page_key_tall_table_markdown();
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }
    let table_outer_index = page_key_table_outer_index(&editor, cx);
    let (cell_id, cell_row, cell_scroll) = page_key_focus_table_cell(&editor, cx);

    editor.update(cx, |editor, cx| editor.page_step(1, cx));
    redraw(cx);

    let (first_id, first_outer, first_row, first_scroll) =
        page_key_landing_after_step(&editor, cx);
    assert_ne!(
        first_id, cell_id,
        "PageDown from a table cell must move off the origin cell, still in {first_id:?}"
    );
    assert_eq!(
        first_outer, Some(table_outer_index),
        "the first PageDown must land on a cell of the same table, outer_index {first_outer:?}"
    );
    // Travel is measured in document space (row minus scroll offset), so the
    // assertion holds regardless of where the viewport clamp settles the scroll.
    let first_travelled = (first_row - first_scroll) - (cell_row - cell_scroll);
    assert!(
        first_travelled > 0.0,
        "the first PageDown must travel downward in document space, travelled {first_travelled}"
    );

    editor.update(cx, |editor, cx| editor.page_step(1, cx));
    redraw(cx);

    let (second_id, _second_outer, second_row, second_scroll) =
        page_key_landing_after_step(&editor, cx);
    assert_ne!(
        second_id, first_id,
        "a second PageDown inside a tall table must not stall on the first landing"
    );
    let second_travelled = (second_row - second_scroll) - (first_row - first_scroll);
    assert!(
        second_travelled > 0.0,
        "the second PageDown must travel downward in document space, travelled {second_travelled}"
    );
}

/// PageUp inside a table taller than one viewport must land on an earlier cell
/// of the same table, mirroring the PageDown walk.
#[gpui::test]
async fn page_key_up_inside_tall_table_lands_on_an_earlier_cell(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = page_key_tall_table_markdown();
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }
    let table_outer_index = page_key_table_outer_index(&editor, cx);
    // Caret near the bottom of the table: one page up from there still lands
    // on a cell of the same table.
    let (cell_id, cell_row, cell_scroll) = page_key_focus_table_cell_at(&editor, 39, 0, cx);

    editor.update(cx, |editor, cx| editor.page_step(-1, cx));
    redraw(cx);

    let (active_id, outer_index, active_row, active_scroll) =
        page_key_landing_after_step(&editor, cx);
    assert_ne!(
        active_id, cell_id,
        "PageUp from a lower table cell must move off the origin cell, still in {active_id:?}"
    );
    assert_eq!(
        outer_index, Some(table_outer_index),
        "the PageUp must land on a cell of the same table, outer_index {outer_index:?}"
    );
    let travelled = (active_row - active_scroll) - (cell_row - cell_scroll);
    assert!(
        travelled < 0.0,
        "PageUp inside a tall table must travel upward in document space, travelled {travelled}"
    );
}

/// Builds the fixture for the vertical-selection repros: a lead paragraph, a
/// 2-column table with four body rows, and a trailing paragraph. Short real
/// lines, matching the page_key table fixture style.
fn vertical_selection_table_markdown() -> String {
    concat!(
        "Lead paragraph before the table.\n",
        "\n",
        "| Header | Column |\n",
        "| --- | --- |\n",
        "| alpha cell | alpha data |\n",
        "| beta cell | beta data |\n",
        "| gamma cell | gamma data |\n",
        "| delta cell | delta data |\n",
        "\n",
        "Trailing paragraph after the table."
    )
    .to_string()
}

/// Builds a five-column fixture for the row-major clip tests: a lead
/// paragraph, a wide table with a header row and four body rows, and a
/// trailing paragraph. Short real lines, matching the vertical_selection
/// fixture style.
fn five_column_table_markdown() -> String {
    concat!(
        "Lead paragraph before the wide table.\n",
        "\n",
        "| Col 0 | Col 1 | Col 2 | Col 3 | Col 4 |\n",
        "| --- | --- | --- | --- | --- |\n",
        "| a cell | a data | b cell | b data | b extra |\n",
        "| c cell | c data | d cell | d data | d extra |\n",
        "| e cell | e data | f cell | f data | f extra |\n",
        "| g cell | g data | h cell | h data | h extra |\n",
        "\n",
        "Trailing paragraph after the wide table."
    )
    .to_string()
}

/// Returns the entity ids of every rendered table body row in visual order
/// (the header row is not included), so a test can check which table cell
/// holds the caret.
fn vertical_selection_table_cell_rows(
    editor: &Entity<Editor>,
    cx: &mut gpui::VisualTestContext,
) -> Vec<Vec<EntityId>> {
    editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .visible_blocks()
            .iter()
            .map(|visible| visible.entity.clone())
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table in the document");
        let runtime = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .clone();
        runtime
            .rows
            .iter()
            .map(|row| row.iter().map(|cell| cell.entity_id()).collect())
            .collect()
    })
}

/// Fail-first reproduction: one Shift+Down from the first body cell of a table
/// must extend the selection down inside the table instead of collapsing it.
/// The cell-anchored cross-block span reads as empty because a table cell has
/// no visible-index entry, so the selection is discarded and the caret never
/// moves to the next row.
#[gpui::test]
async fn shift_down_from_table_cell_stays_in_table_and_extends(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = vertical_selection_table_markdown();
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }

    let cell_rows = vertical_selection_table_cell_rows(&editor, cx);
    assert!(
        cell_rows.len() >= 4,
        "the fixture must render a header plus at least three body rows, got {}",
        cell_rows.len()
    );
    // Caret at offset 0 of the first body row, first column.
    page_key_focus_table_cell_at(&editor, 0, 0, cx);

    let ((line_before, _), _, _) = editor.update(cx, |editor, cx| editor.status_bar_metrics(cx));

    cx.simulate_keystrokes("shift-down");
    redraw(cx);

    let ((line_after, _), _, _) = editor.update(cx, |editor, cx| editor.status_bar_metrics(cx));
    assert!(
        line_after > line_before,
        "the status caret must move down a line, {line_before} -> {line_after}"
    );

    let text = editor
        .update(cx, |editor, cx| editor.selected_markdown_text(cx))
        .unwrap_or_else(|| {
            panic!("extending a selection from a table cell must produce selected markdown text")
        });
    assert!(
        !text.is_empty(),
        "the selection must not collapse on the first Shift+Down"
    );
    assert!(
        text.contains("alpha cell"),
        "the selection must still contain the origin cell's text, got {text:?}"
    );
    assert!(
        text.contains("beta cell"),
        "the selection must reach the next body row of the same table, got {text:?}"
    );
}

/// Fail-first reproduction: repeated Shift+Down from a table cell must carry
/// the selection through every body row and out into the paragraph below the
/// table instead of stopping at the table.
#[gpui::test]
async fn shift_down_through_table_reaches_following_paragraph(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = vertical_selection_table_markdown();
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }

    let cell_rows = vertical_selection_table_cell_rows(&editor, cx);
    assert!(
        cell_rows.len() >= 4,
        "the fixture must render a header plus at least three body rows, got {}",
        cell_rows.len()
    );
    // Caret at offset 0 of the first body row, first column.
    page_key_focus_table_cell_at(&editor, 0, 0, cx);

    // Press until the caret leaves the table.
    let mut presses = 0;
    let mut left_table = false;
    while presses < 20 && !left_table {
        cx.simulate_keystrokes("shift-down");
        redraw(cx);
        presses += 1;
        let in_table = editor.read_with(cx, |editor, _| {
            let active = editor.active_entity_id;
            cell_rows.iter().flatten().any(|id| Some(*id) == active)
        });
        left_table = !in_table;
    }
    let active_after_presses = editor.read_with(cx, |editor, _| editor.active_entity_id);
    assert!(
        left_table,
        "repeated Shift+Down from a table cell must eventually leave the table, \
         active block still {active_after_presses:?} after {presses} presses"
    );

    // Settle the head on the trailing paragraph line so the selection extent
    // cannot hinge on a single press landing exactly at the paragraph edge.
    for _ in 0..3 {
        cx.simulate_keystrokes("shift-down");
        redraw(cx);
    }

    let text = editor
        .update(cx, |editor, cx| editor.selected_markdown_text(cx))
        .unwrap_or_else(|| {
            panic!("a selection extended through the table must produce selected markdown text")
        });
    assert!(
        !text.is_empty(),
        "the selection must not collapse while crossing the table"
    );
    assert!(
        text.contains("alpha cell"),
        "the selection must contain the first cell's text, got {text:?}"
    );
    assert!(
        text.contains("delta cell"),
        "the selection must reach the last body row, got {text:?}"
    );
    assert!(
        text.contains("Trailing paragraph after the table."),
        "the selection must reach the paragraph after the table, got {text:?}"
    );
}

/// Fail-first reproduction: Shift+Up from the end of the paragraph below a
/// table must land the selection head in the table's last row instead of
/// collapsing the cross-block span back to nothing.
#[gpui::test]
async fn shift_up_from_paragraph_below_table_lands_in_last_cell(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = vertical_selection_table_markdown();
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }

    let cell_rows = vertical_selection_table_cell_rows(&editor, cx);
    assert!(
        cell_rows.len() >= 4,
        "the fixture must render a header plus at least three body rows, got {}",
        cell_rows.len()
    );

    // Focus the trailing paragraph and park the caret at its end.
    let para_id = editor.update(cx, |editor, cx| {
        let blocks = editor.document.visible_blocks();
        let para = blocks.last().expect("the document renders blocks").entity.clone();
        editor.focus_block(para.entity_id());
        para.update(cx, |block, cx| {
            let end = block.display_text().chars().count();
            block.move_to(end, cx);
        });
        para.entity_id()
    });
    redraw(cx);
    let caret = editor.read_with(cx, |editor, _| {
        let block = editor.document.block_entity_by_id(para_id).unwrap();
        block.read_with(cx, |block, _| block.cursor_offset())
    });
    assert!(
        caret > 0,
        "the caret must start at the end of the trailing paragraph, offset {caret}"
    );

    cx.simulate_keystrokes("shift-up");
    redraw(cx);

    let last_row_ids = cell_rows.last().cloned().expect("the table has rows");
    let active = editor.read_with(cx, |editor, _| editor.active_entity_id);
    assert!(
        active.is_some() && last_row_ids.contains(&active.expect("asserted just above")),
        "Shift+Up from the paragraph below the table must land the head in the \n         last table row, active {active:?}, last row cells {last_row_ids:?}"
    );

    let text = editor
        .update(cx, |editor, cx| editor.selected_markdown_text(cx))
        .unwrap_or_else(|| {
            panic!("extending a selection up from the paragraph must produce selected markdown text")
        });
    assert!(
        !text.is_empty(),
        "the selection must not collapse on Shift+Up into the table"
    );
    assert!(
        text.contains("delta cell"),
        "the selection must contain the last body row's cell text, got {text:?}"
    );
}

/// Shift+PageDown pressed from a focused table cell must move the head out of
/// the cell: a cell pages like any other painted block, so the head lands on
/// the next measured row past the table. The cell-anchored cross-block
/// selection is kept as well: a table cell resolves to a real source span,
/// so `cross_block_selection_is_empty` no longer reads the span empty and
/// `extend_selection_to_page_landing` preserves it. This test pins both the
/// head's travel and the kept highlight.
#[gpui::test]
async fn page_key_shift_page_down_from_table_cell_moves_head_out_of_cell(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let markdown = page_key_table_markdown();
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }
    let (cell_id, _cell_row, _cell_scroll) = page_key_focus_table_cell(&editor, cx);

    // Record where the table ends in document space before the step scrolls it
    // away: the bottom of the table's last body row is the lowest painted edge
    // of the table, so a head that lands below it is past the table in
    // document order.
    let table_bottom_doc = editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .visible_blocks()
            .iter()
            .map(|visible| visible.entity.clone())
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table in the document");
        let runtime = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .clone();
        let last_cell = runtime
            .rows
            .last()
            .and_then(|row| row.last())
            .expect("the table has body rows with cells");
        let scroll = page_key_px(editor.scroll_handle.offset().y);
        let bounds = last_cell
            .read(cx)
            .last_bounds
            .expect("the table's last row must be painted before the step");
        page_key_px(bounds.bottom()) - scroll
    });

    editor.update(cx, |editor, cx| editor.page_step_extending(1, cx));
    redraw(cx);

    let (selection, active_id, active_top_doc) = editor.read_with(cx, |editor, cx| {
        let scroll = page_key_px(editor.scroll_handle.offset().y);
        let active_id = editor.active_entity_id;
        let top = active_id
            .and_then(|id| editor.focusable_entity_by_id(id))
            .and_then(|block| block.read(cx).last_bounds)
            .map(|bounds| page_key_px(bounds.top()) - scroll);
        (editor.cross_block_selection, active_id, top)
    });

    // (a) The head left the cell: paging works in the extending variant.
    assert!(
        active_id.is_some() && active_id != Some(cell_id),
        "Shift+PageDown from a table cell must leave the cell active, still in {active_id:?}"
    );
    // (b) The head is past the table in document order, not merely off the cell.
    let active_top_doc = active_top_doc.expect("the landing block must have painted bounds");
    assert!(
        active_top_doc > table_bottom_doc,
        "the head must land past the table's last row, head {active_top_doc} vs table bottom {table_bottom_doc}"
    );
    // (c) The cell-anchored cross-block selection survives the step: a table
    // cell resolves to a real source span, so the span no longer reads empty
    // for `cross_block_selection_is_empty` and
    // `extend_selection_to_page_landing` keeps it.
    assert!(
        selection.is_some(),
        "a cell-anchored cross-block selection must survive the page step, got {selection:?}"
    );
}

/// Two consecutive PageDowns from a table cell must both travel: the landing
/// row of the first step becomes the origin of the second, so neither step may
/// be declined by the row it leaves behind.
#[gpui::test]
async fn page_key_two_page_downs_from_table_cell_both_travel(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = page_key_table_markdown();
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }
    let (cell_id, cell_row, cell_scroll) = page_key_focus_table_cell(&editor, cx);

    editor.update(cx, |editor, cx| editor.page_step(1, cx));
    redraw(cx);
    let (first_row, first_scroll, first_active) = editor.read_with(cx, |editor, cx| {
        let scroll = page_key_px(editor.scroll_handle.offset().y);
        let active_id = editor.active_entity_id;
        let row = active_id
            .and_then(|id| editor.focusable_entity_by_id(id))
            .and_then(|block| block.read(cx).last_bounds)
            .map(|bounds| page_key_px(bounds.top()));
        (row, scroll, active_id)
    });
    assert!(
        first_active.is_some() && first_active != Some(cell_id),
        "the first PageDown must leave the cell, still in {first_active:?}"
    );
    let first_row = first_row.expect("the first step must land the caret on a measured row");
    let first_travelled = (first_row - first_scroll) - (cell_row - cell_scroll);
    assert!(
        first_travelled > 0.0,
        "the first PageDown from a table cell must travel downward, travelled {first_travelled}"
    );

    editor.update(cx, |editor, cx| editor.page_step(1, cx));
    redraw(cx);
    let (second_row, second_scroll, second_active) = editor.read_with(cx, |editor, cx| {
        let scroll = page_key_px(editor.scroll_handle.offset().y);
        let active_id = editor.active_entity_id;
        let row = active_id
            .and_then(|id| editor.focusable_entity_by_id(id))
            .and_then(|block| block.read(cx).last_bounds)
            .map(|bounds| page_key_px(bounds.top()));
        (row, scroll, active_id)
    });
    assert!(
        second_active.is_some() && second_active != Some(cell_id),
        "the second PageDown must stay off the table cell, active {second_active:?}"
    );
    let second_row = second_row.expect("the second step must land the caret on a measured row");
    let second_travelled = (second_row - second_scroll) - (first_row - first_scroll);
    assert!(
        second_travelled > 0.0,
        "the second PageDown must travel downward from the first landing, travelled {second_travelled}"
    );
}

#[gpui::test]
async fn page_key_source_mode_moves_caret(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = page_key_markdown();
    let (editor, cx) = cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));
        let root = editor.document.first_root().expect("source root").clone();
        root.update(cx, |block, block_cx| {
            block.move_to(0, block_cx);
        });
        editor.focus_block(root.entity_id());
    });
    for _ in 0..2 {
        redraw(cx);
    }

    let (start_offset, start_row, start_scroll, viewport) = editor.read_with(cx, page_key_snapshot);
    assert!(
        viewport > 0.0,
        "a page step needs a measured viewport, got height {viewport}"
    );

    editor.update(cx, |editor, cx| editor.page_step(1, cx));
    redraw(cx);
    let (down_offset, down_row, down_scroll, _) = editor.read_with(cx, page_key_snapshot);

    assert!(
        down_offset > Some(start_offset.unwrap_or(0)),
        "PageDown in Source mode must move the caret through the single root block, offset {start_offset:?} -> {down_offset:?}"
    );
    let scrolled = start_scroll - down_scroll;
    // Same slack as the rendered-mode round trip: the frame's caret-into-view
    // pass settles the caret row fully inside the viewport a few pixels past the
    // page itself.
    assert!(
        scrolled > viewport - 80.0 && scrolled <= viewport + 80.0,
        "Source mode must scroll about one viewport, viewport {viewport} scrolled {scrolled}"
    );
    let down_row = down_row.expect("PageDown left the caret without a measured row");
    let start_row = start_row.expect("the caret must start on a measured row");
    let travelled_row = (down_row - down_scroll) - (start_row - start_scroll);
    assert!(
        travelled_row > viewport - 80.0,
        "Source mode must move the caret about a page, document row {start_row} -> {down_row} travelled {travelled_row} vs viewport {viewport}"
    );
    assert!(
        (0.0..=viewport).contains(&down_row),
        "the caret row must stay inside the viewport in Source mode, row {down_row} vs viewport {viewport}"
    );

    editor.update(cx, |editor, cx| editor.page_step(-1, cx));
    redraw(cx);
    let (up_offset, _, up_scroll, _) = editor.read_with(cx, page_key_snapshot);
    assert_eq!(
        up_offset,
        Some(0),
        "PageUp in Source mode must return the caret to the start, got {up_offset:?}"
    );
    assert!(
        up_scroll.abs() <= 1.0,
        "PageUp must restore the scroll offset, {up_scroll} left after {scrolled} of PageDown"
    );
}


#[gpui::test]
async fn page_key_into_quote_lands_on_visible_caret(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // A tall document with one quote block that spans well over a page, so a
    // PageDown from the plain-text region must land inside the quote.
    let mut markdown = String::new();
    for index in 0..10 {
        markdown.push_str(&format!(
            "Paragraph body number {index} with enough words to be measurable.\n"
        ));
    }
    for line in 0..60 {
        markdown.push_str(&format!(
            "> Quoted line number {line} with enough words to be measurable.\n"
        ));
    }
    for index in 0..10 {
        markdown.push_str(&format!("Tail paragraph body number {index}.\n"));
    }
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }
    focus_page_key_caret(&editor, cx);

    // Step down until the caret is inside the quote block, bounded so a stuck
    // step fails the test instead of looping forever.
    let mut landed = None;
    for step in 0..12 {
        editor.update(cx, |editor, cx| editor.page_step(1, cx));
        redraw(cx);
        let active = editor.read_with(cx, |editor, _cx| {
            editor
                .active_entity_id
                .and_then(|entity_id| editor.focusable_entity_by_id(entity_id))
                .map(|block| (block.clone(), block.read(_cx).kind()))
        });
        let Some((block, kind)) = active else {
            panic!("PageDown left the editor without an active block after step {step}");
        };
        if kind == BlockKind::Quote {
            landed = Some((step, block));
            break;
        }
    }
    let (step, block) = landed.expect("a PageDown sequence from the top must land inside the quote block");

    editor.read_with(cx, |editor, _cx| {
        let block = block.read(_cx);
        let Some(bounds) = block.last_bounds else {
            panic!("the quote block on step {step} was never painted");
        };
        assert!(
            block.cursor_offset() < block.visible_len(),
            "the quote block caret offset {} must sit inside visible_len {} on step {step}",
            block.cursor_offset(),
            block.visible_len()
        );
        let caret = block
            .active_range_or_cursor_bounds()
            .unwrap_or_else(|| panic!(
                "the quote block caret on step {step} must resolve a caret bounds (offset {} of {} in text {:?})",
                block.cursor_offset(),
                block.visible_len(),
                block.display_text()
            ));
        assert!(
            bounds.contains(&caret.center()),
            "the caret at {caret:?} must sit inside the painted quote block {bounds:?} on step {step}"
        );
        let _ = editor;
    });
}

#[gpui::test]
async fn page_key_shift_page_down_extends_within_one_block(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // One paragraph built from many short hard lines, far taller than the
    // viewport. Pagination lands on hard line starts, so a block made of a
    // single wrapped line could never page within itself (the landing offset
    // would equal the origin and the step would be rejected). Short hard
    // lines give the step real in-block landing targets. The blank line after
    // the paragraph keeps sibling blocks below, so "stays inside the starting
    // block" is a real assertion rather than a trivially single-block doc.
    let mut markdown = String::new();
    for index in 0..100 {
        markdown.push_str(&format!(
            "The quick brown fox jumps over the lazy dog, line {index}.\n"
        ));
    }
    markdown.push('\n');
    for index in 0..3 {
        markdown.push_str(&format!("Tail paragraph number {index}.\n"));
    }
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }
    focus_page_key_caret(&editor, cx);

    let (start_offset, start_row, start_scroll, viewport) = editor.read_with(cx, page_key_snapshot);
    assert!(
        viewport > 0.0,
        "a page step needs a measured viewport, got height {viewport}"
    );
    assert_eq!(
        start_offset,
        Some(0),
        "the caret must start at offset 0 of the first block, got {start_offset:?}"
    );
    let start_row = start_row.expect("the caret must start on a measured row");

    let start_block_id = editor.read_with(cx, |editor, _cx| editor.active_entity_id);
    let start_block = editor.read_with(cx, |editor, _cx| {
        start_block_id.and_then(|entity_id| editor.focusable_entity_by_id(entity_id))
    });
    let Some(start_block) = start_block else {
        panic!("the editor must start with an active block after focusing the caret");
    };

    editor.update(cx, |editor, cx| editor.page_step_extending(1, cx));
    redraw(cx);

    let (down_offset, down_row, down_scroll, _) = editor.read_with(cx, page_key_snapshot);
    let down_block_id = editor.read_with(cx, |editor, _cx| editor.active_entity_id);
    let (selected_range, selection_reversed, has_cross_block) =
        editor.read_with(cx, |editor, _cx| {
            let block = start_block.read(_cx);
            (
                block.selected_range.clone(),
                block.selection_reversed,
                editor.cross_block_selection.is_some(),
            )
        });

    assert_eq!(
        down_block_id,
        start_block_id,
        "Shift+PageDown must stay inside the starting block, active block {start_block_id:?} -> {down_block_id:?}"
    );
    assert_eq!(
        selected_range.start,
        0,
        "the selection must stay anchored at offset 0 of the block, got range {selected_range:?}"
    );
    assert!(
        selected_range.end > 0,
        "Shift+PageDown must extend the selection past offset 0, got range {selected_range:?} with caret offset {down_offset:?}"
    );
    assert!(
        !selection_reversed,
        "the selection must run forward from the anchor, selection_reversed {selection_reversed} for range {selected_range:?}"
    );
    assert!(
        !has_cross_block,
        "a same-block page step must not raise a cross-block selection, cross_block_selection present {has_cross_block}"
    );

    let down_row = down_row.expect("the caret must have a measured row after the step");
    let travelled_row = (down_row - down_scroll) - (start_row - start_scroll);
    assert!(
        travelled_row > viewport - 80.0,
        "Shift+PageDown must advance the caret about a page, document row {start_row} -> {down_row} travelled {travelled_row} vs viewport {viewport}"
    );
    assert!(
        down_row >= -1.0 && down_row <= viewport + 1.0,
        "the caret must stay visible after the step, row {down_row} vs viewport {viewport}"
    );
}

#[gpui::test]
async fn page_key_shift_page_up_shrinks_then_collapses(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // The same fixture shape as the extend test: one paragraph built from
    // many short hard lines, taller than the viewport, followed by a blank
    // line and tail paragraphs. Pagination lands on hard line starts, so
    // each Shift+PageUp step inside the block shrinks the selection by one
    // page, and the last step collapses it back to the original caret at
    // offset 0.
    let mut markdown = String::new();
    for index in 0..100 {
        markdown.push_str(&format!(
            "The quick brown fox jumps over the lazy dog, line {index}.\n"
        ));
    }
    markdown.push('\n');
    for index in 0..3 {
        markdown.push_str(&format!("Tail paragraph number {index}.\n"));
    }
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }
    focus_page_key_caret(&editor, cx);

    let start_block_id = editor.read_with(cx, |editor, _cx| editor.active_entity_id);
    let start_block = editor.read_with(cx, |editor, _cx| {
        start_block_id.and_then(|entity_id| editor.focusable_entity_by_id(entity_id))
    });
    let Some(start_block) = start_block else {
        panic!("the editor must start with an active block after focusing the caret");
    };

    editor.update(cx, |editor, cx| editor.page_step_extending(1, cx));
    redraw(cx);

    let (grown_range, _, grown_cross_block) = editor.read_with(cx, |editor, _cx| {
        let block = start_block.read(_cx);
        (
            block.selected_range.clone(),
            block.selection_reversed,
            editor.cross_block_selection.is_some(),
        )
    });
    assert!(
        grown_range.end > grown_range.start,
        "the extend step must produce a non-empty selection for the shrink loop to shrink, got range {grown_range:?}"
    );
    assert!(
        !grown_cross_block,
        "the extend step must stay block-local before shrinking, cross_block_selection present {grown_cross_block}"
    );

    // Shift+PageUp shrinks the selection one page per step. The loop is
    // bounded so a stuck step fails with the observed state instead of
    // hanging the test.
    let mut last_range = grown_range;
    let mut collapsed_at = None;
    for iteration in 1..=12 {
        editor.update(cx, |editor, cx| editor.page_step_extending(-1, cx));
        redraw(cx);

        let (selected_range, _, has_cross_block) = editor.read_with(cx, |editor, _cx| {
            let block = start_block.read(_cx);
            (
                block.selected_range.clone(),
                block.selection_reversed,
                editor.cross_block_selection.is_some(),
            )
        });
        assert_eq!(
            selected_range.start,
            0,
            "step {iteration}: the anchor must stay at offset 0 of the block, got range {selected_range:?}"
        );
        assert!(
            selected_range.end <= last_range.end,
            "step {iteration}: Shift+PageUp must never grow the selection, previous end {} while the observed range is {selected_range:?}",
            last_range.end
        );
        assert!(
            !has_cross_block,
            "step {iteration}: a same-block page step must not raise a cross-block selection, cross_block_selection present {has_cross_block}"
        );
        last_range = selected_range;
        if last_range.end == 0 {
            collapsed_at = Some(iteration);
            break;
        }
    }
    let Some(collapsed_at) = collapsed_at else {
        panic!(
            "Shift+PageUp must collapse the selection back to offset 0 within 12 steps, last observed range {last_range:?} after 12 steps"
        );
    };

    let (final_offset, _, final_scroll, _) = editor.read_with(cx, page_key_snapshot);
    let (final_range, final_cursor, final_reversed) = editor.read_with(cx, |_editor, _cx| {
        let block = start_block.read(_cx);
        (
            block.selected_range.clone(),
            block.cursor_offset(),
            block.selection_reversed,
        )
    });
    assert_eq!(
        final_range, 0..0,
        "the selection must collapse back to the original caret, got range {final_range:?} after collapsing at step {collapsed_at}"
    );
    assert_eq!(
        final_cursor,
        0,
        "the caret must return to offset 0 of the block, got caret offset {final_cursor}"
    );
    assert_eq!(
        final_offset,
        Some(0),
        "the caret must report offset 0 after the collapse, got {final_offset:?}"
    );
    assert!(
        !final_reversed,
        "the collapsed caret must not stay reversed, selection_reversed {final_reversed} for range {final_range:?}"
    );
    assert!(
        final_scroll.abs() <= 1.0,
        "the viewport must return to the top with the collapsed caret, scroll offset {final_scroll}"
    );
}

#[gpui::test]
async fn page_key_shift_page_down_extends_across_blocks(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // The same tall fixture as `page_key_into_quote_lands_on_visible_caret`:
    // a plain-text region above one quote block that spans well over a page,
    // so a Shift+PageDown sequence from the caret must carry the selection
    // across a block boundary into the quote.
    let mut markdown = String::new();
    for index in 0..10 {
        markdown.push_str(&format!(
            "Paragraph body number {index} with enough words to be measurable.\n"
        ));
    }
    for line in 0..60 {
        markdown.push_str(&format!(
            "> Quoted line number {line} with enough words to be measurable.\n"
        ));
    }
    for index in 0..10 {
        markdown.push_str(&format!("Tail paragraph body number {index}.\n"));
    }
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }
    focus_page_key_caret(&editor, cx);

    let start_entity_id = editor
        .read_with(cx, |editor, _cx| editor.active_entity_id)
        .expect("the editor must focus an active block before the first step");

    // Step down until the selection crosses into the quote block, bounded so a
    // stuck step fails the test instead of looping forever.
    let mut landed = None;
    let mut last_selection = None;
    let mut last_kind = None;
    for step in 0..12 {
        editor.update(cx, |editor, cx| editor.page_step_extending(1, cx));
        redraw(cx);
        let state = editor.read_with(cx, |editor, _cx| {
            let kind = editor
                .active_entity_id
                .and_then(|entity_id| editor.focusable_entity_by_id(entity_id))
                .map(|block| block.read(_cx).kind());
            (editor.cross_block_selection, kind)
        });
        last_selection = state.0;
        last_kind = state.1.clone();
        if state.0.is_some() && state.1 == Some(BlockKind::Quote) {
            landed = Some(step);
            break;
        }
    }
    let step = match landed {
        Some(step) => step,
        None => panic!(
            "12 Shift+PageDown steps from the top never crossed into the quote block: last cross-block selection {last_selection:?}, last active block kind {last_kind:?}"
        ),
    };

    let (anchor, focus) = editor.read_with(cx, |editor, _cx| {
        let selection = editor.cross_block_selection.expect(
            "the landing step must have established an editor-wide cross-block selection"
        );
        (selection.anchor, selection.focus)
    });
    assert_eq!(
        anchor.entity_id,
        start_entity_id,
        "the selection anchor must stay on the starting block {start_entity_id} on step {step}, got anchor {anchor:?}"
    );
    assert_eq!(
        anchor.offset,
        0,
        "the selection anchor must sit at offset 0 of the starting block on step {step}, got {anchor:?}"
    );
    assert_ne!(
        focus.entity_id,
        anchor.entity_id,
        "the landing step must have crossed a block boundary on step {step}, anchor {anchor:?} focus {focus:?}"
    );

    let head = editor
        .read_with(cx, |editor, _cx| {
            editor.focusable_entity_by_id(focus.entity_id)
        })
        .expect("the focus endpoint must resolve to a visible block");
    let (kind, editor_range) = head.read_with(cx, |block, _cx| {
        (block.kind(), block.editor_selection_range.clone())
    });
    assert_eq!(
        kind,
        BlockKind::Quote,
        "the focus block on step {step} must be the quote block, got {kind:?}"
    );
    // For a cross-block selection the head block carries its highlight in
    // `editor_selection_range` while its own `selected_range` stays a caret.
    let range = editor_range.expect(
        "the focus block must carry the cross-block highlight in editor_selection_range on step {step}"
    );
    assert_eq!(
        range.start,
        0,
        "the head block highlight on step {step} must start at offset 0, got {range:?}"
    );
    assert!(
        range.end > 0,
        "the head block highlight on step {step} must be non-empty, got {range:?}"
    );
    assert_eq!(
        focus.offset,
        range.end,
        "the focus endpoint offset must match the head block's highlight end on step {step}, focus {focus:?} range {range:?}"
    );

    let active_after = editor.read_with(cx, |editor, _cx| editor.active_entity_id);
    assert_ne!(
        active_after,
        Some(anchor.entity_id),
        "the anchor block must no longer be the active block after landing on step {step}, both are {}",
        anchor.entity_id
    );

    head.read_with(cx, |block, _cx| {
        let Some(bounds) = block.last_bounds else {
            panic!("the quote block was never painted on step {step}");
        };
        let caret = block
            .active_range_or_cursor_bounds()
            .unwrap_or_else(|| panic!(
                "the quote block caret on step {step} must resolve a caret bounds (offset {} of {} in text {:?})",
                block.cursor_offset(),
                block.visible_len(),
                block.display_text()
            ));
        assert!(
            bounds.contains(&caret.center()),
            "the caret at {caret:?} must sit inside the painted quote block {bounds:?} on step {step}"
        );
    });
}

#[gpui::test]
async fn shift_down_selection_crosses_rendered_separator(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "alpha\n\n---\n\nbeta".to_string(), None)
    });

    // Step 1: pin the visible-block layout. The thematic break must render as a
    // `BlockKind::Separator` block with zero visible text between the two
    // paragraphs. Every assertion message below prints this layout so a
    // failure identifies the block order that produced it.
    let (block0_id, separator_id, block2_id, layout) =
        editor.read_with(cx, |editor, cx| {
            let blocks = editor.document.visible_blocks();
            let layout = blocks
                .iter()
                .map(|visible| {
                    let id = visible.entity.entity_id();
                    let block = visible.entity.read(cx);
                    format!(
                        "  id={id:?} kind={:?} display_text={:?} visible_len={}",
                        block.kind(),
                        block.display_text(),
                        block.visible_len()
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            assert_eq!(
                blocks.len(),
                3,
                "step 1: fixture must render exactly 3 visible blocks, got {}:\n{}",
                blocks.len(),
                layout
            );
            let kinds = blocks
                .iter()
                .map(|visible| visible.entity.read(cx).kind())
                .collect::<Vec<_>>();
            assert_eq!(
                kinds,
                vec![
                    BlockKind::Paragraph,
                    BlockKind::Separator,
                    BlockKind::Paragraph
                ],
                "step 1: the fixture must render paragraph, separator, paragraph; layout=\n{layout}"
            );
            let texts = blocks
                .iter()
                .map(|visible| visible.entity.read(cx).display_text().to_string())
                .collect::<Vec<_>>();
            assert_eq!(
                texts,
                vec!["alpha".to_string(), String::new(), "beta".to_string()],
                "step 1: the separator block must carry zero visible text between the two paragraphs; layout=\n{layout}"
            );
            (
                blocks[0].entity.entity_id(),
                blocks[1].entity.entity_id(),
                blocks[2].entity.entity_id(),
                layout,
            )
        });

    // Step 2: focus the first paragraph and park the caret at offset 0.
    editor.update(cx, |editor, cx| {
        editor.focus_block(block0_id);
        let block = editor.document.block_entity_by_id(block0_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    // Step 3: first Shift+Down. The head must hop from "alpha" onto the
    // separator, while the anchor side keeps the full "alpha" highlight.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    let states = editor.read_with(cx, |editor, cx| {
        let cross_desc = match editor.cross_block_selection {
            Some(c) => format!(
                "Some(anchor={:?}@{}, focus={:?}@{})",
                c.anchor.entity_id, c.anchor.offset, c.focus.entity_id, c.focus.offset
            ),
            None => "None".to_string(),
        };
        let mut lines = vec![format!("cross={cross_desc}")];
        for (label, id) in [
            ("block0", block0_id),
            ("separator", separator_id),
            ("block2", block2_id),
        ] {
            let Some(entity) = editor.document.block_entity_by_id(id) else {
                lines.push(format!("  {label}({id:?}): <missing>"));
                continue;
            };
            let block = entity.read(cx);
            lines.push(format!(
                "  {label}({id:?}): caret={} selected_range={:?} editor_selection_range={:?} cross_block_selection_active={}",
                block.cursor_offset(),
                block.selected_range,
                block.editor_selection_range,
                block.cross_block_selection_active,
            ));
        }
        lines.join("\n")
    });
    println!("after the first Shift+Down:\n{states}\nlayout:\n{layout}");
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("step 3: the first Shift+Down must establish a cross-block selection off the first paragraph");
    assert_eq!(
        cross.anchor.entity_id, block0_id,
        "step 3: the anchor must stay on the first paragraph; states:\n{states}"
    );
    assert_eq!(
        cross.anchor.offset, 0,
        "step 3: the anchor offset must stay 0; states:\n{states}"
    );
    assert_eq!(
        (cross.focus.entity_id, cross.focus.offset),
        (separator_id, 0),
        "step 3: the head must hop onto the separator block itself; measured focus={:?}@{}, separator={separator_id:?}, states:\n{states}",
        cross.focus.entity_id,
        cross.focus.offset
    );
    let block0_editor_range = editor.read_with(cx, |editor, _| {
        editor
            .document
            .block_entity_by_id(block0_id)
            .unwrap()
            .read_with(cx, |block, _| block.editor_selection_range.clone())
    });
    assert_eq!(
        block0_editor_range,
        Some(0..5),
        "step 3: the anchor paragraph must keep its full 0..5 highlight while the head sits on the separator; measured={block0_editor_range:?}, states:\n{states}"
    );

    // Step 4: second Shift+Down, emitted from the separator. THE KEY
    // DISCRIMINATOR: the head must advance past the zero-text separator onto
    // the third block ("beta") at offset 0, and the handoff state must stay
    // visible on the landing block: a caret collapsed at offset 0 is the head
    // at beta's start, so its editor-owned range stays None: a collapsed head
    // projects to an empty range, and the handoff is carried by
    // cross_block_selection_active == true.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    let states = editor.read_with(cx, |editor, cx| {
        let cross_desc = match editor.cross_block_selection {
            Some(c) => format!(
                "Some(anchor={:?}@{}, focus={:?}@{})",
                c.anchor.entity_id, c.anchor.offset, c.focus.entity_id, c.focus.offset
            ),
            None => "None".to_string(),
        };
        let mut lines = vec![format!("cross={cross_desc}")];
        for (label, id) in [
            ("block0", block0_id),
            ("separator", separator_id),
            ("block2", block2_id),
        ] {
            let Some(entity) = editor.document.block_entity_by_id(id) else {
                lines.push(format!("  {label}({id:?}): <missing>"));
                continue;
            };
            let block = entity.read(cx);
            lines.push(format!(
                "  {label}({id:?}): caret={} selected_range={:?} editor_selection_range={:?} cross_block_selection_active={}",
                block.cursor_offset(),
                block.selected_range,
                block.editor_selection_range,
                block.cross_block_selection_active,
            ));
        }
        lines.join("\n")
    });
    println!("after the second Shift+Down:\n{states}\nlayout:\n{layout}");
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("step 4: the cross-block selection must survive the Shift+Down emitted from the separator");
    assert_eq!(
        cross.anchor.entity_id, block0_id,
        "step 4: the anchor must stay on the first paragraph; states:\n{states}"
    );
    assert_eq!(
        cross.anchor.offset, 0,
        "step 4: the anchor offset must stay 0; states:\n{states}"
    );
    assert_eq!(
        (cross.focus.entity_id, cross.focus.offset),
        (block2_id, 0),
        "step 4: the second Shift+Down must advance past the zero-text separator onto the third visible block; measured focus={:?}@{}, expected third block={block2_id:?}@0, states:\n{states}",
        cross.focus.entity_id,
        cross.focus.offset
    );
    let block0_editor_range = editor.read_with(cx, |editor, _| {
        editor
            .document
            .block_entity_by_id(block0_id)
            .unwrap()
            .read_with(cx, |block, _| block.editor_selection_range.clone())
    });
    assert_eq!(
        block0_editor_range,
        Some(0..5),
        "step 4: the anchor paragraph must keep its full 0..5 highlight; measured={block0_editor_range:?}, states:\n{states}"
    );
    let block2_editor_range = editor.read_with(cx, |editor, _| {
        editor
            .document
            .block_entity_by_id(block2_id)
            .unwrap()
            .read_with(cx, |block, _| block.editor_selection_range.clone())
    });
    assert_eq!(
        block2_editor_range,
        None,
        "step 4: the landing block reports no editor-owned range because a collapsed head projects to an empty range; the handoff is carried by cross_block_selection_active == true; measured={block2_editor_range:?}, states:\n{states}"
    );

    // Step 5: third Shift+Down. There is no fourth visible block, so the press
    // must clamp the head onto the last block's final offset instead of
    // dissolving the selection, and the caret must ride the clamped head.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    let states = editor.read_with(cx, |editor, cx| {
        let cross_desc = match editor.cross_block_selection {
            Some(c) => format!(
                "Some(anchor={:?}@{}, focus={:?}@{})",
                c.anchor.entity_id, c.anchor.offset, c.focus.entity_id, c.focus.offset
            ),
            None => "None".to_string(),
        };
        let mut lines = vec![format!("cross={cross_desc}")];
        for (label, id) in [
            ("block0", block0_id),
            ("separator", separator_id),
            ("block2", block2_id),
        ] {
            let Some(entity) = editor.document.block_entity_by_id(id) else {
                lines.push(format!("  {label}({id:?}): <missing>"));
                continue;
            };
            let block = entity.read(cx);
            lines.push(format!(
                "  {label}({id:?}): caret={} selected_range={:?} editor_selection_range={:?} cross_block_selection_active={}",
                block.cursor_offset(),
                block.selected_range,
                block.editor_selection_range,
                block.cross_block_selection_active,
            ));
        }
        lines.join("\n")
    });
    println!("after the third Shift+Down:\n{states}\nlayout:\n{layout}");
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("step 5: stepping past the last block must clamp, not dissolve the selection");
    assert_eq!(
        (cross.anchor.entity_id, cross.anchor.offset),
        (block0_id, 0),
        "step 5: the anchor endpoint must not move during the clamp; states:\n{states}"
    );
    assert_eq!(
        (cross.focus.entity_id, cross.focus.offset),
        (block2_id, 4),
        "step 5: the focus endpoint must clamp onto the last block's final offset (len of \"beta\" = 4); measured focus={:?}@{}, last block={block2_id:?}, states:\n{states}",
        cross.focus.entity_id,
        cross.focus.offset
    );
    let (block2_caret, block2_editor_range) = editor.read_with(cx, |editor, _| {
        editor
            .document
            .block_entity_by_id(block2_id)
            .unwrap()
            .read_with(cx, |block, _| (block.cursor_offset(), block.editor_selection_range.clone()))
    });
    assert_eq!(
        block2_caret, 4,
        "step 5: the caret must ride the clamped head at the last block's end; caret={block2_caret}, states:\n{states}"
    );
    assert_eq!(
        block2_editor_range,
        Some(0..4),
        "step 5: the last block must paint its full 0..4 selection once the head clamps to its end; measured={block2_editor_range:?}, states:\n{states}"
    );
    let block0_editor_range = editor.read_with(cx, |editor, _| {
        editor
            .document
            .block_entity_by_id(block0_id)
            .unwrap()
            .read_with(cx, |block, _| block.editor_selection_range.clone())
    });
    assert_eq!(
        block0_editor_range,
        Some(0..5),
        "step 5: the anchor paragraph must keep its full 0..5 highlight; measured={block0_editor_range:?}, states:\n{states}"
    );
}

#[gpui::test]
async fn shift_down_from_end_of_paragraph_crosses_rendered_separator(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "alpha\n\n---\n\nbeta".to_string(), None)
    });

    let (block0_id, separator_id, block2_id) = editor.read_with(cx, |editor, _cx| {
        let blocks = editor.document.visible_blocks();
        assert_eq!(
            blocks.len(),
            3,
            "fixture must render exactly 3 visible blocks, got {}",
            blocks.len()
        );
        (
            blocks[0].entity.entity_id(),
            blocks[1].entity.entity_id(),
            blocks[2].entity.entity_id(),
        )
    });

    // Focus the first paragraph and park the caret at its END: offset 5 is the
    // visible_len of "alpha". Shift+Down from here must still hop the head onto
    // the zero-text separator first, not jump straight to "beta".
    editor.update(cx, |editor, cx| {
        editor.focus_block(block0_id);
        let block = editor.document.block_entity_by_id(block0_id).unwrap();
        block.update(cx, |block, cx| block.move_to(5, cx));
    });
    redraw(cx);

    // Press 1: the head must land on the separator block itself at offset 0,
    // with the origin paragraph reporting no editor-owned range: a collapsed
    // head projects to an empty range, and the handoff is carried by
    // cross_block_selection_active == true.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    let states = editor.read_with(cx, |editor, cx| {
        let cross_desc = match editor.cross_block_selection {
            Some(c) => format!(
                "Some(anchor={:?}@{}, focus={:?}@{})",
                c.anchor.entity_id, c.anchor.offset, c.focus.entity_id, c.focus.offset
            ),
            None => "None".to_string(),
        };
        let mut lines = vec![format!("cross={cross_desc}")];
        for (label, id) in [
            ("block0", block0_id),
            ("separator", separator_id),
            ("block2", block2_id),
        ] {
            let Some(entity) = editor.document.block_entity_by_id(id) else {
                lines.push(format!("  {label}({id:?}): <missing>"));
                continue;
            };
            let block = entity.read(cx);
            lines.push(format!(
                "  {label}({id:?}): caret={} selected_range={:?} editor_selection_range={:?} cross_block_selection_active={}",
                block.cursor_offset(),
                block.selected_range,
                block.editor_selection_range,
                block.cross_block_selection_active,
            ));
        }
        lines.join("\n")
    });
    println!("after the first Shift+Down from the end of \"alpha\":\n{states}");
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("press 1: the first Shift+Down from the paragraph end must establish a cross-block selection");
    assert_eq!(
        (cross.anchor.entity_id, cross.anchor.offset),
        (block0_id, 5),
        "press 1: the anchor must stay at the caret's origin (block0 @ 5); measured anchor={:?}@{}, states:\n{states}",
        cross.anchor.entity_id,
        cross.anchor.offset
    );
    assert_eq!(
        (cross.focus.entity_id, cross.focus.offset),
        (separator_id, 0),
        "press 1: the head must hop from the paragraph end onto the separator block; measured focus={:?}@{}, separator={separator_id:?}, states:\n{states}",
        cross.focus.entity_id,
        cross.focus.offset
    );
    let (block0_range, block0_flag) = editor.read_with(cx, |editor, _| {
        editor
            .document
            .block_entity_by_id(block0_id)
            .unwrap()
            .read_with(cx, |block, _| {
                (
                    block.editor_selection_range.clone(),
                    block.cross_block_selection_active,
                )
            })
    });
    assert_eq!(
        block0_range,
        None,
        "press 1: the origin paragraph reports no editor-owned range because a collapsed head projects to an empty range; the handoff is carried by cross_block_selection_active == true; measured={block0_range:?}, states:\n{states}"
    );
    assert!(
        block0_flag,
        "press 1: block0 must report cross_block_selection_active inside the selection span 0..=1; flag={block0_flag}, states:\n{states}"
    );
    let (separator_range, separator_flag) = editor.read_with(cx, |editor, _| {
        editor
            .document
            .block_entity_by_id(separator_id)
            .unwrap()
            .read_with(cx, |block, _| {
                (
                    block.editor_selection_range.clone(),
                    block.cross_block_selection_active,
                )
            })
    });
    assert_eq!(
        separator_range,
        None,
        "press 1: the separator reports no editor-owned range because a collapsed head projects to an empty range; the handoff is carried by cross_block_selection_active == true; measured={separator_range:?}, states:\n{states}"
    );
    assert!(
        separator_flag,
        "press 1: the separator must report cross_block_selection_active as the head's block; flag={separator_flag}, states:\n{states}"
    );
    let (block2_range, block2_flag) = editor.read_with(cx, |editor, _| {
        editor
            .document
            .block_entity_by_id(block2_id)
            .unwrap()
            .read_with(cx, |block, _| {
                (
                    block.editor_selection_range.clone(),
                    block.cross_block_selection_active,
                )
            })
    });
    assert_eq!(
        block2_range, None,
        "press 1: the paragraph after the separator must not be highlighted while the head sits on the separator; measured={block2_range:?}, states:\n{states}"
    );
    assert!(
        !block2_flag,
        "press 1: the flag is strictly span-based (span is blocks 0..=1), so block2 must stay inactive here (intended, not a bug); flag={block2_flag}, states:\n{states}"
    );

    // Press 2: the press is emitted from the separator; preferred_x carried
    // since the anchor is preserved, and a caret parked at "alpha"'s end clamps
    // onto the shorter "beta" line end (offset 4), while the anchor stays put.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    let states = editor.read_with(cx, |editor, cx| {
        let cross_desc = match editor.cross_block_selection {
            Some(c) => format!(
                "Some(anchor={:?}@{}, focus={:?}@{})",
                c.anchor.entity_id, c.anchor.offset, c.focus.entity_id, c.focus.offset
            ),
            None => "None".to_string(),
        };
        let mut lines = vec![format!("cross={cross_desc}")];
        for (label, id) in [
            ("block0", block0_id),
            ("separator", separator_id),
            ("block2", block2_id),
        ] {
            let Some(entity) = editor.document.block_entity_by_id(id) else {
                lines.push(format!("  {label}({id:?}): <missing>"));
                continue;
            };
            let block = entity.read(cx);
            lines.push(format!(
                "  {label}({id:?}): caret={} selected_range={:?} editor_selection_range={:?} cross_block_selection_active={}",
                block.cursor_offset(),
                block.selected_range,
                block.editor_selection_range,
                block.cross_block_selection_active,
            ));
        }
        lines.join("\n")
    });
    println!("after the second Shift+Down:\n{states}");
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("press 2: the cross-block selection must survive the Shift+Down emitted from the separator");
    assert_eq!(
        (cross.anchor.entity_id, cross.anchor.offset),
        (block0_id, 5),
        "press 2: the anchor must stay at the paragraph end (block0 @ 5); measured anchor={:?}@{}, states:\n{states}",
        cross.anchor.entity_id,
        cross.anchor.offset
    );
    assert_eq!(
        (cross.focus.entity_id, cross.focus.offset),
        (block2_id, 4),
        "press 2: the second Shift+Down must advance past the zero-text separator onto the third visible block; the head lands on beta's END because the carried preferred_x from the end of \"alpha\" clamps to the shorter line, expectation beta@4; measured focus={:?}@{}, block2={block2_id:?}@4, states:\n{states}",
        cross.focus.entity_id,
        cross.focus.offset
    );
    let (block0_range2, block0_flag2) = editor.read_with(cx, |editor, _| {
        editor
            .document
            .block_entity_by_id(block0_id)
            .unwrap()
            .read_with(cx, |block, _| {
                (
                    block.editor_selection_range.clone(),
                    block.cross_block_selection_active,
                )
            })
    });
    let (separator_range2, separator_flag2) = editor.read_with(cx, |editor, _| {
        editor
            .document
            .block_entity_by_id(separator_id)
            .unwrap()
            .read_with(cx, |block, _| {
                (
                    block.editor_selection_range.clone(),
                    block.cross_block_selection_active,
                )
            })
    });
    let (block2_range2, block2_flag2) = editor.read_with(cx, |editor, _| {
        editor
            .document
            .block_entity_by_id(block2_id)
            .unwrap()
            .read_with(cx, |block, _| {
                (
                    block.editor_selection_range.clone(),
                    block.cross_block_selection_active,
                )
            })
    });
    assert!(
        block0_flag2,
        "press 2: block0 must report cross_block_selection_active while inside the selection span; flag={block0_flag2}, states:\n{states}"
    );
    assert!(
        separator_flag2,
        "press 2: the separator must report cross_block_selection_active while inside the selection span; flag={separator_flag2}, states:\n{states}"
    );
    assert!(
        block2_flag2,
        "press 2: the landing block must report cross_block_selection_active as the head's block; flag={block2_flag2}, states:\n{states}"
    );
    assert_eq!(
        block0_range2,
        None,
        "press 2: the origin paragraph reports no editor-owned range because a collapsed head projects to an empty range; the handoff is carried by cross_block_selection_active == true; measured={block0_range2:?}, states:\n{states}"
    );
    assert_eq!(
        separator_range2,
        None,
        "press 2: the separator reports no editor-owned range because a collapsed head projects to an empty range; the handoff is carried by cross_block_selection_active == true; measured={separator_range2:?}, states:\n{states}"
    );
    assert_eq!(
        block2_range2,
        Some(0..4),
        "press 2: the landing block must carry the end-side projection Some(0..4) (0..focus.offset) for the clamped head, not None; measured={block2_range2:?}, states:\n{states}"
    );
    let block2_caret2 = editor.read_with(cx, |editor, cx| {
        editor
            .document
            .block_entity_by_id(block2_id)
            .unwrap()
            .read_with(cx, |block, _| block.cursor_offset())
    });
    assert_eq!(
        block2_caret2, 4,
        "press 2: caret rides the head at the clamped landing offset; caret={block2_caret2}, expected 4, states:\n{states}"
    );
}

#[gpui::test]
async fn shift_up_selection_crosses_rendered_separator_reverse(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "alpha\n\n---\n\nbeta".to_string(), None)
    });

    let (block0_id, separator_id, block2_id) = editor.read_with(cx, |editor, _cx| {
        let blocks = editor.document.visible_blocks();
        assert_eq!(
            blocks.len(),
            3,
            "fixture must render exactly 3 visible blocks, got {}",
            blocks.len()
        );
        (
            blocks[0].entity.entity_id(),
            blocks[1].entity.entity_id(),
            blocks[2].entity.entity_id(),
        )
    });

    // Reverse direction: focus the last paragraph and park the caret at its END:
    // offset 4 is the visible_len of "beta". Shift+Up from here must hop the
    // head onto the zero-text separator first, not jump straight to "alpha".
    editor.update(cx, |editor, cx| {
        editor.focus_block(block2_id);
        let block = editor.document.block_entity_by_id(block2_id).unwrap();
        block.update(cx, |block, cx| block.move_to(4, cx));
    });
    redraw(cx);

    // Press 1: the head must land on the separator block at offset 0, with the
    // origin paragraph keeping its end-side range Some(0..4); block0 is outside
    // the span (blocks 1..=2) and must stay inactive.
    cx.simulate_keystrokes("shift-up");
    redraw(cx);
    let states = editor.read_with(cx, |editor, cx| {
        let cross_desc = match editor.cross_block_selection {
            Some(c) => format!(
                "Some(anchor={:?}@{}, focus={:?}@{})",
                c.anchor.entity_id, c.anchor.offset, c.focus.entity_id, c.focus.offset
            ),
            None => "None".to_string(),
        };
        let mut lines = vec![format!("cross={cross_desc}")];
        for (label, id) in [
            ("block0", block0_id),
            ("separator", separator_id),
            ("block2", block2_id),
        ] {
            let Some(entity) = editor.document.block_entity_by_id(id) else {
                lines.push(format!("  {label}({id:?}): <missing>"));
                continue;
            };
            let block = entity.read(cx);
            lines.push(format!(
                "  {label}({id:?}): caret={} selected_range={:?} editor_selection_range={:?} cross_block_selection_active={}",
                block.cursor_offset(),
                block.selected_range,
                block.editor_selection_range,
                block.cross_block_selection_active,
            ));
        }
        lines.join("\n")
    });
    println!("after the first Shift+Up from the end of \"beta\":\n{states}");
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("press 1: the first Shift+Up must establish a cross-block selection that survives the press");
    assert_eq!(
        (cross.anchor.entity_id, cross.anchor.offset),
        (block2_id, 4),
        "press 1: the anchor must stay at the caret's origin (block2 @ 4); measured anchor={:?}@{}, states:\n{states}",
        cross.anchor.entity_id,
        cross.anchor.offset
    );
    assert_eq!(
        (cross.focus.entity_id, cross.focus.offset),
        (separator_id, 0),
        "press 1: the head must hop upward onto the zero-text separator; measured focus={:?}@{}, separator={separator_id:?}, states:\n{states}",
        cross.focus.entity_id,
        cross.focus.offset
    );
    let (separator_range, separator_flag) = editor.read_with(cx, |editor, _| {
        editor
            .document
            .block_entity_by_id(separator_id)
            .unwrap()
            .read_with(cx, |block, _| {
                (
                    block.editor_selection_range.clone(),
                    block.cross_block_selection_active,
                )
            })
    });
    assert_eq!(
        separator_range,
        None,
        "press 1: the separator reports no editor-owned range because a collapsed head projects to an empty range; the handoff is carried by cross_block_selection_active == true; measured={separator_range:?}, states:\n{states}"
    );
    assert!(
        separator_flag,
        "press 1: the separator must report cross_block_selection_active as the head's block; flag={separator_flag}, states:\n{states}"
    );
    let (block2_range, block2_flag) = editor.read_with(cx, |editor, _| {
        editor
            .document
            .block_entity_by_id(block2_id)
            .unwrap()
            .read_with(cx, |block, _| {
                (
                    block.editor_selection_range.clone(),
                    block.cross_block_selection_active,
                )
            })
    });
    assert_eq!(
        block2_range,
        Some(0..4),
        "press 1: the origin paragraph must carry its end-side projection Some(0..4) while the head sits on the separator; measured={block2_range:?}, states:\n{states}"
    );
    assert!(
        block2_flag,
        "press 1: block2 must report cross_block_selection_active inside the selection span; flag={block2_flag}, states:\n{states}"
    );
    let (block0_range, block0_flag) = editor.read_with(cx, |editor, _| {
        editor
            .document
            .block_entity_by_id(block0_id)
            .unwrap()
            .read_with(cx, |block, _| {
                (
                    block.editor_selection_range.clone(),
                    block.cross_block_selection_active,
                )
            })
    });
    assert_eq!(
        block0_range, None,
        "press 1: the paragraph before the separator must not be highlighted while the head sits on the separator; measured={block0_range:?}, states:\n{states}"
    );
    assert!(
        !block0_flag,
        "press 1: the flag is strictly span-based (span is blocks 1..=2), so block0 must stay inactive here (intended, not a bug); flag={block0_flag}, states:\n{states}"
    );

    // Press 2: the head crosses the zero-text separator upward onto "alpha".
    // The start-side projection is `focus.offset..len` and the caret rides that
    // head, so the landing offset stays derived from the carried preferred_x
    // and must not be a hardcoded guess.
    cx.simulate_keystrokes("shift-up");
    redraw(cx);
    let states = editor.read_with(cx, |editor, cx| {
        let cross_desc = match editor.cross_block_selection {
            Some(c) => format!(
                "Some(anchor={:?}@{}, focus={:?}@{})",
                c.anchor.entity_id, c.anchor.offset, c.focus.entity_id, c.focus.offset
            ),
            None => "None".to_string(),
        };
        let mut lines = vec![format!("cross={cross_desc}")];
        for (label, id) in [
            ("block0", block0_id),
            ("separator", separator_id),
            ("block2", block2_id),
        ] {
            let Some(entity) = editor.document.block_entity_by_id(id) else {
                lines.push(format!("  {label}({id:?}): <missing>"));
                continue;
            };
            let block = entity.read(cx);
            lines.push(format!(
                "  {label}({id:?}): caret={} selected_range={:?} editor_selection_range={:?} cross_block_selection_active={}",
                block.cursor_offset(),
                block.selected_range,
                block.editor_selection_range,
                block.cross_block_selection_active,
            ));
        }
        lines.join("\n")
    });
    println!("after the second Shift+Up:\n{states}");
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("press 2: the cross-block selection must survive the second Shift+Up");
    assert_eq!(
        (cross.anchor.entity_id, cross.anchor.offset),
        (block2_id, 4),
        "press 2: the anchor must stay at block2 @ 4; measured anchor={:?}@{}, states:\n{states}",
        cross.anchor.entity_id,
        cross.anchor.offset
    );
    assert_eq!(
        cross.focus.entity_id, block0_id,
        "press 2: the head must cross the zero-text separator upward onto block0; measured focus={:?}, states:\n{states}",
        cross.focus.entity_id
    );
    let focus_offset = cross.focus.offset;
    println!("TEST B press 2: measured focus_offset={focus_offset}");
    let (block0_range2, block0_caret2, block0_flag2) = editor.read_with(cx, |editor, cx| {
        editor
            .document
            .block_entity_by_id(block0_id)
            .unwrap()
            .read_with(cx, |block, _| {
                (
                    block.editor_selection_range.clone(),
                    block.cursor_offset(),
                    block.cross_block_selection_active,
                )
            })
    });
    assert_eq!(
        block0_range2,
        Some(focus_offset..5),
        "press 2: the start-side projection must be focus.offset..len, i.e. Some({focus_offset}..5); measured={block0_range2:?}, states:\n{states}"
    );
    assert_eq!(
        block0_caret2, focus_offset,
        "press 2: the caret rides the head at the landing offset; caret={block0_caret2}, expected={focus_offset}, states:\n{states}"
    );
    assert!(
        block0_flag2,
        "press 2: block0 must report cross_block_selection_active as the head's block; flag={block0_flag2}, states:\n{states}"
    );
    let (separator_range2, separator_flag2) = editor.read_with(cx, |editor, _| {
        editor
            .document
            .block_entity_by_id(separator_id)
            .unwrap()
            .read_with(cx, |block, _| {
                (
                    block.editor_selection_range.clone(),
                    block.cross_block_selection_active,
                )
            })
    });
    assert_eq!(
        separator_range2,
        None,
        "press 2: the separator reports no editor-owned range because a collapsed head projects to an empty range; the handoff is carried by cross_block_selection_active == true; measured={separator_range2:?}, states:\n{states}"
    );
    assert!(
        separator_flag2,
        "press 2: the separator must report cross_block_selection_active inside the selection span; flag={separator_flag2}, states:\n{states}"
    );
    let (block2_range2, block2_flag2) = editor.read_with(cx, |editor, _| {
        editor
            .document
            .block_entity_by_id(block2_id)
            .unwrap()
            .read_with(cx, |block, _| {
                (
                    block.editor_selection_range.clone(),
                    block.cross_block_selection_active,
                )
            })
    });
    assert_eq!(
        block2_range2,
        Some(0..4),
        "press 2: the origin paragraph must keep its end-side projection Some(0..4); measured={block2_range2:?}, states:\n{states}"
    );
    assert!(
        block2_flag2,
        "press 2: block2 must report cross_block_selection_active inside the selection span; flag={block2_flag2}, states:\n{states}"
    );

    // Press 3: if press 2 already landed block0 at offset 0 this press is an
    // inert clamp no-op, so assert the STATE (head at block0 @ 0 with the full
    // 0..5 highlight), not that anything moved.
    cx.simulate_keystrokes("shift-up");
    redraw(cx);
    let states = editor.read_with(cx, |editor, cx| {
        let cross_desc = match editor.cross_block_selection {
            Some(c) => format!(
                "Some(anchor={:?}@{}, focus={:?}@{})",
                c.anchor.entity_id, c.anchor.offset, c.focus.entity_id, c.focus.offset
            ),
            None => "None".to_string(),
        };
        let mut lines = vec![format!("cross={cross_desc}")];
        for (label, id) in [
            ("block0", block0_id),
            ("separator", separator_id),
            ("block2", block2_id),
        ] {
            let Some(entity) = editor.document.block_entity_by_id(id) else {
                lines.push(format!("  {label}({id:?}): <missing>"));
                continue;
            };
            let block = entity.read(cx);
            lines.push(format!(
                "  {label}({id:?}): caret={} selected_range={:?} editor_selection_range={:?} cross_block_selection_active={}",
                block.cursor_offset(),
                block.selected_range,
                block.editor_selection_range,
                block.cross_block_selection_active,
            ));
        }
        lines.join("\n")
    });
    println!("after the third Shift+Up:\n{states}");
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("press 3: the cross-block selection must survive the third Shift+Up");
    assert_eq!(
        (cross.anchor.entity_id, cross.anchor.offset),
        (block2_id, 4),
        "press 3: the anchor must stay at block2 @ 4; measured anchor={:?}@{}, states:\n{states}",
        cross.anchor.entity_id,
        cross.anchor.offset
    );
    assert_eq!(
        (cross.focus.entity_id, cross.focus.offset),
        (block0_id, 0),
        "press 3: the head must sit at the start of block0 (clamp no-op if press 2 already landed there); measured focus={:?}@{}, states:\n{states}",
        cross.focus.entity_id,
        cross.focus.offset
    );
    let (block0_range3, block0_caret3, block0_flag3) = editor.read_with(cx, |editor, cx| {
        editor
            .document
            .block_entity_by_id(block0_id)
            .unwrap()
            .read_with(cx, |block, _| {
                (
                    block.editor_selection_range.clone(),
                    block.cursor_offset(),
                    block.cross_block_selection_active,
                )
            })
    });
    assert_eq!(
        block0_range3,
        Some(0..5),
        "press 3: block0 must carry the full 0..5 highlight for a head at its start; measured={block0_range3:?}, states:\n{states}"
    );
    assert_eq!(
        block0_caret3, 0,
        "press 3: the caret rides the head at block0's start; caret={block0_caret3}, expected 0, states:\n{states}"
    );
    assert!(
        block0_flag3,
        "press 3: block0 must report cross_block_selection_active; flag={block0_flag3}, states:\n{states}"
    );
    let (separator_range3, separator_flag3) = editor.read_with(cx, |editor, _| {
        editor
            .document
            .block_entity_by_id(separator_id)
            .unwrap()
            .read_with(cx, |block, _| {
                (
                    block.editor_selection_range.clone(),
                    block.cross_block_selection_active,
                )
            })
    });
    assert_eq!(
        separator_range3,
        None,
        "press 3: the separator reports no editor-owned range because a collapsed head projects to an empty range; the handoff is carried by cross_block_selection_active == true; measured={separator_range3:?}, states:\n{states}"
    );
    assert!(
        separator_flag3,
        "press 3: the separator must report cross_block_selection_active inside the selection span; flag={separator_flag3}, states:\n{states}"
    );
    let (block2_range3, block2_flag3) = editor.read_with(cx, |editor, _| {
        editor
            .document
            .block_entity_by_id(block2_id)
            .unwrap()
            .read_with(cx, |block, _| {
                (
                    block.editor_selection_range.clone(),
                    block.cross_block_selection_active,
                )
            })
    });
    assert_eq!(
        block2_range3,
        Some(0..4),
        "press 3: the origin paragraph must keep its end-side projection Some(0..4); measured={block2_range3:?}, states:\n{states}"
    );
    assert!(
        block2_flag3,
        "press 3: block2 must report cross_block_selection_active inside the selection span; flag={block2_flag3}, states:\n{states}"
    );
}

#[gpui::test]
async fn shift_down_to_document_end_does_not_panic(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = concat!(
        "one two\n\nthree four\n\nfive six\n\nseven eight\n\n",
        "nine ten\n\neleven twelve\n\nthirteen fourteen\n\nfifteen sixteen\n\n",
        "# Heading\n\n",
        "```\ncode line one\ncode line two\n```\n\n",
        "| a | b |\n| --- | --- |\n| 1 | 2 |\n\n",
        "trailing paragraph"
    )
    .to_string();
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, markdown, None)
    });
    redraw(cx);
    redraw(cx);
    redraw(cx);

    let block0_id = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert!(
            !blocks.is_empty(),
            "the fixture must render at least one visible block"
        );
        blocks[0].entity.entity_id()
    });
    editor.update(cx, |editor, cx| {
        editor.focus_block(block0_id);
        let block = editor.document.block_entity_by_id(block0_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    for _ in 0..60 {
        cx.simulate_keystrokes("shift-down");
        redraw(cx);
    }
}

/// Fail-first reproduction: caret parked at the document end (the final block
/// is an ordinary paragraph, no table anywhere near the tail) with Shift held
/// and Down pressed must stay inert past the end instead of crashing. The
/// presses deliberately overshoot the document end so the walk cannot dodge
/// the failure by declining early.
#[gpui::test]
async fn shift_down_at_document_end_does_not_panic(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = concat!(
        "first paragraph\n\n",
        "second paragraph\n\n",
        "third paragraph\n\n",
        "fourth paragraph\n\n",
        "fifth paragraph\n\n",
        "sixth paragraph\n\n",
        "omega final paragraph tail line"
    )
    .to_string();
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, markdown, None)
    });
    redraw(cx);
    redraw(cx);
    redraw(cx);

    let last_id = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert!(
            blocks.len() >= 2,
            "the fixture must render several blocks before the tail, got {}",
            blocks.len()
        );
        blocks[blocks.len() - 1].entity.entity_id()
    });
    let end_offset = editor.read_with(cx, |editor, _| {
        let block = editor.document.block_entity_by_id(last_id).unwrap();
        block.read_with(cx, |block, _| block.display_text().len())
    });
    editor.update(cx, |editor, cx| {
        editor.focus_block(last_id);
        let block = editor.document.block_entity_by_id(last_id).unwrap();
        block.update(cx, |block, cx| block.move_to(end_offset, cx));
    });
    redraw(cx);

    for press in 1..=3 {
        cx.simulate_keystrokes("shift-down");
        redraw(cx);
        let active = editor.read_with(cx, |editor, _| editor.active_entity_id);
        assert_eq!(
            active,
            Some(last_id),
            "press {press}: the caret must stay on the document's final block when Shift+Down overshoots the end"
        );
        let block = editor.read_with(cx, |editor, _| {
            editor.document.block_entity_by_id(last_id).unwrap()
        });
        let (caret, selected_range) = block.read_with(cx, |block, _| {
            (block.cursor_offset(), block.selected_range.clone())
        });
        assert_eq!(
            caret, end_offset,
            "press {press}: the caret must remain parked at the end of the document, display length is {end_offset}"
        );
        assert!(
            selected_range.start <= selected_range.end
                && selected_range.end <= end_offset,
            "press {press}: the selection must stay inside the final block's text, got {selected_range:?} against display length {end_offset}"
        );
    }

    editor.read_with(cx, |editor, _| {
        assert!(
            !editor.document.visible_blocks().is_empty(),
            "the overshooting presses must not destroy the document view"
        );
    });
}

/// Fail-first reproduction: a LOOSE list (two list items separated by a blank
/// root paragraph) followed by a final paragraph, with a cross-block selection
/// extended to the document end. The offset walk in
/// `build_source_target_mappings_with_block_ranges` advances `pending_empty_roots + 1`
/// bytes across a list-item-to-list-item gap while `collect_root_markdown_lines`
/// emits only `pending_empty_roots` blank lines, so every mapping past the gap
/// is one byte too large. `markdown_chunk_for_block` then slices
/// `markdown_text()` with those drifted offsets and no clamp, which must not
/// panic and must extract unshifted text.
#[gpui::test]
async fn repro_loose_list_gap_shift_down_to_end(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = concat!("- one\n\n- two\n\ntail é → end").to_string();
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, markdown, None)
    });
    redraw(cx);
    redraw(cx);
    redraw(cx);

    let block0_id = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert!(
            !blocks.is_empty(),
            "the loose-list fixture must render at least one visible block"
        );
        blocks[0].entity.entity_id()
    });
    editor.update(cx, |editor, cx| {
        editor.focus_block(block0_id);
        let block = editor.document.block_entity_by_id(block0_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    for press in 1..=20 {
        cx.simulate_keystrokes("shift-down");
        redraw(cx);
        let _ = press;
    }

    // The status-bar path runs the same slices as rendering.
    let ((line, col), _, _) = editor.update(cx, |editor, cx| editor.status_bar_metrics(cx));
    println!("repro loose-list: status caret at line {line}, col {col}");

    let text = editor.update(cx, |editor, cx| editor.selected_markdown_text(cx));
    println!("repro loose-list: selected_markdown_text = {text:?}");
    assert!(
        text.is_some(),
        "a selection spanning multiple blocks must extract selected markdown text"
    );
    let text = text.unwrap();
    assert_eq!(
        text,
        "- one\n\n- two\n\ntail é → end",
        "the selection from the first block to the document end must recover exactly the source it covers"
    );
}

/// Regression guard for tight lists: no blank-line gaps at all, so the
/// list-item separator advance must be zero and every mapping past the list
/// must stay byte-exact. Shift+Down to the document end must recover the
/// source verbatim.
#[gpui::test]
async fn repro_tight_list_shift_down_to_end(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    // `tail` is indented so it parses as a lazy continuation of the "- two"
    // list item; the mapping fix must keep the recovered selection aligned
    // with this canonical list-continuation form.
    let markdown = concat!("- one\n- two\n  tail").to_string();
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, markdown, None)
    });
    let canonical = editor.read_with(cx, |editor, cx| editor.document.markdown_text(cx));
    assert_eq!(
        canonical,
        "- one\n- two\n  tail",
        "from_markdown must round-trip the fixture to its canonical form"
    );
    redraw(cx);
    redraw(cx);
    redraw(cx);

    let block0_id = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert!(
            !blocks.is_empty(),
            "the tight-list fixture must render at least one visible block"
        );
        blocks[0].entity.entity_id()
    });
    editor.update(cx, |editor, cx| {
        editor.focus_block(block0_id);
        let block = editor.document.block_entity_by_id(block0_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    for press in 1..=20 {
        cx.simulate_keystrokes("shift-down");
        redraw(cx);
        let _ = press;
    }

    let ((line, col), _, _) = editor.update(cx, |editor, cx| editor.status_bar_metrics(cx));
    println!("repro tight-list: status caret at line {line}, col {col}");

    let text = editor.update(cx, |editor, cx| editor.selected_markdown_text(cx));
    println!("repro tight-list: selected_markdown_text = {text:?}");
    assert!(
        text.is_some(),
        "a selection spanning multiple blocks must extract selected markdown text"
    );
    let text = text.unwrap();
    assert_eq!(
        text,
        "- one\n- two\n  tail",
        "the selection from the first block to the document end must recover exactly the source it covers"
    );
}

/// Fail-first reproduction, control shape for the loose-list gap: the gap sits
/// mid-document (three paragraphs after it) and the tail carries a multibyte
/// char, so a one-byte walk over-advance either panics on the drifted end
/// slice or silently shifts every recovered chunk.
#[gpui::test]
async fn repro_loose_list_gap_mid_document_selection(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = concat!(
        "- one\n\n- two\n\nthree\n\nfour\n\nfive é"
    )
    .to_string();
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, markdown, None)
    });
    redraw(cx);
    redraw(cx);
    redraw(cx);

    let block0_id = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        assert!(
            !blocks.is_empty(),
            "the mid-document loose-list fixture must render visible blocks"
        );
        blocks[0].entity.entity_id()
    });
    editor.update(cx, |editor, cx| {
        editor.focus_block(block0_id);
        let block = editor.document.block_entity_by_id(block0_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    for _ in 1..=20 {
        cx.simulate_keystrokes("shift-down");
        redraw(cx);
    }

    let ((line, col), _, _) = editor.update(cx, |editor, cx| editor.status_bar_metrics(cx));
    println!("repro mid-document: status caret at line {line}, col {col}");

    let text = editor.update(cx, |editor, cx| editor.selected_markdown_text(cx));
    println!("repro mid-document: selected_markdown_text = {text:?}");
    let text = text.expect("a cross-block selection must extract selected markdown text");
    assert_eq!(
        text,
        "- one\n\n- two\n\nthree\n\nfour\n\nfive é",
        "the selection from the first block to the document end must recover exactly the source it covers"
    );
}

/// Fail-first reproduction: a table nested inside a list item with a trailing
/// paragraph. The serializer emits table lines with NO list indentation while
/// the walk charges indentation bytes per table line, so mappings past the
/// table over-advance and the recovered text is shifted or the end slice
/// panics.
#[gpui::test]
async fn repro_table_in_list_item_selection(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = concat!(
        "- item\n\n",
        "  | h1 | h2 |\n",
        "  | --- | --- |\n",
        "  | a | b |\n\n",
        "tail paragraph é"
    )
    .to_string();
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, markdown, None)
    });
    redraw(cx);
    redraw(cx);
    redraw(cx);

    let layout = editor.read_with(cx, |editor, _| {
        editor
            .document
            .visible_blocks()
            .iter()
            .map(|v| {
                let block = v.entity.read_with(cx, |b, _| b.kind());
                format!("{block:?}")
            })
            .collect::<Vec<_>>()
    });
    println!("repro table-in-list: layout = {layout:?}");

    let block0_id = editor.read_with(cx, |editor, _| {
        editor.document.visible_blocks()[0].entity.entity_id()
    });
    editor.update(cx, |editor, cx| {
        editor.focus_block(block0_id);
        let block = editor.document.block_entity_by_id(block0_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    for _ in 1..=20 {
        cx.simulate_keystrokes("shift-down");
        redraw(cx);
    }

    let ((line, col), _, _) = editor.update(cx, |editor, cx| editor.status_bar_metrics(cx));
    println!("repro table-in-list: status caret at line {line}, col {col}");

    let text = editor.update(cx, |editor, cx| editor.selected_markdown_text(cx));
    println!("repro table-in-list: selected_markdown_text = {text:?}");
    let text = text.expect("a cross-block selection must extract selected markdown text");
    assert_eq!(
        text,
        "- item\n\n| h1 | h2 |\n| --- | --- |\n| a | b |\n\ntail paragraph é",
        "the selection must recover the list item, the unindented table, and the tail paragraph"
    );
}

/// Fail-first reproduction: a quote nested inside a list item with a paragraph
/// child, followed by a trailing paragraph. The serializer prefixes every quote
/// line with the list indentation plus `> ` while the walk never adds the list
/// indentation, so mappings past the quote under-advance and recover shifted
/// text.
#[gpui::test]
async fn repro_quote_in_list_item_selection(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = concat!(
        "- item\n\n",
        "  > quoted title\n",
        "  >\n",
        "  > child paragraph\n\n",
        "tail paragraph é"
    )
    .to_string();
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, markdown, None)
    });
    redraw(cx);
    redraw(cx);
    redraw(cx);

    let layout = editor.read_with(cx, |editor, _| {
        editor
            .document
            .visible_blocks()
            .iter()
            .map(|v| {
                let block = v.entity.read_with(cx, |b, _| b.kind());
                format!("{block:?}")
            })
            .collect::<Vec<_>>()
    });
    println!("repro quote-in-list: layout = {layout:?}");

    // Canonical mapping assertion: the Quote block's mapping must slice the
    // document source in the serializer's `{indentation}> {line}` form.
    let quote_slice = editor.read_with(cx, |editor, cx| {
        let source = editor.current_document_source(cx);
        let (mappings, _block_ranges) = editor.build_source_target_mappings_with_block_ranges(cx);
        let quote = mappings
            .iter()
            .find(|m| m.entity.read(cx).kind() == BlockKind::Quote)
            .expect("a Quote block mapping must exist");
        source[quote.full_source_range.clone()].to_string()
    });
    assert_eq!(
        quote_slice,
        "  > quoted title\n  > \n  > child paragraph",
        "the quote mapping must cover the indented canonical quote lines"
    );

    let block0_id = editor.read_with(cx, |editor, _| {
        editor.document.visible_blocks()[0].entity.entity_id()
    });
    editor.update(cx, |editor, cx| {
        editor.focus_block(block0_id);
        let block = editor.document.block_entity_by_id(block0_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    for _ in 1..=20 {
        cx.simulate_keystrokes("shift-down");
        redraw(cx);
    }

    let ((line, col), _, _) = editor.update(cx, |editor, cx| editor.status_bar_metrics(cx));
    println!("repro quote-in-list: status caret at line {line}, col {col}");

    let text = editor.update(cx, |editor, cx| editor.selected_markdown_text(cx));
    println!("repro quote-in-list: selected_markdown_text = {text:?}");
    let text = text.expect("a cross-block selection must extract selected markdown text");
    assert_eq!(
        text,
        "- item\n\n  > quoted title\n  > \n  > child paragraph\n\ntail paragraph é",
        "the selection must recover the list item, the indented quote block, and the tail paragraph"
    );
}

/// Diagnostic probe: walk a caret with held Shift+Down/Up across a tail that
/// ends on a native table (no trailing paragraph), logging per-step state so a
/// panic localizes to the exact press and block transition.
#[gpui::test]
async fn probe_walk_tail_table_last(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = concat!(
        "first paragraph line one\nsecond paragraph line two\n\n",
        "```rust\nfn main() {\n    println!(\"probe\");\n}\n```\n\n",
        "| h1 | h2 |\n| --- | --- |\n| r1c1 | r1c2 |\n| r2c1 | r2c2 |"
    )
    .to_string();
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, markdown, None)
    });
    redraw(cx);
    redraw(cx);
    redraw(cx);

    let layout = editor.read_with(cx, |editor, _| {
        editor
            .document
            .visible_blocks()
            .iter()
            .map(|v| {
                let block = v.entity.read_with(cx, |b, _| b.kind());
                (v.entity.entity_id(), format!("{block:?}"))
            })
            .collect::<Vec<_>>()
    });
    println!("probe layout: {layout:?}");

    let block0_id = layout.first().map(|(id, _)| *id).expect("fixture blocks");
    editor.update(cx, |editor, cx| {
        editor.focus_block(block0_id);
        let block = editor.document.block_entity_by_id(block0_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    for step in 0..40 {
        cx.simulate_keystrokes("shift-down");
        redraw(cx);
        let state = editor.update(cx, |editor, cx| {
            let active = editor.active_entity_id;
            let active_desc = active.and_then(|id| {
                editor.document.block_entity_by_id(id).map(|block| {
                    let block = block.read(cx);
                    (
                        format!("{:?}", block.kind()),
                        block.cursor_offset(),
                        block.selected_range.clone(),
                    )
                })
            });
            let xbs = editor.cross_block_selection.map(|s| {
                (
                    s.anchor.entity_id,
                    s.anchor.offset,
                    s.focus.entity_id,
                    s.focus.offset,
                )
            });
            (active, active_desc, xbs)
        });
        println!("probe tail-table down {step}: {state:?}");
    }

    for step in 0..40 {
        cx.simulate_keystrokes("shift-up");
        redraw(cx);
        let state = editor.update(cx, |editor, cx| {
            let active = editor.active_entity_id;
            let active_desc = active.and_then(|id| {
                editor.document.block_entity_by_id(id).map(|block| {
                    let block = block.read(cx);
                    (
                        format!("{:?}", block.kind()),
                        block.cursor_offset(),
                        block.selected_range.clone(),
                    )
                })
            });
            let xbs = editor.cross_block_selection.map(|s| {
                (
                    s.anchor.entity_id,
                    s.anchor.offset,
                    s.focus.entity_id,
                    s.focus.offset,
                )
            });
            (active, active_desc, xbs)
        });
        println!("probe tail-table up {step}: {state:?}");
    }

    editor.read_with(cx, |editor, _| {
        assert!(
            !editor.document.visible_blocks().is_empty(),
            "the walk must not destroy the document view"
        );
    });
}

/// Diagnostic probe: tail ends on a soft-wrapped code block (long lines);
/// exercises visual-row vs hard-line divergence in the vertical walk.
#[gpui::test]
async fn probe_walk_tail_wrapped_code_last(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let long_line = "x".repeat(240);
    let markdown = concat!(
        "paragraph before code\n\n",
        "```\n",
    )
    .to_string()
        + &long_line
        + "\nshort tail line\n```";
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, markdown, None)
    });
    redraw(cx);
    redraw(cx);
    redraw(cx);

    let block0_id = editor.read_with(cx, |editor, _| {
        let blocks = editor.document.visible_blocks();
        blocks[0].entity.entity_id()
    });
    editor.update(cx, |editor, cx| {
        editor.focus_block(block0_id);
        let block = editor.document.block_entity_by_id(block0_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    for step in 0..40 {
        cx.simulate_keystrokes("shift-down");
        redraw(cx);
        let state = editor.update(cx, |editor, cx| {
            let active = editor.active_entity_id;
            let active_desc = active.and_then(|id| {
                editor.document.block_entity_by_id(id).map(|block| {
                    let block = block.read(cx);
                    (
                        format!("{:?}", block.kind()),
                        block.cursor_offset(),
                        block.selected_range.clone(),
                    )
                })
            });
            let xbs = editor.cross_block_selection.map(|s| {
                (
                    s.anchor.entity_id,
                    s.anchor.offset,
                    s.focus.entity_id,
                    s.focus.offset,
                )
            });
            (active, active_desc, xbs)
        });
        println!("probe wrapped-code down {step}: {state:?}");
    }

    for step in 0..40 {
        cx.simulate_keystrokes("shift-up");
        redraw(cx);
        let state = editor.update(cx, |editor, cx| {
            let active = editor.active_entity_id;
            let active_desc = active.and_then(|id| {
                editor.document.block_entity_by_id(id).map(|block| {
                    let block = block.read(cx);
                    (
                        format!("{:?}", block.kind()),
                        block.cursor_offset(),
                        block.selected_range.clone(),
                    )
                })
            });
            let xbs = editor.cross_block_selection.map(|s| {
                (
                    s.anchor.entity_id,
                    s.anchor.offset,
                    s.focus.entity_id,
                    s.focus.offset,
                )
            });
            (active, active_desc, xbs)
        });
        println!("probe wrapped-code up {step}: {state:?}");
    }

    editor.read_with(cx, |editor, _| {
        assert!(
            !editor.document.visible_blocks().is_empty(),
            "the walk must not destroy the document view"
        );
    });
}

/// Diagnostic probe: tail ends on a table whose cells wrap over multiple
/// visual lines, starting the walk inside the preceding code block.
#[gpui::test]
async fn probe_walk_starts_in_code_into_wrapped_table(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let wide_cell = "word ".repeat(30);
    let markdown = concat!(
        "lead paragraph\n\n",
        "```\ncode one\ncode two\n```\n\n",
        "| h1 | h2 |\n| --- | --- |\n|"
    )
    .to_string()
        + &wide_cell
        + " | short |\n| c3 | c4 |";
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, markdown, None)
    });
    redraw(cx);
    redraw(cx);
    redraw(cx);

    let layout = editor.read_with(cx, |editor, _| {
        editor
            .document
            .visible_blocks()
            .iter()
            .map(|v| {
                let kind = v.entity.read_with(cx, |b, _| b.kind());
                (v.entity.entity_id(), format!("{kind:?}"))
            })
            .collect::<Vec<_>>()
    });
    println!("probe code-into-table layout: {layout:?}");
    let code_id = layout
        .iter()
        .rev()
        .find(|(_, kind)| kind.contains("Code"))
        .map(|(id, _)| *id)
        .expect("fixture must contain a code block");
    editor.update(cx, |editor, cx| {
        editor.focus_block(code_id);
        let block = editor.document.block_entity_by_id(code_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    for step in 0..40 {
        cx.simulate_keystrokes("shift-down");
        redraw(cx);
        let state = editor.update(cx, |editor, cx| {
            let active = editor.active_entity_id;
            let active_desc = active.and_then(|id| {
                editor.document.block_entity_by_id(id).map(|block| {
                    let block = block.read(cx);
                    (
                        format!("{:?}", block.kind()),
                        block.cursor_offset(),
                        block.selected_range.clone(),
                    )
                })
            });
            let xbs = editor.cross_block_selection.map(|s| {
                (
                    s.anchor.entity_id,
                    s.anchor.offset,
                    s.focus.entity_id,
                    s.focus.offset,
                )
            });
            (active, active_desc, xbs)
        });
        println!("probe code-into-table down {step}: {state:?}");
    }

    for step in 0..40 {
        cx.simulate_keystrokes("shift-up");
        redraw(cx);
        let state = editor.update(cx, |editor, cx| {
            let active = editor.active_entity_id;
            let active_desc = active.and_then(|id| {
                editor.document.block_entity_by_id(id).map(|block| {
                    let block = block.read(cx);
                    (
                        format!("{:?}", block.kind()),
                        block.cursor_offset(),
                        block.selected_range.clone(),
                    )
                })
            });
            let xbs = editor.cross_block_selection.map(|s| {
                (
                    s.anchor.entity_id,
                    s.anchor.offset,
                    s.focus.entity_id,
                    s.focus.offset,
                )
            });
            (active, active_desc, xbs)
        });
        println!("probe code-into-table up {step}: {state:?}");
    }

    editor.read_with(cx, |editor, _| {
        assert!(
            !editor.document.visible_blocks().is_empty(),
            "the walk must not destroy the document view"
        );
    });
}

/// Diagnostic probe (step 2a): multi-byte characters INSIDE a fenced code
/// block, so the block's `display_text()` diverges from its raw source
/// mapping. The caret starts in the paragraph above the block and is walked
/// down through the block and back up with Shift held. Every step recomputes
/// the status bar and logs per-step block state so any panic localizes to the
/// exact press and block transition.
#[gpui::test]
async fn probe_walk_multibyte_inside_code_block(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = concat!(
        "intro paragraph with é and 🎉\n",
        "\n",
        "```rust\n",
        "let café = \"naïve — ok 🚀\";\n",
        "let tête = \"première\"; // 🎉\n",
        "```\n",
        "\n",
        "trailing paragraph with naïve and —\n",
    )
    .to_string();
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, markdown, None)
    });
    redraw(cx);
    redraw(cx);
    redraw(cx);

    let layout = editor.read_with(cx, |editor, _cx| {
        editor
            .document
            .visible_blocks()
            .iter()
            .map(|v| {
                let block = v.entity.read_with(cx, |b, _| b.kind());
                (v.entity.entity_id(), format!("{block:?}"))
            })
            .collect::<Vec<_>>()
    });
    println!("probe code-multibyte layout: {layout:?}");

    let block0_id = layout.first().map(|(id, _)| *id).expect("fixture blocks");
    editor.update(cx, |editor, cx| {
        editor.focus_block(block0_id);
        let block = editor.document.block_entity_by_id(block0_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    for step in 0..24 {
        cx.simulate_keystrokes("shift-down");
        redraw(cx);
        let state = editor.update(cx, |editor, cx| {
            let active = editor.active_entity_id;
            let active_desc = active.and_then(|id| {
                editor.document.block_entity_by_id(id).map(|block| {
                    let block = block.read(cx);
                    (
                        format!("{:?}", block.kind()),
                        block.cursor_offset(),
                        block.selected_range.clone(),
                        block.display_text().len(),
                    )
                })
            });
            let xbs = editor.cross_block_selection.map(|s| {
                (
                    s.anchor.entity_id,
                    s.anchor.offset,
                    s.focus.entity_id,
                    s.focus.offset,
                )
            });
            let ((line, col), _, _) = editor.status_bar_metrics(cx);
            (active, active_desc, xbs, (line, col))
        });
        println!("probe code-multibyte down {step}: {state:?}");
    }

    for step in 0..24 {
        cx.simulate_keystrokes("shift-up");
        redraw(cx);
        let state = editor.update(cx, |editor, cx| {
            let active = editor.active_entity_id;
            let active_desc = active.and_then(|id| {
                editor.document.block_entity_by_id(id).map(|block| {
                    let block = block.read(cx);
                    (
                        format!("{:?}", block.kind()),
                        block.cursor_offset(),
                        block.selected_range.clone(),
                        block.display_text().len(),
                    )
                })
            });
            let xbs = editor.cross_block_selection.map(|s| {
                (
                    s.anchor.entity_id,
                    s.anchor.offset,
                    s.focus.entity_id,
                    s.focus.offset,
                )
            });
            let ((line, col), _, _) = editor.status_bar_metrics(cx);
            (active, active_desc, xbs, (line, col))
        });
        println!("probe code-multibyte up {step}: {state:?}");
    }

    editor.read_with(cx, |editor, _| {
        assert!(
            !editor.document.visible_blocks().is_empty(),
            "the walk must not destroy the document view"
        );
    });
}

/// Diagnostic probe (step 2b): multi-byte characters inside native table
/// cells, with the caret STARTING inside a cell entity. Shift+Down must hand
/// off from the cell to the next block; the cross-block hop goes through the
/// table container, whose `visible_len()` is 0, so this probe localizes any
/// offset-space confusion or char-boundary panic in that transition.
#[gpui::test]
async fn probe_walk_multibyte_in_table_cell_starting_in_cell(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = concat!(
        "leading paragraph\n",
        "\n",
        "| tête | café |\n",
        "| --- | --- |\n",
        "| naïve | 🚀 |\n",
        "| premier | — ok |\n",
        "\n",
        "trailing paragraph with é\n",
    )
    .to_string();
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, markdown, None)
    });
    redraw(cx);
    redraw(cx);
    redraw(cx);

    // Find the first table cell entity and focus the caret inside it.
    let cell_id = editor.read_with(cx, |editor, _cx| {
        editor
            .table_cells
            .keys()
            .copied()
            .next()
            .expect("fixture must bind table cells")
    });
    editor.update(cx, |editor, cx| {
        editor.active_entity_id = Some(cell_id);
        if let Some(cell) = editor.document.block_entity_by_id(cell_id) {
            cell.update(cx, |block, cx| {
                block.move_to(0, cx);
            });
        }
    });
    redraw(cx);

    for step in 0..24 {
        cx.simulate_keystrokes("shift-down");
        redraw(cx);
        let state = editor.update(cx, |editor, cx| {
            let active = editor.active_entity_id;
            let active_desc = active.map(|id| {
                editor.document.block_entity_by_id(id).map(|block| {
                    let block = block.read(cx);
                    (
                        format!("{:?}", block.kind()),
                        block.cursor_offset(),
                        block.selected_range.clone(),
                        block.display_text().len(),
                    )
                })
            });
            let xbs = editor.cross_block_selection.map(|s| {
                (
                    s.anchor.entity_id,
                    s.anchor.offset,
                    s.focus.entity_id,
                    s.focus.offset,
                )
            });
            let ((line, col), _, _) = editor.status_bar_metrics(cx);
            (active, active_desc, xbs, (line, col))
        });
        println!("probe cell-multibyte down {step}: {state:?}");
    }

    for step in 0..24 {
        cx.simulate_keystrokes("shift-up");
        redraw(cx);
        let state = editor.update(cx, |editor, cx| {
            let active = editor.active_entity_id;
            let active_desc = active.map(|id| {
                editor.document.block_entity_by_id(id).map(|block| {
                    let block = block.read(cx);
                    (
                        format!("{:?}", block.kind()),
                        block.cursor_offset(),
                        block.selected_range.clone(),
                        block.display_text().len(),
                    )
                })
            });
            let xbs = editor.cross_block_selection.map(|s| {
                (
                    s.anchor.entity_id,
                    s.anchor.offset,
                    s.focus.entity_id,
                    s.focus.offset,
                )
            });
            let ((line, col), _, _) = editor.status_bar_metrics(cx);
            (active, active_desc, xbs, (line, col))
        });
        println!("probe cell-multibyte up {step}: {state:?}");
    }

    editor.read_with(cx, |editor, _| {
        assert!(
            !editor.document.visible_blocks().is_empty(),
            "the walk must not destroy the document view"
        );
    });
}

/// Diagnostic probe (step 2c): multi-byte tail whose LAST block is a native
/// table, with the caret starting in the paragraph above and walked down
/// across the table to the document end and back up. Walking past the final
/// block is where selection clamping and container offset spaces meet.
#[gpui::test]
async fn probe_walk_multibyte_table_last_past_end(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = concat!(
        "leading paragraph with é\n",
        "\n",
        "| tête | café |\n",
        "| --- | --- |\n",
        "| naïve | 🚀 |\n",
        "| premier | — ok 🎉 |"
    )
    .to_string();
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, markdown, None)
    });
    redraw(cx);
    redraw(cx);
    redraw(cx);

    let block0_id = editor.read_with(cx, |editor, _| {
        editor
            .document
            .visible_blocks()
            .first()
            .map(|v| v.entity.entity_id())
            .expect("fixture blocks")
    });
    editor.update(cx, |editor, cx| {
        editor.focus_block(block0_id);
        let block = editor.document.block_entity_by_id(block0_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    for step in 0..24 {
        cx.simulate_keystrokes("shift-down");
        redraw(cx);
        let state = editor.update(cx, |editor, cx| {
            let active = editor.active_entity_id;
            let active_desc = active.and_then(|id| {
                editor.document.block_entity_by_id(id).map(|block| {
                    let block = block.read(cx);
                    (
                        format!("{:?}", block.kind()),
                        block.cursor_offset(),
                        block.selected_range.clone(),
                        block.display_text().len(),
                    )
                })
            });
            let xbs = editor.cross_block_selection.map(|s| {
                (
                    s.anchor.entity_id,
                    s.anchor.offset,
                    s.focus.entity_id,
                    s.focus.offset,
                )
            });
            let ((line, col), _, _) = editor.status_bar_metrics(cx);
            (active, active_desc, xbs, (line, col))
        });
        println!("probe table-last down {step}: {state:?}");
    }

    for step in 0..24 {
        cx.simulate_keystrokes("shift-up");
        redraw(cx);
        let state = editor.update(cx, |editor, cx| {
            let active = editor.active_entity_id;
            let active_desc = active.and_then(|id| {
                editor.document.block_entity_by_id(id).map(|block| {
                    let block = block.read(cx);
                    (
                        format!("{:?}", block.kind()),
                        block.cursor_offset(),
                        block.selected_range.clone(),
                        block.display_text().len(),
                    )
                })
            });
            let xbs = editor.cross_block_selection.map(|s| {
                (
                    s.anchor.entity_id,
                    s.anchor.offset,
                    s.focus.entity_id,
                    s.focus.offset,
                )
            });
            let ((line, col), _, _) = editor.status_bar_metrics(cx);
            (active, active_desc, xbs, (line, col))
        });
        println!("probe table-last up {step}: {state:?}");
    }

    editor.read_with(cx, |editor, _| {
        assert!(
            !editor.document.visible_blocks().is_empty(),
            "the walk must not destroy the document view"
        );
    });
}

/// Extending a cross-block selection from a paragraph ABOVE a rendered table
/// into that table must grow the selection one row at a time: the first press
/// that reaches the table lands on the FIRST HEADER CELL, and every following
/// press advances exactly one body row. The pre-fix behavior collapsed the
/// whole table into the selection on a single keypress.
#[gpui::test]
async fn shift_down_into_table_with_existing_selection_lands_on_entry_cell(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(
            cx,
            "First lead before the table.\n\n\
             Second lead before the table.\n\n\
             | Header | Column |\n\
             | --- | --- |\n\
             | alpha cell | alpha data |\n\
             | beta cell | beta data |\n\
             | gamma cell | gamma data |\n\
             | delta cell | delta data |\n\n\
             Trailing paragraph after the table."
                .to_string(),
            None,
        )
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Pin the visible layout: two lead paragraphs, the table container, then
    // the trailing paragraph. Cells are not visible blocks.
    let (block0_id, block1_id, table_id, layout) = editor.read_with(cx, |editor, cx| {
        let blocks = editor.document.visible_blocks();
        let layout = blocks
            .iter()
            .map(|visible| {
                let id = visible.entity.entity_id();
                let block = visible.entity.read(cx);
                format!(
                    "  id={id:?} kind={:?} display_text={:?} visible_len={}",
                    block.kind(),
                    block.display_text(),
                    block.visible_len()
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            blocks.len(),
            4,
            "the fixture must render exactly 4 visible blocks, got {}:\n{}",
            blocks.len(),
            layout
        );
        let table_id = blocks
            .iter()
            .find(|visible| visible.entity.read(cx).kind() == BlockKind::Table)
            .expect("the fixture must contain a table container block")
            .entity
            .entity_id();
        (
            blocks[0].entity.entity_id(),
            blocks[1].entity.entity_id(),
            table_id,
            layout,
        )
    });

    // Resolve the cell ids from the table runtime: header first cell, then the
    // first cell of each body row.
    let (h0_id, row_first_cells) = editor.read_with(cx, |editor, cx| {
        editor
            .document
            .block_entity_by_id(table_id)
            .expect("the table container block must exist")
            .read_with(cx, |block, _| {
                let runtime = block
                    .table_runtime
                    .as_ref()
                    .expect("the table runtime must exist")
                    .clone();
                (
                    runtime.header[0].entity_id(),
                    runtime
                        .rows
                        .iter()
                        .map(|row| row[0].entity_id())
                        .collect::<Vec<_>>(),
                )
            })
    });
    assert_eq!(
        row_first_cells.len(),
        4,
        "the fixture table must have 4 body rows, got {}:\nlayout=\n{layout}",
        row_first_cells.len()
    );

    // Focus the first paragraph with the caret at offset 0.
    editor.update(cx, |editor, cx| {
        editor.focus_block(block0_id);
        let block = editor.document.block_entity_by_id(block0_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    // Press 1: Shift+Down hands the head from the first paragraph to the
    // second paragraph (a plain block hop, no table yet).
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("press 1: the first Shift+Down must establish a cross-block selection");
    println!(
        "press 1 measured: anchor={:?}@{}, focus={:?}@{}",
        cross.anchor.entity_id, cross.anchor.offset, cross.focus.entity_id, cross.focus.offset
    );
    assert_eq!(
        (cross.anchor.entity_id, cross.anchor.offset),
        (block0_id, 0),
        "press 1: the anchor must stay on the first paragraph; layout=\n{layout}"
    );
    assert_eq!(
        (cross.focus.entity_id, cross.focus.offset),
        (block1_id, 0),
        "press 1: the head must hop onto the second paragraph; measured focus={:?}@{}, expected={block1_id:?}@0, layout=\n{layout}",
        cross.focus.entity_id,
        cross.focus.offset
    );

    // Press 2: THE DISCRIMINATOR. An existing cross-block selection reaches
    // the table: the head must land on the FIRST HEADER CELL, not on the table
    // container and not on every cell at once.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("press 2: the cross-block selection must survive the second Shift+Down");
    println!(
        "press 2 measured: anchor={:?}@{}, focus={:?}@{}",
        cross.anchor.entity_id, cross.anchor.offset, cross.focus.entity_id, cross.focus.offset
    );
    assert_eq!(
        (cross.anchor.entity_id, cross.anchor.offset),
        (block0_id, 0),
        "press 2: the anchor must stay on the first paragraph; layout=\n{layout}"
    );
    assert_eq!(
        (cross.focus.entity_id, cross.focus.offset),
        (h0_id, 0),
        "press 2: with an existing selection the head must enter the table on the first header cell, not the container; \
         measured focus={:?}@{}, expected first header cell={h0_id:?}@0, table container={table_id:?}, layout=\n{layout}",
        cross.focus.entity_id,
        cross.focus.offset
    );
    let text_after_entry = editor
        .update(cx, |editor, cx| editor.selected_markdown_text(cx))
        .unwrap_or_default();
    println!("press 2 selected text: {text_after_entry:?}");
    assert!(
        !text_after_entry.contains("delta cell"),
        "press 2: a single keypress must not pull in later body rows, selected={text_after_entry:?}"
    );

    // Presses 3-6: every following press advances exactly one body row, from
    // the header onto body rows 0 through 3, one cell per press.
    for (press, cell_id) in row_first_cells.iter().enumerate() {
        cx.simulate_keystrokes("shift-down");
        redraw(cx);
        let cross = editor
            .read_with(cx, |editor, _| editor.cross_block_selection)
            .expect("the cross-block selection must survive every row press");
        println!(
            "press {} measured: focus={:?}@{}",
            press + 3,
            cross.focus.entity_id,
            cross.focus.offset
        );
        assert_eq!(
            (cross.focus.entity_id, cross.focus.offset),
            (*cell_id, 0),
            "press {}: the head must advance exactly one body row; measured focus={:?}@{}, expected={cell_id:?}@0, layout=\n{layout}",
            press + 3,
            cross.focus.entity_id,
            cross.focus.offset
        );
        let text = editor
            .update(cx, |editor, cx| editor.selected_markdown_text(cx))
            .unwrap_or_default();
        println!("press {} selected text: {text:?}", press + 3);
        // The selection after press N must contain the last row's text but
        // none of the rows below it.
        for later in &row_first_cells[(press + 1)..] {
            let later_text = editor.read_with(cx, |editor, cx| {
                editor
                    .document
                    .block_entity_by_id(*later)
                    .map(|block| block.read_with(cx, |block, _| block.display_text().to_string()))
            });
            if let Some(later_text) = later_text {
                assert!(
                    !text.contains(&later_text),
                    "press {}: the selection must not yet contain a later body row's text; measured={:?}, later row text={later_text:?}",
                    press + 3,
                    text
                );
            }
        }
    }
}

/// Page-stepping an extending selection from outside a tall rendered table
/// into that table must keep the selection partial: the head lands on a real
/// table cell (never the table container) and the text below the landing row
/// stays outside the selection.
#[gpui::test]
async fn select_page_down_into_table_from_outside_stays_partial(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = page_key_tall_table_markdown();
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }

    // Resolve the intro paragraph, the table container, every cell id, and the
    // last body row's cells so the partial-selection assertions are exact.
    let (intro_id, table_id, all_cell_ids, last_row_text) = editor.read_with(cx, |editor, cx| {
        let blocks = editor.document.visible_blocks();
        let intro_id = blocks
            .iter()
            .find(|visible| visible.entity.read(cx).kind() != BlockKind::Table)
            .expect("the fixture must have a non-table block before the table")
            .entity
            .entity_id();
        let table = blocks
            .iter()
            .find(|visible| visible.entity.read(cx).kind() == BlockKind::Table)
            .expect("the fixture must contain a table container block")
            .entity
            .clone();
        let runtime = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("the table runtime must exist")
            .clone();
        let all_cell_ids = runtime
            .header
            .iter()
            .chain(runtime.rows.iter().flatten())
            .map(|cell| cell.entity_id())
            .collect::<Vec<_>>();
        let last_row_text = runtime
            .rows
            .last()
            .and_then(|row| row.first())
            .map(|cell| cell.read(cx).display_text().to_string())
            .expect("the table must have body rows");
        (intro_id, table.entity_id(), all_cell_ids, last_row_text)
    });
    assert_eq!(
        last_row_text, "cell 39",
        "the fixture's last body row must read {last_row_text:?}"
    );

    // Focus the intro paragraph with the caret at offset 0.
    editor.update(cx, |editor, cx| {
        editor.focus_block(intro_id);
        let block = editor.document.block_entity_by_id(intro_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Page down while extending: the head must land inside the tall table.
    editor.update(cx, |editor, cx| editor.page_step_extending(1, cx));
    redraw(cx);

    let (selection, text) = editor.read_with(cx, |editor, cx| {
        let text = editor.selected_markdown_text(cx).unwrap_or_default();
        (editor.cross_block_selection, text)
    });
    let selection = selection.expect(
        "the page step must establish a cross-block selection; without a viewport-sized page the step may decline",
    );
    println!(
        "page step measured: anchor={:?}@{}, focus={:?}@{}, table container={table_id:?}, \
         selected text={text:?}",
        selection.anchor.entity_id,
        selection.anchor.offset,
        selection.focus.entity_id,
        selection.focus.offset
    );
    // The multi-block serialization intentionally includes the whole table's
    // text (include_atomic), so partiality must be asserted per cell instead.
    let cell_states = editor.read_with(cx, |editor, cx| {
        let blocks = editor.document.visible_blocks();
        let table = blocks
            .iter()
            .find(|visible| visible.entity.read(cx).kind() == BlockKind::Table)
            .expect("the table container must stay visible")
            .entity
            .clone();
        let runtime = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("the table runtime must exist")
            .clone();
        let state_of = |cell: &Entity<crate::components::Block>| {
            let block = cell.read(cx);
            (
                block.editor_selection_range.clone(),
                block.cross_block_selection_active,
            )
        };
        (
            runtime.header.iter().map(&state_of).collect::<Vec<_>>(),
            runtime
                .rows
                .get(19)
                .map(|row| row.iter().map(&state_of).collect::<Vec<_>>()),
            runtime
                .rows
                .get(20)
                .map(|row| row.iter().map(&state_of).collect::<Vec<_>>()),
            runtime
                .rows
                .get(21)
                .map(|row| row.iter().map(&state_of).collect::<Vec<_>>()),
            runtime
                .rows
                .get(39)
                .map(|row| row.iter().map(&state_of).collect::<Vec<_>>()),
        )
    });
    assert_eq!(
        cell_states.0,
        vec![(Some(0..6), true), (Some(0..6), true)],
        "both header cells must be fully selected while the head grows row-by-row"
    );
    assert_eq!(
        cell_states.1,
        Some(vec![(Some(0..7), true), (Some(0..7), true)]),
        "body row 19 (the last fully selected row) must be fully selected in both cells"
    );
    assert_eq!(
        cell_states.2,
        Some(vec![(None, true), (None, false)]),
        "body row 20 holds the head: column 0 has the empty caret range and is the active head cell, column 1 must not be selected yet"
    );
    assert_eq!(
        cell_states.3,
        Some(vec![(None, false), (None, false)]),
        "body row 21 must not be selected: the page step grew the head one row into the table, not to the end"
    );
    assert_eq!(
        cell_states.4,
        Some(vec![(None, false), (None, false)]),
        "the last body row must not be selected: extending into a table selects row-by-row, never every cell"
    );
    assert_eq!(
        selection.anchor.entity_id, intro_id,
        "the anchor must stay on the intro paragraph, measured={:?}",
        selection.anchor
    );
    assert!(
        all_cell_ids.contains(&selection.focus.entity_id),
        "the head must land on a real table cell, not the table container; measured focus={:?}, table container={table_id:?}, layout cells={all_cell_ids:?}, text={text:?}",
        selection.focus
    );
    assert_ne!(
        selection.focus.entity_id, table_id,
        "the head must never land on the table container itself; measured focus={:?}",
        selection.focus
    );
    assert!(
        text.contains("Intro paragraph before the tall table."),
        "the selection must contain the intro paragraph's text, got {text:?}"
    );
}

/// Toggling Rendered -> Source -> Rendered must preserve a partial
/// cross-block selection whose head sits inside a rendered table cell: after
/// the rebuild the anchor must resolve to the freshly created first header
/// cell and the focus to the freshly created first cell of the first body
/// row, and the exported text must stay partial (never the whole table).
#[gpui::test]
async fn toggle_view_mode_preserves_partial_table_selection(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(
            cx,
            [
                "| Header | Column |",
                "| --- | --- |",
                "| alpha cell | alpha data |",
                "| beta cell | beta data |",
                "| gamma cell | gamma data |",
            ]
            .join("\n"),
            None,
        )
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Resolve the table container and the exact cells the test drives.
    let (header0, header0_id, row0_cell0_id, row2_cell0_text, layout) =
        editor.read_with(cx, |editor, cx| {
            let blocks = editor.document.visible_blocks();
            let layout = blocks
                .iter()
                .map(|visible| {
                    let block = visible.entity.read(cx);
                    format!(
                        "  id={:?} kind={:?} display_text={:?} visible_len={}",
                        visible.entity.entity_id(),
                        block.kind(),
                        block.display_text(),
                        block.visible_len()
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            let table = blocks
                .iter()
                .find(|visible| visible.entity.read(cx).kind() == BlockKind::Table)
                .expect("the fixture must contain a table container block")
                .entity
                .clone();
            let runtime = table
                .read(cx)
                .table_runtime
                .as_ref()
                .expect("the table runtime must exist")
                .clone();
            let row2_cell0_text = runtime
                .rows
                .get(2)
                .and_then(|row| row.first())
                .map(|cell| cell.read(cx).display_text().to_string())
                .expect("the fixture must have three body rows");
            (
                runtime.header[0].clone(),
                runtime.header[0].entity_id(),
                runtime.rows[0][0].entity_id(),
                row2_cell0_text,
                layout,
            )
        });
    assert_eq!(
        row2_cell0_text, "gamma cell",
        "the fixture's last body row must start with \"gamma cell\", measured={row2_cell0_text:?}"
    );

    // Focus the first header cell with the caret at offset 0.
    editor.update(cx, |editor, cx| {
        editor.focus_block(header0_id);
        header0.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    let selection = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("shift-down from the header cell must establish a cross-block selection");
    assert_eq!(
        (selection.anchor.entity_id, selection.anchor.offset),
        (header0_id, 0),
        "the anchor must stay on the first header cell; measured anchor={:?}@{}, layout=\n{layout}",
        selection.anchor.entity_id,
        selection.anchor.offset
    );
    assert_eq!(
        (selection.focus.entity_id, selection.focus.offset),
        (row0_cell0_id, 0),
        "the focus must land on the first cell of the first body row; measured focus={:?}@{}, expected={row0_cell0_id:?}@0, layout=\n{layout}",
        selection.focus.entity_id,
        selection.focus.offset
    );

    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the first toggle must enter source mode"
        );
        editor.toggle_view_mode(cx);
        assert!(
            matches!(editor.view_mode, ViewMode::Rendered),
            "the second toggle must return to rendered mode"
        );
    });
    redraw(cx);

    // The rebuild recreates every block, so re-resolve the cells and compare
    // the restored selection against the fresh ids exactly.
    let (restored_header0_id, restored_row0_cell0_id) = editor.read_with(cx, |editor, cx| {
        let blocks = editor.document.visible_blocks();
        let table = blocks
            .iter()
            .find(|visible| visible.entity.read(cx).kind() == BlockKind::Table)
            .expect("the rebuilt document must contain a table container block")
            .entity
            .clone();
        let runtime = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("the rebuilt table runtime must exist")
            .clone();
        (
            runtime.header[0].entity_id(),
            runtime.rows[0][0].entity_id(),
        )
    });
    let selection = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("the partial table selection must survive the view-mode toggle");
    assert_eq!(
        (selection.anchor.entity_id, selection.anchor.offset),
        (restored_header0_id, 0),
        "the restored anchor must be the rebuilt first header cell; measured anchor={:?}@{}, expected={restored_header0_id:?}@0, original header cell={header0_id:?}",
        selection.anchor.entity_id,
        selection.anchor.offset
    );
    assert_eq!(
        (selection.focus.entity_id, selection.focus.offset),
        (restored_row0_cell0_id, 0),
        "the restored focus must be the rebuilt first body row's first cell; measured focus={:?}@{}, expected={restored_row0_cell0_id:?}@0, original cell={row0_cell0_id:?}",
        selection.focus.entity_id,
        selection.focus.offset
    );

    let text = editor.update(cx, |editor, cx| editor.selected_markdown_text(cx));
    assert!(
        text.is_some(),
        "the restored partial selection must export some text"
    );
    let text = text.unwrap_or_default();
    assert!(
        !text.contains("gamma cell"),
        "a partial in-table selection must not export the whole table; measured={text:?}"
    );
}

/// Fail-first reproduction: a column-0 run spanning four rows copies as a
/// row-major cell run: the alpha..beta..gamma rows stay whole while the
/// delta row clips to its selected column-0 cell. Shift+Left at the
/// column-0 row edge is a no-op that keeps all four rows instead of
/// reshaping the run into fewer rows or extra columns.
#[gpui::test]
async fn shift_left_after_multi_row_table_run_keeps_rows(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = vertical_selection_table_markdown();
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }

    page_key_focus_table_cell_at(&editor, 0, 0, cx);
    redraw(cx);

    cx.simulate_keystrokes("shift-down");
    for _ in 0..4 {
        redraw(cx);
    }
    cx.simulate_keystrokes("shift-down");
    for _ in 0..4 {
        redraw(cx);
    }
    cx.simulate_keystrokes("shift-down");
    for _ in 0..4 {
        redraw(cx);
    }
    let text = editor.update(cx, |editor, cx| editor.selected_markdown_text(cx));
    assert_eq!(
        text,
        Some(String::from(
            "| alpha cell | alpha data |\n| beta cell | beta data |\n| gamma cell | gamma data |\n| delta cell |"
        )),
        "three shift-down presses from alpha select the four-row alpha..delta column-0 run, copied row-major with the delta row clipped to its selected cell"
    );
    let cell_rows = vertical_selection_table_cell_rows(&editor, cx);
    let (anchor, focus) = editor.read_with(cx, |editor, _cx| {
        let selection = editor
            .cross_block_selection
            .expect("three shift-downs must establish a cross-block selection");
        (selection.anchor, selection.focus)
    });
    assert_eq!(
        anchor.entity_id,
        cell_rows[0][0],
        "the anchor must stay on the alpha cell where the run began"
    );
    assert_eq!(
        focus.entity_id,
        cell_rows[3][0],
        "the head must sit on delta's first cell after three shift-downs"
    );

    cx.simulate_keystrokes("shift-left");
    for _ in 0..4 {
        redraw(cx);
    }
    let text = editor.update(cx, |editor, cx| editor.selected_markdown_text(cx));
    assert_eq!(
        text,
        Some(String::from(
            "| alpha cell | alpha data |\n| beta cell | beta data |\n| gamma cell | gamma data |\n| delta cell |"
        )),
        "shift-left at the row edge of a multi-row run must not reshape the run or drop the delta row, keeping all four rows with the row-major copy unchanged"
    );
    let cell_rows = vertical_selection_table_cell_rows(&editor, cx);
    let (anchor, focus) = editor.read_with(cx, |editor, _cx| {
        let selection = editor
            .cross_block_selection
            .expect("the edge shift-left must keep the cross-block selection");
        (selection.anchor, selection.focus)
    });
    assert_eq!(
        anchor.entity_id,
        cell_rows[0][0],
        "the anchor must stay on alpha through the row-edge shift-left"
    );
    assert_eq!(
        focus.entity_id,
        cell_rows[3][0],
        "the row-edge shift-left must leave the head on delta's first cell"
    );

    cx.simulate_keystrokes("shift-left");
    for _ in 0..4 {
        redraw(cx);
    }
    let text = editor.update(cx, |editor, cx| editor.selected_markdown_text(cx));
    assert_eq!(
        text,
        Some(String::from(
            "| alpha cell | alpha data |\n| beta cell | beta data |\n| gamma cell | gamma data |\n| delta cell |"
        )),
        "repeated shift-left must stay a no-op at the multi-row run's row edge, keeping all four rows with the row-major copy unchanged"
    );
    let cell_rows = vertical_selection_table_cell_rows(&editor, cx);
    let (anchor, focus) = editor.read_with(cx, |editor, _cx| {
        let selection = editor
            .cross_block_selection
            .expect("the repeated edge shift-left must keep the cross-block selection");
        (selection.anchor, selection.focus)
    });
    assert_eq!(
        anchor.entity_id,
        cell_rows[0][0],
        "the anchor must stay on alpha through the repeated row-edge shift-left"
    );
    assert_eq!(
        focus.entity_id,
        cell_rows[3][0],
        "the repeated row-edge shift-left must leave the head on delta's first cell"
    );
}

/// Extending upward from a table cell builds a multi-row run whose row-major
/// copy clips each row to the cells it actually selects. The first
/// Shift+Right grows the head into column 1, clipping the alpha row to that
/// column; the second Shift+Right clamps the head back to alpha column 1
/// instead of collapsing the run, so all rows stay selected and the copy stays
/// ragged.
#[gpui::test]
async fn shift_right_after_shift_up_multi_row_table_run_keeps_rows(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = vertical_selection_table_markdown();
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }

    page_key_focus_table_cell_at(&editor, 2, 0, cx);
    redraw(cx);

    cx.simulate_keystrokes("shift-up");
    for _ in 0..4 {
        redraw(cx);
    }
    cx.simulate_keystrokes("shift-up");
    for _ in 0..4 {
        redraw(cx);
    }
    let text = editor.update(cx, |editor, cx| editor.selected_markdown_text(cx));
    assert_eq!(
        text,
        Some(String::from(
            "| alpha cell | alpha data |\n| beta cell | beta data |\n| gamma cell |"
        )),
        "two shift-up presses from gamma select the three-row alpha..gamma column-0 run, copied row-major with the gamma row clipped to its selected cell"
    );
    let cell_rows = vertical_selection_table_cell_rows(&editor, cx);
    let (anchor, focus) = editor.read_with(cx, |editor, _cx| {
        let selection = editor
            .cross_block_selection
            .expect("two shift-ups must establish a cross-block selection");
        (selection.anchor, selection.focus)
    });
    assert_eq!(
        anchor.entity_id,
        cell_rows[2][0],
        "the anchor must stay on the gamma cell where the run began"
    );
    assert_eq!(
        focus.entity_id,
        cell_rows[0][0],
        "the head must sit on alpha's first cell after two shift-ups"
    );

    cx.simulate_keystrokes("shift-right");
    for _ in 0..4 {
        redraw(cx);
    }
    let text = editor.update(cx, |editor, cx| editor.selected_markdown_text(cx));
    assert_eq!(
        text,
        Some(String::from(
            "| alpha data |\n| beta cell | beta data |\n| gamma cell |"
        )),
        "shift-right grows the head to alpha column 1; the row-major copy clips the alpha row to column 1 and keeps beta and gamma on their selected column-0 cells"
    );
    let cell_rows = vertical_selection_table_cell_rows(&editor, cx);
    let (anchor, focus) = editor.read_with(cx, |editor, _cx| {
        let selection = editor
            .cross_block_selection
            .expect("the first shift-right must keep the cross-block selection");
        (selection.anchor, selection.focus)
    });
    assert_eq!(
        anchor.entity_id,
        cell_rows[2][0],
        "the anchor must stay on gamma through the first shift-right"
    );
    assert_eq!(
        focus.entity_id,
        cell_rows[0][1],
        "the first shift-right must move the head to alpha's second cell"
    );

    cx.simulate_keystrokes("shift-right");
    for _ in 0..4 {
        redraw(cx);
    }
    let text = editor.update(cx, |editor, cx| editor.selected_markdown_text(cx));
    assert_eq!(
        text,
        Some(String::from(
            "| alpha data |\n| beta cell | beta data |\n| gamma cell |"
        )),
        "the second shift-right clamps the head back to alpha column 1, so the row-major copy stays ragged: alpha clipped to column 1, beta and gamma on their selected column-0 cells; no row is dropped and the run is not collapsed"
    );
    let cell_rows = vertical_selection_table_cell_rows(&editor, cx);
    let (anchor, focus) = editor.read_with(cx, |editor, _cx| {
        let selection = editor
            .cross_block_selection
            .expect("the second shift-right must keep the cross-block selection");
        (selection.anchor, selection.focus)
    });
    assert_eq!(
        anchor.entity_id,
        cell_rows[2][0],
        "the anchor must stay on gamma through the second shift-right"
    );
    assert_eq!(
        focus.entity_id,
        cell_rows[0][1],
        "the second shift-right must clamp the head back onto alpha's second cell"
    );
}

/// Regression guard: after a four-row column-0 run (copied row-major with the
/// delta row clipped to its selected cell), Shift+Right moves the head to
/// delta column 1 while all four rows stay selected, and the trailing
/// Shift+Left returns the head to delta column 0, keeping all four rows. The
/// table-edge press is out of scope here: it hops out to the next block by
/// pre-existing design.
#[gpui::test]
async fn shift_right_then_left_after_multi_row_table_run_keeps_all_rows(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = vertical_selection_table_markdown();
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }

    page_key_focus_table_cell_at(&editor, 0, 0, cx);
    redraw(cx);

    cx.simulate_keystrokes("shift-down");
    for _ in 0..4 {
        redraw(cx);
    }
    cx.simulate_keystrokes("shift-down");
    for _ in 0..4 {
        redraw(cx);
    }
    cx.simulate_keystrokes("shift-down");
    for _ in 0..4 {
        redraw(cx);
    }
    let text = editor.update(cx, |editor, cx| editor.selected_markdown_text(cx));
    assert_eq!(
        text,
        Some(String::from(
            "| alpha cell | alpha data |\n| beta cell | beta data |\n| gamma cell | gamma data |\n| delta cell |"
        )),
        "three shift-down presses from alpha select the four-row alpha..delta column-0 run, copied row-major with the delta row clipped to its selected cell"
    );
    let cell_rows = vertical_selection_table_cell_rows(&editor, cx);
    let (anchor, focus) = editor.read_with(cx, |editor, _cx| {
        let selection = editor
            .cross_block_selection
            .expect("three shift-downs must establish a cross-block selection");
        (selection.anchor, selection.focus)
    });
    assert_eq!(
        anchor.entity_id,
        cell_rows[0][0],
        "the anchor must stay on the alpha cell where the run began"
    );
    assert_eq!(
        focus.entity_id,
        cell_rows[3][0],
        "the head must sit on delta's first cell after three shift-downs"
    );

    cx.simulate_keystrokes("shift-right");
    for _ in 0..4 {
        redraw(cx);
    }
    let text = editor.update(cx, |editor, cx| editor.selected_markdown_text(cx));
    assert_eq!(
        text,
        Some(String::from(
            "| alpha cell | alpha data |\n| beta cell | beta data |\n| gamma cell | gamma data |\n| delta cell | delta data |"
        )),
        "shift-right moves the head to delta column 1 while all four rows stay selected and copied whole"
    );
    let cell_rows = vertical_selection_table_cell_rows(&editor, cx);
    let (anchor, focus) = editor.read_with(cx, |editor, _cx| {
        let selection = editor
            .cross_block_selection
            .expect("the shift-right must keep the cross-block selection");
        (selection.anchor, selection.focus)
    });
    assert_eq!(
        anchor.entity_id,
        cell_rows[0][0],
        "the anchor must stay on alpha through the shift-right"
    );
    assert_eq!(
        focus.entity_id,
        cell_rows[3][1],
        "the shift-right must move the head to delta's second cell"
    );

    cx.simulate_keystrokes("shift-left");
    for _ in 0..4 {
        redraw(cx);
    }
    let text = editor.update(cx, |editor, cx| editor.selected_markdown_text(cx));
    assert_eq!(
        text,
        Some(String::from(
            "| alpha cell | alpha data |\n| beta cell | beta data |\n| gamma cell | gamma data |\n| delta cell |"
        )),
        "shift-left must keep all four rows, with the row-major copy clipping the delta row to its selected cell"
    );
    let cell_rows = vertical_selection_table_cell_rows(&editor, cx);
    let (anchor, focus) = editor.read_with(cx, |editor, _cx| {
        let selection = editor
            .cross_block_selection
            .expect("the trailing shift-left must keep the cross-block selection");
        (selection.anchor, selection.focus)
    });
    assert_eq!(
        anchor.entity_id,
        cell_rows[0][0],
        "the anchor must stay on alpha through the trailing shift-left"
    );
    assert_eq!(
        focus.entity_id,
        cell_rows[3][0],
        "the trailing shift-left must return the head to delta's first cell"
    );
}

/// A row-major copy that stops on the table header: the anchor sits in the
/// paragraph above the table and the head ends on the header's second cell,
/// so the copy clips the header line and its separator to the two covered
/// columns and drops every body row entirely.
#[gpui::test]
async fn copy_header_row_window_from_paragraph_anchor(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = five_column_table_markdown();
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }

    // Pin the visible layout: the lead paragraph, the table container, then
    // the trailing paragraph. Cells are not visible blocks.
    let (paragraph_id, table_id) = editor.read_with(cx, |editor, _cx| {
        let blocks = editor.document.visible_blocks();
        assert_eq!(
            blocks.len(),
            3,
            "the fixture must render exactly 3 visible blocks"
        );
        let table_id = blocks
            .iter()
            .find(|visible| visible.entity.read(_cx).kind() == BlockKind::Table)
            .expect("the fixture must contain a table container block")
            .entity
            .entity_id();
        (blocks[0].entity.entity_id(), table_id)
    });

    // Resolve the header cell ids and their visible lengths from the table
    // runtime so the assertions can demand whole-cell edges, not graphemes.
    let (_h0_id, _h0_len, h1_id, h1_len) = editor.read_with(cx, |editor, cx| {
        editor
            .document
            .block_entity_by_id(table_id)
            .expect("the table container block must exist")
            .read_with(cx, |block, cx| {
                let runtime = block
                    .table_runtime
                    .as_ref()
                    .expect("the table runtime must exist")
                    .clone();
                (
                    runtime.header[0].entity_id(),
                    runtime.header[0].read(cx).visible_len(),
                    runtime.header[1].entity_id(),
                    runtime.header[1].read(cx).visible_len(),
                )
            })
    });

    // Focus the lead paragraph with a collapsed caret at offset 0.
    editor.update(cx, |editor, cx| {
        editor.focus_block(paragraph_id);
        let block = editor
            .document
            .block_entity_by_id(paragraph_id)
            .expect("the lead paragraph must exist");
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    // Press 1 hops the head into the table's first header cell; presses 2 and
    // 3 step it right as whole-cell selections until it sits on the header's
    // second cell.
    cx.simulate_keystrokes("shift-down");
    for _ in 0..4 {
        redraw(cx);
    }
    cx.simulate_keystrokes("shift-right");
    for _ in 0..4 {
        redraw(cx);
    }
    cx.simulate_keystrokes("shift-right");
    for _ in 0..4 {
        redraw(cx);
    }

    let text = editor.update(cx, |editor, cx| editor.selected_markdown_text(cx));
    assert_eq!(
        text,
        Some(String::from(
            "Lead paragraph before the wide table.\n\n| Col 0 | Col 1 |\n| --- | --- |"
        )),
        "the copy must keep the paragraph and clip the header plus separator to the two covered columns, dropping every body row; measured={text:?}"
    );
    let (anchor, focus) = editor.read_with(cx, |editor, _cx| {
        let selection = editor
            .cross_block_selection
            .expect("the presses must establish a cross-block selection");
        (selection.anchor, selection.focus)
    });
    assert_eq!(
        anchor.entity_id, paragraph_id,
        "the anchor must stay on the lead paragraph above the table"
    );
    assert_eq!(
        (focus.entity_id, focus.offset),
        (h1_id, h1_len),
        "the head must sit whole on the header's second cell; measured=({:?}, {}), expected=({h1_id:?}, {h1_len})",
        focus.entity_id,
        focus.offset
    );
}

/// A row-major copy of a two-row run across a five-column table: the anchor
/// sits on the header's first cell and the head on the first body row's
/// second cell, so the copy emits the whole header line plus separator, then
/// only the two selected cells of the body row, never whole unselected rows.
#[gpui::test]
async fn copy_row0_to_row1_run_across_five_columns(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = five_column_table_markdown();
    let (editor, cx) =
        cx.add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown, None));
    for _ in 0..3 {
        redraw(cx);
    }

    // Focus the header's first cell with a collapsed caret at offset 0.
    let header0_id = editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .visible_blocks()
            .iter()
            .map(|visible| visible.entity.clone())
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table in the document");
        let runtime = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .clone();
        let cell = runtime.header[0].clone();
        editor.focus_block(cell.entity_id());
        cell.update(cx, |block, block_cx| block.move_to(0, block_cx));
        cell.entity_id()
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Press 1 hops the head down into the first body row's first cell; press
    // 2 steps the head right one whole cell while the anchor stays on the
    // header's first cell.
    cx.simulate_keystrokes("shift-down");
    for _ in 0..4 {
        redraw(cx);
    }
    cx.simulate_keystrokes("shift-right");
    for _ in 0..4 {
        redraw(cx);
    }

    let (header0_id_fresh, row0_cell1_id, row0_cell1_len) = editor.read_with(cx, |editor, cx| {
        let table = editor
            .document
            .visible_blocks()
            .iter()
            .map(|visible| visible.entity.clone())
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table in the document");
        let runtime = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .clone();
        (
            runtime.header[0].entity_id(),
            runtime.rows[0][1].entity_id(),
            runtime.rows[0][1].read(cx).visible_len(),
        )
    });
    assert_eq!(
        header0_id, header0_id_fresh,
        "focusing the header cell must not rebuild the table"
    );

    let text = editor.update(cx, |editor, cx| editor.selected_markdown_text(cx));
    assert_eq!(
        text,
        Some(String::from(
            "| Col 0 | Col 1 | Col 2 | Col 3 | Col 4 |\n| --- | --- | --- | --- | --- |\n| a cell | a data |"
        )),
        "the copy must emit the whole header line plus separator, then only the first body row's first two cells; measured={text:?}"
    );
    let (anchor, focus) = editor.read_with(cx, |editor, _cx| {
        let selection = editor
            .cross_block_selection
            .expect("the presses must establish a cross-block selection");
        (selection.anchor, selection.focus)
    });
    assert_eq!(
        (anchor.entity_id, anchor.offset),
        (header0_id_fresh, 0),
        "the anchor must stay on the header's first cell where the run began"
    );
    assert_eq!(
        (focus.entity_id, focus.offset),
        (row0_cell1_id, row0_cell1_len),
        "the head must sit whole on the first body row's second cell; measured=({:?}, {}), expected=({row0_cell1_id:?}, {row0_cell1_len})",
        focus.entity_id,
        focus.offset
    );
}

/// Extending a cross-block selection whose anchor sits ABOVE a rendered table
/// must keep that anchor when the head moves horizontally out of the entry
/// cell: the head snaps to whole-cell edges and steps cell by cell, never
/// selecting a partial range of characters inside a single cell. The selection
/// stays anchored on the external block instead of restarting inside the table.
#[gpui::test]
async fn shift_right_extends_cross_block_selection_anchored_above_table(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(
            cx,
            "Lead paragraph before the table.\n\n\
             | Header | Column |\n\
             | --- | --- |\n\
             | alpha cell | alpha data |\n\
             | beta cell | beta data |\n\n\
             Trailing paragraph after the table."
                .to_string(),
            None,
        )
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Pin the visible layout: the lead paragraph, the table container, then
    // the trailing paragraph. Cells are not visible blocks.
    let (block0_id, table_id, layout) = editor.read_with(cx, |editor, cx| {
        let blocks = editor.document.visible_blocks();
        let layout = blocks
            .iter()
            .map(|visible| {
                let id = visible.entity.entity_id();
                let block = visible.entity.read(cx);
                format!(
                    "  id={id:?} kind={:?} display_text={:?} visible_len={}",
                    block.kind(),
                    block.display_text(),
                    block.visible_len()
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            blocks.len(),
            3,
            "the fixture must render exactly 3 visible blocks, got {}:\n{}",
            blocks.len(),
            layout
        );
        let table_id = blocks
            .iter()
            .find(|visible| visible.entity.read(cx).kind() == BlockKind::Table)
            .expect("the fixture must contain a table container block")
            .entity
            .entity_id();
        (blocks[0].entity.entity_id(), table_id, layout)
    });

    // Resolve the header cell ids and their visible lengths from the table
    // runtime so the assertions can demand whole-cell edges, not graphemes.
    let (h0_id, h0_len, h1_id, h1_len) = editor.read_with(cx, |editor, cx| {
        editor
            .document
            .block_entity_by_id(table_id)
            .expect("the table container block must exist")
            .read_with(cx, |block, cx| {
                let runtime = block
                    .table_runtime
                    .as_ref()
                    .expect("the table runtime must exist")
                    .clone();
                (
                    runtime.header[0].entity_id(),
                    runtime.header[0].read(cx).visible_len(),
                    runtime.header[1].entity_id(),
                    runtime.header[1].read(cx).visible_len(),
                )
            })
    });

    // Focus the lead paragraph with the caret at offset 0.
    editor.update(cx, |editor, cx| {
        editor.focus_block(block0_id);
        let block = editor.document.block_entity_by_id(block0_id).unwrap();
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    // Press 1: Shift+Down carries the head from the paragraph into the table,
    // landing on the first header cell. The selection now begins OUTSIDE the
    // table and ends partway inside it.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("press 1: Shift+Down from the paragraph must establish a cross-block selection");
    assert_eq!(
        (cross.anchor.entity_id, cross.anchor.offset),
        (block0_id, 0),
        "press 1: the anchor must stay on the lead paragraph; layout=\n{layout}"
    );
    assert_eq!(
        (cross.focus.entity_id, cross.focus.offset),
        (h0_id, 0),
        "press 1: the head must enter the table on the first header cell; \
         measured focus={:?}@{}, expected={h0_id:?}@0, layout=\n{layout}",
        cross.focus.entity_id,
        cross.focus.offset
    );

    // Press 2: THE DISCRIMINATOR. The head sits inside the entry cell while
    // the anchor is outside the table, so Shift+Right must snap the head to
    // the far edge of the entry cell (whole-cell granularity), keeping the
    // paragraph anchor.
    cx.simulate_keystrokes("shift-right");
    redraw(cx);
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("press 2: the cross-block selection must survive Shift+Right");
    assert_eq!(
        (cross.anchor.entity_id, cross.anchor.offset),
        (block0_id, 0),
        "press 2: the anchor must stay on the lead paragraph instead of being \
         replaced by a fresh whole-cell run; measured anchor={:?}@{}, \
         expected={block0_id:?}@0, layout=\n{layout}",
        cross.anchor.entity_id,
        cross.anchor.offset
    );
    assert!(
        cross.focus.offset == 0 || cross.focus.offset == h0_len,
        "press 2: character-level selection inside a cell is forbidden; \
         measured focus={:?}@{}, expected an edge of {h0_id:?} (0 or {h0_len}), \
         layout=\n{layout}",
        cross.focus.entity_id,
        cross.focus.offset
    );
    assert_eq!(
        (cross.focus.entity_id, cross.focus.offset),
        (h0_id, h0_len),
        "press 2: the head must snap to the far edge of the entry cell; \
         measured focus={:?}@{}, expected={h0_id:?}@{h0_len}, layout=\n{layout}",
        cross.focus.entity_id,
        cross.focus.offset
    );

    // Press 3: stepping again advances the head one whole cell to the next
    // header cell, landing on the edge facing the anchor.
    cx.simulate_keystrokes("shift-right");
    redraw(cx);
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("press 3: the cross-block selection must survive the second Shift+Right");
    assert_eq!(
        (cross.anchor.entity_id, cross.anchor.offset),
        (block0_id, 0),
        "press 3: the anchor must stay on the lead paragraph; measured \
         anchor={:?}@{}, expected={block0_id:?}@0, layout=\n{layout}",
        cross.anchor.entity_id,
        cross.anchor.offset
    );
    assert!(
        cross.focus.offset == 0 || cross.focus.offset == h1_len,
        "press 3: character-level selection inside a cell is forbidden; \
         measured focus={:?}@{}, expected an edge of {h1_id:?} (0 or {h1_len}), \
         layout=\n{layout}",
        cross.focus.entity_id,
        cross.focus.offset
    );
    assert_eq!(
        (cross.focus.entity_id, cross.focus.offset),
        (h1_id, h1_len),
        "press 3: the head must advance one whole cell to the next header cell; \
         measured focus={:?}@{}, expected={h1_id:?}@{h1_len}, layout=\n{layout}",
        cross.focus.entity_id,
        cross.focus.offset
    );
}

/// Shrinking a cross-block selection whose anchor sits ABOVE a rendered table
/// must hand the selection back to the anchor block when the head steps out of
/// the entry cell toward the anchor. The head enters the first header cell at
/// offset 0, which is already the near edge relative to the paragraph anchor,
/// so Shift+Left has nothing left to shrink inside the cell: the whole
/// selection collapses into a block-local range on the lead paragraph instead
/// of being dropped or restarting inside the table.
#[gpui::test]
async fn shift_left_shrinks_external_anchor_selection_back_out_of_table(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(
            cx,
            "Lead paragraph before the table.\n\n\
             | Header | Column |\n\
             | --- | --- |\n\
             | alpha cell | alpha data |\n\
             | beta cell | beta data |\n\n\
             Trailing paragraph after the table."
                .to_string(),
            None,
        )
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Pin the visible layout: the lead paragraph, the table container, then
    // the trailing paragraph. Cells are not visible blocks.
    let (block0_id, block0_len, table_id, layout) = editor.read_with(cx, |editor, cx| {
        let blocks = editor.document.visible_blocks();
        let layout = blocks
            .iter()
            .map(|visible| {
                let id = visible.entity.entity_id();
                let block = visible.entity.read(cx);
                format!(
                    "  id={id:?} kind={:?} display_text={:?} visible_len={}",
                    block.kind(),
                    block.display_text(),
                    block.visible_len()
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            blocks.len(),
            3,
            "the fixture must render exactly 3 visible blocks, got {}:\n{}",
            blocks.len(),
            layout
        );
        let block0_len = blocks[0].entity.read(cx).visible_len();
        let table_id = blocks
            .iter()
            .find(|visible| visible.entity.read(cx).kind() == BlockKind::Table)
            .expect("the fixture must contain a table container block")
            .entity
            .entity_id();
        (blocks[0].entity.entity_id(), block0_len, table_id, layout)
    });

    // Resolve the first header cell id from the table runtime so the press-1
    // assertion can demand whole-cell landing, not graphemes.
    let h0_id = editor.read_with(cx, |editor, cx| {
        editor
            .document
            .block_entity_by_id(table_id)
            .expect("the table container block must exist")
            .read_with(cx, |block, _cx| {
                let runtime = block
                    .table_runtime
                    .as_ref()
                    .expect("the table runtime must exist")
                    .clone();
                runtime.header[0].entity_id()
            })
    });

    // Focus the lead paragraph with the caret at offset 0.
    editor.update(cx, |editor, cx| {
        editor.focus_block(block0_id);
        let block = editor
            .document
            .block_entity_by_id(block0_id)
            .expect("the lead paragraph block must exist");
        block.update(cx, |block, cx| block.move_to(0, cx));
    });
    redraw(cx);

    // Press 1: Shift+Down carries the head from the paragraph into the table,
    // landing at offset 0 of the first header cell. The selection now begins
    // OUTSIDE the table and ends at the entry cell's near edge.
    cx.simulate_keystrokes("shift-down");
    redraw(cx);
    let cross = editor
        .read_with(cx, |editor, _| editor.cross_block_selection)
        .expect("press 1: Shift+Down from the paragraph must establish a cross-block selection");
    assert_eq!(
        (cross.anchor.entity_id, cross.anchor.offset),
        (block0_id, 0),
        "press 1: the anchor must stay on the lead paragraph; layout=\n{layout}"
    );
    assert_eq!(
        (cross.focus.entity_id, cross.focus.offset),
        (h0_id, 0),
        "press 1: the head must enter the table at the near edge of the first header cell; \
         measured focus={:?}@{}, expected={h0_id:?}@0, layout=\n{layout}",
        cross.focus.entity_id,
        cross.focus.offset
    );

    // Press 2: THE DISCRIMINATOR. The head sits at offset 0 of the entry cell,
    // already the near edge relative to the paragraph anchor above, so
    // Shift+Left has nothing left to shrink inside the cell. The selection
    // must hand back to the anchor paragraph as a block-local whole-block
    // range, and the cross-block selection must be dropped.
    cx.simulate_keystrokes("shift-left");
    redraw(cx);
    let cross = editor.read_with(cx, |editor, _| editor.cross_block_selection);
    assert!(
        cross.is_none(),
        "press 2: stepping out of the entry cell toward the anchor must end the \
         cross-block selection; measured selection={cross:?}, layout=\n{layout}"
    );
    editor.update_in(cx, |editor, window, cx| {
        let block = editor
            .document
            .block_entity_by_id(block0_id)
            .expect("the lead paragraph block must exist");
        let block = block.read(cx);
        let measured = block.selected_range.clone();
        assert_eq!(
            measured, 0..block0_len,
            "press 2: the handed-back selection must cover the whole lead paragraph \
             (anchor at 0, head at the paragraph's visible_len); \
             measured range={measured:?}, expected=0..{block0_len}, layout=\n{layout}"
        );
        assert!(
            block.focus_handle.is_focused(window),
            "press 2: focus must return to the lead paragraph; layout=\n{layout}"
        );
    });
}

#[gpui::test]
async fn view_mode_round_trip_keeps_table_cell_caret_visible(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    let markdown = ["| Name | Value |", "| --- | --- |", "| alpha | beta |"].join("\n");
    let (editor, cx) = cx.add_window_view(move |_window, cx| {
        Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Locate the table by scanning root blocks: the table lives in a windowed
    // row and must not be assumed to be in the rendered (culled) window.
    let cell_id = editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[0][1]
            .clone();
        cell.update(cx, |block, _cx| {
            block.selected_range = 2..2;
        });
        editor.active_entity_id = Some(cell.entity_id());
        cell.entity_id()
    });
    for _ in 0..3 {
        redraw(cx);
    }

    let (pre_bounds, pre_text, pre_range) = editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[0][1]
            .clone();
        assert_eq!(cell.entity_id(), cell_id, "the caret cell must be the same cell");
        let cell = cell.read(cx);
        (
            cell.last_bounds,
            cell.display_text().to_string(),
            cell.selected_range.clone(),
        )
    });
    assert!(
        pre_bounds.is_some(),
        "the caret cell must be painted before the toggle"
    );

    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    assert!(
        matches!(editor.read_with(cx, |editor, _| editor.view_mode), ViewMode::Source),
        "the first toggle must switch to source mode"
    );


    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(
            matches!(editor.view_mode, ViewMode::Rendered),
            "the second toggle must switch back to rendered mode"
        );
        let restored_cell = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a restored table root block must exist")
            .clone()
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored table runtime")
            .rows[0][1]
            .clone();
        assert_eq!(
            editor.pending_focus,
            Some(restored_cell.entity_id()),
            "the restored cell must receive pending focus"
        );
        let cell = restored_cell.read(cx);
        assert_eq!(cell.display_text(), pre_text, "restored cell text");
        assert_eq!(cell.selected_range, pre_range, "restored cell selection");
    });

    for _ in 0..10 {
        redraw(cx);
    }
    assert!(
        matches!(editor.read_with(cx, |editor, _| editor.view_mode), ViewMode::Rendered),
        "the second toggle must switch back to rendered mode"
    );

    editor.update(cx, |editor, cx| {
        let restored_cell = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a restored table root block must exist")
            .clone()
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored table runtime")
            .rows[0][1]
            .clone();
        let viewport = editor.scroll_handle.bounds();
        let cell = restored_cell.read(cx);
        assert_eq!(cell.display_text(), pre_text, "restored cell text");
        assert_eq!(cell.selected_range, pre_range, "restored cell selection");
        let bounds = cell.last_bounds.expect("restored cell must be painted");
        assert!(
            f32::from(bounds.top()) >= f32::from(viewport.top()) - 1.0,
            "restored cell top {:?} must be inside viewport top {:?}",
            bounds.top(),
            viewport.top()
        );
        assert!(
            f32::from(bounds.bottom()) <= f32::from(viewport.bottom()) + 1.0,
            "restored cell bottom {:?} must be inside viewport bottom {:?}",
            bounds.bottom(),
            viewport.bottom()
        );
    });
    editor.read_with(cx, |editor, _cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Rendered),
            "the second toggle must switch back to rendered mode"
        );
    });
}

#[gpui::test]
async fn view_mode_round_trip_preserves_table_cell_selection(cx: &mut TestAppContext) {
    let markdown = ["| Name | Value |", "| --- | --- |", "| alpha | beta |"].join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        let table = editor.document.first_root().expect("table root").clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[0][1]
            .clone();
        cell.update(cx, |block, _cx| {
            block.selected_range = 1..3;
            block.selection_reversed = true;
        });
        editor.active_entity_id = Some(cell.entity_id());

        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));

        editor.toggle_view_mode(cx);
        assert!(matches!(editor.view_mode, ViewMode::Rendered));
        let restored_table = editor
            .document
            .first_root()
            .expect("restored table")
            .clone();
        let restored_cell = restored_table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored runtime")
            .rows[0][1]
            .clone();
        assert_eq!(restored_cell.read(cx).display_text(), "beta");
        assert_eq!(restored_cell.read(cx).selected_range, 1..3);
        assert!(restored_cell.read(cx).selection_reversed);
    });
}

#[gpui::test]
async fn view_mode_round_trip_preserves_callout_table_cell_caret(cx: &mut TestAppContext) {
    let markdown = [
        "> [!NOTE]",
        "> | Name | Value |",
        "> | --- | --- |",
        "> | alpha | beta |",
    ]
    .join("\n");
    let editor = cx.new(|cx| Editor::from_markdown(cx, markdown, None));

    editor.update(cx, |editor, cx| {
        let callout = editor.document.first_root().expect("callout root").clone();
        let table = callout
            .read(cx)
            .children
            .iter()
            .find(|child| child.read(cx).kind() == BlockKind::Table)
            .expect("nested table child")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[0][1]
            .clone();
        cell.update(cx, |block, _cx| {
            block.selected_range = 2..2;
        });
        editor.active_entity_id = Some(cell.entity_id());

        editor.toggle_view_mode_from_ui(cx);
        assert!(matches!(editor.view_mode, ViewMode::Source));

        editor.toggle_view_mode_from_ui(cx);
        assert!(matches!(editor.view_mode, ViewMode::Rendered));
        let restored_callout = editor
            .document
            .first_root()
            .expect("restored callout")
            .clone();
        let restored_table = restored_callout
            .read(cx)
            .children
            .iter()
            .find(|child| child.read(cx).kind() == BlockKind::Table)
            .expect("restored nested table")
            .clone();
        let restored_cell = restored_table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored runtime")
            .rows[0][1]
            .clone();
        assert_eq!(restored_cell.read(cx).display_text(), "beta");
        assert_eq!(restored_cell.read(cx).selected_range, 2..2);
        assert_eq!(editor.pending_focus, Some(restored_cell.entity_id()));
    });
}

#[gpui::test]
async fn view_mode_round_trip_scrolls_offscreen_table_cell_caret_into_view(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let mut lines: Vec<String> = Vec::new();
    for i in 0..8 {
        lines.push(format!("intro paragraph {i}"));
    }
    lines.push("| Name | Value |".to_string());
    lines.push("| --- | --- |".to_string());
    for i in 0..60 {
        lines.push(format!("| alpha {i} | beta {i} |"));
    }
    let markdown = lines.join("\n");
    let (editor, cx) = cx.add_window_view(move |_window, cx| {
        Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    let cell_id = editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[59][1]
            .clone();
        cell.update(cx, |block, _cx| {
            block.selected_range = 2..2;
        });
        editor.active_entity_id = Some(cell.entity_id());
        cell.entity_id()
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Scroll so the table's first body row sits at the viewport top: the
    // viewport anchor then lies inside the caret's own table while the caret
    // cell itself is far below and off screen.
    let anchor_offset = editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let first_cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[0][0]
            .clone();
        let bounds = first_cell
            .read(cx)
            .last_bounds
            .expect("first row must be painted");
        let viewport = editor.scroll_handle.bounds();
        let desired = editor.scroll_handle.offset().y + (viewport.top() - bounds.top());
        editor.set_vertical_scroll_offset(desired, cx);
        desired
    });
    for _ in 0..4 {
        redraw(cx);
    }

    let caret_visible = editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[59][1]
            .clone();
        let viewport = editor.scroll_handle.bounds();
        let cell = cell.read(cx);
        match cell.last_bounds {
            None => false,
            Some(bounds) => {
                f32::from(bounds.bottom()) > f32::from(viewport.top())
                    && f32::from(bounds.top()) < f32::from(viewport.bottom())
            }
        }
    });
    if caret_visible {
        editor.update(cx, |editor, cx| {
            editor.set_vertical_scroll_offset(anchor_offset, cx);
        });
        for _ in 0..2 {
            redraw(cx);
        }
    }

    let (pre_text, pre_range) = editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[59][1]
            .clone();
        assert_eq!(cell.entity_id(), cell_id, "the caret cell must be the same cell");
        let viewport = editor.scroll_handle.bounds();
        let cell = cell.read(cx);
        let offscreen = match cell.last_bounds {
            None => true,
            Some(bounds) => f32::from(bounds.top()) > f32::from(viewport.bottom()),
        };
        assert!(
            offscreen,
            "caret cell must start outside the viewport before the round trip"
        );
        (
            cell.display_text().to_string(),
            cell.selected_range.clone(),
        )
    });

    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    assert!(
        matches!(editor.read_with(cx, |editor, _| editor.view_mode), ViewMode::Source),
        "the first toggle must switch to source mode"
    );

    // In source mode, scroll so the table's header line sits at the viewport
    // top (line 9: eight intro lines, the blank separator line, then the table
    // header). The source anchor captured by the return toggle then lies inside
    // the caret's own table span, not at the unrelated document head.
    editor.update(cx, |editor, cx| {
        let source = editor
            .document
            .first_root()
            .expect("source document root")
            .clone();
        let line_top_offset = {
            let block = source.read(cx);
            let bounds = block.last_bounds.expect("source block must be painted");
            let line_height = block.last_line_height;
            let line_top = block
                .last_layout
                .as_ref()
                .expect("source layout")
                .iter()
                .take(9)
                .fold(gpui::px(0.0), |height, line| {
                    height + line.size(line_height).height
                });
            bounds.top() + line_top
        };
        let viewport = editor.scroll_handle.bounds();
        let desired = editor.scroll_handle.offset().y + (viewport.top() - line_top_offset);
        editor.set_vertical_scroll_offset(desired, cx);
    });
    for _ in 0..4 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(
            matches!(editor.view_mode, ViewMode::Rendered),
            "the second toggle must switch back to rendered mode"
        );
        let restored_cell = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a restored table root block must exist")
            .clone()
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored table runtime")
            .rows[59][1]
            .clone();
        assert_eq!(
            editor.pending_focus,
            Some(restored_cell.entity_id()),
            "the restored cell must receive pending focus"
        );
        let cell = restored_cell.read(cx);
        assert_eq!(cell.display_text(), pre_text, "restored cell text");
        assert_eq!(cell.selected_range, pre_range, "restored cell selection");
    });

    for _ in 0..10 {
        redraw(cx);
    }
    assert!(
        matches!(editor.read_with(cx, |editor, _| editor.view_mode), ViewMode::Rendered),
        "the second toggle must switch back to rendered mode"
    );

    editor.update(cx, |editor, cx| {
        let restored_cell = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a restored table root block must exist")
            .clone()
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored table runtime")
            .rows[59][1]
            .clone();
        let viewport = editor.scroll_handle.bounds();
        let cell = restored_cell.read(cx);
        assert_eq!(cell.display_text(), pre_text, "restored cell text");
        assert_eq!(cell.selected_range, pre_range, "restored cell selection");
        let bounds = cell.last_bounds.expect("restored cell must be painted");
        assert!(
            f32::from(bounds.top()) >= f32::from(viewport.top()) - 1.0,
            "restored cell top {:?} must be inside viewport top {:?}",
            bounds.top(),
            viewport.top()
        );
        assert!(
            f32::from(bounds.bottom()) <= f32::from(viewport.bottom()) + 1.0,
            "restored cell bottom {:?} must be inside viewport bottom {:?}",
            bounds.bottom(),
            viewport.bottom()
        );
    });
}

#[gpui::test]
async fn view_mode_round_trip_reveals_table_cell_caret_from_unrelated_anchor(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let mut lines: Vec<String> = Vec::new();
    // Enough intro filler to push the table well below the tall test viewport,
    // so the caret row is genuinely off screen while the anchor is at the head.
    for i in 0..48 {
        lines.push(format!("intro paragraph {i}"));
    }
    lines.push("| Name | Value |".to_string());
    lines.push("| --- | --- |".to_string());
    for i in 0..12 {
        lines.push(format!("| alpha {i} | beta {i} |"));
    }
    let markdown = lines.join("\n");
    let (editor, cx) = cx.add_window_view(move |_window, cx| {
        Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    let (cell_id, expected_text) = editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[11][1]
            .clone();
        cell.update(cx, |block, _cx| {
            block.selected_range = 2..2;
        });
        editor.active_entity_id = Some(cell.entity_id());
        (
            cell.entity_id(),
            cell.read(cx).display_text().to_string(),
        )
    });
    assert_eq!(expected_text, "beta 11", "remembered cell text");
    for _ in 0..3 {
        redraw(cx);
    }

    // Move the viewport to the unrelated intro paragraph at the document head.
    editor.update(cx, |editor, _cx| {
        editor
            .scroll_handle
            .set_offset(gpui::point(gpui::px(0.0), gpui::px(0.0)));
    });
    for _ in 0..4 {
        redraw(cx);
    }

    // Precondition: the anchor is the document head, unrelated to the table,
    // while the caret cell sits outside the viewport.
    editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[11][1]
            .clone();
        assert_eq!(
            cell.entity_id(),
            cell_id,
            "the caret cell must be the same cell"
        );
        let viewport = editor.scroll_handle.bounds();
        let offscreen = match cell.read(cx).last_bounds {
            None => true,
            Some(bounds) => f32::from(bounds.top()) > f32::from(viewport.bottom()),
        };
        assert!(offscreen, "caret cell must start outside the viewport");
        assert_eq!(
            editor.top_of_viewport_source_offset(cx),
            0,
            "the viewport anchor must be the unrelated document head"
        );
    });

    // Round trip without ever scrolling back toward the table.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    assert!(
        matches!(
            editor.read_with(cx, |editor, _| editor.view_mode),
            ViewMode::Source
        ),
        "the first toggle must switch to source mode"
    );

    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(
            matches!(editor.view_mode, ViewMode::Rendered),
            "the second toggle must switch back to rendered mode"
        );
        let restored_cell = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a restored table root block must exist")
            .clone()
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored table runtime")
            .rows[11][1]
            .clone();
        assert_eq!(
            editor.pending_focus,
            Some(restored_cell.entity_id()),
            "the restored cell must receive pending focus"
        );
    });
    for _ in 0..10 {
        redraw(cx);
    }
    assert!(
        matches!(
            editor.read_with(cx, |editor, _| editor.view_mode),
            ViewMode::Rendered
        ),
        "the second toggle must switch back to rendered mode"
    );

    editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a restored table root block must exist")
            .clone();
        let restored_cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored table runtime")
            .rows[11][1]
            .clone();
        let viewport = editor.scroll_handle.bounds();
        let cell = restored_cell.read(cx);
        assert_eq!(cell.display_text(), "beta 11", "restored cell text");
        assert_eq!(cell.selected_range, 2..2, "restored cell selection");
        let bounds = cell.last_bounds.expect("restored cell must be painted");
        assert!(
            f32::from(bounds.top()) >= f32::from(viewport.top()) - 1.0,
            "restored cell top {:?} must be inside viewport top {:?}",
            bounds.top(),
            viewport.top()
        );
        assert!(
            f32::from(bounds.bottom()) <= f32::from(viewport.bottom()) + 1.0,
            "restored cell bottom {:?} must be inside viewport bottom {:?}",
            bounds.bottom(),
            viewport.bottom()
        );
    });
}

#[gpui::test]
async fn view_mode_round_trip_reveals_source_caret_line_in_tall_document(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let mut lines: Vec<String> = Vec::new();
    for i in 0..6 {
        lines.push(format!("intro paragraph {i}"));
    }
    lines.push("| Name | Value |".to_string());
    lines.push("| --- | --- |".to_string());
    for i in 0..60 {
        lines.push(format!("| alpha {i} | beta {i} |"));
    }
    let markdown = lines.join("\n");
    let (editor, cx) = cx.add_window_view(move |_window, cx| {
        Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[59][1]
            .clone();
        cell.update(cx, |block, _cx| {
            block.selected_range = 3..3;
        });
        editor.active_entity_id = Some(cell.entity_id());
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Scroll the table's first body row to the viewport top so the caret cell
    // sits far below and off screen.
    let anchor_offset = editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let first_cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[0][0]
            .clone();
        let bounds = first_cell
            .read(cx)
            .last_bounds
            .expect("first row must be painted");
        let viewport = editor.scroll_handle.bounds();
        let desired = editor.scroll_handle.offset().y + (viewport.top() - bounds.top());
        editor.set_vertical_scroll_offset(desired, cx);
        desired
    });
    for _ in 0..3 {
        redraw(cx);
    }

    let caret_offscreen = editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[59][1]
            .clone();
        let viewport = editor.scroll_handle.bounds();
        match cell.read(cx).last_bounds {
            None => true,
            Some(bounds) => f32::from(bounds.top()) > f32::from(viewport.bottom()),
        }
    });
    if !caret_offscreen {
        editor.update(cx, |editor, cx| {
            editor.set_vertical_scroll_offset(anchor_offset, cx);
        });
        for _ in 0..2 {
            redraw(cx);
        }
    }

    editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[59][1]
            .clone();
        let viewport = editor.scroll_handle.bounds();
        let offscreen = match cell.read(cx).last_bounds {
            None => true,
            Some(bounds) => f32::from(bounds.top()) > f32::from(viewport.bottom()),
        };
        assert!(
            offscreen,
            "caret cell must start outside the viewport before the round trip"
        );
    });

    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    assert!(
        matches!(
            editor.read_with(cx, |editor, _| editor.view_mode),
            ViewMode::Source
        ),
        "the first toggle must switch to source mode"
    );

    editor.update(cx, |editor, cx| {
        let source = editor
            .document
            .first_root()
            .expect("source block")
            .clone();
        let block = source.read(cx);
        let last_bounds = block.last_bounds.expect("source block must be painted");
        let last_layout = block
            .last_layout
            .as_ref()
            .expect("source mode populates last_layout");
        let last_line_height = block.last_line_height;
        let display_text = block.display_text().to_string();
        let selected_range = block.selected_range.clone();
        let selection_reversed = block.selection_reversed;
        let head = if selection_reversed {
            selected_range.start
        } else {
            selected_range.end
        };
        let line_index = display_text[..head.min(display_text.len())]
            .match_indices('\n')
            .count();
        let line_top = last_layout
            .iter()
            .take(line_index)
            .map(|line| line.size(last_line_height).height)
            .fold(gpui::px(0.0), |acc, height| acc + height);
        let line_height_total = last_layout[line_index].size(last_line_height).height;
        let row_top = last_bounds.top() + line_top;
        let row_bottom = row_top + line_height_total;
        let viewport = editor.scroll_handle.bounds();
        assert!(
            f32::from(row_top) >= f32::from(viewport.top()) - 1.0,
            "restored Source caret line must be inside the viewport: row top {:?}, viewport top {:?}",
            row_top,
            viewport.top()
        );
        assert!(
            f32::from(row_bottom) <= f32::from(viewport.bottom()) + 1.0,
            "restored Source caret line must be inside the viewport: row bottom {:?}, viewport bottom {:?}",
            row_bottom,
            viewport.bottom()
        );
        let header_byte = display_text
            .find("| Name | Value |")
            .expect("source table header line");
        let header_line = display_text[..header_byte].matches('\n').count();
        let header_line_top = last_layout
            .iter()
            .take(header_line)
            .map(|line| line.size(last_line_height).height)
            .fold(gpui::px(0.0), |acc, height| acc + height);
        let header_top_offset = last_bounds.top() + header_line_top;
        let desired = editor.scroll_handle.offset().y + (viewport.top() - header_top_offset);
        editor.set_vertical_scroll_offset(desired, cx);
    });
    for _ in 0..4 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..10 {
        redraw(cx);
    }
    assert!(
        matches!(
            editor.read_with(cx, |editor, _| editor.view_mode),
            ViewMode::Rendered
        ),
        "the second toggle must switch back to rendered mode"
    );

    editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a restored table root block must exist")
            .clone();
        let restored_cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored table runtime")
            .rows[59][1]
            .clone();
        let viewport = editor.scroll_handle.bounds();
        let cell = restored_cell.read(cx);
        assert_eq!(cell.selected_range, 3..3, "restored cell selection");
        let bounds = cell.last_bounds.expect("restored cell must be painted");
        assert!(
            f32::from(bounds.top()) >= f32::from(viewport.top()) - 1.0,
            "restored cell top {:?} must be inside viewport top {:?}",
            bounds.top(),
            viewport.top()
        );
        assert!(
            f32::from(bounds.bottom()) <= f32::from(viewport.bottom()) + 1.0,
            "restored cell bottom {:?} must be inside viewport bottom {:?}",
            bounds.bottom(),
            viewport.bottom()
        );
    });
}

/// Compute the painted visual row of a block's caret focus endpoint with the
/// exact same row arithmetic `outgoing_view_frames_caret` uses:
/// `last_bounds` + `last_layout` + hard-line ranges + wrapped-row index. The
/// head follows the selection direction (a reversed selection keeps the caret
/// at the range start, a forward one at the range end). Returns the row's top
/// and bottom in viewport coordinates, or `None` when the block carries no
/// painted geometry.
fn painted_caret_focus_row(block: &crate::components::Block) -> Option<(gpui::Pixels, gpui::Pixels)> {
    let bounds = block.last_bounds?;
    let lines = block.last_layout.as_ref()?;
    let text = block.display_text();
    let ranges = super::viewport_sync::hard_line_ranges(&text);
    let selected = block.selected_range.clone();
    let head = if block.selection_reversed {
        selected.start
    } else {
        selected.end
    };
    let line_index = super::viewport_sync::line_index_for_offset(&ranges, head);
    let line = lines.get(line_index)?;
    let line_height = block.last_line_height;
    let line_top = super::viewport_sync::wrapped_line_top(lines, line_height, line_index);
    let line_start = ranges.get(line_index).map(|range| range.start).unwrap_or(0);
    let offset_in_line = head.saturating_sub(line_start).min(line.len());
    let row_index = super::viewport_sync::wrapped_row_index_for_offset(line, offset_in_line);
    let row_top = bounds.top() + line_top + line_height * row_index as f32;
    let row_bottom = row_top + line_height;
    Some((row_top, row_bottom))
}

/// Regression for the Gate-2 finding `caret_reveal_gated_by_old_target`: when
/// the outgoing (Rendered) caret focus row only PARTIALLY intersects the
/// viewport — clipped at the bottom edge — the deferred post-toggle reveal
/// must still be armed, so the restored Source caret line is scrolled into
/// the visible viewport instead of being left off screen.
#[gpui::test]
async fn view_mode_toggle_reveals_clipped_caret_row_pushed_offscreen_in_source(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let mut lines: Vec<String> = Vec::new();
    // Links whose destinations are long enough to wrap onto extra rows in
    // Source mode, so the Source layout is taller than the Rendered layout
    // above the target paragraph.
    for i in 0..3 {
        lines.push(format!(
            "[link {i}](https://example.com/a/very/long/destination/path/that/wraps/in/source/mode/{i})"
        ));
    }
    // Filler paragraphs push the target paragraph down so its rendered focus
    // row can straddle the viewport's bottom edge once the viewport is
    // scrolled down from the document head.
    for i in 0..40 {
        lines.push(format!("filler paragraph number {i} with some extra words"));
    }
    lines.push("target paragraph with enough text to wrap onto a second row".to_string());
    let markdown = lines.join("\n");
    let (editor, cx) = cx.add_window_view(move |_window, cx| {
        Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // The viewport starts at the document head.
    editor.update(cx, |editor, cx| {
        editor
            .scroll_handle
            .set_offset(gpui::point(gpui::px(0.0), gpui::px(0.0)));
    });
    for _ in 0..2 {
        redraw(cx);
    }

    // Place a collapsed caret inside the target paragraph.
    editor.update(cx, |editor, cx| {
        let target = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Paragraph)
            .expect("a paragraph root block must exist")
            .clone();
        let text = target.read(cx).display_text().to_string();
        let head = text.len();
        target.update(cx, |block, _cx| {
            block.selected_range = head..head;
            block.selection_reversed = false;
        });
        editor.active_entity_id = Some(target.entity_id());
        target.entity_id()
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Adjust the scroll offset so the caret's rendered focus row is PARTIALLY
    // clipped at the bottom edge of the viewport: the row top stays inside the
    // viewport while the row bottom falls past the viewport bottom.
    editor.update(cx, |editor, cx| {
        let target = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Paragraph)
            .expect("a paragraph root block must exist")
            .clone();
        let (row_top, row_bottom) = painted_caret_focus_row(&target.read(cx))
            .expect("the rendered caret row must be painted");
        let viewport = editor.scroll_handle.bounds();
        // Scroll so the row bottom sits half a line past the viewport bottom
        // while the row top remains inside the viewport: a genuine partial
        // clip at the bottom edge, not a full hide.
        let line_height = row_bottom - row_top;
        let desired = editor.scroll_handle.offset().y + viewport.bottom() - row_top - line_height / 2.0;
        editor.set_vertical_scroll_offset(desired, cx);
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Precondition, from painted geometry: the outgoing caret row only
    // partially intersects the outgoing viewport — top inside, bottom past the
    // viewport bottom.
    editor.update(cx, |editor, cx| {
        let target = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Paragraph)
            .expect("a paragraph root block must exist")
            .clone();
        let (row_top, row_bottom) = painted_caret_focus_row(&target.read(cx))
            .expect("the rendered caret row must be painted");
        let viewport = editor.scroll_handle.bounds();
        assert!(
            row_top >= viewport.top() && row_top <= viewport.bottom(),
            "precondition: the outgoing caret row top {:?} must be inside the viewport {:?}",
            row_top,
            viewport
        );
        assert!(
            row_bottom > viewport.bottom(),
            "precondition: the outgoing caret row bottom {:?} must be past the viewport bottom {:?}",
            row_bottom,
            viewport.bottom()
        );
    });

    // Toggle to Source and let the layout settle.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..10 {
        redraw(cx);
    }
    assert!(
        matches!(
            editor.read_with(cx, |editor, _| editor.view_mode),
            ViewMode::Source
        ),
        "the toggle must switch to source mode"
    );

    // From real painted source-block geometry: the restored caret line must
    // lie inside the visible viewport bounds, not merely that a stored scroll
    // offset changed.
    editor.update(cx, |editor, cx| {
        let source = editor.document.first_root().expect("source block").clone();
        let (row_top, row_bottom) = painted_caret_focus_row(&source.read(cx))
            .expect("the restored source caret row must be painted");
        let viewport = editor.scroll_handle.bounds();
        assert!(
            row_top >= viewport.top(),
            "restored Source caret row top {:?} must be inside the viewport top {:?}",
            row_top,
            viewport.top()
        );
        assert!(
            row_bottom <= viewport.bottom(),
            "restored Source caret row bottom {:?} must be inside the viewport bottom {:?}",
            row_bottom,
            viewport.bottom()
        );
    });
}

/// Control case for the clipped-caret regression: when the outgoing caret row
/// and the restored Source caret row are both fully visible, the toggle must
/// not scroll — the scroll offset delta stays at or below 0.5px.
#[gpui::test]
async fn view_mode_toggle_fully_visible_caret_row_leaves_scroll_untouched(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let markdown = "first paragraph\n\nsecond paragraph\n".to_string();
    let (editor, cx) = cx.add_window_view(move |_window, cx| {
        Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // The viewport starts at the document head; place a collapsed caret in the
    // first paragraph so its row is fully visible both before and after the
    // toggle.
    editor.update(cx, |editor, cx| {
        let target = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Paragraph)
            .expect("a paragraph root block must exist")
            .clone();
        let text = target.read(cx).display_text().to_string();
        let head = text.len();
        target.update(cx, |block, _cx| {
            block.selected_range = head..head;
            block.selection_reversed = false;
        });
        editor.active_entity_id = Some(target.entity_id());
    });
    for _ in 0..3 {
        redraw(cx);
    }

    let (offset_before, row_fully_visible) = editor.update(cx, |editor, cx| {
        let target = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Paragraph)
            .expect("a paragraph root block must exist")
            .clone();
        let (row_top, row_bottom) = painted_caret_focus_row(&target.read(cx))
            .expect("the rendered caret row must be painted");
        let viewport = editor.scroll_handle.bounds();
        (
            editor.scroll_handle.offset().y,
            row_top >= viewport.top() && row_bottom <= viewport.bottom(),
        )
    });
    assert!(
        row_fully_visible,
        "control precondition: the outgoing caret row must be fully visible"
    );

    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..10 {
        redraw(cx);
    }
    assert!(
        matches!(
            editor.read_with(cx, |editor, _| editor.view_mode),
            ViewMode::Source
        ),
        "the toggle must switch to source mode"
    );

    editor.update(cx, |editor, cx| {
        let source = editor.document.first_root().expect("source block").clone();
        let (row_top, row_bottom) = painted_caret_focus_row(&source.read(cx))
            .expect("the restored source caret row must be painted");
        let viewport = editor.scroll_handle.bounds();
        assert!(
            row_top >= viewport.top() && row_bottom <= viewport.bottom(),
            "control: the restored Source caret row must be fully visible: top {:?}, bottom {:?}, viewport {:?}",
            row_top,
            row_bottom,
            viewport
        );
        let delta = (editor.scroll_handle.offset().y - offset_before).abs();
        assert!(
            delta <= gpui::px(0.5),
            "control: a fully visible restored caret row must not scroll the viewport, delta {:?}",
            delta
        );
    });
}

#[gpui::test]
async fn view_mode_round_trip_leaves_already_visible_row_untouched(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let mut lines: Vec<String> = Vec::new();
    for i in 0..60 {
        lines.push(format!("intro paragraph {i}"));
    }
    lines.push("| Name | Value |".to_string());
    lines.push("| --- | --- |".to_string());
    lines.push("| alpha | beta |".to_string());
    lines.push("| gamma | delta |".to_string());
    let markdown = lines.join("\n");
    let (editor, cx) = cx.add_window_view(move |_window, cx| {
        Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[1][1]
            .clone();
        cell.update(cx, |block, _cx| {
            block.selected_range = 2..2;
        });
        editor.active_entity_id = Some(cell.entity_id());
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Position the viewport so the caret cell's bottom sits about 10px above
    // the viewport bottom: fully visible but within 20px of the edge.
    editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[1][1]
            .clone();
        let bounds = cell.read(cx).last_bounds.expect("cell painted");
        let viewport = editor.scroll_handle.bounds();
        let desired = editor.scroll_handle.offset().y
            + (viewport.bottom() - gpui::px(10.0) - bounds.bottom());
        editor.set_vertical_scroll_offset(desired, cx);
    });
    for _ in 0..4 {
        redraw(cx);
    }

    let (anchor_before, offset_before) = editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[1][1]
            .clone();
        let bounds = cell.read(cx).last_bounds.expect("cell painted");
        let viewport = editor.scroll_handle.bounds();
        assert!(
            f32::from(bounds.top()) >= f32::from(viewport.top()),
            "caret cell top {:?} must be inside viewport top {:?}",
            bounds.top(),
            viewport.top()
        );
        assert!(
            f32::from(bounds.bottom()) <= f32::from(viewport.bottom()),
            "caret cell bottom {:?} must be inside viewport bottom {:?}",
            bounds.bottom(),
            viewport.bottom()
        );
        assert!(
            f32::from(viewport.bottom()) - f32::from(bounds.bottom()) <= 20.0,
            "caret cell bottom {:?} must sit within 20px of viewport bottom {:?}",
            bounds.bottom(),
            viewport.bottom()
        );
        (
            editor.top_of_viewport_source_offset(cx),
            editor.scroll_handle.offset().y,
        )
    });

    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    assert!(
        matches!(
            editor.read_with(cx, |editor, _| editor.view_mode),
            ViewMode::Source
        ),
        "the first toggle must switch to source mode"
    );

    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..10 {
        redraw(cx);
    }
    assert!(
        matches!(
            editor.read_with(cx, |editor, _| editor.view_mode),
            ViewMode::Rendered
        ),
        "the second toggle must switch back to rendered mode"
    );

    editor.update(cx, |editor, cx| {
        let anchor_after = editor.top_of_viewport_source_offset(cx);
        assert_eq!(
            anchor_after, anchor_before,
            "the top-of-viewport source anchor must be unchanged across the round trip"
        );
        let offset_after = editor.scroll_handle.offset().y;
        assert!(
            (f32::from(offset_after) - f32::from(offset_before)).abs() <= 0.5,
            "the scroll offset must be unchanged across the round trip: before {:?}, after {:?}",
            offset_before,
            offset_after
        );
    });
}

#[gpui::test]
async fn view_mode_round_trip_reveals_caret_row_inside_tall_wrapped_cell(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let mut lines: Vec<String> = Vec::new();
    lines.push("| Name | Value |".to_string());
    lines.push("| --- | --- |".to_string());
    lines.push(format!("| alpha | {} |", "word ".repeat(1000)));
    for i in 0..20 {
        lines.push(format!("trailer paragraph {i}"));
    }
    let markdown = lines.join("\n");
    let (editor, cx) = cx.add_window_view(move |_window, cx| {
        Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    let (cell_id, expected_text, caret) = editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[0][1]
            .clone();
        let text = cell.read(cx).display_text().to_string();
        let caret = text.len() - 5;
        cell.update(cx, |block, _cx| {
            block.selected_range = caret..caret;
        });
        editor.active_entity_id = Some(cell.entity_id());
        (cell.entity_id(), text, caret)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Precondition: the cell's single hard line soft-wraps into more visual
    // rows than the viewport is tall, and the caret's visual row starts below
    // the viewport bottom.
    editor.update(cx, |editor, cx| {
                let table = editor
                    .document
                    .root_blocks()
                    .iter()
                    .find(|block| block.read(cx).kind() == BlockKind::Table)
                    .expect("a table root block must exist")
                    .clone();
                let cell = table
                    .read(cx)
                    .table_runtime
                    .as_ref()
                    .expect("table runtime")
                    .rows[0][1]
                    .clone();
                assert_eq!(
                    cell.entity_id(),
                    cell_id,
                    "the caret cell must be the same cell"
                );
                cell.update(cx, |block, _cx| {
                    let lines = block
                        .last_layout
                        .as_ref()
                        .expect("the cell must have a layout");
                    let line = lines.first().expect("the cell must have a line");
                    assert!(
                        line.wrap_boundaries().len() >= 1,
                        "the hard line must soft-wrap"
                    );
                    assert!(
                        f32::from(line.size(block.last_line_height).height)
                            > f32::from(editor.scroll_handle.bounds().size.height),
                        "wrapped hard line must be taller than the viewport"
                    );
                });
                let bounds = cell.read(cx).last_bounds;
                let Some(bounds) = bounds else {
                    return;
                };
                let row_top = cell.read_with(cx, |block, _| {
                    let line_height = block.last_line_height;
                    let lines = block
                        .last_layout
                        .as_ref()
                        .expect("the cell must have a layout");
                    let line = lines.first().expect("the cell must have a line");
                    let offsets = shaped_row_offsets(line);
                    let row_index = (0..offsets.len().saturating_sub(1))
                        .find(|index| caret <= offsets[index + 1])
                        .unwrap_or_else(|| offsets.len().saturating_sub(2));
                    bounds.top() + line_height * row_index as f32
                });
                assert!(
                    f32::from(row_top) > f32::from(editor.scroll_handle.bounds().bottom()),
                    "caret row must start outside the viewport"
                );
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Round trip through source mode and back.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    assert!(
        matches!(
            editor.read_with(cx, |editor, _| editor.view_mode),
            ViewMode::Source
        ),
        "the first toggle must switch to source mode"
    );
    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(
            matches!(editor.view_mode, ViewMode::Rendered),
            "the second toggle must switch back to rendered mode"
        );
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a restored table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored table runtime")
            .rows[0][1]
            .clone();
        assert_eq!(
            cell.read(cx).display_text(),
            expected_text.as_str(),
            "restored cell text"
        );
        assert_eq!(
            cell.read(cx).selected_range,
            caret..caret,
            "restored cell selection"
        );
        assert_eq!(
            editor.pending_focus,
            Some(cell.entity_id()),
            "the restored cell must receive pending focus"
        );
    });
    for _ in 0..12 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a restored table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored table runtime")
            .rows[0][1]
            .clone();
        let bounds = cell
            .read(cx)
            .last_bounds
            .expect("restored cell must be painted");
        let (row_top, row_bottom) = cell.read_with(cx, |block, _| {
            let line_height = block.last_line_height;
            let lines = block
                .last_layout
                .as_ref()
                .expect("restored cell must have a layout");
            let line = lines.first().expect("restored cell must have a line");
            let offsets = shaped_row_offsets(line);
            let row_index = (0..offsets.len().saturating_sub(1))
                .find(|index| caret <= offsets[index + 1])
                .unwrap_or_else(|| offsets.len().saturating_sub(2));
            let row_top = bounds.top() + line_height * row_index as f32;
            (row_top, row_top + line_height)
        });
        let viewport = editor.scroll_handle.bounds();
        assert!(
            f32::from(row_top) >= f32::from(viewport.top()) - 1.0,
            "caret row top {:?} must be inside viewport top {:?}",
            row_top,
            viewport.top()
        );
        assert!(
            f32::from(row_bottom) <= f32::from(viewport.bottom()) + 1.0,
            "caret row bottom {:?} must be inside viewport bottom {:?}",
            row_bottom,
            viewport.bottom()
        );
    });
}

#[gpui::test]
async fn view_mode_round_trip_preserves_table_cell_selection_raw_markdown_span(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let markdown = ["| Name | Value |", "| --- | --- |", "| alpha | beta |"].join("\n");
    let (editor, cx) = cx.add_window_view(move |_window, cx| {
        Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Rendered mode: partial selection "et" inside the cell text "beta".
    editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[0][1]
            .clone();
        assert_eq!(cell.read(cx).display_text(), "beta");
        cell.update(cx, |block, _cx| {
            block.selected_range = 1..3;
            block.selection_reversed = false;
        });
        editor.active_entity_id = Some(cell.entity_id());
    });
    for _ in 0..2 {
        redraw(cx);
    }

    // Rendered -> Source: the identical raw-Markdown substring must be selected.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the first toggle must switch to source mode"
        );
        let raw = editor.document.raw_source_text(cx);
        let source = editor.document.first_root().expect("source root").read(cx);
        let range = source.selected_range.clone();
        assert!(
            !range.is_empty(),
            "the partial cell selection must survive the toggle to Source as a \
             selection, got {range:?}"
        );
        assert_eq!(
            &raw[range.start..range.end],
            "et",
            "the source selection must cover the identical raw-Markdown substring of \
             the in-cell span (measured slice: {:?}, range {range:?}, raw {raw:?})",
            &raw[range.start.min(raw.len())..range.end.min(raw.len())]
        );
        assert!(
            !source.selection_reversed,
            "the forward direction must survive Rendered -> Source"
        );
    });

    // Source -> Rendered: the identical in-cell span with the same direction.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..10 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Rendered),
            "the second toggle must switch back to rendered mode"
        );
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a restored table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored table runtime")
            .rows[0][1]
            .clone();
        let cell = cell.read(cx);
        assert_eq!(cell.display_text(), "beta", "restored cell text");
        let range = cell.selected_range.clone();
        assert_eq!(
            range, 1..3,
            "the restored selection must cover the identical in-cell span, got {range:?}"
        );
        assert_eq!(
            &cell.display_text()[range.start..range.end],
            "et",
            "the restored selection must still cover `et`"
        );
        assert!(
            !cell.selection_reversed,
            "the forward direction must survive the round trip"
        );
    });
}

#[gpui::test]
async fn view_mode_round_trip_preserves_reversed_table_cell_selection_raw_markdown_span(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let markdown = ["| Name | Value |", "| --- | --- |", "| alpha | beta |"].join("\n");
    let (editor, cx) = cx.add_window_view(move |_window, cx| {
        Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Rendered mode: reversed partial selection over "et" inside "beta".
    editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[0][1]
            .clone();
        assert_eq!(cell.read(cx).display_text(), "beta");
        cell.update(cx, |block, _cx| {
            block.selected_range = 1..3;
            block.selection_reversed = true;
        });
        editor.active_entity_id = Some(cell.entity_id());
    });
    for _ in 0..2 {
        redraw(cx);
    }

    // Rendered -> Source: the identical raw-Markdown substring, still reversed.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the first toggle must switch to source mode"
        );
        let raw = editor.document.raw_source_text(cx);
        let source = editor.document.first_root().expect("source root").read(cx);
        let range = source.selected_range.clone();
        assert!(
            !range.is_empty(),
            "the reversed cell selection must survive the toggle to Source as a \
             selection, got {range:?}"
        );
        assert_eq!(
            &raw[range.start..range.end],
            "et",
            "the source selection must cover the identical raw-Markdown substring of \
             the reversed in-cell span (measured slice: {:?}, range {range:?}, raw {raw:?})",
            &raw[range.start.min(raw.len())..range.end.min(raw.len())]
        );
        assert!(
            source.selection_reversed,
            "the reversed direction must survive Rendered -> Source"
        );
    });

    // Source -> Rendered: the identical in-cell span with the reversed direction.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..10 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Rendered),
            "the second toggle must switch back to rendered mode"
        );
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a restored table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored table runtime")
            .rows[0][1]
            .clone();
        let cell = cell.read(cx);
        assert_eq!(cell.display_text(), "beta", "restored cell text");
        let range = cell.selected_range.clone();
        assert_eq!(
            range, 1..3,
            "the restored selection must cover the identical in-cell span, got {range:?}"
        );
        assert_eq!(
            &cell.display_text()[range.start..range.end],
            "et",
            "the restored selection must still cover `et`"
        );
        assert!(
            cell.selection_reversed,
            "the reversed direction must survive the round trip"
        );
    });
}

#[gpui::test]
async fn view_mode_round_trip_restores_offscreen_table_cell_caret_row_within_viewport(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let mut lines: Vec<String> = Vec::new();
    for i in 0..8 {
        lines.push(format!("intro paragraph {i}"));
    }
    lines.push("| Name | Value |".to_string());
    lines.push("| --- | --- |".to_string());
    for i in 0..60 {
        lines.push(format!("| alpha {i} | beta {i} |"));
    }
    let markdown = lines.join("\n");
    let (editor, cx) = cx.add_window_view(move |_window, cx| {
        Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    let cell_id = editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[59][1]
            .clone();
        assert_eq!(cell.read(cx).display_text(), "beta 59");
        // Partial selection "ta" inside "beta 59".
        cell.update(cx, |block, _cx| {
            block.selected_range = 2..4;
        });
        editor.active_entity_id = Some(cell.entity_id());
        cell.entity_id()
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Scroll so the table's first body row sits at the viewport top: the caret
    // row (last body row) then lies far below and off screen.
    editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let first_cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[0][0]
            .clone();
        let bounds = first_cell
            .read(cx)
            .last_bounds
            .expect("first row must be painted");
        let viewport = editor.scroll_handle.bounds();
        let desired = editor.scroll_handle.offset().y + (viewport.top() - bounds.top());
        editor.set_vertical_scroll_offset(desired, cx);
    });
    for _ in 0..4 {
        redraw(cx);
    }

    // Precondition: the caret cell is painted and starts below the viewport.
    editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[59][1]
            .clone();
        assert_eq!(cell.entity_id(), cell_id, "the caret cell must be the same cell");
        let viewport = editor.scroll_handle.bounds();
        let cell = cell.read(cx);
        let bounds = cell.last_bounds.expect("caret cell must be painted");
        assert!(
            f32::from(bounds.top()) > f32::from(viewport.bottom()),
            "caret cell top {:?} must start below viewport bottom {:?} before the \
             round trip",
            bounds.top(),
            viewport.bottom()
        );
    });

    // Rendered -> Source: the identical raw-Markdown substring must be selected.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the first toggle must switch to source mode"
        );
        let raw = editor.document.raw_source_text(cx);
        let source = editor.document.first_root().expect("source root").read(cx);
        let range = source.selected_range.clone();
        assert!(
            !range.is_empty(),
            "the partial cell selection must survive the toggle to Source as a \
             selection, got {range:?}"
        );
        assert!(
            range.end <= raw.len(),
            "the source selection {range:?} must stay inside the raw document of \
             length {}",
            raw.len()
        );
        assert_eq!(
            &raw[range.start..range.end],
            "ta",
            "the source selection must cover the identical raw-Markdown substring \
             of the offscreen in-cell span (range {range:?})"
        );
    });

    // In source mode, scroll so the table's header line sits at the viewport
    // top (line 9: eight intro lines, the blank separator line, then the table
    // header). The source anchor captured by the return toggle then lies inside
    // the caret's own table span, not at the unrelated document head.
    editor.update(cx, |editor, cx| {
        let source = editor
            .document
            .first_root()
            .expect("source document root")
            .clone();
        let line_top_offset = {
            let block = source.read(cx);
            let bounds = block.last_bounds.expect("source block must be painted");
            let line_height = block.last_line_height;
            let line_top = block
                .last_layout
                .as_ref()
                .expect("source layout")
                .iter()
                .take(9)
                .fold(gpui::px(0.0), |height, line| {
                    height + line.size(line_height).height
                });
            bounds.top() + line_top
        };
        let viewport = editor.scroll_handle.bounds();
        let desired = editor.scroll_handle.offset().y + (viewport.top() - line_top_offset);
        editor.set_vertical_scroll_offset(desired, cx);
    });
    for _ in 0..4 {
        redraw(cx);
    }

    // Source -> Rendered.
    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(
            matches!(editor.view_mode, ViewMode::Rendered),
            "the second toggle must switch back to rendered mode"
        );
        let restored_cell = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a restored table root block must exist")
            .clone()
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored table runtime")
            .rows[59][1]
            .clone();
        assert_eq!(
            editor.pending_focus,
            Some(restored_cell.entity_id()),
            "the restored cell must receive pending focus"
        );
        assert_eq!(
            restored_cell.read(cx).selected_range,
            2..4,
            "restored cell selection"
        );
    });
    for _ in 0..10 {
        redraw(cx);
    }

    // The restored caret row's painted bounds must lie inside the viewport.
    editor.update(cx, |editor, cx| {
        let restored_cell = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a restored table root block must exist")
            .clone()
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored table runtime")
            .rows[59][1]
            .clone();
        let cell = restored_cell.read(cx);
        assert_eq!(cell.display_text(), "beta 59", "restored cell text");
        let range = cell.selected_range.clone();
        assert_eq!(range, 2..4, "restored cell selection");
        assert_eq!(
            &cell.display_text()[range.start..range.end],
            "ta",
            "the restored selection must still cover `ta`"
        );
        let bounds = cell.last_bounds.expect("restored cell must be painted");
        let (row_top, row_bottom) = restored_cell.read_with(cx, |block, _| {
            let line_height = block.last_line_height;
            let lines = block
                .last_layout
                .as_ref()
                .expect("restored cell must have a layout");
            let line = lines.first().expect("restored cell must have a line");
            let offsets = shaped_row_offsets(line);
            let row_index = (0..offsets.len().saturating_sub(1))
                .find(|index| 2 <= offsets[index + 1])
                .unwrap_or_else(|| offsets.len().saturating_sub(2));
            let row_top = bounds.top() + line_height * row_index as f32;
            (row_top, row_top + line_height)
        });
        let viewport = editor.scroll_handle.bounds();
        assert!(
            f32::from(row_top) >= f32::from(viewport.top()) - 1.0,
            "restored caret row top {:?} must be inside viewport top {:?}",
            row_top,
            viewport.top()
        );
        assert!(
            f32::from(row_bottom) <= f32::from(viewport.bottom()) + 1.0,
            "restored caret row bottom {:?} must be inside viewport bottom {:?}",
            row_bottom,
            viewport.bottom()
        );
    });
}

#[gpui::test]
async fn view_mode_round_trip_keeps_viewport_fixed_for_visible_table_cell_caret(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    let mut lines: Vec<String> = Vec::new();
    for i in 0..60 {
        lines.push(format!("intro paragraph {i}"));
    }
    lines.push("| Name | Value |".to_string());
    lines.push("| --- | --- |".to_string());
    lines.push("| alpha | beta |".to_string());
    lines.push("| gamma | delta |".to_string());
    let markdown = lines.join("\n");
    let (editor, cx) = cx.add_window_view(move |_window, cx| {
        Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[1][1]
            .clone();
        assert_eq!(cell.read(cx).display_text(), "delta");
        // Partial selection "el" inside "delta".
        cell.update(cx, |block, _cx| {
            block.selected_range = 1..3;
        });
        editor.active_entity_id = Some(cell.entity_id());
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Position the viewport so the caret cell's bottom sits about 10px above
    // the viewport bottom: fully visible but within 20px of the edge.
    editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[1][1]
            .clone();
        let bounds = cell.read(cx).last_bounds.expect("cell painted");
        let viewport = editor.scroll_handle.bounds();
        let desired = editor.scroll_handle.offset().y
            + (viewport.bottom() - gpui::px(10.0) - bounds.bottom());
        editor.set_vertical_scroll_offset(desired, cx);
    });
    for _ in 0..4 {
        redraw(cx);
    }

    let (offset_before, cell_top_before) = editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[1][1]
            .clone();
        let bounds = cell.read(cx).last_bounds.expect("cell painted");
        let viewport = editor.scroll_handle.bounds();
        assert!(
            f32::from(bounds.top()) >= f32::from(viewport.top()),
            "caret cell top {:?} must be inside viewport top {:?}",
            bounds.top(),
            viewport.top()
        );
        assert!(
            f32::from(bounds.bottom()) <= f32::from(viewport.bottom()),
            "caret cell bottom {:?} must be inside viewport bottom {:?}",
            bounds.bottom(),
            viewport.bottom()
        );
        (editor.scroll_handle.offset().y, bounds.top())
    });

    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    assert!(
        matches!(editor.read_with(cx, |editor, _| editor.view_mode), ViewMode::Source),
        "the first toggle must switch to source mode"
    );
    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(
            matches!(editor.view_mode, ViewMode::Rendered),
            "the second toggle must switch back to rendered mode"
        );
    });
    for _ in 0..10 {
        redraw(cx);
    }

    // The already-visible caret row must not move the viewport.
    editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a restored table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored table runtime")
            .rows[1][1]
            .clone();
        let cell = cell.read(cx);
        assert_eq!(cell.display_text(), "delta", "restored cell text");
        let range = cell.selected_range.clone();
        assert_eq!(range, 1..3, "restored cell selection");
        assert_eq!(
            &cell.display_text()[range.start..range.end],
            "el",
            "the restored selection must still cover `el`"
        );
        let offset_after = editor.scroll_handle.offset().y;
        assert!(
            (f32::from(offset_after) - f32::from(offset_before)).abs() <= 0.5,
            "the scroll offset must not move when the caret row was already visible: \
             before {:?}, after {:?}",
            offset_before,
            offset_after
        );
        let bounds = cell.last_bounds.expect("restored cell must be painted");
        let viewport = editor.scroll_handle.bounds();
        assert!(
            (f32::from(bounds.top()) - f32::from(cell_top_before)).abs() <= 0.5,
            "the painted caret cell top must not move when it was already visible: \
             before {:?}, after {:?}",
            cell_top_before,
            bounds.top()
        );
        assert!(
            f32::from(bounds.top()) >= f32::from(viewport.top()) - 1.0
                && f32::from(bounds.bottom()) <= f32::from(viewport.bottom()) + 1.0,
            "restored caret cell {:?} must stay inside viewport {:?}",
            bounds,
            viewport
        );
    });
}






#[gpui::test]
async fn view_mode_round_trip_empty_cell_row_preserves_selection(cx: &mut TestAppContext) {
    init_editor_test_app(cx);
    for reversed in [false, true] {
        let markdown = "\n\n| Name | Value |\n| --- | --- |\n| alpha | beta |".to_string();
        let (editor, cx) = cx
            .add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None));
        for _ in 0..3 {
            redraw(cx);
        }
        editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
        for _ in 0..4 {
            redraw(cx);
        }
        editor.update(cx, |editor, cx| {
            assert!(matches!(editor.view_mode, ViewMode::Source));
            let source = editor.document.first_root().expect("source root").clone();
            source.update(cx, |block, cx| {
                let text = block.display_text().to_string();
                let row_start = text.find("| alpha").expect("fixture must contain the row");
                block.replace_text_in_visible_range(
                    row_start..text.len(),
                    "| |beta|",
                    None,
                    false,
                    cx,
                );
            });
        });
        for _ in 0..3 {
            redraw(cx);
        }
        editor.update(cx, |editor, cx| {
            let raw = editor.document.raw_source_text(cx);
            let last_line = raw.lines().last().expect("source must have a final row");
            assert!(
                last_line.contains("| |beta|"),
                "actual final row: {last_line:?}"
            );
            assert!(last_line.contains("beta"));
            let cell_start = raw.find("beta").expect("raw fixture must contain `beta`");
            let et_start = cell_start + 1;
            let source = editor.document.first_root().expect("source root").clone();
            source.update(cx, |block, _cx| {
                block.selected_range = et_start..et_start + 2;
                block.selection_reversed = reversed;
            });
            editor.active_entity_id = Some(source.entity_id());
        });
        for _ in 0..2 {
            redraw(cx);
        }
        editor.read_with(cx, |editor, cx| {
            let raw = editor.document.raw_source_text(cx);
            let source = editor.document.first_root().expect("source root").read(cx);
            let range = source.selected_range.clone();
            assert_eq!(&raw[range.start..range.end], "et");
            assert_eq!(source.selection_reversed, reversed);
        });

        editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
        for _ in 0..8 {
            redraw(cx);
        }
        editor.read_with(cx, |editor, cx| {
            assert!(matches!(editor.view_mode, ViewMode::Rendered));
            let canonical = editor.document.markdown_text(cx);
            assert!(
                canonical.lines().any(|line| {
                    let cells: Vec<_> = line
                        .trim()
                        .trim_matches('|')
                        .split('|')
                        .map(str::trim)
                        .collect();
                    cells.as_slice() == ["", "beta"]
                }),
                "canonical Markdown must contain the empty-cell row: {canonical:?}"
            );
            let table = editor
                .document
                .root_blocks()
                .iter()
                .find(|block| block.read(cx).kind() == BlockKind::Table)
                .expect("a restored table root block must exist")
                .clone();
            let table = table.read(cx);
            let row = &table
                .table_runtime
                .as_ref()
                .expect("restored table runtime")
                .rows[0];
            assert!(row[0].read(cx).display_text().is_empty());
            let cell = row[1].read(cx);
            assert_eq!(cell.display_text(), "beta");
            let range = cell.selected_range.clone();
            assert!(
                !range.is_empty(),
                "rendered selection must not collapse: {range:?}"
            );
            assert_eq!(
                &cell.display_text()[range.start..range.end],
                "et",
                "rendered range {range:?}, canonical {canonical:?}"
            );
            assert_eq!(cell.selection_reversed, reversed);
        });

        editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
        for _ in 0..8 {
            redraw(cx);
        }
        editor.read_with(cx, |editor, cx| {
            assert!(matches!(editor.view_mode, ViewMode::Source));
            let raw = editor.document.raw_source_text(cx);
            let source = editor.document.first_root().expect("source root").read(cx);
            let range = source.selected_range.clone();
            assert!(
                !range.is_empty(),
                "source selection must not collapse: {range:?}"
            );
            assert_eq!(&raw[range.start..range.end], "et", "source range {range:?}");
            assert_eq!(source.selection_reversed, reversed);
        });
    }
}

#[gpui::test]
async fn source_mode_escaped_pipe_cell_preserves_selection_on_toggle(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    for reversed in [false, true] {
        let markdown = "\n\n| Name | Value |\n| --- | --- |\n| alpha | beta |".to_string();
        let (editor, cx) = cx
            .add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None));
        for _ in 0..3 {
            redraw(cx);
        }

        editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
        for _ in 0..4 {
            redraw(cx);
        }

        editor.update(cx, |editor, cx| {
            assert!(matches!(editor.view_mode, ViewMode::Source));
            let source = editor.document.first_root().expect("source root").clone();
            source.update(cx, |block, cx| {
                let text = block.display_text().to_string();
                let row_start = text.find("| alpha").expect("fixture must contain the row");
                block.replace_text_in_visible_range(
                    row_start..text.len(),
                    "|alpha|beta\\||",
                    None,
                    false,
                    cx,
                );
            });
        });
        for _ in 0..3 {
            redraw(cx);
        }

        editor.update(cx, |editor, cx| {
            let raw = editor.document.raw_source_text(cx);
            let last_line = raw.lines().last().expect("source must have a final row");
            assert!(
                last_line.contains("beta\\|"),
                "actual final row: {last_line:?}"
            );
            let cells = crate::components::markdown::table::table_row_cells_with_spans(last_line)
                .expect("the raw final row must still parse as a table row");
            assert_eq!(cells.len(), 2, "the raw final row must still have exactly two cells");
        });

        editor.update(cx, |editor, cx| {
            let raw = editor.document.raw_source_text(cx);
            let cell_start = raw.find("beta").expect("raw fixture must contain `beta`") + 1;
            let source = editor.document.first_root().expect("source root").clone();
            source.update(cx, |block, _cx| {
                block.selected_range = cell_start..cell_start + 2;
                block.selection_reversed = reversed;
            });
            editor.active_entity_id = Some(source.entity_id());
        });
        for _ in 0..2 {
            redraw(cx);
        }
        editor.read_with(cx, |editor, cx| {
            let raw = editor.document.raw_source_text(cx);
            let source = editor.document.first_root().expect("source root").read(cx);
            let range = source.selected_range.clone();
            assert_eq!(&raw[range.start..range.end], "et");
            assert_eq!(source.selection_reversed, reversed);
        });

        editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
        for _ in 0..8 {
            redraw(cx);
        }
        editor.read_with(cx, |editor, cx| {
            assert!(matches!(editor.view_mode, ViewMode::Rendered));
            let canonical = editor.document.markdown_text(cx);
            assert!(
                canonical.contains("beta\\|"),
                "canonical Markdown must carry the escaped pipe, got {canonical:?}"
            );
            let table = editor
                .document
                .root_blocks()
                .iter()
                .find(|block| block.read(cx).kind() == BlockKind::Table)
                .expect("a restored table root block must exist")
                .clone();
            let table = table.read(cx);
            let row = &table
                .table_runtime
                .as_ref()
                .expect("restored table runtime")
                .rows[0];
            assert_eq!(row[0].read(cx).display_text(), "alpha");
            let cell = row[1].read(cx);
            assert_eq!(cell.display_text(), "beta|");
            let range = cell.selected_range.clone();
            assert!(
                !range.is_empty(),
                "rendered selection must not collapse: {range:?}"
            );
            assert_eq!(
                &cell.display_text()[range.start..range.end],
                "et",
                "rendered range {range:?}, canonical {canonical:?}"
            );
            assert_eq!(cell.selection_reversed, reversed);
        });

        editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
        for _ in 0..8 {
            redraw(cx);
        }
        editor.read_with(cx, |editor, cx| {
            assert!(matches!(editor.view_mode, ViewMode::Source));
            let raw = editor.document.raw_source_text(cx);
            let source = editor.document.first_root().expect("source root").read(cx);
            let range = source.selected_range.clone();
            assert!(
                !range.is_empty(),
                "source selection must not collapse: {range:?}"
            );
            assert_eq!(&raw[range.start..range.end], "et", "source range {range:?}");
            assert_eq!(source.selection_reversed, reversed);
        });
    }
}

#[gpui::test]
async fn source_mode_leading_blank_lines_preserve_table_cell_selection_on_toggle(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    // Leading blank lines and noncanonical trailing padding: the source-mode
    // selection lives in raw-source coordinates, but the rebuilt rendered tree
    // serializes canonical Markdown where those bytes shift. The restore must
    // translate the snapshot onto the canonical text before resolving it.
    let markdown = "\n\n| Name | Value |\n| --- | --- |\n| alpha | beta  |".to_string();
    let (editor, cx) = cx.add_window_view(move |_window, cx| {
        Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Source-first: toggle into Source mode, then make the raw source
    // noncanonical (tight pipes plus trailing padding on the last row) so the
    // snapshot coordinates genuinely differ from the canonical rebuild.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..4 {
        redraw(cx);
    }
    editor.update(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the first toggle must switch to source mode"
        );
        let source = editor.document.first_root().expect("source root").clone();
        source.update(cx, |block, cx| {
            let text = block.display_text().to_string();
            let row_start = text.find("| alpha").expect("fixture must contain the row");
            block.replace_text_in_visible_range(
                row_start..text.len(),
                "|alpha|beta  |",
                None,
                false,
                cx,
            );
        });
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Select the partial substring `et` inside the last cell's raw text
    // (`beta  `), reversed so the direction must survive the round trip too.
    editor.update(cx, |editor, cx| {
        let raw = editor.document.raw_source_text(cx);
        let source = editor.document.first_root().expect("source root").clone();
        let cell_start = raw.find("beta").expect("raw fixture must contain `beta`");
        let et_start = cell_start + 1;
        source.update(cx, |block, _cx| {
            block.selected_range = et_start..et_start + 2;
            block.selection_reversed = true;
        });
        editor.active_entity_id = Some(source.entity_id());
    });
    for _ in 0..2 {
        redraw(cx);
    }

    // Source -> Rendered: the resolved rendered selection must map back to the
    // identical substring of the canonical Markdown, with the reversed flag
    // preserved.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Rendered),
            "the second toggle must switch back to rendered mode"
        );
        let canonical = editor.document.markdown_text(cx);
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a restored table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored table runtime")
            .rows[0][1]
            .clone();
        let cell = cell.read(cx);
        assert_eq!(cell.display_text(), "beta", "restored cell text");
        let range = cell.selected_range.clone();
        assert!(
            !range.is_empty(),
            "the partial selection must survive Source -> Rendered, got {range:?}"
        );
        assert_eq!(
            &cell.display_text()[range.start..range.end],
            "et",
            "the resolved rendered selection must cover the identical substring of \
             the canonical Markdown (range {range:?}, canonical {canonical:?})"
        );
        assert!(
            cell.selection_reversed,
            "the reversed direction must survive Source -> Rendered"
        );
    });

    // Rendered -> Source: toggling back must select the same substring again.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the third toggle must switch back to source mode"
        );
        let raw = editor.document.raw_source_text(cx);
        let source = editor.document.first_root().expect("source root").read(cx);
        let range = source.selected_range.clone();
        assert!(
            !range.is_empty(),
            "the partial selection must survive Rendered -> Source, got {range:?}"
        );
        assert_eq!(
            &raw[range.start..range.end],
            "et",
            "the restored source selection must again cover `et` (range {range:?})"
        );
        assert!(
            source.selection_reversed,
            "the reversed direction must survive the round trip"
        );
    });
}

#[gpui::test]
async fn source_mode_row_without_final_pipe_preserves_selection_on_toggle(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    // Gate-2 end-to-end regression: a table body row whose raw source omits
    // the optional final pipe (`| alpha | beta`). The canonical Markdown
    // rebuild re-pads the row, so the Source->Rendered selection restore must
    // translate the raw-source snapshot onto the canonical text and resolve to
    // the identical substring instead of the whole row, an empty range, or a
    // shifted span.
    let markdown = "\n\n| Name | Value |\n| --- | --- |\n| alpha | beta".to_string();
    let (editor, cx) = cx.add_window_view(move |_window, cx| {
        Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Source-first: toggle into Source mode so the source root exists.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..4 {
        redraw(cx);
    }
    editor.update(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the first toggle must switch to source mode"
        );
    });

    // Select the partial substring `et` inside `beta` of the last row, derived
    // from the block's actual display text.
    editor.update(cx, |editor, cx| {
        let source = editor.document.first_root().expect("source root").clone();
        let et_start = source.read(cx).display_text().find("beta").expect(
            "fixture must contain `beta` in the final row",
        ) + 1;
        source.update(cx, |block, _cx| {
            block.selected_range = et_start..et_start + 2;
            block.selection_reversed = false;
        });
        editor.active_entity_id = Some(source.entity_id());
    });
    editor.update(cx, |editor, cx| {
        let raw = editor.document.raw_source_text(cx);
        let source = editor.document.first_root().expect("source root").read(cx);
        let range = source.selected_range.clone();
        assert_eq!(
            &raw[range.start..range.end],
            "et",
            "the fixture selection must cover `et` in the raw source (range {range:?})"
        );
    });
    for _ in 0..2 {
        redraw(cx);
    }

    // Source -> Rendered: the restored rendered selection must resolve to the
    // identical substring of the canonical Markdown, direction preserved.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Rendered),
            "the second toggle must switch back to rendered mode"
        );
        let canonical = editor.document.markdown_text(cx);
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a restored table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored table runtime")
            .rows[0][1]
            .clone();
        let cell = cell.read(cx);
        assert_eq!(cell.display_text(), "beta", "restored cell text");
        let range = cell.selected_range.clone();
        assert!(
            !range.is_empty(),
            "the partial selection must survive Source -> Rendered, got {range:?}"
        );
        assert_eq!(
            &cell.display_text()[range.start..range.end],
            "et",
            "the resolved rendered selection must cover the identical substring of \
             the canonical Markdown (range {range:?}, canonical {canonical:?})"
        );
        assert!(
            !cell.selection_reversed,
            "a forward selection must stay forward across Source -> Rendered"
        );
    });

    // Rendered -> Source: toggling back must select the same substring again.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the third toggle must switch back to source mode"
        );
        let raw = editor.document.raw_source_text(cx);
        let source = editor.document.first_root().expect("source root").read(cx);
        let range = source.selected_range.clone();
        assert!(
            !range.is_empty(),
            "the partial selection must survive Rendered -> Source, got {range:?}"
        );
        assert_eq!(
            &raw[range.start..range.end],
            "et",
            "the restored source selection must again cover `et` (range {range:?})"
        );
        assert!(
            !source.selection_reversed,
            "a forward selection must stay forward across the round trip"
        );
    });

    // Repeat with a reversed selection: the direction must survive both
    // toggle directions without the endpoints being swapped.
    editor.update(cx, |editor, cx| {
        let source = editor.document.first_root().expect("source root").clone();
        source.update(cx, |block, _cx| {
            block.selection_reversed = true;
        });
        editor.active_entity_id = Some(source.entity_id());
    });
    for _ in 0..2 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Rendered),
            "the fourth toggle must switch back to rendered mode"
        );
        let canonical = editor.document.markdown_text(cx);
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a restored table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored table runtime")
            .rows[0][1]
            .clone();
        let cell = cell.read(cx);
        assert_eq!(cell.display_text(), "beta", "restored cell text");
        let range = cell.selected_range.clone();
        assert!(
            !range.is_empty(),
            "the reversed partial selection must survive Source -> Rendered, got {range:?}"
        );
        assert_eq!(
            &cell.display_text()[range.start..range.end],
            "et",
            "the reversed rendered selection must cover the identical substring of \
             the canonical Markdown (range {range:?}, canonical {canonical:?})"
        );
        assert!(
            cell.selection_reversed,
            "the reversed direction must survive Source -> Rendered"
        );
    });

    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the fifth toggle must switch back to source mode"
        );
        let raw = editor.document.raw_source_text(cx);
        let source = editor.document.first_root().expect("source root").read(cx);
        let range = source.selected_range.clone();
        assert!(
            !range.is_empty(),
            "the reversed partial selection must survive Rendered -> Source, got {range:?}"
        );
        assert_eq!(
            &raw[range.start..range.end],
            "et",
            "the restored source selection must again cover `et` (range {range:?})"
        );
        assert!(
            source.selection_reversed,
            "the reversed direction must survive the round trip"
        );
    });
}

#[gpui::test]
async fn source_mode_autolink_body_row_preserves_selection_on_toggle(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    for reversed in [false, true] {
        // A two-column table whose final body row omits the opening (and
        // closing) pipe and begins with an autolink.
        let markdown = "\n\n| Name | Value |\n| --- | --- |\n<https://example.com> | beta".to_string();
        let (editor, cx) = cx
            .add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None));
        for _ in 0..3 {
            redraw(cx);
        }

        // Rendered mode: the pipeless autolink row stays inside the table.
        editor.read_with(cx, |editor, cx| {
            let table = editor
                .document
                .root_blocks()
                .iter()
                .find(|block| block.read(cx).kind() == BlockKind::Table)
                .expect("a table root block must exist")
                .clone();
            let table = table.read(cx);
            let rows = &table
                .table_runtime
                .as_ref()
                .expect("table runtime must exist")
                .rows;
            assert_eq!(
                rows.len(),
                1,
                "the pipeless autolink row must remain a single body row"
            );
            let row = &rows[0];
            let first = row[0].read(cx).display_text().to_string();
            assert!(
                first.contains("https://example.com"),
                "first cell must contain the autolink destination: {first:?}"
            );
            assert_eq!(row[1].read(cx).display_text(), "beta");
        });

        // Source-first: toggle into Source mode so the source root exists.
        editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
        for _ in 0..4 {
            redraw(cx);
        }
        editor.update(cx, |editor, cx| {
            assert!(
                matches!(editor.view_mode, ViewMode::Source),
                "the first toggle must switch to source mode"
            );
            let raw = editor.document.raw_source_text(cx);
            let last_line = raw.lines().last().expect("source must have a final row");
            assert!(
                last_line.contains("beta"),
                "actual final row: {last_line:?}"
            );
            assert!(
                last_line.contains("https://example.com"),
                "actual final row: {last_line:?}"
            );
        });

        // Select the partial substring `et` inside `beta`, derived from the
        // raw source text.
        editor.update(cx, |editor, cx| {
            let raw = editor.document.raw_source_text(cx);
            let source = editor.document.first_root().expect("source root").clone();
            let cell_start = raw
                .find("beta")
                .expect("raw fixture must contain `beta`")
                + 1;
            source.update(cx, |block, _cx| {
                block.selected_range = cell_start..cell_start + 2;
                block.selection_reversed = reversed;
            });
            editor.active_entity_id = Some(source.entity_id());
        });
        for _ in 0..2 {
            redraw(cx);
        }
        editor.read_with(cx, |editor, cx| {
            let raw = editor.document.raw_source_text(cx);
            let source = editor.document.first_root().expect("source root").read(cx);
            let range = source.selected_range.clone();
            assert_eq!(&raw[range.start..range.end], "et");
            assert_eq!(source.selection_reversed, reversed);
        });

        // Source -> Rendered: the pipeless autolink row and the partial
        // selection must both survive.
        editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
        for _ in 0..8 {
            redraw(cx);
        }
        editor.read_with(cx, |editor, cx| {
            assert!(
                matches!(editor.view_mode, ViewMode::Rendered),
                "the second toggle must switch back to rendered mode"
            );
            let canonical = editor.document.markdown_text(cx);
            assert!(
                canonical.lines().any(|line| {
                    let cells: Vec<_> = line
                        .trim()
                        .trim_matches('|')
                        .split('|')
                        .map(str::trim)
                        .collect();
                    cells.contains(&"<https://example.com>") && cells.contains(&"beta")
                }),
                "canonical Markdown must contain the autolink row: {canonical:?}"
            );
            let table = editor
                .document
                .root_blocks()
                .iter()
                .find(|block| block.read(cx).kind() == BlockKind::Table)
                .expect("a restored table root block must exist")
                .clone();
            let table = table.read(cx);
            let rows = &table
                .table_runtime
                .as_ref()
                .expect("restored table runtime")
                .rows;
            assert_eq!(
                rows.len(),
                1,
                "the pipeless autolink row must remain a single body row"
            );
            let row = &rows[0];
            let first = row[0].read(cx).display_text().to_string();
            assert!(
                first.contains("https://example.com"),
                "first cell must contain the autolink destination: {first:?}"
            );
            let cell = row[1].read(cx);
            assert_eq!(cell.display_text(), "beta");
            let range = cell.selected_range.clone();
            assert!(
                !range.is_empty(),
                "rendered selection must not collapse: {range:?}"
            );
            assert_eq!(
                &cell.display_text()[range.start..range.end],
                "et",
                "rendered range {range:?}, canonical {canonical:?}"
            );
            assert_eq!(cell.selection_reversed, reversed);
        });

        // Rendered -> Source: toggling back must select the same substring
        // again with the direction preserved.
        editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
        for _ in 0..8 {
            redraw(cx);
        }
        editor.read_with(cx, |editor, cx| {
            assert!(
                matches!(editor.view_mode, ViewMode::Source),
                "the third toggle must switch back to source mode"
            );
            let raw = editor.document.raw_source_text(cx);
            let source = editor.document.first_root().expect("source root").read(cx);
            let range = source.selected_range.clone();
            assert!(
                !range.is_empty(),
                "source selection must not collapse: {range:?}"
            );
            assert_eq!(&raw[range.start..range.end], "et", "source range {range:?}");
            assert_eq!(source.selection_reversed, reversed);
        });
    }
}

#[gpui::test]
async fn view_mode_threshold_body_row_preserves_selection_on_toggle(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    for reversed in [false, true] {
        // A two-column table whose final body row omits the opening (and
        // closing) pipe and begins with a numeric threshold `<10 kg`.
        let markdown = "\n\n| Name | Value |\n| --- | --- |\n<10 kg | beta".to_string();
        let (editor, cx) = cx
            .add_window_view(move |_window, cx| Editor::from_markdown(cx, markdown.clone(), None));
        for _ in 0..3 {
            redraw(cx);
        }

        // Rendered mode: the pipeless threshold row stays inside the table.
        editor.read_with(cx, |editor, cx| {
            let table = editor
                .document
                .root_blocks()
                .iter()
                .find(|block| block.read(cx).kind() == BlockKind::Table)
                .expect("a table root block must exist")
                .clone();
            let table = table.read(cx);
            let rows = &table
                .table_runtime
                .as_ref()
                .expect("table runtime must exist")
                .rows;
            assert_eq!(
                rows.len(),
                1,
                "the pipeless threshold row must remain a single body row"
            );
            let row = &rows[0];
            let first = row[0].read(cx).display_text().to_string();
            assert!(
                first.contains("10 kg"),
                "first cell must contain the numeric threshold: {first:?}"
            );
            assert_eq!(row[1].read(cx).display_text(), "beta");
        });

        // Source-first: toggle into Source mode so the source root exists.
        editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
        for _ in 0..4 {
            redraw(cx);
        }
        editor.update(cx, |editor, cx| {
            assert!(
                matches!(editor.view_mode, ViewMode::Source),
                "the first toggle must switch to source mode"
            );
            let raw = editor.document.raw_source_text(cx);
            let last_line = raw
                .lines()
                .rev()
                .find(|line| !line.trim().is_empty())
                .expect("source must have a final non-blank row");
            assert!(
                last_line.contains("10 kg"),
                "actual final row: {last_line:?}"
            );
            assert!(
                last_line.contains("beta"),
                "actual final row: {last_line:?}"
            );
            assert!(
                last_line.contains("10 kg") && last_line.contains("beta"),
                "the threshold body row must survive into source: {last_line:?}"
            );
        });

        // Select the partial substring `et` inside `beta`, derived from the
        // raw source text.
        editor.update(cx, |editor, cx| {
            let raw = editor.document.raw_source_text(cx);
            let source = editor.document.first_root().expect("source root").clone();
            let cell_start = raw
                .find("beta")
                .expect("raw fixture must contain `beta`")
                + 1;
            source.update(cx, |block, _cx| {
                block.selected_range = cell_start..cell_start + 2;
                block.selection_reversed = reversed;
            });
            editor.active_entity_id = Some(source.entity_id());
        });
        for _ in 0..2 {
            redraw(cx);
        }
        editor.read_with(cx, |editor, cx| {
            let raw = editor.document.raw_source_text(cx);
            let source = editor.document.first_root().expect("source root").read(cx);
            let range = source.selected_range.clone();
            assert_eq!(&raw[range.start..range.end], "et");
            assert_eq!(source.selection_reversed, reversed);
        });

        // Source -> Rendered: the pipeless threshold row and the partial
        // selection must both survive.
        editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
        for _ in 0..8 {
            redraw(cx);
        }
        editor.read_with(cx, |editor, cx| {
            assert!(
                matches!(editor.view_mode, ViewMode::Rendered),
                "the second toggle must switch back to rendered mode"
            );
            let canonical = editor.document.markdown_text(cx);
            assert!(
                canonical.lines().any(|line| {
                    let cells: Vec<_> = line
                        .trim()
                        .trim_matches('|')
                        .split('|')
                        .map(str::trim)
                        .collect();
                    cells
                        .iter()
                        .any(|cell| *cell == "beta")
                        && cells.iter().any(|cell| cell.contains("10 kg"))
                }),
                "canonical Markdown must contain the threshold row: {canonical:?}"
            );
            let table = editor
                .document
                .root_blocks()
                .iter()
                .find(|block| block.read(cx).kind() == BlockKind::Table)
                .expect("a restored table root block must exist")
                .clone();
            let table = table.read(cx);
            let rows = &table
                .table_runtime
                .as_ref()
                .expect("restored table runtime")
                .rows;
            assert_eq!(
                rows.len(),
                1,
                "the pipeless threshold row must remain a single body row"
            );
            let row = &rows[0];
            let first = row[0].read(cx).display_text().to_string();
            assert!(
                first.contains("10 kg"),
                "first cell must contain the numeric threshold: {first:?}"
            );
            let cell = row[1].read(cx);
            assert_eq!(cell.display_text(), "beta");
            let range = cell.selected_range.clone();
            assert!(
                !range.is_empty(),
                "rendered selection must not collapse: {range:?}"
            );
            assert_eq!(
                &cell.display_text()[range.start..range.end],
                "et",
                "rendered range {range:?}, canonical {canonical:?}"
            );
            assert_eq!(cell.selection_reversed, reversed);
        });

        // Rendered -> Source: toggling back must select the same substring
        // again with the direction preserved.
        editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
        for _ in 0..8 {
            redraw(cx);
        }
        editor.read_with(cx, |editor, cx| {
            assert!(
                matches!(editor.view_mode, ViewMode::Source),
                "the third toggle must switch back to source mode"
            );
            let raw = editor.document.raw_source_text(cx);
            let source = editor.document.first_root().expect("source root").read(cx);
            let range = source.selected_range.clone();
            assert!(
                !range.is_empty(),
                "source selection must not collapse: {range:?}"
            );
            assert_eq!(&raw[range.start..range.end], "et", "source range {range:?}");
            assert_eq!(source.selection_reversed, reversed);
        });
    }
}

#[gpui::test]
async fn source_mode_heading_after_table_stays_a_heading_across_toggle(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    // Gate-2 end-to-end regression: an ATX heading containing a pipe follows a
    // table body row with no blank line between them. The heading must parse
    // as its own block (never absorbed into the table region), and that
    // separation must survive a Rendered -> Source -> Rendered round trip
    // together with the table row's selection.
    let markdown =
        "\n\n| Name | Value |\n| --- | --- |\n| alpha | beta |\n# Status | Notes".to_string();
    let (editor, cx) = cx.add_window_view(move |_window, cx| {
        Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Rendered mode: the parsed tree separates the table from the heading.
    editor.read_with(cx, |editor, cx| {
        let blocks = editor.document.root_blocks();
        let table = blocks
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("the fixture must render a table root block")
            .clone();
        let rows = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows
            .clone();
        assert_eq!(
            rows.len(),
            1,
            "the table must have exactly one body row, got {rows:?}"
        );
        let cells: Vec<String> = rows[0]
            .iter()
            .map(|cell| cell.read(cx).display_text().to_string())
            .collect();
        assert_eq!(cells, vec!["alpha".to_string(), "beta".to_string()]);
        let heading = blocks
            .iter()
            .find(|block| matches!(block.read(cx).kind(), BlockKind::Heading { level: 1 }))
            .expect("the heading must render as its own root block")
            .clone();
        assert_eq!(
            heading.read(cx).display_text(),
            "Status | Notes",
            "the heading must carry the pipe-bearing text without the marker"
        );
    });

    // Toggle to Source mode and select the `et` bytes of `beta` in the raw
    // source, with the direction cleared.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..4 {
        redraw(cx);
    }
    editor.update(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the first toggle must switch to source mode"
        );
        let raw = editor.document.raw_source_text(cx);
        let source = editor.document.first_root().expect("source root").clone();
        let cell_start = raw.find("beta").expect("raw fixture must contain `beta`");
        let et_start = cell_start + 1;
        source.update(cx, |block, _cx| {
            block.selected_range = et_start..et_start + 2;
            block.selection_reversed = false;
        });
        editor.active_entity_id = Some(source.entity_id());
    });
    for _ in 0..2 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        let raw = editor.document.raw_source_text(cx);
        let source = editor.document.first_root().expect("source root").read(cx);
        let range = source.selected_range.clone();
        assert_eq!(
            &raw[range.start..range.end],
            "et",
            "the source selection must cover the `et` bytes (range {range:?})"
        );
    });

    // Toggle back to Rendered: the rebuilt tree must still separate the table
    // from the heading, and the canonical Markdown must keep the heading as a
    // heading line rather than a table row.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Rendered),
            "the second toggle must switch back to rendered mode"
        );
        let blocks = editor.document.root_blocks();
        let table = blocks
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a restored table root block must exist")
            .clone();
        let rows = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored table runtime")
            .rows
            .clone();
        assert_eq!(
            rows.len(),
            1,
            "the restored table must still have exactly one body row, got {rows:?}"
        );
        assert_eq!(
            rows[0][1].read(cx).display_text(),
            "beta",
            "the restored table's second cell must still read `beta`"
        );
        let heading = blocks
            .iter()
            .find(|block| matches!(block.read(cx).kind(), BlockKind::Heading { level: 1 }))
            .expect("a separate heading root block must survive the round trip")
            .clone();
        assert_eq!(
            heading.read(cx).display_text(),
            "Status | Notes",
            "the restored heading must still carry `Status | Notes`"
        );
        let canonical = editor.document.markdown_text(cx);
        assert!(
            canonical.lines().any(|line| line == "# Status | Notes"),
            "the canonical Markdown must keep the heading line, got {canonical:?}"
        );
        assert!(
            !canonical
                .lines()
                .any(|line| line.starts_with("| #")),
            "the heading must not be folded into a table row, got {canonical:?}"
        );
    });

    // Toggle to Source again: the raw source must still hold the heading line
    // immediately after the table row, and the restored selection must still
    // be exactly `et`.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the third toggle must switch back to source mode"
        );
        let raw = editor.document.raw_source_text(cx);
        let row_start = raw
            .find("| alpha")
            .expect("raw source must still contain the table row");
        let row_end = raw[row_start..]
            .find('\n')
            .map(|offset| row_start + offset)
            .expect("the table row must end with a newline");
        // Canonical block serialization separates the table from the heading
        // with a blank line; the heading must be the next non-blank line and
        // must not have been folded into another table row.
        let after_row = raw[row_end..]
            .lines()
            .find(|line| !line.trim().is_empty())
            .expect("some line must follow the table row");
        assert_eq!(
            after_row, "# Status | Notes",
            "the heading line must directly follow the table row, got {raw:?}"
        );
        let source = editor.document.first_root().expect("source root").read(cx);
        let range = source.selected_range.clone();
        assert_eq!(
            &raw[range.start..range.end],
            "et",
            "the restored source selection must still be exactly `et` (range {range:?})"
        );
    });
}

#[gpui::test]
async fn source_mode_heading_after_table_pipeless_stays_a_heading_across_toggle(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    // Gate-2 end-to-end regression: an ATX heading containing a pipe follows a
    // pipeless table body row with no blank line between them. The heading
    // must parse as its own block (never absorbed into the pipeless table
    // region), and that separation must survive a Rendered -> Source ->
    // Rendered round trip together with the table row's selection.
    let markdown =
        "\n\nName | Value\n--- | ---\nalpha | beta\n# Status | Notes".to_string();
    let (editor, cx) = cx.add_window_view(move |_window, cx| {
        Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Rendered mode: the parsed tree separates the table from the heading.
    editor.read_with(cx, |editor, cx| {
        let blocks = editor.document.root_blocks();
        let table = blocks
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("the fixture must render a table root block")
            .clone();
        let rows = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows
            .clone();
        assert_eq!(
            rows.len(),
            1,
            "the table must have exactly one body row, got {rows:?}"
        );
        let cells: Vec<String> = rows[0]
            .iter()
            .map(|cell| cell.read(cx).display_text().to_string())
            .collect();
        assert_eq!(cells, vec!["alpha".to_string(), "beta".to_string()]);
        let heading = blocks
            .iter()
            .find(|block| matches!(block.read(cx).kind(), BlockKind::Heading { level: 1 }))
            .expect("the heading must render as its own root block")
            .clone();
        assert_eq!(
            heading.read(cx).display_text(),
            "Status | Notes",
            "the heading must carry the pipe-bearing text without the marker"
        );
    });

    // Toggle to Source mode and select the `et` bytes of `beta` in the raw
    // source, with the direction cleared.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..4 {
        redraw(cx);
    }
    editor.update(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the first toggle must switch to source mode"
        );
        let raw = editor.document.raw_source_text(cx);
        let source = editor.document.first_root().expect("source root").clone();
        let cell_start = raw.find("beta").expect("raw fixture must contain `beta`");
        let et_start = cell_start + 1;
        source.update(cx, |block, _cx| {
            block.selected_range = et_start..et_start + 2;
            block.selection_reversed = false;
        });
        editor.active_entity_id = Some(source.entity_id());
    });
    for _ in 0..2 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        let raw = editor.document.raw_source_text(cx);
        let source = editor.document.first_root().expect("source root").read(cx);
        let range = source.selected_range.clone();
        assert_eq!(
            &raw[range.start..range.end],
            "et",
            "the source selection must cover the `et` bytes (range {range:?})"
        );
    });

    // Toggle back to Rendered: the rebuilt tree must still separate the table
    // from the heading, and the canonical Markdown must keep the heading as a
    // heading line rather than a table row.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Rendered),
            "the second toggle must switch back to rendered mode"
        );
        let blocks = editor.document.root_blocks();
        let table = blocks
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a restored table root block must exist")
            .clone();
        let rows = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored table runtime")
            .rows
            .clone();
        assert_eq!(
            rows.len(),
            1,
            "the restored table must still have exactly one body row, got {rows:?}"
        );
        assert_eq!(
            rows[0][1].read(cx).display_text(),
            "beta",
            "the restored table's second cell must still read `beta`"
        );
        let heading = blocks
            .iter()
            .find(|block| matches!(block.read(cx).kind(), BlockKind::Heading { level: 1 }))
            .expect("a separate heading root block must survive the round trip")
            .clone();
        assert_eq!(
            heading.read(cx).display_text(),
            "Status | Notes",
            "the restored heading must still carry `Status | Notes`"
        );
        let canonical = editor.document.markdown_text(cx);
        assert!(
            canonical.lines().any(|line| line == "# Status | Notes"),
            "the canonical Markdown must keep the heading line, got {canonical:?}"
        );
        assert!(
            !canonical
                .lines()
                .any(|line| line.starts_with("| #")),
            "the heading must not be folded into a table row, got {canonical:?}"
        );
    });

    // Toggle to Source again: the raw source must still hold the heading line
    // immediately after the table row, and the restored selection must still
    // be exactly `et`.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the third toggle must switch back to source mode"
        );
        let raw = editor.document.raw_source_text(cx);
        let row_line = raw
            .lines()
            .position(|line| line.contains("alpha") && line.contains("beta"))
            .expect("raw source must still contain the table row");
        // Canonical block serialization separates the table from the heading
        // with a blank line; the heading must be the next non-blank line and
        // must not have been folded into another table row.
        let after_row = raw
            .lines()
            .skip(row_line + 1)
            .find(|line| !line.trim().is_empty())
            .expect("some line must follow the table row");
        assert_eq!(
            after_row, "# Status | Notes",
            "the heading line must directly follow the table row, got {raw:?}"
        );
        let source = editor.document.first_root().expect("source root").read(cx);
        let range = source.selected_range.clone();
        assert_eq!(
            &raw[range.start..range.end],
            "et",
            "the restored source selection must still be exactly `et` (range {range:?})"
        );
    });
}

#[gpui::test]
async fn source_mode_row_without_opening_pipe_preserves_selection_on_toggle(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    // Gate-2 end-to-end regression: the final table body row's raw source
    // omits the optional opening pipe (`alpha | beta |`). The canonical
    // Markdown rebuild re-pads the row with an opening pipe, so the
    // Source->Rendered selection restore must translate the raw-source
    // snapshot onto the canonical text and resolve to the identical substring
    // instead of the whole cell, an empty range, or a shifted span. The row
    // must also remain a table body row (not demoted to a paragraph).
    let markdown = "\n\n| Name | Value |\n| --- | --- |\n| alpha | beta |".to_string();
    let (editor, cx) = cx.add_window_view(move |_window, cx| {
        Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Source-first: toggle into Source mode so the source root exists.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..4 {
        redraw(cx);
    }
    editor.update(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the first toggle must switch to source mode"
        );
    });

    // Rewrite the whole final body row through the block's edit path so the
    // raw text ends with a row at column 0 whose opening pipe is omitted.
    editor.update(cx, |editor, cx| {
        let source = editor.document.first_root().expect("source root").clone();
        source.update(cx, |block, cx| {
            let text = block.display_text().to_string();
            let row_start = text.rfind("| alpha").expect("fixture must contain the row");
            block.replace_text_in_visible_range(
                row_start..text.len(),
                "alpha | beta |",
                None,
                false,
                cx,
            );
        });
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Precondition from the buffer's actual text: the last line no longer
    // starts with `|` and still contains `beta`.
    editor.update(cx, |editor, cx| {
        let raw = editor.document.raw_source_text(cx);
        let last_line = raw.lines().last().expect("raw source must have a last line");
        assert!(
            !last_line.starts_with('|'),
            "the final row must omit the opening pipe, got {last_line:?}"
        );
        assert!(
            last_line.contains("beta"),
            "the final row must still contain `beta`, got {last_line:?}"
        );
    });

    // Select the partial substring `et` inside `beta` of the last row, derived
    // from the source block's actual display text.
    editor.update(cx, |editor, cx| {
        let source = editor.document.first_root().expect("source root").clone();
        let et_start = source.read(cx).display_text().find("beta").expect(
            "fixture must contain `beta` in the final row",
        ) + 1;
        source.update(cx, |block, _cx| {
            block.selected_range = et_start..et_start + 2;
            block.selection_reversed = false;
        });
        editor.active_entity_id = Some(source.entity_id());
    });
    editor.update(cx, |editor, cx| {
        let raw = editor.document.raw_source_text(cx);
        let source = editor.document.first_root().expect("source root").read(cx);
        let range = source.selected_range.clone();
        assert_eq!(
            &raw[range.start..range.end],
            "et",
            "the fixture selection must cover `et` in the raw source (range {range:?})"
        );
    });
    for _ in 0..2 {
        redraw(cx);
    }

    // Source -> Rendered: the restored rendered selection must resolve to the
    // identical substring of the canonical Markdown, direction preserved.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Rendered),
            "the second toggle must switch back to rendered mode"
        );
        let canonical = editor.document.markdown_text(cx);
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a restored table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored table runtime")
            .rows[0][1]
            .clone();
        let cell = cell.read(cx);
        assert_eq!(cell.display_text(), "beta", "restored cell text");
        let range = cell.selected_range.clone();
        assert!(
            !range.is_empty(),
            "the partial selection must survive Source -> Rendered, got {range:?}"
        );
        assert_eq!(
            &cell.display_text()[range.start..range.end],
            "et",
            "the resolved rendered selection must cover the identical substring of \
             the canonical Markdown (range {range:?}, canonical {canonical:?})"
        );
        assert!(
            !cell.selection_reversed,
            "a forward selection must stay forward across Source -> Rendered"
        );
        assert!(
            canonical.contains("| alpha | beta |") || canonical.contains("alpha | beta |"),
            "the canonical Markdown must contain a `| alpha | beta |`-shaped row, \
             got {canonical:?}"
        );
    });

    // Rendered -> Source: toggling back must select the same substring again.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the third toggle must switch back to source mode"
        );
        let raw = editor.document.raw_source_text(cx);
        let source = editor.document.first_root().expect("source root").read(cx);
        let range = source.selected_range.clone();
        assert!(
            !range.is_empty(),
            "the partial selection must survive Rendered -> Source, got {range:?}"
        );
        assert_eq!(
            &raw[range.start..range.end],
            "et",
            "the restored source selection must again cover `et` (range {range:?})"
        );
        assert!(
            !source.selection_reversed,
            "a forward selection must stay forward across the round trip"
        );
    });

    // Repeat with a reversed selection: the direction must survive both
    // toggle directions without the endpoints being swapped.
    editor.update(cx, |editor, cx| {
        let source = editor.document.first_root().expect("source root").clone();
        source.update(cx, |block, _cx| {
            block.selection_reversed = true;
        });
        editor.active_entity_id = Some(source.entity_id());
    });
    for _ in 0..2 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Rendered),
            "the fourth toggle must switch back to rendered mode"
        );
        let canonical = editor.document.markdown_text(cx);
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a restored table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored table runtime")
            .rows[0][1]
            .clone();
        let cell = cell.read(cx);
        assert_eq!(cell.display_text(), "beta", "restored cell text");
        let range = cell.selected_range.clone();
        assert!(
            !range.is_empty(),
            "the reversed partial selection must survive Source -> Rendered, got {range:?}"
        );
        assert_eq!(
            &cell.display_text()[range.start..range.end],
            "et",
            "the reversed rendered selection must cover the identical substring of \
             the canonical Markdown (range {range:?}, canonical {canonical:?})"
        );
        assert!(
            cell.selection_reversed,
            "the reversed direction must survive Source -> Rendered"
        );
    });

    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the fifth toggle must switch back to source mode"
        );
        let raw = editor.document.raw_source_text(cx);
        let source = editor.document.first_root().expect("source root").read(cx);
        let range = source.selected_range.clone();
        assert!(
            !range.is_empty(),
            "the reversed partial selection must survive Rendered -> Source, got {range:?}"
        );
        assert_eq!(
            &raw[range.start..range.end],
            "et",
            "the restored source selection must again cover `et` (range {range:?})"
        );
        assert!(
            source.selection_reversed,
            "the reversed direction must survive the round trip"
        );
    });
}

#[gpui::test]
async fn source_mode_trailing_spaces_after_closing_pipe_preserves_selection_on_toggle(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    // Gate-2 end-to-end regression: the last body row's closing pipe is
    // followed by trailing spaces (`| alpha | beta |  `). The canonical
    // Markdown rebuild may normalize that padding, so the Source->Rendered
    // selection restore must translate the raw-source snapshot onto the
    // canonical text and resolve to the identical substring instead of the
    // whole cell, an empty range, or a shifted span such as ` b`/`bet`.
    let markdown = "\n\n| Name | Value |\n| --- | --- |\n| alpha | beta |  ".to_string();
    let (editor, cx) = cx.add_window_view(move |_window, cx| {
        Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Source-first: toggle into Source mode so the source root exists.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..4 {
        redraw(cx);
    }
    editor.update(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the first toggle must switch to source mode"
        );
    });

    // Derive the selection offsets from the source block's actual display text:
    // the partial substring `et` inside `beta` of the last row.
    editor.update(cx, |editor, cx| {
        let source = editor.document.first_root().expect("source root").clone();
        let et_start = source.read(cx).display_text().find("beta").expect(
            "fixture must contain `beta` in the final row",
        ) + 1;
        source.update(cx, |block, _cx| {
            block.selected_range = et_start..et_start + 2;
            block.selection_reversed = false;
        });
        editor.active_entity_id = Some(source.entity_id());
    });

    // Precondition: the raw source slice for the selected range is exactly `et`.
    editor.update(cx, |editor, cx| {
        let raw = editor.document.raw_source_text(cx);
        let source = editor.document.first_root().expect("source root").read(cx);
        let range = source.selected_range.clone();
        assert_eq!(
            &raw[range.start..range.end],
            "et",
            "the fixture selection must cover `et` in the raw source (range {range:?})"
        );
    });
    for _ in 0..2 {
        redraw(cx);
    }

    // Source -> Rendered: the restored rendered selection must resolve to the
    // identical substring of the canonical Markdown, direction preserved.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Rendered),
            "the second toggle must switch back to rendered mode"
        );
        let canonical = editor.document.markdown_text(cx);
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a restored table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored table runtime")
            .rows[0][1]
            .clone();
        let cell = cell.read(cx);
        assert_eq!(cell.display_text(), "beta", "restored cell text");
        let range = cell.selected_range.clone();
        assert!(
            !range.is_empty(),
            "the partial selection must survive Source -> Rendered, got {range:?}"
        );
        assert_eq!(
            &cell.display_text()[range.start..range.end],
            "et",
            "the resolved rendered selection must cover the identical substring of \n             the canonical Markdown (range {range:?}, canonical {canonical:?})"
        );
        assert!(
            !cell.selection_reversed,
            "a forward selection must stay forward across Source -> Rendered"
        );
    });

    // Rendered -> Source: toggling back must select the same substring again.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the third toggle must switch back to source mode"
        );
        let raw = editor.document.raw_source_text(cx);
        let source = editor.document.first_root().expect("source root").read(cx);
        let range = source.selected_range.clone();
        assert!(
            !range.is_empty(),
            "the partial selection must survive Rendered -> Source, got {range:?}"
        );
        assert_eq!(
            &raw[range.start..range.end],
            "et",
            "the restored source selection must again cover `et` (range {range:?})"
        );
        assert!(
            !source.selection_reversed,
            "a forward selection must stay forward across the round trip"
        );
    });

    // Repeat with a reversed selection: the direction must survive both
    // toggle directions without the endpoints being swapped.
    editor.update(cx, |editor, cx| {
        let source = editor.document.first_root().expect("source root").clone();
        source.update(cx, |block, _cx| {
            block.selection_reversed = true;
        });
        editor.active_entity_id = Some(source.entity_id());
    });
    for _ in 0..2 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Rendered),
            "the fourth toggle must switch back to rendered mode"
        );
        let canonical = editor.document.markdown_text(cx);
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a restored table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("restored table runtime")
            .rows[0][1]
            .clone();
        let cell = cell.read(cx);
        assert_eq!(cell.display_text(), "beta", "restored cell text");
        let range = cell.selected_range.clone();
        assert!(
            !range.is_empty(),
            "the reversed partial selection must survive Source -> Rendered, got {range:?}"
        );
        assert_eq!(
            &cell.display_text()[range.start..range.end],
            "et",
            "the reversed rendered selection must cover the identical substring of \n             the canonical Markdown (range {range:?}, canonical {canonical:?})"
        );
        assert!(
            cell.selection_reversed,
            "the reversed direction must survive Source -> Rendered"
        );
    });

    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the fifth toggle must switch back to source mode"
        );
        let raw = editor.document.raw_source_text(cx);
        let source = editor.document.first_root().expect("source root").read(cx);
        let range = source.selected_range.clone();
        assert!(
            !range.is_empty(),
            "the reversed partial selection must survive Rendered -> Source, got {range:?}"
        );
        assert_eq!(
            &raw[range.start..range.end],
            "et",
            "the restored source selection must again cover `et` (range {range:?})"
        );
        assert!(
            source.selection_reversed,
            "the reversed direction must survive the round trip"
        );
    });
}

#[gpui::test]
async fn view_mode_toggle_trailing_newline_keeps_caret_at_canonical_end_on_toggle(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    // Gate-2 end-to-end regression: pressing Enter at EOF in Source mode
    // appends a trailing newline to the raw source, but the canonical Markdown
    // rebuild drops it. The snapshot restore must translate the caret onto the
    // canonical document end (the end of the last paragraph), never onto
    // offset 0 / the start of the last line.
    let (editor, cx) = cx.add_window_view(|_window, cx| {
        Editor::from_markdown(cx, "alpha\n\nbeta".to_string(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Source-first: toggle into Source mode so the source root exists.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..4 {
        redraw(cx);
    }
    editor.update(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the first toggle must switch to source mode"
        );
        let source = editor.document.first_root().expect("source root").clone();
        editor.active_entity_id = Some(source.entity_id());
    });

    // (a) Enter at EOF: park the caret at the end of the raw source text and
    // insert the newline through the block's own Enter path.
    let raw_before =
        editor.read_with(cx, |editor, cx| editor.document.raw_source_text(cx));
    editor.update_in(cx, |editor, window, cx| {
        let source = editor.document.first_root().expect("source root").clone();
        editor.focus_block(source.entity_id());
        source.update(cx, |block, block_cx| {
            let len = block.display_text().len();
            block.selected_range = len..len;
            block.selection_reversed = false;
            block.on_newline(&Newline, window, block_cx);
        });
    });
    for _ in 0..3 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        let raw = editor.document.raw_source_text(cx);
        assert!(
            raw.ends_with('\n'),
            "Enter at EOF must append a trailing newline to the raw source, got {raw:?}"
        );
        assert_eq!(
            raw, raw_before.clone() + "\n",
            "the raw source must be exactly the previous text plus one newline"
        );
    });

    // Source -> Rendered: the restored caret must sit at the canonical
    // document end, i.e. the end of the last paragraph's text.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Rendered),
            "the second toggle must switch back to rendered mode"
        );
        let canonical = editor.document.markdown_text(cx);
        assert!(
            !canonical.ends_with('\n'),
            "the canonical Markdown must not carry a trailing blank line, got {canonical:?}"
        );
        let focused_id = editor
            .active_entity_id
            .expect("the toggle must restore an active entity");
        let block = editor
            .focusable_entity_by_id(focused_id)
            .expect("the restored active entity must resolve to a block");
        let block = block.read(cx);
        let range = block.selected_range.clone();
        assert!(
            range.is_empty(),
            "the restored caret must be collapsed, got {range:?}"
        );
        assert_eq!(
            range.start, block.display_text().len(),
            "the restored caret must sit at the end of the focused block's text \
             (range {range:?}, text {:?}, canonical {canonical:?})",
            block.display_text()
        );
        assert_ne!(
            range.start, 0,
            "the restored caret must never land at offset 0 / the start of the last line"
        );
    });

    // Rendered -> Source: toggling back must keep the caret at the document
    // end of the raw source (the end of the text, past the trailing newline).
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the third toggle must switch back to source mode"
        );
        let raw = editor.document.raw_source_text(cx);
        let source = editor.document.first_root().expect("source root").read(cx);
        let range = source.selected_range.clone();
        assert!(
            range.is_empty(),
            "the restored caret must stay collapsed, got {range:?}"
        );
        assert!(
            range.start == raw.len() || range.start + 1 == raw.len(),
            "the restored caret must sit at the document end of the raw source \
             (range {range:?}, raw {raw:?}): either at the very end or on the \
             line before the trailing newline"
        );
    });

    // (b) Non-empty tail selection: starting again from Source mode, select
    // from inside the last line's content through the end of the raw source.
    let tail_start = editor.read_with(cx, |editor, cx| {
        let raw = editor.document.raw_source_text(cx);
        let beta = raw.rfind("beta").expect("fixture must contain the last paragraph");
        beta + 2 // the `ta` bytes of `beta`
    });
    editor.update(cx, |editor, cx| {
        let raw = editor.document.raw_source_text(cx);
        let source = editor.document.first_root().expect("source root").clone();
        editor.focus_block(source.entity_id());
        source.update(cx, |block, _cx| {
            block.selected_range = tail_start..raw.len();
            block.selection_reversed = false;
        });
        editor.active_entity_id = Some(source.entity_id());
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Source -> Rendered with `selection_reversed = false`: the restored
    // selection must cover exactly the tail substring with its end at the
    // last block's text end.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Rendered),
            "the second toggle must switch back to rendered mode"
        );
        let canonical = editor.document.markdown_text(cx);
        let focused_id = editor
            .active_entity_id
            .expect("the toggle must restore an active entity");
        let block = editor
            .focusable_entity_by_id(focused_id)
            .expect("the restored active entity must resolve to a block");
        let block = block.read(cx);
        let range = block.selected_range.clone();
        assert!(
            !range.is_empty(),
            "the tail selection must survive Source -> Rendered, got {range:?}"
        );
        assert_eq!(
            &block.display_text()[range.clone()],
            "ta",
            "the restored rendered selection must cover exactly the tail substring \
             (range {range:?}, canonical {canonical:?})"
        );
        assert_eq!(
            range.end, block.display_text().len(),
            "the selection end must sit at the last block's text end \
             (range {range:?}, text {:?})",
            block.display_text()
        );
        assert!(
            !block.selection_reversed,
            "the forward direction must be preserved for selection_reversed = false"
        );
        assert!(
            range.start < range.end,
            "the endpoints must not swap for the forward direction, got {range:?}"
        );
    });

    // Toggle back to Source, re-select the same tail range in the reversed
    // direction, and toggle to Rendered again: the direction must survive and
    // the endpoints must not swap.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.update(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the third toggle must switch back to source mode"
        );
        let raw = editor.document.raw_source_text(cx);
        let beta = raw.rfind("beta").expect("fixture must contain the last paragraph");
        let source = editor.document.first_root().expect("source root").clone();
        editor.focus_block(source.entity_id());
        source.update(cx, |block, _cx| {
            block.selected_range = (beta + 2)..raw.len();
            block.selection_reversed = true;
        });
        editor.active_entity_id = Some(source.entity_id());
    });
    for _ in 0..3 {
        redraw(cx);
    }
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.read_with(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Rendered),
            "the fourth toggle must switch back to rendered mode"
        );
        let canonical = editor.document.markdown_text(cx);
        let focused_id = editor
            .active_entity_id
            .expect("the toggle must restore an active entity");
        let block = editor
            .focusable_entity_by_id(focused_id)
            .expect("the restored active entity must resolve to a block");
        let block = block.read(cx);
        let range = block.selected_range.clone();
        assert!(
            !range.is_empty(),
            "the reversed tail selection must survive Source -> Rendered, got {range:?}"
        );
        assert_eq!(
            &block.display_text()[range.clone()],
            "ta",
            "the reversed selection must still cover exactly the tail substring \
             (range {range:?}, canonical {canonical:?})"
        );
        assert_eq!(
            range.end, block.display_text().len(),
            "the selection end must still sit at the last block's text end \
             (range {range:?})"
        );
        assert!(
            block.selection_reversed,
            "the reversed direction must be preserved for selection_reversed = true"
        );
        assert!(
            range.start < range.end,
            "the endpoints must not swap for the reversed direction, got {range:?}"
        );
    });
}

#[gpui::test]
async fn view_mode_toggle_reveals_caret_pushed_below_viewport_in_source_mode(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);
    // The link destination wraps across several source rows, so toggling to
    // Source pushes the caret paragraph below the viewport even though the
    // viewport anchor sits at the document head. The restored caret row must
    // be revealed inside the visible viewport bounds.
    let long_destination = "https://example.com/".to_string()
        + &"segment/".repeat(24)
        + &"a".repeat(40);
    let markdown = format!(
        "[velotype]({long_destination})\n\nThe caret paragraph sits below the wrapped link."
    );
    let (editor, cx) = cx.add_window_view(move |_window, cx| {
        Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Viewport at the document head; caret in the paragraph below the link.
    editor.update(cx, |editor, cx| {
        editor
            .scroll_handle
            .set_offset(gpui::point(gpui::px(0.0), gpui::px(0.0)));
        let paragraph = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).display_text().starts_with("The caret paragraph"))
            .expect("the caret paragraph root block must exist")
            .clone();
        let paragraph_id = paragraph.entity_id();
        editor.focus_block(paragraph_id);
    });
    for _ in 0..4 {
        redraw(cx);
    }

    // Precondition: in rendered mode the caret paragraph is fully visible at
    // the document head.
    let paragraph_bounds = editor.update(cx, |editor, cx| {
        let paragraph = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).display_text().starts_with("The caret paragraph"))
            .expect("the caret paragraph root block must exist")
            .clone();
        let bounds = paragraph
            .read(cx)
            .last_bounds
            .expect("caret paragraph must be painted");
        let viewport = editor.scroll_handle.bounds();
        assert!(
            f32::from(bounds.top()) >= f32::from(viewport.top()) - 1.0
                && f32::from(bounds.bottom()) <= f32::from(viewport.bottom()) + 1.0,
            "caret paragraph {bounds:?} must be visible at the document head before \
             the toggle (viewport {viewport:?})"
        );
        bounds
    });

    // Rendered -> Source: the wrapped link rows push the caret row down; the
    // restore must reveal the caret row inside the viewport.
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..10 {
        redraw(cx);
    }
    editor.update(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the first toggle must switch to source mode"
        );
        let source = editor.document.first_root().expect("source root").clone();
        let bounds = source
            .read(cx)
            .active_range_or_cursor_bounds()
            .expect("restored caret bounds in source mode");
        let viewport = editor.scroll_handle.bounds();
        assert!(
            f32::from(bounds.top()) >= f32::from(viewport.top()) - 1.0
                && f32::from(bounds.bottom()) <= f32::from(viewport.bottom()) + 1.0,
            "restored caret row {bounds:?} must lie inside the visible viewport \
             {viewport:?} after the toggle (pre-toggle paragraph was {paragraph_bounds:?})"
        );
    });

    // Control: with the caret row already fully visible in the target mode,
    // toggling must leave the scroll offset unchanged. Park the caret on the
    // link's first source row (visible at the document head in both modes).
    editor.update(cx, |editor, cx| {
        editor.toggle_view_mode(cx);
        assert!(
            matches!(editor.view_mode, ViewMode::Rendered),
            "the second toggle must switch back to rendered mode"
        );
    });
    for _ in 0..8 {
        redraw(cx);
    }
    let offset_before = editor.update(cx, |editor, cx| {
        let link = editor
            .document
            .root_blocks()
            .first()
            .expect("link root block")
            .clone();
        link.update(cx, |block, cx| block.move_to(0, cx));
        editor.active_entity_id = Some(link.entity_id());
        let bounds = link.read(cx).last_bounds.expect("link must be painted");
        let viewport = editor.scroll_handle.bounds();
        assert!(
            f32::from(bounds.top()) >= f32::from(viewport.top()) - 1.0
                && f32::from(bounds.bottom()) <= f32::from(viewport.bottom()) + 1.0,
            "link row {bounds:?} must be fully visible for the control case \
             (viewport {viewport:?})"
        );
        editor.scroll_handle.offset().y
    });
    for _ in 0..3 {
        redraw(cx);
    }
    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    editor.update(cx, |editor, cx| {
        assert!(
            matches!(editor.view_mode, ViewMode::Source),
            "the third toggle must switch back to source mode"
        );
        let offset_after = editor.scroll_handle.offset().y;
        assert!(
            (f32::from(offset_after) - f32::from(offset_before)).abs() <= 0.5,
            "the scroll offset must not move when the caret row was already fully \
             visible: before {offset_before:?}, after {offset_after:?}"
        );
        let source = editor.document.first_root().expect("source root").clone();
        let bounds = source
            .read(cx)
            .active_range_or_cursor_bounds()
            .expect("restored caret bounds in source mode");
        let viewport = editor.scroll_handle.bounds();
        assert!(
            f32::from(bounds.top()) >= f32::from(viewport.top()) - 1.0
                && f32::from(bounds.bottom()) <= f32::from(viewport.bottom()) + 1.0,
            "restored caret row {bounds:?} must stay inside the viewport {viewport:?}"
        );
    });
}

#[gpui::test]
async fn view_mode_toggle_reveals_table_cell_selection_from_unrelated_anchor(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);

    // A tall document: intro paragraphs, a table with trailing pipes, then
    // several trailing paragraphs so the document spans many screens.
    let mut lines: Vec<String> = Vec::new();
    for i in 0..40 {
        lines.push(format!("intro paragraph {i}"));
    }
    lines.push("| Name | Value |".to_string());
    lines.push("| --- | --- |".to_string());
    for i in 0..8 {
        lines.push(format!("| alpha {i} | beta {i} |"));
    }
    for i in 0..40 {
        lines.push(format!("trailing paragraph {i}"));
    }
    let markdown = lines.join("\n");
    let (editor, cx) = cx.add_window_view(move |_window, cx| {
        Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Select the partial substring "et" inside a table cell ("beta 2").
    editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[2][1]
            .clone();
        let display_text = cell.read(cx).display_text().to_string();
        let start = display_text
            .find("et")
            .expect("cell text must contain the 'et' substring");
        cell.update(cx, |block, _cx| {
            block.selected_range = start..start + 2;
            block.selection_reversed = false;
        });
        editor.active_entity_id = Some(cell.entity_id());
    });
    for _ in 0..3 {
        redraw(cx);
    }

    // Frame the cell first so it is painted, then scroll to the very top of
    // the document so the anchor is unrelated to the table: neither the cell
    // nor the table may intersect the viewport.
    editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[2][1]
            .clone();
        let bounds = cell.read(cx).last_bounds.expect("cell must be painted");
        let viewport = editor.scroll_handle.bounds();
        let desired = editor.scroll_handle.offset().y + (viewport.top() - bounds.top());
        editor.set_vertical_scroll_offset(desired, cx);
    });
    for _ in 0..3 {
        redraw(cx);
    }
    editor.update(cx, |editor, _cx| {
        editor
            .scroll_handle
            .set_offset(gpui::point(gpui::px(0.0), gpui::px(0.0)));
    });
    for _ in 0..3 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[2][1]
            .clone();
        let viewport = editor.scroll_handle.bounds();
        let intersects = |bounds: gpui::Bounds<gpui::Pixels>| {
            f32::from(bounds.top()) < f32::from(viewport.bottom())
                && f32::from(bounds.bottom()) > f32::from(viewport.top())
        };
        // An unpainted block (last_bounds == None) was never framed by the
        // outgoing viewport, which also satisfies the off-screen precondition.
        if let Some(table_bounds) = table.read(cx).last_bounds {
            assert!(
                !intersects(table_bounds),
                "table bounds {table_bounds:?} must not intersect viewport {viewport:?} before \
                 the toggle"
            );
        }
        if let Some(cell_bounds) = cell.read(cx).last_bounds {
            assert!(
                !intersects(cell_bounds),
                "cell bounds {cell_bounds:?} must not intersect viewport {viewport:?} before \
                 the toggle"
            );
        }
    });

    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    assert!(
        matches!(
            editor.read_with(cx, |editor, _| editor.view_mode),
            ViewMode::Source
        ),
        "the toggle must switch to source mode"
    );

    // From real painted geometry, the restored caret line must sit inside the
    // visible viewport even though the outgoing anchor was unrelated to it.
    editor.update(cx, |editor, cx| {
        let source = editor
            .document
            .first_root()
            .expect("source block")
            .clone();
        let block = source.read(cx);
        let last_bounds = block.last_bounds.expect("source block must be painted");
        let last_layout = block
            .last_layout
            .as_ref()
            .expect("source mode populates last_layout");
        let last_line_height = block.last_line_height;
        let display_text = block.display_text().to_string();
        let selected_range = block.selected_range.clone();
        let selection_reversed = block.selection_reversed;
        let head = if selection_reversed {
            selected_range.start
        } else {
            selected_range.end
        };
        let line_index = display_text[..head.min(display_text.len())]
            .match_indices('\n')
            .count();
        let line_top = last_layout
            .iter()
            .take(line_index)
            .map(|line| line.size(last_line_height).height)
            .fold(gpui::px(0.0), |acc, height| acc + height);
        let line_height_total = last_layout[line_index].size(last_line_height).height;
        let row_top = last_bounds.top() + line_top;
        let row_bottom = row_top + line_height_total;
        let viewport = editor.scroll_handle.bounds();
        assert!(
            f32::from(row_top) >= f32::from(viewport.top()) - 1.0,
            "restored Source caret line must be inside the viewport: row top {:?}, viewport \
             top {:?}",
            row_top,
            viewport.top()
        );
        assert!(
            f32::from(row_bottom) <= f32::from(viewport.bottom()) + 1.0,
            "restored Source caret line must be inside the viewport: row bottom {:?}, viewport \
             bottom {:?}",
            row_bottom,
            viewport.bottom()
        );
        // The reveal must not mask a selection shift: the restored selection
        // must still be exactly the intended source substring.
        assert_eq!(
            &display_text[selected_range.clone()],
            "et",
            "restored source selection must still be the original 'et' substring"
        );
    });
}

#[gpui::test]
async fn view_mode_toggle_table_cell_selection_visible_anchor_control(
    cx: &mut TestAppContext,
) {
    init_editor_test_app(cx);

    // Control case: with the table cell selection already visible in the
    // viewport before the toggle, the scroll offset must not move.
    let mut lines: Vec<String> = Vec::new();
    for i in 0..8 {
        lines.push(format!("intro paragraph {i}"));
    }
    lines.push("| Name | Value |".to_string());
    lines.push("| --- | --- |".to_string());
    for i in 0..8 {
        lines.push(format!("| alpha {i} | beta {i} |"));
    }
    for i in 0..8 {
        lines.push(format!("trailing paragraph {i}"));
    }
    let markdown = lines.join("\n");
    let (editor, cx) = cx.add_window_view(move |_window, cx| {
        Editor::from_markdown(cx, markdown.clone(), None)
    });
    for _ in 0..3 {
        redraw(cx);
    }

    editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[2][1]
            .clone();
        let display_text = cell.read(cx).display_text().to_string();
        let start = display_text
            .find("et")
            .expect("cell text must contain the 'et' substring");
        cell.update(cx, |block, _cx| {
            block.selected_range = start..start + 2;
            block.selection_reversed = false;
        });
        editor.active_entity_id = Some(cell.entity_id());
    });
    for _ in 0..3 {
        redraw(cx);
    }

    let offset_before = editor.update(cx, |editor, cx| {
        let table = editor
            .document
            .root_blocks()
            .iter()
            .find(|block| block.read(cx).kind() == BlockKind::Table)
            .expect("a table root block must exist")
            .clone();
        let cell = table
            .read(cx)
            .table_runtime
            .as_ref()
            .expect("table runtime")
            .rows[2][1]
            .clone();
        let bounds = cell.read(cx).last_bounds.expect("cell must be painted");
        let viewport = editor.scroll_handle.bounds();
        assert!(
            f32::from(bounds.top()) >= f32::from(viewport.top())
                && f32::from(bounds.bottom()) <= f32::from(viewport.bottom()),
            "caret cell {bounds:?} must be fully visible in viewport {viewport:?} before the \
             toggle"
        );
        editor.scroll_handle.offset().y
    });

    editor.update(cx, |editor, cx| editor.toggle_view_mode(cx));
    for _ in 0..8 {
        redraw(cx);
    }
    assert!(
        matches!(
            editor.read_with(cx, |editor, _| editor.view_mode),
            ViewMode::Source
        ),
        "the toggle must switch to source mode"
    );

    editor.update(cx, |editor, _cx| {
        let offset_after = editor.scroll_handle.offset().y;
        assert!(
            (f32::from(offset_after) - f32::from(offset_before)).abs() <= 0.5,
            "an already-visible caret row must not move the scroll offset: {offset_before:?} -> \
             {offset_after:?}"
        );
    });
}

/// Mirrors the private render-level image budget helpers in
/// `src/components/block/render.rs` (`container_image_width_budget`,
/// `effective_image_width`, and `effective_list_item_image_width`) so tests
/// can assert the painted bounds against the exact inset budget the render
/// path applies. The arithmetic here is a deliberate copy of those helpers:
/// the centered column minus the quote inset (`quote_padding_left` times the
/// visible quote guides) and the callout inset, then minus the block padding
/// (`block_padding_x * 2.0`) and the nested list indentation
/// (`nested_block_indent * render_depth`); list items additionally subtract
/// their marker column (`list_marker_width`) plus `list_marker_gap`.
fn mirrored_container_image_width_budget(
    viewport_width: f32,
    visible_quote_guides: usize,
    callout_depth: usize,
    d: &crate::theme::ThemeDimensions,
) -> f32 {
    let base_width = Editor::centered_column_width(viewport_width, d);
    let quote_inset = d.quote_padding_left * visible_quote_guides as f32;
    let callout_inset = if callout_depth > 0 {
        d.callout_padding_x * 2.0 + d.callout_border_width
    } else {
        0.0
    };
    base_width - quote_inset - callout_inset
}

/// Mirrors `effective_image_width` in `src/components/block/render.rs`: the
/// container budget minus block padding and nested indentation, floored at
/// 160px. Used for the image inside the blockquote.
fn mirrored_effective_image_width(
    viewport_width: f32,
    visible_quote_guides: usize,
    callout_depth: usize,
    render_depth: usize,
    d: &crate::theme::ThemeDimensions,
) -> f32 {
    let list_inset = d.nested_block_indent * render_depth as f32;
    (mirrored_container_image_width_budget(
        viewport_width,
        visible_quote_guides,
        callout_depth,
        d,
    ) - d.block_padding_x * 2.0
        - list_inset)
        .max(160.0)
}

/// Mirrors `effective_list_item_image_width` in `src/components/block/render.rs`:
/// the container budget minus block padding, nested indentation, the bulleted
/// marker column, and the marker gap, floored at 160px. Used for the image
/// inside the bulleted list item.
fn mirrored_effective_list_item_image_width(
    viewport_width: f32,
    visible_quote_guides: usize,
    callout_depth: usize,
    render_depth: usize,
    d: &crate::theme::ThemeDimensions,
) -> f32 {
    let marker_width = d.list_marker_width;
    let list_inset = d.nested_block_indent * render_depth as f32;
    (mirrored_container_image_width_budget(
        viewport_width,
        visible_quote_guides,
        callout_depth,
        d,
    ) - d.block_padding_x * 2.0
        - list_inset
        - marker_width
        - d.list_marker_gap)
        .max(160.0)
}

/// Asserts the painted image does not overflow its block's laid-out content
/// box horizontally, using the content-column bounds the render path records
/// under `image-content-{probe_key}` (both recorded bounds come from
/// `on_children_prepainted` child bounds, so they share one coordinate
/// convention). Also asserts the image is horizontally centered inside the
/// measured content box within the same tolerance.
fn assert_painted_image_within_block_bounds(
    probe_key: &str,
    bounds: gpui::Bounds<gpui::Pixels>,
) {
    let tolerance = 2.0f32;
    let image_left = f32::from(bounds.origin.x);
    let image_right = image_left + f32::from(bounds.size.width);

    let content = crate::components::Block::painted_media_bounds_for_test(&format!(
        "image-content-{probe_key}"
    ))
    .expect("render path must record the laid-out content box for the mounted image");
    let content_left = f32::from(content.origin.x);
    let content_right = content_left + f32::from(content.size.width);

    assert!(
        image_left >= content_left - tolerance,
        "painted image left edge {image_left} must not overflow left of the laid-out content box left edge {content_left}"
    );
    assert!(
        image_right <= content_right + tolerance,
        "painted image right edge {image_right} must not overflow right of the laid-out content box right edge {content_right}"
    );

    let left_inset = image_left - content_left;
    let right_inset = content_right - image_right;
    assert!(
        (left_inset - right_inset).abs() <= tolerance,
        "painted image must be horizontally centered inside the laid-out content box: left inset {left_inset}, right inset {right_inset}"
    );
}

/// Regression half of `media_tests_do_not_measure_painted_bounds` for images
/// inside reduced-width containers: a standalone image in a blockquote and a
/// standalone image in a bulleted list item must both paint inside their inset
/// content budgets — strictly narrower than the paragraph-level column budget —
/// keep their natural 2:1 ratio, and stay within their block's painted content
/// box.
#[gpui::test]
async fn quote_and_list_image_fits_document_column_inset_budget(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!(
        "velotype-image-inset-{}-{:?}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before unix epoch")
    ));
    fs::create_dir_all(&dir).expect("create fixture dir");
    // Two distinct 1600x800 PNGs so the painted-bounds probe keys differ.
    let quote_image_path = dir.join("quote-wide.png");
    let list_image_path = dir.join("list-wide.png");
    write_test_png(&quote_image_path, 1600, 800);
    write_test_png(&list_image_path, 1600, 800);
    let quote_probe_key = quote_image_path.to_string_lossy().into_owned();
    let list_probe_key = list_image_path.to_string_lossy().into_owned();

    let markdown = format!(
        "> ![wide]( {} )\n\n- ![wide]( {} )\n\ntail paragraph after the inset images\n",
        quote_image_path.display(),
        list_image_path.display()
    );

    init_editor_test_app(cx);
    crate::components::Block::clear_painted_media_bounds_for_test();
    let (editor, cx) =
        cx.add_window_view(|_window, cx| Editor::from_markdown(cx, markdown.into(), None));
    for _ in 0..4 {
        redraw(cx);
    }
    let viewport_width = cx.update(|window, _cx| f32::from(window.viewport_size().width));

    let quote_bounds = crate::components::Block::painted_media_bounds_for_test(&quote_probe_key)
        .expect("the blockquote image probe must record painted bounds");
    let list_bounds = crate::components::Block::painted_media_bounds_for_test(&list_probe_key)
        .expect("the list-item image probe must record painted bounds");

    // Locate the two image blocks and their container geometry for the budget
    // mirror and the overflow check.
    let (quote_image_block, list_image_block) = editor.read_with(cx, |editor, cx| {
        let mut quote_block = None;
        let mut list_block = None;
        for visible in editor.document.visible_blocks() {
            let block = visible.entity.read(cx);
            if block.image_runtime().is_none() {
                continue;
            }
            let src = block.display_text();
            if src.contains(&quote_image_path.to_string_lossy().to_string()) {
                quote_block = Some(visible.entity.clone());
            } else if src.contains(&list_image_path.to_string_lossy().to_string()) {
                list_block = Some(visible.entity.clone());
            }
        }
        (
            quote_block.expect("the blockquote image block must be mounted"),
            list_block.expect("the list-item image block must be mounted"),
        )
    });
    let (quote_guides, quote_callout_depth, quote_render_depth) =
        quote_image_block.read_with(cx, |block, _cx| {
            (
                block.visible_quote_depth,
                block.callout_depth,
                block.render_depth,
            )
        });
    let (list_guides, list_callout_depth, list_render_depth) =
        list_image_block.read_with(cx, |block, _cx| {
            (
                block.visible_quote_depth,
                block.callout_depth,
                block.render_depth,
            )
        });

    let theme = Theme::default_theme();
    let d = &theme.dimensions;
    let paragraph_budget = paragraph_image_column_budget(viewport_width);
    let quote_budget = mirrored_effective_image_width(
        viewport_width,
        quote_guides,
        quote_callout_depth,
        quote_render_depth,
        d,
    );
    let list_budget = mirrored_effective_list_item_image_width(
        viewport_width,
        list_guides,
        list_callout_depth,
        list_render_depth,
        d,
    );

    // The inset budgets must actually be tighter than the paragraph-level
    // budget, otherwise the fixture would not exercise the inset path.
    assert!(
        quote_budget < paragraph_budget,
        "the quote inset budget {quote_budget} must be tighter than the paragraph budget {paragraph_budget}"
    );
    assert!(
        list_budget < paragraph_budget,
        "the list-item inset budget {list_budget} must be tighter than the paragraph budget {paragraph_budget}"
    );

    let quote_painted_width = f32::from(quote_bounds.size.width);
    let list_painted_width = f32::from(list_bounds.size.width);
    assert!(
        quote_painted_width < paragraph_budget,
        "blockquote image width {quote_painted_width} must be strictly narrower than the paragraph budget {paragraph_budget}"
    );
    assert!(
        list_painted_width < paragraph_budget,
        "list-item image width {list_painted_width} must be strictly narrower than the paragraph budget {paragraph_budget}"
    );
    assert!(
        quote_painted_width <= quote_budget + 0.5,
        "blockquote image width {quote_painted_width} exceeds the mirrored quote inset budget {quote_budget}"
    );
    assert!(
        list_painted_width <= list_budget + 0.5,
        "list-item image width {list_painted_width} exceeds the mirrored list inset budget {list_budget}"
    );

    assert_painted_ratio_preserved(quote_bounds, 1600.0, 800.0);
    assert_painted_ratio_preserved(list_bounds, 1600.0, 800.0);

    // The measured content boxes must be genuinely inset relative to the
    // paragraph-level column budget, proving the quote-guide inset (for the
    // blockquote) and the marker column / gap inset (for the list item) are
    // part of the measured box, and must not exceed their mirrored budgets.
    let quote_content = crate::components::Block::painted_media_bounds_for_test(&format!(
        "image-content-{quote_probe_key}"
    ))
    .expect("the blockquote image content box must be recorded");
    let list_content = crate::components::Block::painted_media_bounds_for_test(&format!(
        "image-content-{list_probe_key}"
    ))
    .expect("the list-item image content box must be recorded");
    let quote_content_width = f32::from(quote_content.size.width);
    let list_content_width = f32::from(list_content.size.width);
    assert!(
        quote_content_width <= paragraph_budget - 1.0,
        "blockquote measured content width {quote_content_width} must be inset from the paragraph budget {paragraph_budget} (quote-guide inset missing?)"
    );
    assert!(
        list_content_width <= paragraph_budget - 1.0,
        "list-item measured content width {list_content_width} must be inset from the paragraph budget {paragraph_budget} (marker column / gap inset missing?)"
    );
    assert!(
        quote_content_width <= quote_budget + 2.0,
        "blockquote measured content width {quote_content_width} exceeds the mirrored quote inset budget {quote_budget}"
    );
    assert!(
        list_content_width <= list_budget + 2.0,
        "list-item measured content width {list_content_width} exceeds the mirrored list inset budget {list_budget}"
    );

    assert_painted_image_within_block_bounds(&quote_probe_key, quote_bounds);
    assert_painted_image_within_block_bounds(&list_probe_key, list_bounds);

    let _ = fs::remove_dir_all(&dir);
}
