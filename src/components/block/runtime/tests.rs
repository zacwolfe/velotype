use std::cell::RefCell;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use super::projection::{
    expanded_display_cursor_offset_for_clean, expanded_display_offset_for_clean,
};
use crate::components::markdown::code_highlight::CodeLanguageKey;
use crate::components::markdown::inline::{
    InlineFragment, InlineInsertionAttributes, InlineLinkHit, InlineScript, InlineStyle,
    InlineTextTree,
};
use crate::components::markdown::link::parse_link_reference_definitions;
use crate::components::{
    Block, BlockEvent, BlockKind, BlockRecord, DeleteBack, FocusPrev, ImageResolvedSource,
    IndentBlock, Newline, TableCellPosition, TableColumnAlignment, TableData,
};
use crate::i18n::I18nManager;
use crate::theme::ThemeManager;
use gpui::{
    AppContext, EntityInputHandler, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    TestAppContext, point, px,
};

fn assert_only_code_range(block: &Block, expected: Range<usize>) {
    let code_ranges = block
        .inline_spans()
        .iter()
        .filter(|span| span.style.code)
        .map(|span| span.range.clone())
        .collect::<Vec<_>>();
    assert_eq!(code_ranges, vec![expected]);
}

#[gpui::test]
async fn unicode_selection_and_replacement_stay_on_scalar_boundaries(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| Block::with_record(cx, BlockRecord::paragraph("*测试")));

    cx.update(|_, cx| {
        block.update(cx, |block, block_cx| {
            for offset in 0..=block.display_text().len() + 1 {
                block.move_to(offset, block_cx);
                assert!(block.display_text().is_char_boundary(block.cursor_offset()));
                assert!(
                    block
                        .display_text()
                        .is_char_boundary(block.previous_boundary(offset))
                );
                assert!(
                    block
                        .display_text()
                        .is_char_boundary(block.next_boundary(offset))
                );
                block.select_to(offset, block_cx);
                assert!(
                    block
                        .display_text()
                        .get(block.selected_range.clone())
                        .is_some()
                );
            }
            block.replace_text_in_visible_range(2..5, "X", None, false, block_cx);
        });
    });

    block.read_with(cx, |block, _| {
        assert_eq!(block.display_text(), "*X");
        assert!(block.display_text().is_char_boundary(block.cursor_offset()));
    });
}

#[gpui::test]
async fn unicode_ime_range_conversion_preserves_surrogate_and_combining_edges(
    cx: &mut TestAppContext,
) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| Block::with_record(cx, BlockRecord::paragraph("a😀e\u{301}")));

    block.read_with(cx, |block, _| {
        assert_eq!(block.range_from_utf16(&(2..2)), 1..1);
        assert_eq!(block.range_from_utf16(&(1..2)), 1..5);
        assert_eq!(block.range_from_utf16(&(4..5)), 6..8);
        assert_eq!(block.range_to_utf16(&(6..8)), 4..5);
    });
}

#[gpui::test]
async fn ime_cancel_removes_only_marked_text_after_cjk_content(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| Block::with_record(cx, BlockRecord::paragraph("前文")));

    cx.update(|window, cx| {
        block.update(cx, |block, block_cx| {
            block.move_to("前文".len(), block_cx);
            <Block as EntityInputHandler>::replace_and_mark_text_in_range(
                block,
                None,
                "ni",
                Some(2..2),
                window,
                block_cx,
            );
            assert_eq!(block.display_text(), "前文ni");
            assert_eq!(block.marked_range, Some(6..8));
            <Block as EntityInputHandler>::replace_text_in_range(block, None, "", window, block_cx);
        });
    });

    block.read_with(cx, |block, _| {
        assert_eq!(block.display_text(), "前文");
        assert_eq!(block.selected_range, 6..6);
        assert_eq!(block.marked_range, None);
    });
}

#[gpui::test]
async fn projected_unicode_footnote_maps_only_to_source_boundaries(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let mut title = InlineTextTree::from_markdown("[^测试]");
    title.apply_footnote_reference_state(|_| Some((1, 0)));
    let block = cx.new(|cx| Block::with_record(cx, BlockRecord::new(BlockKind::Paragraph, title)));

    cx.update(|_, cx| {
        block.update(cx, |block, block_cx| {
            block.move_to(0, block_cx);
            block.sync_inline_projection_for_focus(true);
            assert_eq!(block.display_text(), "[^测试]");
            let markdown = block.record.title.serialize_markdown();
            for offset in 0..=block.display_text().len() {
                let clean = block.current_to_clean_offset(offset);
                assert!(block.render_cache().visible_text().is_char_boundary(clean));
                let source_range = block.current_range_to_markdown_range(offset..offset);
                assert!(markdown.get(source_range).is_some());
            }
        });
    });
}

#[gpui::test]
async fn tab_inserts_character_in_paragraph(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| Block::with_record(cx, BlockRecord::paragraph("ab")));

    cx.update(|window, cx| {
        block.update(cx, |block, block_cx| {
            block.move_to(1, block_cx);
            block.on_indent_block(&IndentBlock, window, block_cx);
        });
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(block.display_text(), "a    b");
        assert_eq!(block.selected_range, 5..5);
    });
}

#[gpui::test]
async fn tab_inserts_character_in_code_block(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::with_plain_text(BlockKind::CodeBlock { language: None }, "ab"),
        )
    });

    cx.update(|window, cx| {
        block.update(cx, |block, block_cx| {
            block.move_to(1, block_cx);
            block.on_indent_block(&IndentBlock, window, block_cx);
        });
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(block.display_text(), "a    b");
        assert_eq!(block.selected_range, 5..5);
    });
}

#[test]
fn expanded_code_cursor_offset_stays_before_closing_backtick() {
    let fragments = vec![InlineFragment {
        text: "123".to_string(),
        style: InlineStyle {
            code: true,
            ..InlineStyle::default()
        },
        html_style: None,
        link: None,
        footnote: None,
        math: None,
        image: None,
    }];

    assert_eq!(expanded_display_offset_for_clean(&fragments, 0), 1);
    assert_eq!(expanded_display_offset_for_clean(&fragments, 3), 5);
    assert_eq!(expanded_display_cursor_offset_for_clean(&fragments, 0), 1);
    assert_eq!(expanded_display_cursor_offset_for_clean(&fragments, 3), 4);
}

#[test]
fn expanded_code_cursor_offset_keeps_plain_text_boundaries() {
    let fragments = vec![
        InlineFragment {
            text: "a".to_string(),
            style: InlineStyle::default(),
            html_style: None,
            link: None,
            footnote: None,
            math: None,
            image: None,
        },
        InlineFragment {
            text: "bc".to_string(),
            style: InlineStyle {
                code: true,
                ..InlineStyle::default()
            },
            html_style: None,
            link: None,
            footnote: None,
            math: None,
            image: None,
        },
    ];

    assert_eq!(expanded_display_cursor_offset_for_clean(&fragments, 1), 1);
    assert_eq!(expanded_display_cursor_offset_for_clean(&fragments, 3), 4);
}

#[test]
fn typing_inside_manual_backticks_keeps_cursor_inside_code_span() {
    let tree = InlineTextTree::plain("``");
    let result = tree.replace_visible_range(1..1, "1", InlineInsertionAttributes::default());

    assert_eq!(result.tree.visible_text(), "1");
    assert_eq!(
        result.tree.fragments,
        vec![InlineFragment {
            text: "1".to_string(),
            style: InlineStyle {
                code: true,
                ..InlineStyle::default()
            },
            html_style: None,
            link: None,
            footnote: None,
            math: None,
            image: None,
        }]
    );

    let clean_cursor = result.map_offset(2);
    assert_eq!(clean_cursor, 1);
    assert_eq!(
        expanded_display_cursor_offset_for_clean(&result.tree.fragments, clean_cursor),
        2
    );
}

#[gpui::test]
async fn enter_inside_multiline_inline_code_inserts_hard_line_without_splitting(
    cx: &mut TestAppContext,
) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("`line 1\nline 2`"),
            ),
        )
    });

    block.update(cx, |block, cx| {
        let offset = "line 1\n".len();
        block.selected_range = offset..offset;
        cx.notify();
    });

    cx.update(|window, cx| {
        block.update(cx, |block, block_cx| {
            block.on_newline(&Newline, window, block_cx);
        });
    });

    block.read_with(cx, |block, _cx| {
        let text = "line 1\n\nline 2";
        assert_eq!(block.kind(), BlockKind::Paragraph);
        assert_eq!(block.display_text(), text);
        assert_eq!(block.selected_range, "line 1\n\n".len().."line 1\n\n".len());
        assert!(
            block
                .inline_spans()
                .iter()
                .any(|span| { span.style.code && span.range == (0..text.len()) })
        );
    });
}

#[gpui::test]
async fn inline_math_focus_stays_rendered_rich_and_keeps_links(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("**bold** $x^2$ [repo](https://example.com)"),
            ),
        )
    });

    block.update(cx, |block, cx| {
        // The math source is shown inline (`$x^2$`) while bold and the link stay
        // collapsed; the block never falls back to raw Markdown editing.
        assert_eq!(block.display_text(), "bold $x^2$ repo");

        // Focusing with the caret inside the math keeps the rendered-rich
        // projection rather than dumping the whole block to raw source, so the
        // link in the same block keeps its link attribute.
        let caret = "bold $".len();
        block.move_to(caret, cx);
        block.sync_inline_projection_for_focus(true);
        assert!(!block.uses_raw_text_editing());
        assert!(block.record.title.has_mixed_inline_visuals());
        assert!(block.record.title.has_inline_links());
        assert!(
            block.inline_spans().iter().any(|span| span.link().is_some()),
            "link must stay styled while editing the math in the same block"
        );
        assert_eq!(
            block.record.title.serialize_markdown(),
            "**bold** $x^2$ [repo](https://example.com)"
        );
    });
}

#[gpui::test]
async fn inline_html_image_in_a_heading_renders_rich_and_keeps_the_link(cx: &mut TestAppContext) {
    let markdown =
        "<img alt=\"Smithy\" src=\"anvil.svg\" width=\"32\"> [Smithy Plugin](https://example.com/p)";
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Heading { level: 1 },
                InlineTextTree::from_markdown(markdown),
            ),
        )
    });

    block.update(cx, |block, cx| {
        // The tag source is the visible text, so search and caret offsets see it.
        assert_eq!(
            block.display_text(),
            "<img alt=\"Smithy\" src=\"anvil.svg\" width=\"32\"> Smithy Plugin"
        );
        assert!(block.record.title.has_mixed_inline_visuals());

        let image_span = block
            .inline_spans()
            .iter()
            .find_map(|span| span.image().clone())
            .expect("inline image span reaches the renderer");
        assert_eq!(image_span.src, "anvil.svg");
        assert_eq!(image_span.alt, "Smithy");

        // Caret inside the tag keeps the rich projection; the sibling link and
        // the round-tripped source both survive.
        block.move_to("<img alt=\"Smi".len(), cx);
        block.sync_inline_projection_for_focus(true);
        assert!(!block.uses_raw_text_editing());
        assert!(block.record.title.has_inline_links());
        assert_eq!(block.record.title.serialize_markdown(), markdown);
    });
}

#[gpui::test]
async fn inline_image_heading_focus_does_not_auto_expand(cx: &mut TestAppContext) {
    let markdown =
        "<img alt=\"Smithy\" src=\"anvil.svg\" width=\"32\"> [Smithy Plugin](https://example.com/p)";
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Heading { level: 1 },
                InlineTextTree::from_markdown(markdown),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        // Nothing has requested the click-to-edit expansion yet, so the gate
        // `render_text_or_mixed_inline_visuals` reads must report "still
        // rendered" even though a real window would report this block as
        // focused (the editor auto-focuses the first block on open).
        assert!(block.record.title.has_inline_images());
        assert!(!block.image_edit_expanded());
        assert_eq!(
            block.display_text(),
            "<img alt=\"Smithy\" src=\"anvil.svg\" width=\"32\"> Smithy Plugin"
        );
        assert_eq!(block.record.title.serialize_markdown(), markdown);
    });
}

#[gpui::test]
async fn requested_inline_image_expansion_enters_raw_heading_editing(cx: &mut TestAppContext) {
    let markdown =
        "<img alt=\"Smithy\" src=\"anvil.svg\" width=\"32\"> [Smithy Plugin](https://example.com/p)";
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Heading { level: 1 },
                InlineTextTree::from_markdown(markdown),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        // An explicit click (modeled here as request + focus-sync, mirroring
        // the standalone-image click gesture) swaps the block into the
        // caret-hosting text path.
        block.request_image_edit_expansion();
        assert!(block.sync_image_focus_state(true));
        assert!(block.image_edit_expanded());
        assert_eq!(block.cursor_offset(), block.visible_len());
    });
}

#[gpui::test]
async fn blurred_inline_image_heading_reverts_to_rendered_icon(cx: &mut TestAppContext) {
    let markdown =
        "<img alt=\"Smithy\" src=\"anvil.svg\" width=\"32\"> [Smithy Plugin](https://example.com/p)";
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Heading { level: 1 },
                InlineTextTree::from_markdown(markdown),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.request_image_edit_expansion();
        assert!(block.sync_image_focus_state(true));
        assert!(block.image_edit_expanded());

        // Moving focus away (or clicking elsewhere) restores the rendered
        // icon, exactly like blurring a standalone image block.
        assert!(block.sync_image_focus_state(false));
        assert!(!block.image_edit_expanded());
    });
}

#[gpui::test]
async fn inline_math_heading_expansion_gate_is_unaffected_by_image_generalization(
    cx: &mut TestAppContext,
) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("**bold** $x^2$ [repo](https://example.com)"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        // Inline math (unlike an inline image) never carries the
        // click-to-edit expansion, so mere focus keeps revealing source for
        // it the same way it always has — confirming the generalized gate in
        // `image.rs` did not leak into non-image mixed visuals.
        assert!(!block.record.title.has_inline_images());
        assert!(block.record.title.has_mixed_inline_visuals());

        block.request_image_edit_expansion();
        assert!(!block.sync_image_focus_state(true));
        assert!(!block.image_edit_expanded());
    });
}

#[gpui::test]
async fn script_spans_focus_stay_rendered_rich(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("x^2^ and H~2~O"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        assert_eq!(block.display_text(), "x2 and H2O");
        assert_eq!(block.inline_spans()[0].style.script, InlineScript::Normal);
        assert_eq!(
            block.inline_spans()[1].style.script,
            InlineScript::Superscript
        );
        assert!(!block.uses_raw_text_editing());
        assert_eq!(block.display_text(), "x2 and H2O");
        assert_eq!(block.record.title.serialize_markdown(), "x^2^ and H~2~O");
    });
}

#[gpui::test]
async fn link_anchor_emphasis_delimiters_are_revealed_when_caret_inside(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("[**bold**](https://example.com)"),
            ),
        )
    });

    block.update(cx, |block, cx| {
        // Collapsed, only the styled anchor text is shown.
        assert_eq!(block.display_text(), "bold");

        // With the caret inside the bold anchor text, the projection reveals both
        // the link syntax and the anchor's own `**` emphasis markers, so they can
        // be edited instead of staying invisible.
        block.move_to(2, cx);
        block.sync_inline_projection_for_focus(true);
        assert_eq!(block.display_text(), "[**bold**](https://example.com)");
    });
}

#[gpui::test]
async fn mermaid_block_uses_raw_text_editing(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let markdown = "```mermaid\nflowchart LR\nA --> B\n```";
    let block = cx.new(|cx| Block::with_record(cx, BlockRecord::mermaid(markdown)));

    block.update(cx, |block, _cx| {
        assert_eq!(block.kind(), BlockKind::MermaidBlock);
        assert!(block.uses_raw_text_editing());
        assert_eq!(block.display_text(), markdown);
        assert_eq!(block.record.markdown_line(0, None), markdown);
    });
}

#[gpui::test]
async fn mermaid_block_reveals_source_on_focus_only_when_setting_enabled(cx: &mut TestAppContext) {
    let markdown = "```mermaid\nflowchart LR\nA --> B\n```";
    let block = cx.new(|cx| Block::with_record(cx, BlockRecord::mermaid(markdown)));

    // The opt-in setting defaults off: a focused mermaid block stays rendered.
    block.update(cx, |block, cx| {
        assert!(!block.reveals_raw_source_when_focused(false, cx));
        assert!(!block.reveals_raw_source_when_focused(true, cx));
        // Unfocused blocks always render the diagram regardless of the setting.
        assert!(!block.renders_raw_source_in_source_mode(false, cx));
        // Focused blocks render the diagram while the setting is off.
        assert!(!block.renders_raw_source_in_source_mode(true, cx));
    });

    cx.update(|cx| crate::config::EditorSettings::set_reveal_source_on_focus(cx, true));

    // Enabled: a focused mermaid block reveals raw source; unfocused stays rendered.
    block.update(cx, |block, cx| {
        assert!(!block.reveals_raw_source_when_focused(false, cx));
        assert!(block.reveals_raw_source_when_focused(true, cx));
        assert!(!block.renders_raw_source_in_source_mode(false, cx));
        assert!(block.renders_raw_source_in_source_mode(true, cx));
    });
}

#[gpui::test]
async fn math_block_reveals_source_on_focus_only_when_setting_enabled(cx: &mut TestAppContext) {
    let markdown = "$$n^2$$";
    let block = cx.new(|cx| Block::with_record(cx, BlockRecord::math(markdown)));

    // The opt-in setting defaults off: a focused math block stays rendered.
    block.update(cx, |block, cx| {
        assert!(!block.reveals_raw_source_when_focused(false, cx));
        assert!(!block.reveals_raw_source_when_focused(true, cx));
        // Unfocused blocks always render the formula regardless of the setting.
        assert!(!block.renders_raw_source_in_source_mode(false, cx));
        // Focused blocks render the formula while the setting is off.
        assert!(!block.renders_raw_source_in_source_mode(true, cx));
    });

    cx.update(|cx| crate::config::EditorSettings::set_reveal_source_on_focus(cx, true));

    // Enabled: a focused math block reveals raw source; unfocused stays rendered.
    block.update(cx, |block, cx| {
        assert!(!block.reveals_raw_source_when_focused(false, cx));
        assert!(block.reveals_raw_source_when_focused(true, cx));
        assert!(!block.renders_raw_source_in_source_mode(false, cx));
        assert!(block.renders_raw_source_in_source_mode(true, cx));
    });
}

#[gpui::test]
async fn diagram_blocks_start_unrevealed_and_stay_rendered(cx: &mut TestAppContext) {
    let mermaid = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::mermaid("```mermaid\nflowchart LR\nA --> B\n```"),
        )
    });
    let math = cx.new(|cx| Block::with_record(cx, BlockRecord::math("$$n^2$$")));

    for block in [&mermaid, &math] {
        // A fresh diagram block is never revealed; with both opt-in settings
        // off (the defaults), even a focused block stays rendered.
        block.update(cx, |block, cx| {
            assert!(!block.diagram_source_revealed);
            assert!(!block.reveals_raw_source_when_focused(false, cx));
            assert!(!block.reveals_raw_source_when_focused(true, cx));
            assert!(!block.renders_raw_source_in_source_mode(true, cx));
        });
    }
}

#[gpui::test]
async fn revealed_diagram_stays_raw_while_unfocused(cx: &mut TestAppContext) {
    let mermaid = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::mermaid("```mermaid\nflowchart LR\nA --> B\n```"),
        )
    });
    let math = cx.new(|cx| Block::with_record(cx, BlockRecord::math("$$n^2$$")));

    for block in [&mermaid, &math] {
        // A user-toggled reveal outlives focus: the raw Markdown source stays
        // visible even when the block is not focused.
        block.update(cx, |block, cx| {
            block.diagram_source_revealed = true;
            assert!(block.reveals_raw_source_when_focused(false, cx));
            assert!(block.reveals_raw_source_when_focused(true, cx));
            assert!(block.renders_raw_source_in_source_mode(false, cx));
        });
    }
}

#[gpui::test]
async fn double_click_on_diagram_without_pref_keeps_rendered_and_focuses(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let math = cx.new(|cx| Block::with_record(cx, BlockRecord::math("$$n^2$$")));

    let seen: Rc<RefCell<Vec<BlockEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = seen.clone();
    cx.update(|_window, cx| {
        cx.subscribe(&math, move |_block, event: &BlockEvent, _cx| {
            sink.borrow_mut().push(event.clone());
        })
        .detach();
    });

    // With the double-click preference off (default), a double click does not
    // toggle the reveal; it falls through to the normal mouse-down path.
    cx.update(|window, cx| {
        let event = MouseDownEvent {
            button: MouseButton::Left,
            position: point(px(10.0), px(10.0)),
            modifiers: Modifiers::default(),
            click_count: 2,
            first_mouse: false,
        };
        math.update(cx, |block, cx| block.on_mouse_down(&event, window, cx));
    });

    math.read_with(cx, |block, _cx| {
        assert!(!block.diagram_source_revealed);
        assert!(!block.reveals_raw_source_when_focused(false, _cx));
    });
    // The fall-through path requested focus for the block.
    assert!(
        seen.borrow()
            .iter()
            .any(|event| matches!(event, BlockEvent::RequestFocus))
    );
}

#[gpui::test]
async fn double_click_toggles_diagram_source_reveal_when_pref_enabled(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let mermaid = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::mermaid("```mermaid\nflowchart LR\nA --> B\n```"),
        )
    });
    let math = cx.new(|cx| Block::with_record(cx, BlockRecord::math("$$n^2$$")));

    // The preference is opt-in and defaults off.
    assert!(!cx.update(|_window, cx| {
        crate::config::EditorSettings::reveal_diagram_source_on_double_click(cx)
    }));

    for block in [&mermaid, &math] {
        cx.update(|_window, cx| {
            crate::config::EditorSettings::set_reveal_diagram_source_on_double_click(cx, true)
        });

        let double_click = || MouseDownEvent {
            button: MouseButton::Left,
            position: point(px(10.0), px(10.0)),
            modifiers: Modifiers::default(),
            click_count: 2,
            first_mouse: false,
        };

        // First double-click reveals the raw Markdown source.
        cx.update(|window, cx| {
            let event = double_click();
            block.update(cx, |block, cx| block.on_mouse_down(&event, window, cx));
        });
        block.read_with(cx, |block, _cx| {
            assert!(block.diagram_source_revealed);
            // The reveal holds even while the block is unfocused.
            assert!(block.reveals_raw_source_when_focused(false, _cx));
        });

        // A second double-click toggles back to the rendered diagram.
        cx.update(|window, cx| {
            let event = double_click();
            block.update(cx, |block, cx| block.on_mouse_down(&event, window, cx));
        });
        block.read_with(cx, |block, _cx| {
            assert!(!block.diagram_source_revealed);
            assert!(!block.reveals_raw_source_when_focused(false, _cx));
        });
    }
}

#[gpui::test]
async fn html_block_focus_reveals_raw_source_regardless_of_setting(cx: &mut TestAppContext) {
    let block = cx.new(|cx| Block::with_record(cx, BlockRecord::html("<details>...</details>")));

    // HTML keeps its pre-existing behavior: a focused block reveals raw source
    // whether or not `reveal_source_on_focus` is set; unfocused renders the
    // HTML widget.
    block.update(cx, |block, cx| {
        assert!(!block.renders_raw_source_in_source_mode(false, cx));
        assert!(block.renders_raw_source_in_source_mode(true, cx));
    });

    cx.update(|cx| crate::config::EditorSettings::set_reveal_source_on_focus(cx, true));

    block.update(cx, |block, cx| {
        assert!(!block.renders_raw_source_in_source_mode(false, cx));
        assert!(block.renders_raw_source_in_source_mode(true, cx));
    });
}

#[gpui::test]
async fn enter_inside_projected_inline_code_inserts_hard_line_without_splitting(
    cx: &mut TestAppContext,
) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("`line 1\nline 2`"),
            ),
        )
    });

    block.update(cx, |block, cx| {
        let offset = "line 1\n".len();
        block.selected_range = offset..offset;
        block.sync_inline_projection_for_focus(true);
        cx.notify();
    });

    cx.update(|window, cx| {
        block.update(cx, |block, block_cx| {
            block.on_newline(&Newline, window, block_cx);
        });
    });

    block.read_with(cx, |block, _cx| {
        let text = "line 1\n\nline 2";
        assert_eq!(block.kind(), BlockKind::Paragraph);
        assert_eq!(block.record.title.visible_text(), text);
        assert!(
            block
                .record
                .title
                .render_cache()
                .spans()
                .iter()
                .any(|span| span.style.code && span.range == (0..text.len()))
        );
    });
}

#[gpui::test]
async fn enter_outside_inline_code_still_splits_paragraph(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("alpha beta"),
            ),
        )
    });

    block.update(cx, |block, cx| {
        block.selected_range = "alpha".len().."alpha".len();
        cx.notify();
    });

    cx.update(|window, cx| {
        block.update(cx, |block, block_cx| {
            block.on_newline(&Newline, window, block_cx);
        });
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(block.kind(), BlockKind::Paragraph);
        assert_eq!(block.display_text(), "alpha");
        assert_eq!(block.selected_range, "alpha".len().."alpha".len());
    });
}

#[gpui::test]
async fn enter_inside_comment_block_inserts_hard_line_without_splitting(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::comment("<!--\n**not bold** [not link](https://example.com)\n-->"),
        )
    });

    block.update(cx, |block, cx| {
        let offset = "<!--\n".len();
        block.selected_range = offset..offset;
        cx.notify();
    });

    cx.update(|window, cx| {
        block.update(cx, |block, block_cx| {
            block.on_newline(&Newline, window, block_cx);
        });
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(block.kind(), BlockKind::Comment);
        assert_eq!(
            block.display_text(),
            "<!--\n\n**not bold** [not link](https://example.com)\n-->"
        );
        assert_eq!(block.inline_spans().len(), 1);
        assert_eq!(block.inline_spans()[0].range, 0..block.display_text().len());
        assert_eq!(block.inline_spans()[0].style, InlineStyle::default());
    });
}

#[gpui::test]
async fn paragraph_shortcut_creates_task_item_directly(cx: &mut TestAppContext) {
    let block = cx.new(|cx| Block::with_record(cx, BlockRecord::paragraph(String::new())));

    block.update(cx, |block, cx| {
        block.apply_title_edit(
            InlineTextTree::plain("- [x] task"),
            10,
            None,
            None,
            None,
            false,
            cx,
        );
    });

    let kind = block.read_with(cx, |block, _cx| block.kind());
    let text = block.read_with(cx, |block, _cx| block.display_text().to_string());
    assert_eq!(kind, BlockKind::TaskListItem { checked: true });
    assert_eq!(text, "task");
}

#[gpui::test]
async fn paragraph_shortcut_creates_parenthesized_numbered_list_directly(cx: &mut TestAppContext) {
    let block = cx.new(|cx| Block::with_record(cx, BlockRecord::paragraph(String::new())));

    block.update(cx, |block, cx| {
        block.apply_title_edit(
            InlineTextTree::plain("1) item"),
            7,
            None,
            None,
            None,
            false,
            cx,
        );
    });

    let kind = block.read_with(cx, |block, _cx| block.kind());
    let text = block.read_with(cx, |block, _cx| block.display_text().to_string());
    assert_eq!(kind, BlockKind::NumberedListItem);
    assert_eq!(text, "item");
}

#[gpui::test]
async fn bullet_shortcut_upgrades_to_task_item_after_box_prefix(cx: &mut TestAppContext) {
    let block = cx.new(|cx| Block::with_record(cx, BlockRecord::paragraph(String::new())));

    block.update(cx, |block, cx| {
        block.apply_title_edit(InlineTextTree::plain("- "), 2, None, None, None, false, cx);
    });
    let kind = block.read_with(cx, |block, _cx| block.kind());
    assert_eq!(kind, BlockKind::BulletedListItem);

    block.update(cx, |block, cx| {
        block.apply_title_edit(
            InlineTextTree::plain("[ ] "),
            4,
            None,
            None,
            None,
            false,
            cx,
        );
    });

    let kind = block.read_with(cx, |block, _cx| block.kind());
    let text = block.read_with(cx, |block, _cx| block.display_text().to_string());
    assert_eq!(kind, BlockKind::TaskListItem { checked: false });
    assert_eq!(text, "");
}

#[gpui::test]
async fn inline_code_projection_only_expands_touched_span(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("a `code` b"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.selected_range = 0..0;
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "a code b"
    );

    block.update(cx, |block, _cx| {
        block.selected_range = 2..2;
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "a `code` b"
    );

    block.update(cx, |block, _cx| {
        block.selected_range = 9..9;
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "a code b"
    );
}

#[gpui::test]
async fn inline_code_projection_expands_only_the_selected_code_span(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("`one` and `two`"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.selected_range = 1..1;
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "`one` and two"
    );

    block.update(cx, |block, _cx| {
        block.selected_range = 10..10;
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "one and `two`"
    );
}

#[gpui::test]
async fn bold_projection_only_expands_touched_span(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("a **bold** b"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.selected_range = 0..0;
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "a bold b"
    );

    block.update(cx, |block, _cx| {
        block.selected_range = 2..2;
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "a **bold** b"
    );
}

#[gpui::test]
async fn bold_projection_expands_only_the_selected_bold_span(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("**one** and **two**"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.selected_range = 1..1;
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "**one** and two"
    );

    block.update(cx, |block, _cx| {
        block.clear_inline_projection();
        block.selected_range = "one and ".len().."one and ".len();
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "one and **two**"
    );
}

// A block-level guard for the `Block::render` reveal gate: setting
// `editor_selection_settled` directly must not reveal delimiters while
// `reveal_source_on_focus` is off. This bypasses
// `Editor::sync_cross_block_selection_visuals`, so the editor-level gate
// cannot mask the render-side one.
#[gpui::test]
async fn settled_flag_does_not_reveal_when_reveal_preference_is_off(
    cx: &mut TestAppContext,
) {
    // Deliberately no `EditorSettings`: the preference defaults to off.
    cx.update(|cx| {
        I18nManager::init(cx);
        ThemeManager::init(cx);
    });
    let (block, cx) = cx.add_window_view(|_window, cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("a **bold** b"),
            ),
        )
    });

    // Offset 2 is the start of "bold", which reveals the span once the
    // projection accepts the selection.
    block.update(cx, |block, cx| {
        block.selected_range = 2..2;
        block.editor_selection_settled = true;
        cx.notify();
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();

    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "a bold b",
        "a settled flag alone must not reveal Markdown while the preference is off; showed {:?}",
        block.read_with(cx, |block, _cx| block.display_text().to_string())
    );

    // Positive control: with the preference on, the same settled flag reveals.
    cx.update(|_window, cx| {
        crate::config::EditorSettings::init(cx, true, false, true, false, false)
    });
    block.update(cx, |_block, cx| cx.notify());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();

    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "a **bold** b",
        "the settled selection should reveal once the preference is on; showed {:?}",
        block.read_with(cx, |block, _cx| block.display_text().to_string())
    );
}

#[gpui::test]
async fn bold_projection_expands_selected_range_and_html_strong(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("a **bold** b"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.selected_range = 2..6;
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "a **bold** b"
    );

    let html_block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("<strong>bold</strong>"),
            ),
        )
    });

    html_block.update(cx, |block, _cx| {
        block.selected_range = 0..0;
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(
        html_block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "**bold**"
    );
}

#[gpui::test]
async fn bold_projection_marker_edit_unwraps_bold_style(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("**bold**"),
            ),
        )
    });

    block.update(cx, |block, cx| {
        block.selected_range = 0..0;
        block.sync_inline_projection_for_focus(true);
        assert_eq!(block.display_text(), "**bold**");
        block.replace_text_in_visible_range(0..2, "", None, false, cx);
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(block.display_text(), "bold");
        assert_eq!(block.record.title.serialize_markdown(), "bold");
        assert!(
            block
                .record
                .title
                .render_cache()
                .spans()
                .iter()
                .all(|span| !span.style.bold)
        );
    });
}

#[gpui::test]
async fn bold_projection_insertion_inside_span_preserves_bold_style(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("**bold**"),
            ),
        )
    });

    block.update(cx, |block, cx| {
        block.selected_range = 0..0;
        block.sync_inline_projection_for_focus(true);
        assert_eq!(block.display_text(), "**bold**");
        block.replace_text_in_visible_range(3..3, "X", None, false, cx);
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(block.display_text(), "**bXold**");
        assert_eq!(block.record.title.serialize_markdown(), "**bXold**");
        assert!(block.record.title.render_cache().spans()[0].style.bold);
    });
}

#[gpui::test]
async fn italic_projection_only_expands_touched_span(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("a *italic* b"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.selected_range = 0..0;
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "a italic b"
    );

    block.update(cx, |block, _cx| {
        block.selected_range = 2..2;
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "a *italic* b"
    );
}

#[gpui::test]
async fn italic_projection_marker_edit_unwraps_italic_style(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(BlockKind::Paragraph, InlineTextTree::from_markdown("*it*")),
        )
    });

    block.update(cx, |block, cx| {
        block.selected_range = 0..0;
        block.sync_inline_projection_for_focus(true);
        assert_eq!(block.display_text(), "*it*");
        block.replace_text_in_visible_range(0..1, "", None, false, cx);
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(block.display_text(), "it");
        assert_eq!(block.record.title.serialize_markdown(), "it");
        assert!(
            block
                .record
                .title
                .render_cache()
                .spans()
                .iter()
                .all(|span| !span.style.italic)
        );
    });
}

#[gpui::test]
async fn typing_closing_italic_marker_places_caret_after_marker(cx: &mut TestAppContext) {
    // `*italic` is literal until the closing `*` is typed; afterwards the caret
    // must land *after* the closing marker so further typing stays plain.
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("*italic"),
            ),
        )
    });

    block.update(cx, |block, cx| {
        block.selected_range = 7..7;
        block.sync_inline_projection_for_focus(true);
        assert_eq!(block.display_text(), "*italic");
        block.replace_text_in_visible_range(7..7, "*", None, false, cx);
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(block.display_text(), "*italic*");
        assert_eq!(block.cursor_offset(), "*italic*".len());
        assert_eq!(
            block.collapsed_caret_affinity,
            super::CollapsedCaretAffinity::OuterEnd
        );
    });
}

#[gpui::test]
async fn typing_closing_bold_marker_places_caret_after_marker(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("**bold*"),
            ),
        )
    });

    block.update(cx, |block, cx| {
        block.selected_range = 7..7;
        block.sync_inline_projection_for_focus(true);
        assert_eq!(block.display_text(), "**bold*");
        block.replace_text_in_visible_range(7..7, "*", None, false, cx);
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(block.display_text(), "**bold**");
        assert_eq!(block.cursor_offset(), "**bold**".len());
        assert_eq!(
            block.collapsed_caret_affinity,
            super::CollapsedCaretAffinity::OuterEnd
        );
    });
}

#[gpui::test]
async fn typing_inside_span_keeps_default_affinity(cx: &mut TestAppContext) {
    // Inserting an ordinary character inside a bold span must not jump the
    // caret outside the span.
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("**bold**"),
            ),
        )
    });

    block.update(cx, |block, cx| {
        block.selected_range = 0..0;
        block.sync_inline_projection_for_focus(true);
        assert_eq!(block.display_text(), "**bold**");
        // Insert "X" inside the bold word (display offset 3 = after "**b").
        block.replace_text_in_visible_range(3..3, "X", None, false, cx);
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(block.display_text(), "**bXold**");
        assert_eq!(
            block.collapsed_caret_affinity,
            super::CollapsedCaretAffinity::Default
        );
    });
}

#[gpui::test]
async fn typing_bold_markers_char_by_char_produces_bold_not_italic(cx: &mut TestAppContext) {
    // Typing `**bold**` one character at a time must yield bold, not italic.
    // The clean parse is committed on each keystroke, so the intermediate
    // `**bold*` must not collapse to a literal `*` plus an italic `bold`.
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(BlockKind::Paragraph, InlineTextTree::from_markdown("")),
        )
    });

    block.update(cx, |block, cx| {
        block.selected_range = 0..0;
        block.sync_inline_projection_for_focus(true);
        for ch in "**bold**".chars() {
            let caret = block.cursor_offset();
            block.replace_text_in_visible_range(caret..caret, &ch.to_string(), None, false, cx);
        }
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(block.record.title.visible_text(), "bold");
        assert_eq!(block.record.title.serialize_markdown(), "**bold**");
        assert!(
            block
                .record
                .title
                .render_cache()
                .spans()
                .iter()
                .all(|span| span.style.bold && !span.style.italic),
            "typed `**bold**` must be bold, not italic"
        );
    });
}

#[gpui::test]
async fn typing_after_closing_italic_marker_inserts_plain_text(cx: &mut TestAppContext) {
    // After typing `*italic*` the caret sits after the closing `*`, so further
    // typing must be plain text rather than being absorbed back into the span.
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(BlockKind::Paragraph, InlineTextTree::from_markdown("")),
        )
    });

    block.update(cx, |block, cx| {
        block.selected_range = 0..0;
        block.sync_inline_projection_for_focus(true);
        for ch in "*italic* x".chars() {
            let caret = block.cursor_offset();
            block.replace_text_in_visible_range(caret..caret, &ch.to_string(), None, false, cx);
        }
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(block.record.title.visible_text(), "italic x");
        assert_eq!(block.record.title.serialize_markdown(), "*italic* x");
        // The trailing " x" must be a plain (non-italic) fragment.
        let trailing_is_italic = block
            .record
            .title
            .fragments
            .iter()
            .any(|fragment| fragment.text.contains('x') && fragment.style.italic);
        assert!(
            !trailing_is_italic,
            "text after closing `*` must not be italic"
        );
    });
}

#[gpui::test]
async fn typing_after_closing_bold_marker_inserts_plain_text(cx: &mut TestAppContext) {
    // Same as above for bold: typing past the closing `**` must be plain.
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(BlockKind::Paragraph, InlineTextTree::from_markdown("")),
        )
    });

    block.update(cx, |block, cx| {
        block.selected_range = 0..0;
        block.sync_inline_projection_for_focus(true);
        for ch in "**bold** more".chars() {
            let caret = block.cursor_offset();
            block.replace_text_in_visible_range(caret..caret, &ch.to_string(), None, false, cx);
        }
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(block.record.title.visible_text(), "bold more");
        assert_eq!(block.record.title.serialize_markdown(), "**bold** more");
        let trailing_is_bold = block
            .record
            .title
            .fragments
            .iter()
            .any(|fragment| fragment.text.contains("more") && fragment.style.bold);
        assert!(
            !trailing_is_bold,
            "text after closing `**` must not be bold"
        );
    });
}

#[gpui::test]
async fn strikethrough_projection_only_expands_touched_span(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("a ~~gone~~ b"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.selected_range = 0..0;
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "a gone b"
    );

    block.update(cx, |block, _cx| {
        block.selected_range = 2..2;
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "a ~~gone~~ b"
    );
}

#[gpui::test]
async fn script_projection_expands_only_touched_span(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("x^2^ and H~2~O"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.selected_range = 0..0;
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "x2 and H2O"
    );

    block.update(cx, |block, _cx| {
        block.selected_range = 1..1;
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "x^2^ and H2O"
    );

    block.update(cx, |block, _cx| {
        block.clear_inline_projection();
        block.selected_range = "x2 and H".len().."x2 and H".len();
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "x2 and H~2~O"
    );
}

#[gpui::test]
async fn standalone_script_projection_uses_html_marker_fallback(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("<sup>2</sup> and <sub>n</sub>"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.selected_range = 0..0;
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "<sup>2</sup> and n"
    );

    block.update(cx, |block, _cx| {
        block.clear_inline_projection();
        block.selected_range = "2 and ".len().."2 and ".len();
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "2 and <sub>n</sub>"
    );
}

#[gpui::test]
async fn script_projection_marker_edit_unwraps_script_style(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(BlockKind::Paragraph, InlineTextTree::from_markdown("x^2^")),
        )
    });

    block.update(cx, |block, cx| {
        block.selected_range = 1..1;
        block.sync_inline_projection_for_focus(true);
        assert_eq!(block.display_text(), "x^2^");
        block.replace_text_in_visible_range(1..2, "", None, false, cx);
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(block.display_text(), "x2");
        assert_eq!(block.record.title.serialize_markdown(), "x2");
        assert!(
            block
                .inline_spans()
                .iter()
                .all(|span| span.style.script == InlineScript::Normal)
        );
    });
}

#[gpui::test]
async fn subscript_projection_marker_edit_unwraps_script_style(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(BlockKind::Paragraph, InlineTextTree::from_markdown("H~2~O")),
        )
    });

    block.update(cx, |block, cx| {
        block.selected_range = 1..1;
        block.sync_inline_projection_for_focus(true);
        assert_eq!(block.display_text(), "H~2~O");
        block.replace_text_in_visible_range(1..2, "", None, false, cx);
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(block.display_text(), "H2O");
        assert_eq!(block.record.title.serialize_markdown(), "H2O");
        assert!(
            block
                .record
                .title
                .render_cache()
                .spans()
                .iter()
                .all(|span| span.style.script == InlineScript::Normal)
        );
    });
}

#[gpui::test]
async fn script_projection_insertion_inside_span_preserves_script_style(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(BlockKind::Paragraph, InlineTextTree::from_markdown("x^2^")),
        )
    });

    block.update(cx, |block, cx| {
        block.selected_range = 1..1;
        block.sync_inline_projection_for_focus(true);
        assert_eq!(block.display_text(), "x^2^");
        block.replace_text_in_visible_range(3..3, "3", None, false, cx);
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(block.display_text(), "x^23^");
        assert_eq!(block.record.title.serialize_markdown(), "x^23^");
        assert_eq!(
            block.record.title.render_cache().spans()[1].style.script,
            InlineScript::Superscript
        );
    });
}

#[gpui::test]
async fn inline_code_projection_right_escape_stays_outside_after_rebuild(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("a `123` b"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.selected_range = 5..5;
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(block.read_with(cx, |block, _cx| block.cursor_offset()), 6);

    block.update(cx, |block, _cx| {
        let (target, affinity) = block
            .projected_move_right_target(block.cursor_offset())
            .expect("inner end should jump to outer end");
        block.assign_collapsed_selection_offset(target, affinity, None);
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "a `123` b"
    );
    assert_eq!(block.read_with(cx, |block, _cx| block.cursor_offset()), 7);

    block.update(cx, |block, _cx| {
        let target = block.next_boundary(block.cursor_offset());
        block.move_to_with_preferred_x(target, None, _cx);
    });
    assert_eq!(block.read_with(cx, |block, _cx| block.cursor_offset()), 8);
}

#[gpui::test]
async fn inline_code_projection_left_escape_stays_outside_after_rebuild(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("a `123` b"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.selected_range = 2..2;
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(block.read_with(cx, |block, _cx| block.cursor_offset()), 3);

    block.update(cx, |block, _cx| {
        let (target, affinity) = block
            .projected_move_left_target(block.cursor_offset())
            .expect("inner start should jump to outer start");
        block.assign_collapsed_selection_offset(target, affinity, None);
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(block.read_with(cx, |block, _cx| block.cursor_offset()), 2);

    block.update(cx, |block, _cx| {
        let target = block.previous_boundary(block.cursor_offset());
        block.move_to_with_preferred_x(target, None, _cx);
    });
    assert_eq!(block.read_with(cx, |block, _cx| block.cursor_offset()), 1);
}

#[gpui::test]
async fn strikethrough_projection_right_escape_stays_outside_after_rebuild(
    cx: &mut TestAppContext,
) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("a ~~123~~ b"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.selected_range = 5..5;
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(block.read_with(cx, |block, _cx| block.cursor_offset()), 7);

    block.update(cx, |block, _cx| {
        let (target, affinity) = block
            .projected_move_right_target(block.cursor_offset())
            .expect("inner end should jump to outer end");
        block.assign_collapsed_selection_offset(target, affinity, None);
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(block.read_with(cx, |block, _cx| block.cursor_offset()), 9);

    block.update(cx, |block, _cx| {
        let target = block.next_boundary(block.cursor_offset());
        block.move_to_with_preferred_x(target, None, _cx);
    });
    assert_eq!(block.read_with(cx, |block, _cx| block.cursor_offset()), 10);
}

#[gpui::test]
async fn strikethrough_projection_left_escape_stays_outside_after_rebuild(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("a ~~bc~~ d"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.selected_range = 2..2;
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(block.read_with(cx, |block, _cx| block.cursor_offset()), 4);

    block.update(cx, |block, _cx| {
        let (target, affinity) = block
            .projected_move_left_target(block.cursor_offset())
            .expect("expected projected move left target");
        block.assign_collapsed_selection_offset(target, affinity, None);
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(block.read_with(cx, |block, _cx| block.cursor_offset()), 2);

    block.update(cx, |block, _cx| {
        let target = block.previous_boundary(block.cursor_offset());
        block.move_to_with_preferred_x(target, None, _cx);
    });
    assert_eq!(block.read_with(cx, |block, _cx| block.cursor_offset()), 1);
}

#[gpui::test]
async fn word_start_boundaries_step_over_whole_words(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("hello world foo"),
            ),
        )
    });

    block.read_with(cx, |block, _cx| {
        // Word starts are at offsets 0 ("hello"), 6 ("world"), 12 ("foo").
        assert_eq!(block.next_word_start(0), 6);
        assert_eq!(block.next_word_start(3), 6);
        assert_eq!(block.next_word_start(6), 12);
        assert_eq!(block.next_word_start(12), 15);

        assert_eq!(block.previous_word_start(15), 12);
        assert_eq!(block.previous_word_start(12), 6);
        assert_eq!(block.previous_word_start(7), 6);
        assert_eq!(block.previous_word_start(6), 0);
        assert_eq!(block.previous_word_start(0), 0);
    });
}

#[gpui::test]
async fn select_word_at_selects_middle_word(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("alpha bravo charlie"),
            ),
        )
    });

    // "bravo" spans byte offsets 6..11; probe an offset inside it.
    block.update(cx, |block, cx| {
        assert!(block.select_word_at(8, cx));
    });
    block.read_with(cx, |block, _cx| {
        assert_eq!(block.selected_range, 6..11);
        assert!(!block.selection_reversed);
    });
}

#[gpui::test]
async fn select_word_at_trailing_boundary_excludes_following_space(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("alpha bravo charlie"),
            ),
        )
    });

    // Offset 11 sits right at the end of "bravo" (6..11), before the space.
    block.update(cx, |block, cx| {
        assert!(block.select_word_at(11, cx));
    });
    block.read_with(cx, |block, _cx| {
        assert_eq!(block.selected_range, 6..11);
    });
}

#[gpui::test]
async fn select_word_at_whitespace_leaves_selection_unchanged(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("alpha  bravo"),
            ),
        )
    });

    block.update(cx, |block, cx| {
        block.selected_range = 2..2;
        // Two spaces separate the words (5..7); offset 6 sits strictly
        // between them, past "alpha"'s trailing boundary at 5.
        assert!(!block.select_word_at(6, cx));
    });
    block.read_with(cx, |block, _cx| {
        assert_eq!(block.selected_range, 2..2);
    });
}

#[gpui::test]
async fn select_word_at_handles_multibyte_word(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("café bar"),
            ),
        )
    });

    // "café" is 5 bytes ('é' is 2 bytes in UTF-8), so it spans 0..5.
    block.update(cx, |block, cx| {
        assert!(block.select_word_at(2, cx));
    });
    block.read_with(cx, |block, _cx| {
        assert_eq!(block.selected_range, 0.."café".len());
        assert_eq!("café".len(), 5);
    });
}

#[gpui::test]
async fn inline_link_projection_only_expands_touched_span(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("a [link](https://example.com) b"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.selected_range = 0..0;
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "a link b"
    );

    block.update(cx, |block, _cx| {
        block.selected_range = 2..2;
        block.sync_inline_projection_for_focus(true);
    });
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "a [link](https://example.com) b"
    );
}

#[gpui::test]
async fn reference_style_link_resolves_and_expands_preserving_raw_syntax(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        let mut block = Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("[reference link][ref-link]"),
            ),
        );
        block.set_runtime_context(
            None,
            Arc::default(),
            Arc::new(parse_link_reference_definitions(
                "[ref-link]: https://example.com",
            )),
            Arc::default(),
        );
        block
    });

    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "reference link"
    );
    assert_eq!(
        block.read_with(cx, |block, _cx| block.inline_link_at(0).map(str::to_string)),
        Some("https://example.com".to_string())
    );

    block.update(cx, |block, _cx| {
        block.selected_range = 0..0;
        block.sync_inline_projection_for_focus(true);
    });

    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "[reference link][ref-link]"
    );
    assert_eq!(
        block.read_with(cx, |block, _cx| block.record.title.serialize_markdown()),
        "[reference link][ref-link]"
    );
}

#[gpui::test]
async fn reference_style_link_hit_exposes_raw_prompt_and_resolved_open_target(
    cx: &mut TestAppContext,
) {
    let block = cx.new(|cx| {
        let mut block = Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("[reference link][ref-links]"),
            ),
        );
        block.set_runtime_context(
            None,
            Arc::default(),
            Arc::new(parse_link_reference_definitions(
                "[ref-links]: https://example.com",
            )),
            Arc::default(),
        );
        block
    });

    assert_eq!(
        block.read_with(cx, |block, _cx| block.inline_link_hit_at(0).cloned()),
        Some(InlineLinkHit {
            prompt_target: "ref-links".to_string(),
            open_target: "https://example.com".to_string(),
        })
    );
}

#[gpui::test]
async fn inline_link_with_title_expands_title_but_opens_destination(cx: &mut TestAppContext) {
    let markdown = "[ABC](https://abc.com \"https://abc.com\")";
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown(markdown),
            ),
        )
    });

    assert_eq!(
        block.read_with(cx, |block, _cx| block.inline_link_hit_at(0).cloned()),
        Some(InlineLinkHit {
            prompt_target: "https://abc.com".to_string(),
            open_target: "https://abc.com".to_string(),
        })
    );

    block.update(cx, |block, _cx| {
        block.selected_range = 0..0;
        block.sync_inline_projection_for_focus(true);
    });

    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        markdown
    );
    assert_eq!(
        block.read_with(cx, |block, _cx| block.record.title.serialize_markdown()),
        markdown
    );
}

#[gpui::test]
async fn autolink_expands_with_angle_brackets_when_touched(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("<https://example.com>"),
            ),
        )
    });

    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "https://example.com"
    );

    block.update(cx, |block, _cx| {
        block.selected_range = 0..0;
        block.sync_inline_projection_for_focus(true);
    });

    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "<https://example.com>"
    );
}

#[gpui::test]
async fn projected_reference_target_stays_link_hit_testable(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        let mut block = Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("[reference link][ref-link]"),
            ),
        );
        block.set_runtime_context(
            None,
            Arc::default(),
            Arc::new(parse_link_reference_definitions(
                "[ref-link]: https://example.com",
            )),
            Arc::default(),
        );
        block
    });

    let target_offset = block.update(cx, |block, _cx| {
        block.selected_range = 0..0;
        block.sync_inline_projection_for_focus(true);
        block
            .display_text()
            .find("ref-link")
            .expect("projection should expose reference target")
    });

    assert_eq!(
        block.read_with(cx, |block, _cx| block
            .inline_link_hit_at(target_offset)
            .cloned()),
        Some(InlineLinkHit {
            prompt_target: "ref-link".to_string(),
            open_target: "https://example.com".to_string(),
        })
    );
}

#[gpui::test]
async fn projected_reference_syntax_maps_full_delimiter_range_back_to_markdown(
    cx: &mut TestAppContext,
) {
    let block = cx.new(|cx| {
        let mut block = Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("[reference link][ref-link]"),
            ),
        );
        block.set_runtime_context(
            None,
            Arc::default(),
            Arc::new(parse_link_reference_definitions(
                "[ref-link]: https://example.com",
            )),
            Arc::default(),
        );
        block
    });

    let display_len = block.update(cx, |block, _cx| {
        block.selected_range = 0..0;
        block.sync_inline_projection_for_focus(true);
        block.display_text().len()
    });

    assert_eq!(
        block.read_with(cx, |block, _cx| {
            block.current_range_to_markdown_range(0..display_len)
        }),
        0.."[reference link][ref-link]".len()
    );
}

#[gpui::test]
async fn editing_link_destination_inside_projection_preserves_link(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("a [link](https://example.com) b"),
            ),
        )
    });

    block.update(cx, |block, cx| {
        block.selected_range = 2..2;
        block.sync_inline_projection_for_focus(true);
        let expanded = block.display_text().to_string();
        let insert_at = expanded
            .find("example.com")
            .expect("expanded link should expose its destination");
        block.replace_text_in_visible_range(insert_at..insert_at, "docs.", None, false, cx);
    });

    assert_eq!(
        block.read_with(cx, |block, _cx| block.record.title.serialize_markdown()),
        "a [link](https://docs.example.com) b"
    );
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "a [link](https://docs.example.com) b"
    );
    assert_eq!(
        block.read_with(cx, |block, _cx| block.inline_link_at(3).map(str::to_string)),
        Some("https://docs.example.com".to_string())
    );
}

#[gpui::test]
async fn typing_after_inline_link_preserves_link(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("[Link](https://example.com/) x"),
            ),
        )
    });

    block.update(cx, |block, cx| {
        // Place the caret past the link (in the trailing text) so the edit does
        // not touch the link's projected run, then type. This is the case that
        // previously re-parsed from collapsed text and dropped the link.
        block.selected_range = 0..0;
        block.sync_inline_projection_for_focus(true);
        let end = block.display_text().len();
        block.selected_range = end..end;
        block.sync_inline_projection_for_focus(true);
        block.replace_text_in_visible_range(end..end, "y", None, false, cx);
    });

    assert_eq!(
        block.read_with(cx, |block, _cx| block.record.title.serialize_markdown()),
        "[Link](https://example.com/) xy"
    );
    assert_eq!(
        block.read_with(cx, |block, _cx| block.inline_link_at(0).map(str::to_string)),
        Some("https://example.com/".to_string())
    );
}

#[gpui::test]
async fn deleting_adjacent_text_preserves_reference_style_link_syntax(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        let mut block = Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("[ref][ref-link]a"),
            ),
        );
        block.set_runtime_context(
            None,
            Arc::default(),
            Arc::new(parse_link_reference_definitions(
                "[ref-link]: https://example.com",
            )),
            Arc::default(),
        );
        block
    });

    block.update(cx, |block, cx| {
        block.replace_text_in_visible_range(3..4, "", None, false, cx);
    });

    assert_eq!(
        block.read_with(cx, |block, _cx| block.record.title.serialize_markdown()),
        "[ref][ref-link]"
    );
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "ref"
    );
}

#[gpui::test]
async fn deleting_adjacent_text_preserves_autolink_syntax(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("<ref2>a"),
            ),
        )
    });

    block.update(cx, |block, cx| {
        block.replace_text_in_visible_range(4..5, "", None, false, cx);
    });

    assert_eq!(
        block.read_with(cx, |block, _cx| block.record.title.serialize_markdown()),
        "<ref2>"
    );
    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "ref2"
    );
}

#[gpui::test]
async fn link_projection_preserves_cursor_inside_destination_after_rebuild(
    cx: &mut TestAppContext,
) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("a [link](https://example.com) b"),
            ),
        )
    });

    block.update(cx, |block, cx| {
        block.selected_range = 2..2;
        block.sync_inline_projection_for_focus(true);
        let expanded = block.display_text().to_string();
        let destination_offset = expanded
            .find("example.com")
            .expect("expanded link should expose destination text");
        block.move_to_with_preferred_x(destination_offset, None, cx);
        block.sync_inline_projection_for_focus(true);
    });

    let destination_offset = block.read_with(cx, |block, _cx| {
        block
            .display_text()
            .find("example.com")
            .expect("expanded link should expose destination text")
    });
    assert_eq!(
        block.read_with(cx, |block, _cx| block.cursor_offset()),
        destination_offset
    );
}

#[gpui::test]
async fn link_projection_preserves_selection_inside_destination_after_rebuild(
    cx: &mut TestAppContext,
) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("a [link](https://example.com) b"),
            ),
        )
    });

    let selected_range = block.update(cx, |block, _cx| {
        block.selected_range = 2..2;
        block.sync_inline_projection_for_focus(true);
        let expanded = block.display_text().to_string();
        let destination_offset = expanded
            .find("example.com")
            .expect("expanded link should expose destination text");
        let selected_range = destination_offset..destination_offset + "example".len();
        block.selected_range = selected_range.clone();
        block.selection_reversed = false;
        block.sync_inline_projection_for_focus(true);
        selected_range
    });

    assert_eq!(
        block.read_with(cx, |block, _cx| block.selected_range.clone()),
        selected_range
    );
}

#[gpui::test]
async fn link_middle_delimiter_click_snaps_to_destination_start(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("a [link](https://example.com) b"),
            ),
        )
    });

    let destination_offset = block.update(cx, |block, cx| {
        block.selected_range = 2..2;
        block.sync_inline_projection_for_focus(true);
        let expanded = block.display_text().to_string();
        let middle = expanded
            .find("](")
            .expect("expanded link should expose middle delimiter");
        let destination_offset = expanded
            .find("https://")
            .expect("expanded link should expose destination start");
        let click_target = block.pointer_target_offset(middle + 1);
        block.move_to_with_preferred_x(click_target, None, cx);
        block.sync_inline_projection_for_focus(true);
        destination_offset
    });

    assert_eq!(
        block.read_with(cx, |block, _cx| block.cursor_offset()),
        destination_offset
    );
}

#[gpui::test]
async fn reversed_selection_survives_projection_focus_refresh(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("alpha beta"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.selected_range = 1..7;
        block.selection_reversed = true;
        block.sync_inline_projection_for_focus(true);
    });

    assert_eq!(
        block.read_with(cx, |block, _cx| block.selected_range.clone()),
        1..7
    );
    assert!(block.read_with(cx, |block, _cx| block.selection_reversed));
}

#[gpui::test]
async fn reversed_selection_survives_render_cache_refresh(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("alpha beta"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.selected_range = 1..7;
        block.selection_reversed = true;
        block.sync_render_cache();
    });

    assert_eq!(
        block.read_with(cx, |block, _cx| block.selected_range.clone()),
        1..7
    );
    assert!(block.read_with(cx, |block, _cx| block.selection_reversed));
}

#[gpui::test]
async fn reversed_selection_survives_clear_inline_projection(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("`code`"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.selected_range = 2..2;
        block.sync_inline_projection_for_focus(true);
        block.selected_range = 1..5;
        block.selection_reversed = true;
        block.clear_inline_projection();
    });

    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "code"
    );
    assert_eq!(
        block.read_with(cx, |block, _cx| block.selected_range.clone()),
        0..4
    );
    assert!(block.read_with(cx, |block, _cx| block.selection_reversed));
}

#[gpui::test]
async fn reversed_selection_inside_link_destination_survives_focus_refresh(
    cx: &mut TestAppContext,
) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("a [link](https://example.com) b"),
            ),
        )
    });

    let expected = block.update(cx, |block, _cx| {
        block.selected_range = 2..2;
        block.sync_inline_projection_for_focus(true);
        let expanded = block.display_text().to_string();
        let destination_offset = expanded
            .find("example.com")
            .expect("expanded link should expose destination text");
        let expected = destination_offset..destination_offset + "example".len();
        block.selected_range = expected.clone();
        block.selection_reversed = true;
        block.sync_inline_projection_for_focus(true);
        expected
    });

    assert_eq!(
        block.read_with(cx, |block, _cx| block.selected_range.clone()),
        expected
    );
    assert!(block.read_with(cx, |block, _cx| block.selection_reversed));
}

#[gpui::test]
async fn ime_selected_text_range_reports_reversed_for_right_to_left_selection(
    cx: &mut TestAppContext,
) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("alpha beta"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.selected_range = 1..7;
        block.selection_reversed = true;
    });

    let selection = cx.update(|window, cx| {
        block.update(cx, |block, block_cx| {
            <Block as EntityInputHandler>::selected_text_range(block, false, window, block_cx)
                .expect("selection")
        })
    });

    assert_eq!(selection.range, 1..7);
    assert!(selection.reversed);
}

#[gpui::test]
async fn ime_replace_text_replaces_right_to_left_selection_in_source_raw_mode(
    cx: &mut TestAppContext,
) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        let mut block = Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("alpha beta"),
            ),
        );
        block.set_source_raw_mode();
        block
    });

    block.update(cx, |block, _cx| {
        block.selected_range = 1..7;
        block.selection_reversed = true;
    });

    cx.update(|window, cx| {
        block.update(cx, |block, block_cx| {
            <Block as EntityInputHandler>::replace_text_in_range(
                block, None, "Z", window, block_cx,
            );
        });
    });

    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "aZeta"
    );
    assert_eq!(
        block.read_with(cx, |block, _cx| block.selected_range.clone()),
        2..2
    );
    assert!(!block.read_with(cx, |block, _cx| block.selection_reversed));
}

#[gpui::test]
async fn source_document_mode_enables_line_numbers(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        let mut block = Block::with_record(
            cx,
            BlockRecord::new(BlockKind::Paragraph, InlineTextTree::plain("a\nb")),
        );
        block.set_source_document_mode();
        block
    });

    block.read_with(cx, |block, _cx| {
        assert!(block.is_source_raw_mode());
        assert!(block.show_source_line_numbers());
    });
}

#[gpui::test]
async fn source_raw_mode_does_not_enable_line_numbers(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        let mut block = Block::with_record(
            cx,
            BlockRecord::new(BlockKind::Paragraph, InlineTextTree::plain("raw")),
        );
        block.set_source_raw_mode();
        block
    });

    block.read_with(cx, |block, _cx| {
        assert!(block.is_source_raw_mode());
        assert!(!block.show_source_line_numbers());
    });
}

#[gpui::test]
async fn ime_replace_and_mark_text_replaces_right_to_left_selection_in_table_cell(
    cx: &mut TestAppContext,
) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        let mut block = Block::with_record(
            cx,
            BlockRecord::new(BlockKind::Paragraph, InlineTextTree::from_markdown("alpha")),
        );
        block.set_table_cell_mode(
            TableCellPosition { row: 0, column: 0 },
            crate::components::TableColumnAlignment::Left,
        );
        block
    });

    block.update(cx, |block, _cx| {
        block.selected_range = 1..4;
        block.selection_reversed = true;
    });

    cx.update(|window, cx| {
        block.update(cx, |block, block_cx| {
            <Block as EntityInputHandler>::replace_and_mark_text_in_range(
                block,
                None,
                "XY",
                Some(0..1),
                window,
                block_cx,
            );
        });
    });

    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "aXYa"
    );
    assert_eq!(
        block.read_with(cx, |block, _cx| block.selected_range.clone()),
        1..2
    );
    assert_eq!(
        block.read_with(cx, |block, _cx| block.marked_range.clone()),
        Some(1..3)
    );
    assert!(!block.read_with(cx, |block, _cx| block.selection_reversed));
}

#[gpui::test]
async fn ime_commit_inside_inline_code_preserves_code_style(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("aaa`hello world`aaa"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        let cursor = "aaahello".len();
        block.selected_range = cursor..cursor;
    });

    cx.update(|window, cx| {
        block.update(cx, |block, block_cx| {
            <Block as EntityInputHandler>::replace_and_mark_text_in_range(
                block,
                None,
                "ni",
                Some(2..2),
                window,
                block_cx,
            );
            <Block as EntityInputHandler>::replace_text_in_range(
                block, None, "你", window, block_cx,
            );
        });
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(block.display_text(), "aaahello你 worldaaa");
        assert_eq!(
            block.record.title.serialize_markdown(),
            "aaa`hello你 world`aaa"
        );
        assert_only_code_range(block, "aaa".len().."aaahello你 world".len());
    });
}

#[gpui::test]
async fn ime_commit_inside_projected_inline_code_preserves_code_style(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("aaa`hello world`aaa"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        let cursor = "aaahello".len();
        block.selected_range = cursor..cursor;
        block.sync_inline_projection_for_focus(true);
        assert_eq!(block.display_text(), "aaa`hello world`aaa");
    });

    cx.update(|window, cx| {
        block.update(cx, |block, block_cx| {
            <Block as EntityInputHandler>::replace_and_mark_text_in_range(
                block,
                None,
                "ni",
                Some(2..2),
                window,
                block_cx,
            );
            <Block as EntityInputHandler>::replace_text_in_range(
                block, None, "你", window, block_cx,
            );
        });
    });

    block.update(cx, |block, _cx| {
        assert_eq!(
            block.record.title.serialize_markdown(),
            "aaa`hello你 world`aaa"
        );
        block.clear_inline_projection();
        assert_eq!(block.display_text(), "aaahello你 worldaaa");
        assert_only_code_range(block, "aaa".len().."aaahello你 world".len());
    });
}

#[gpui::test]
async fn replacing_selection_inside_inline_code_preserves_code_style(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("aaa`hello world`aaa"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        let start = "aaahello ".len();
        let end = "aaahello world".len();
        block.selected_range = start..end;
    });

    cx.update(|window, cx| {
        block.update(cx, |block, block_cx| {
            <Block as EntityInputHandler>::replace_text_in_range(
                block, None, "你", window, block_cx,
            );
        });
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(block.display_text(), "aaahello 你aaa");
        assert_eq!(block.record.title.serialize_markdown(), "aaa`hello 你`aaa");
        assert_only_code_range(block, "aaa".len().."aaahello 你".len());
    });
}

#[gpui::test]
async fn replacing_selection_across_inline_code_boundary_stays_plain(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("aaa`hello`bbb"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.selected_range = "aaahel".len().."aaahellobb".len();
    });

    cx.update(|window, cx| {
        block.update(cx, |block, block_cx| {
            <Block as EntityInputHandler>::replace_text_in_range(
                block, None, "你", window, block_cx,
            );
        });
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(block.display_text(), "aaahel你b");
        assert_eq!(block.record.title.serialize_markdown(), "aaa`hel`你b");
        assert_only_code_range(block, "aaa".len().."aaahel".len());
    });
}

#[test]
fn ime_utf16_ranges_keep_multilingual_boundaries() {
    let text = "中文😀かな";
    let emoji_utf8 = "中文".len().."中文😀".len();
    assert_eq!(Block::utf16_range_to_utf8_in(text, &(2..4)), emoji_utf8);
    assert_eq!(Block::utf8_range_to_utf16_in(text, &emoji_utf8), 2..4);
}

#[gpui::test]
async fn ime_replace_text_handles_cjk_and_emoji_utf16_ranges(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        let mut block = Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::plain("中文😀かな".to_string()),
            ),
        );
        block.set_source_raw_mode();
        block
    });

    cx.update(|window, cx| {
        block.update(cx, |block, block_cx| {
            <Block as EntityInputHandler>::replace_text_in_range(
                block,
                Some(2..4),
                "語",
                window,
                block_cx,
            );
        });
    });

    assert_eq!(
        block.read_with(cx, |block, _cx| block.display_text().to_string()),
        "中文語かな"
    );
    assert_eq!(
        block.read_with(cx, |block, _cx| block.selected_range.clone()),
        "中文語".len().."中文語".len()
    );
}

#[gpui::test]
async fn ime_selection_ignores_editor_external_selection(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("alpha beta"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.selected_range = 1..1;
        block.editor_selection_range = Some(0..block.visible_len());
    });

    let selection = cx.update(|window, cx| {
        block.update(cx, |block, block_cx| {
            <Block as EntityInputHandler>::selected_text_range(block, false, window, block_cx)
                .expect("selection")
        })
    });

    assert_eq!(selection.range, 1..1);
    assert!(!selection.reversed);
}

#[gpui::test]
async fn focusing_rendered_image_does_not_auto_expand(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("![diagram](./assets/diagram.png)"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.sync_render_cache();
        assert!(block.showing_rendered_image());
        assert!(!block.image_edit_expanded);

        assert!(!block.sync_image_focus_state(true));
        assert!(block.showing_rendered_image());
        assert!(!block.image_edit_expanded);
    });
}

#[gpui::test]
async fn changing_runtime_context_base_dir_invalidates_resolved_image_cache(
    cx: &mut TestAppContext,
) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("![diagram](assets/diagram.png)"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.sync_render_cache();

        block.set_runtime_context(
            Some(PathBuf::from("/tmp/velotype-test-a")),
            Arc::default(),
            Arc::default(),
            Arc::default(),
        );
        let first = block
            .image_runtime()
            .expect("standalone image runtime")
            .resolved_source
            .clone();
        assert_eq!(
            first,
            ImageResolvedSource::Local(PathBuf::from("/tmp/velotype-test-a/assets/diagram.png"))
        );

        // A save-as or move to another directory must not keep serving the
        // path resolved against the old `image_base_dir`: the cache is
        // keyed only by `src`, so it has to be invalidated whenever
        // `base_dir` changes.
        block.set_runtime_context(
            Some(PathBuf::from("/tmp/velotype-test-b")),
            Arc::default(),
            Arc::default(),
            Arc::default(),
        );
        let second = block
            .image_runtime()
            .expect("standalone image runtime")
            .resolved_source
            .clone();
        assert_eq!(
            second,
            ImageResolvedSource::Local(PathBuf::from("/tmp/velotype-test-b/assets/diagram.png"))
        );
        assert_ne!(first, second);
    });
}

#[gpui::test]
async fn requested_rendered_image_expansion_enters_raw_markdown_editing(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("![diagram](./assets/diagram.png)"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.sync_render_cache();
        block.request_image_edit_expansion();
        assert!(block.sync_image_focus_state(true));
        assert!(block.image_edit_expanded);
        assert!(!block.showing_rendered_image());
        assert_eq!(block.cursor_offset(), block.visible_len());
    });
}

#[gpui::test]
async fn blurred_valid_rendered_image_recovers_image_presentation(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("![diagram](./assets/diagram.png)"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.sync_render_cache();
        block.request_image_edit_expansion();
        assert!(block.sync_image_focus_state(true));
        assert!(block.image_edit_expanded);

        assert!(block.sync_image_focus_state(false));
        assert!(!block.image_edit_expanded);
        assert!(block.showing_rendered_image());
    });
}

#[gpui::test]
async fn broken_rendered_image_syntax_blurs_back_to_plain_text(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("![diagram](./assets/diagram.png)"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.sync_render_cache();
        block.request_image_edit_expansion();
        assert!(block.sync_image_focus_state(true));

        block
            .record
            .set_title(InlineTextTree::from_markdown("not an image anymore"));
        block.sync_render_cache();
        assert!(!block.sync_image_focus_state(false));
        assert!(block.image_runtime().is_none());
        assert!(!block.image_edit_expanded);
        assert!(!block.showing_rendered_image());
        assert_eq!(block.display_text(), "not an image anymore");
    });
}

fn sample_table_with_widths() -> TableData {
    TableData {
        header: vec![
            InlineTextTree::plain("A".to_string()),
            InlineTextTree::plain("B".to_string()),
        ],
        rows: vec![vec![
            InlineTextTree::plain("1".to_string()),
            InlineTextTree::plain("2".to_string()),
        ]],
        alignments: vec![TableColumnAlignment::Left, TableColumnAlignment::Right],
        // Non-uniform so the round trip exercises the explicit-width path
        // rather than collapsing to auto-sized (`None`) dashes.
        widths: Some(vec![0.25, 0.75]),
    }
}

#[gpui::test]
async fn table_markdown_editing_disabled_by_default_keeps_native_grid(cx: &mut TestAppContext) {
    let block =
        cx.new(|cx| Block::with_record(cx, BlockRecord::table(sample_table_with_widths())));

    block.update(cx, |block, _cx| {
        // `enabled: false` is the default-off preference: focusing must not
        // enter raw-Markdown edit mode, so the native grid is unaffected.
        assert!(!block.sync_table_markdown_focus_state(true, false));
        assert!(!block.is_table_markdown_editing());
        assert!(block.record.table.is_some());
    });
}

#[gpui::test]
async fn focusing_table_with_markdown_editing_enabled_shows_its_markdown(cx: &mut TestAppContext) {
    let block =
        cx.new(|cx| Block::with_record(cx, BlockRecord::table(sample_table_with_widths())));

    block.update(cx, |block, _cx| {
        assert!(block.sync_table_markdown_focus_state(true, true));
        assert!(block.is_table_markdown_editing());
        let markdown = block.record.title.visible_text().to_string();
        assert!(markdown.contains("| A | B |"));
        assert!(markdown.contains("| 1 | 2 |"));
    });
}

#[gpui::test]
async fn blurring_table_markdown_edit_reparses_into_equivalent_table_data(cx: &mut TestAppContext) {
    let original = sample_table_with_widths();
    let block = cx.new(|cx| Block::with_record(cx, BlockRecord::table(original.clone())));

    block.update(cx, |block, _cx| {
        assert!(block.sync_table_markdown_focus_state(true, true));
        // Blur without changing the text: it must reparse into an equivalent
        // `TableData`, including the explicit widths.
        assert!(block.sync_table_markdown_focus_state(false, true));
        assert!(!block.is_table_markdown_editing());
        let table = block.record.table.as_ref().expect("table should reparse");
        assert_eq!(table.header, original.header);
        assert_eq!(table.rows, original.rows);
        assert_eq!(table.alignments, original.alignments);
        assert_eq!(table.widths, original.widths);
    });
}

#[gpui::test]
async fn invalid_table_markdown_at_blur_keeps_editing_and_keeps_typed_text(cx: &mut TestAppContext) {
    let block =
        cx.new(|cx| Block::with_record(cx, BlockRecord::table(sample_table_with_widths())));

    block.update(cx, |block, _cx| {
        assert!(block.sync_table_markdown_focus_state(true, true));
        block
            .record
            .set_title(InlineTextTree::plain("not a table at all".to_string()));

        // Blurring with Markdown that no longer parses as a table must not
        // drop the typed text or silently revert to the pre-edit table.
        assert!(!block.sync_table_markdown_focus_state(false, true));
        assert!(block.is_table_markdown_editing());
        assert_eq!(block.record.title.visible_text(), "not a table at all");
    });
}

#[gpui::test]
async fn code_block_cache_builds_rust_highlight_spans(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::CodeBlock {
                    language: Some("rust".into()),
                },
                InlineTextTree::plain("fn main() {\n    let value: i32 = 42;\n}\n"),
            ),
        )
    });

    let highlight = block
        .read_with(cx, |block, _cx| block.code_highlight_result().cloned())
        .expect("code block should cache a highlight result");
    assert_eq!(highlight.language, CodeLanguageKey::Rust);
    assert!(!highlight.spans.is_empty());
}

#[gpui::test]
async fn code_block_cache_updates_when_language_changes(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::CodeBlock {
                    language: Some("rust".into()),
                },
                InlineTextTree::plain("fn main() {\n    let value = 42;\n}\n"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.record.kind = BlockKind::CodeBlock {
            language: Some("text".into()),
        };
        block.sync_render_cache();
    });

    let highlight = block
        .read_with(cx, |block, _cx| block.code_highlight_result().cloned())
        .expect("known plain fallback should still cache a result");
    assert_eq!(highlight.language, CodeLanguageKey::PlainText);
    assert!(highlight.spans.is_empty());
}

#[gpui::test]
async fn code_block_language_setter_updates_highlight_without_changing_content(
    cx: &mut TestAppContext,
) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::CodeBlock {
                    language: Some("rust".into()),
                },
                InlineTextTree::plain("print('hello')"),
            ),
        )
    });

    block.update(cx, |block, cx| {
        let range = 0..block.code_language_text().len();
        block.replace_code_language_text_in_range(range, "python", None, false, cx);
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(block.code_language_text(), "python");
        assert_eq!(block.display_text(), "print('hello')");
        assert_eq!(
            block
                .code_highlight_result()
                .expect("python should highlight")
                .language,
            CodeLanguageKey::Python
        );
    });
}

#[gpui::test]
async fn code_block_language_accepts_unknown_language_as_plain_rendering(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::CodeBlock {
                    language: Some("rust".into()),
                },
                InlineTextTree::plain("fn main() {}"),
            ),
        )
    });

    block.update(cx, |block, cx| {
        let range = 0..block.code_language_text().len();
        block.replace_code_language_text_in_range(range, "unknown-lang", None, false, cx);
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(block.code_language_text(), "unknown-lang");
        assert!(block.code_highlight_result().is_none());
    });
}

#[gpui::test]
async fn code_language_input_uses_ime_path_without_touching_code_content(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::CodeBlock {
                    language: Some("rust".into()),
                },
                InlineTextTree::plain("fn main() {}"),
            ),
        )
    });

    cx.update(|window, cx| {
        block.update(cx, |block, block_cx| {
            block.code_language_focus_handle.focus(window, block_cx);
            block.code_language_selected_range = 0..block.code_language_text().len();
            block.selected_range = 3..3;
            <Block as EntityInputHandler>::replace_text_in_range(
                block, None, "python", window, block_cx,
            );
        });
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(block.code_language_text(), "python");
        assert_eq!(block.display_text(), "fn main() {}");
        assert_eq!(block.selected_range, 3..3);
        assert_eq!(block.code_language_selected_range, 6..6);
    });
}

#[gpui::test]
async fn code_language_input_handles_utf16_ranges(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::CodeBlock {
                    language: Some("zh😀kana".into()),
                },
                InlineTextTree::plain("body"),
            ),
        )
    });

    cx.update(|window, cx| {
        block.update(cx, |block, block_cx| {
            block.code_language_focus_handle.focus(window, block_cx);
            <Block as EntityInputHandler>::replace_text_in_range(
                block,
                Some(2..4),
                "py",
                window,
                block_cx,
            );
        });
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(block.code_language_text(), "zhpykana");
        assert_eq!(block.display_text(), "body");
    });
}

#[gpui::test]
async fn code_language_ime_selection_tracks_collapsed_crlf(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::CodeBlock {
                    language: Some("rust".into()),
                },
                InlineTextTree::plain("body"),
            ),
        )
    });

    cx.update(|window, cx| {
        block.update(cx, |block, block_cx| {
            block.code_language_focus_handle.focus(window, block_cx);
            block.code_language_selected_range = 0..4;
            <Block as EntityInputHandler>::replace_and_mark_text_in_range(
                block,
                None,
                "a\r\n😀",
                Some(3..5),
                window,
                block_cx,
            );
        });
    });

    block.read_with(cx, |block, _| {
        assert_eq!(block.code_language_text(), "a 😀");
        assert_eq!(block.code_language_selected_range, 2..6);
        assert_eq!(block.code_language_marked_range, Some(0..6));
        assert_eq!(block.display_text(), "body");
    });
}

#[gpui::test]
async fn code_language_input_clears_language_when_empty(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::CodeBlock {
                    language: Some("rust".into()),
                },
                InlineTextTree::plain("body"),
            ),
        )
    });

    cx.update(|window, cx| {
        block.update(cx, |block, block_cx| {
            block.code_language_focus_handle.focus(window, block_cx);
            block.code_language_selected_range = 0..block.code_language_text().len();
            <Block as EntityInputHandler>::replace_text_in_range(block, None, "", window, block_cx);
        });
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(block.code_language_text(), "");
        assert!(matches!(
            block.kind(),
            BlockKind::CodeBlock { language: None }
        ));
        assert!(block.code_highlight_result().is_none());
    });
}

#[gpui::test]
async fn ending_pointer_selection_session_preserves_text_state(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::CodeBlock {
                    language: Some("rust".into()),
                },
                InlineTextTree::plain("fn main() {}"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.is_selecting = true;
        block.code_language_is_selecting = true;
        block.selected_range = 3..7;
        block.marked_range = Some(4..6);
        block.code_language_selected_range = 1..3;
        block.code_language_marked_range = Some(1..2);

        assert!(block.end_pointer_selection_session());
        assert!(!block.is_selecting);
        assert!(!block.code_language_is_selecting);
        assert_eq!(block.selected_range, 3..7);
        assert_eq!(block.marked_range, Some(4..6));
        assert_eq!(block.code_language_selected_range, 1..3);
        assert_eq!(block.code_language_marked_range, Some(1..2));

        assert!(!block.end_pointer_selection_session());
    });
}

#[gpui::test]
async fn non_dragging_mouse_move_ends_stale_text_selection(cx: &mut TestAppContext) {
    cx.update(|cx| {
        I18nManager::init(cx);
        ThemeManager::init(cx);
    });
    let (block, cx) = cx.add_window_view(|_window, cx| {
        Block::with_record(
            cx,
            BlockRecord::new(BlockKind::Paragraph, InlineTextTree::plain("hello world")),
        )
    });

    let event = MouseMoveEvent {
        position: point(px(8.0), px(8.0)),
        pressed_button: None,
        modifiers: Modifiers::default(),
    };
    cx.update(|window, cx| {
        block.update(cx, |block, cx| {
            block.is_selecting = true;
            block.selected_range = 3..7;
            block.marked_range = Some(4..6);

            block.on_mouse_move(&event, window, cx);

            assert!(!block.is_selecting);
            assert_eq!(block.selected_range, 3..7);
            assert_eq!(block.marked_range, Some(4..6));
        });
    });
}

#[gpui::test]
async fn dragging_mouse_move_keeps_text_selection_session_active(cx: &mut TestAppContext) {
    cx.update(|cx| {
        I18nManager::init(cx);
        ThemeManager::init(cx);
    });
    let (block, cx) = cx.add_window_view(|_window, cx| {
        Block::with_record(
            cx,
            BlockRecord::new(BlockKind::Paragraph, InlineTextTree::plain("hello world")),
        )
    });

    let event = MouseMoveEvent {
        position: point(px(8.0), px(8.0)),
        pressed_button: Some(MouseButton::Left),
        modifiers: Modifiers::default(),
    };
    cx.update(|window, cx| {
        block.update(cx, |block, cx| {
            block.is_selecting = true;
            block.on_mouse_move(&event, window, cx);
            assert!(block.is_selecting);
        });
    });
}

#[gpui::test]
async fn non_dragging_mouse_move_ends_stale_code_language_selection(cx: &mut TestAppContext) {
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
                InlineTextTree::plain("fn main() {}"),
            ),
        )
    });

    let event = MouseMoveEvent {
        position: point(px(8.0), px(8.0)),
        pressed_button: None,
        modifiers: Modifiers::default(),
    };
    cx.update(|window, cx| {
        block.update(cx, |block, cx| {
            block.code_language_is_selecting = true;
            block.code_language_selected_range = 1..3;
            block.code_language_marked_range = Some(1..2);

            block.on_code_language_mouse_move(&event, window, cx);

            assert!(!block.code_language_is_selecting);
            assert_eq!(block.code_language_selected_range, 1..3);
            assert_eq!(block.code_language_marked_range, Some(1..2));
        });
    });
}

#[gpui::test]
async fn code_language_mouse_up_out_ends_selection_without_clearing_text_state(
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
                BlockKind::CodeBlock {
                    language: Some("rust".into()),
                },
                InlineTextTree::plain("fn main() {}"),
            ),
        )
    });

    let event = MouseUpEvent {
        position: point(px(200.0), px(200.0)),
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 1,
    };
    cx.update(|window, cx| {
        block.update(cx, |block, cx| {
            block.is_selecting = true;
            block.code_language_is_selecting = true;
            block.selected_range = 3..7;
            block.marked_range = Some(4..6);
            block.code_language_selected_range = 1..3;
            block.code_language_marked_range = Some(1..2);

            block.on_code_language_mouse_up_out(&event, window, cx);

            assert!(block.is_selecting);
            assert!(!block.code_language_is_selecting);
            assert_eq!(block.selected_range, 3..7);
            assert_eq!(block.marked_range, Some(4..6));
            assert_eq!(block.code_language_selected_range, 1..3);
            assert_eq!(block.code_language_marked_range, Some(1..2));
        });
    });
}

#[gpui::test]
async fn code_block_without_language_keeps_plain_rendering(cx: &mut TestAppContext) {
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::CodeBlock { language: None },
                InlineTextTree::plain("no highlighting here"),
            ),
        )
    });

    assert!(block.read_with(cx, |block, _cx| block.code_highlight_result().is_none()));
}

#[gpui::test]
async fn editing_link_anchor_in_math_block_matches_plain_paragraph(cx: &mut TestAppContext) {
    // A block mixing inline math with a link is "source preserving", which used
    // to route its link edits through the markdown-space path. That path assumed
    // the anchor label began right after `[`, so the anchor's own emphasis
    // markers shifted the mapping and edits landed on the wrong character. Inline
    // links now edit through the link projection in every block, so deleting a
    // revealed anchor delimiter touches the delimiter, not a label character.
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("$x^2$ [**bold**](https://e.com)"),
            ),
        )
    });

    cx.update(|window, cx| {
        block.update(cx, |block, cx| {
            block.move_to("$x^2$ bo".len(), cx);
            block.sync_inline_projection_for_focus(true);

            // Caret just past the revealed opening `**` of the bold anchor.
            let projected = block.display_text().to_string();
            assert_eq!(projected, "$x^2$ [**bold**](https://e.com)");
            let after_open = projected.find("[**").unwrap() + "[**".len();
            block.selected_range = after_open..after_open;

            block.on_delete_back(&DeleteBack, window, cx);

            let markdown = block.record.title.serialize_markdown();
            assert!(
                markdown.starts_with("$x^2$ "),
                "math source preserved: {markdown:?}"
            );
            assert!(
                markdown.contains("bold"),
                "anchor label must stay intact, only the delimiter is edited: {markdown:?}"
            );
        });
    });
}

#[gpui::test]
async fn completing_link_in_math_block_places_caret_after_closing_paren(cx: &mut TestAppContext) {
    // A block mixing math with a link edits in markdown space. Typing the closing
    // `)` completes the link, and the caret must land just past it (like a plain
    // paragraph) rather than inside the anchor before `]`.
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("$x$ [link](google.com"),
            ),
        )
    });

    cx.update(|window, cx| {
        block.update(cx, |block, cx| {
            block.move_to(block.visible_len(), cx);
            block.sync_inline_projection_for_focus(true);
            block.replace_text_in_range(None, ")", window, cx);
            block.sync_inline_projection_for_focus(true);

            assert_eq!(
                block.record.title.serialize_markdown(),
                "$x$ [link](google.com)"
            );
            assert_eq!(block.display_text(), "$x$ [link](google.com)");
            let end = block.visible_len();
            assert_eq!(block.selected_range, end..end);
        });
    });
}

#[gpui::test]
async fn rtl_selection_across_trailing_link_keeps_block_end_anchor(cx: &mut TestAppContext) {
    // A link sitting at the very end of a block that also contains inline math
    // stays expanded while the projection is rebuilt on every render. Dragging a
    // selection right-to-left from the block end across the link used to collapse
    // the anchor onto the closing `]` of the anchor text, because the trailing
    // `](url)` delimiters all share one clean offset and the remap snapped back
    // to the inner cursor position. The anchor must stay at the block end.
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("$x$ [link](google.com)"),
            ),
        )
    });

    block.update(cx, |block, cx| {
        block.move_to(block.visible_len(), cx);
        block.sync_inline_projection_for_focus(true);
        let end = block.visible_len();
        assert_eq!(block.display_text(), "$x$ [link](google.com)");

        // Start an RTL selection at the block end and drag the head left,
        // re-syncing the projection after each move like the render loop does.
        block.move_to(end, cx);
        block.sync_inline_projection_for_focus(true);
        for target in (0..end).rev() {
            block.select_to(target, cx);
            block.sync_inline_projection_for_focus(true);
            assert_eq!(
                block.selected_range,
                target..end,
                "RTL selection anchor must stay at the block end (head {target})"
            );
            assert!(block.selection_reversed);
        }
    });
}

#[gpui::test]
async fn typing_destination_into_empty_link_parens_keeps_caret_inside(cx: &mut TestAppContext) {
    // Fixes an edge case where batched auto-pair macro `()+Left` caused first character typed
    // into `()` of link to snap the caret past `)` with rest of URL landing outside the link.
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("[GitHub]"),
            ),
        )
    });

    block.update(cx, |block, cx| {
        // Auto-pair the `()` after the label, then drop the caret between them.
        block.selected_range = 8..8;
        block.sync_inline_projection_for_focus(true);
        block.replace_text_in_visible_range(8..8, "()", None, false, cx);
        block.sync_inline_projection_for_focus(true);
        let between = block.display_text().find(')').expect("closing paren");
        block.selected_range = between..between;
        block.sync_inline_projection_for_focus(true);
        for ch in "https://github.com".chars() {
            let at = block.selected_range.clone();
            block.replace_text_in_visible_range(at, &ch.to_string(), None, false, cx);
            block.sync_inline_projection_for_focus(true);
        }
    });

    block.read_with(cx, |block, _cx| {
        assert_eq!(
            block.record.title.serialize_markdown(),
            "[GitHub](https://github.com)"
        );
        assert_eq!(
            block.inline_link_at(1).map(str::to_string),
            Some("https://github.com".to_string())
        );
        // Caret stays inside `()`, just before the closing `)`.
        let close = block.display_text().find(')').expect("closing paren");
        assert_eq!(block.selected_range, close..close);
    });
}

#[gpui::test]
async fn clicking_rendered_image_emits_expand_request(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(
            cx,
            BlockRecord::new(
                BlockKind::Paragraph,
                InlineTextTree::from_markdown("![diagram](./assets/diagram.png)"),
            ),
        )
    });

    block.update(cx, |block, _cx| {
        block.sync_render_cache();
        assert!(block.showing_rendered_image());
    });

    let seen: Rc<RefCell<Vec<BlockEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = seen.clone();
    cx.update(|_window, cx| {
        cx.subscribe(&block, move |_block, event: &BlockEvent, _cx| {
            sink.borrow_mut().push(event.clone());
        })
        .detach();
    });

    cx.update(|window, cx| {
        let event = MouseDownEvent {
            button: MouseButton::Left,
            position: point(px(10.0), px(10.0)),
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        };
        block.update(cx, |block, cx| block.on_mouse_down(&event, window, cx));
    });

    let events = seen.borrow();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, BlockEvent::RequestExpandImage { .. }))
            .count(),
        1,
        "clicking a rendered image should emit exactly one expand request"
    );
    let runtime = events
        .iter()
        .find_map(|event| match event {
            BlockEvent::RequestExpandImage { runtime } => Some(runtime.clone()),
            _ => None,
        })
        .expect("expand request should carry an image runtime");
    assert!(!matches!(
        runtime.resolved_source,
        ImageResolvedSource::Unusable
    ));
}

#[gpui::test]
async fn clicking_rendered_mermaid_emits_expand_request(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let raw = "```mermaid\nflowchart LR\nA --> B\n```";
    let block = cx.new(|cx| Block::with_record(cx, BlockRecord::mermaid(raw)));

    let seen: Rc<RefCell<Vec<BlockEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = seen.clone();
    cx.update(|_window, cx| {
        crate::config::EditorSettings::set_reveal_diagram_source_on_double_click(cx, false);
        cx.subscribe(&block, move |_block, event: &BlockEvent, _cx| {
            sink.borrow_mut().push(event.clone());
        })
        .detach();
    });

    cx.update(|window, cx| {
        let event = MouseDownEvent {
            button: MouseButton::Left,
            position: point(px(10.0), px(10.0)),
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        };
        block.update(cx, |block, cx| block.on_mouse_down(&event, window, cx));
    });

    let events = seen.borrow();
    let expand_requests: Vec<_> = events
        .iter()
        .filter(|event| matches!(event, BlockEvent::RequestExpandDiagram { .. }))
        .collect();
    assert_eq!(
        expand_requests.len(),
        1,
        "clicking a rendered mermaid diagram should emit exactly one expand request"
    );
    if let Some(BlockEvent::RequestExpandDiagram { source }) = expand_requests.first() {
        assert_eq!(source, raw);
    } else {
        panic!("expand request should carry the raw markdown");
    }
}

#[gpui::test]
async fn clicking_mermaid_with_revealed_source_does_not_emit_expand_request(
    cx: &mut TestAppContext,
) {
    let cx = cx.add_empty_window();
    let raw = "```mermaid\nflowchart LR\nA --> B\n```";
    let block = cx.new(|cx| Block::with_record(cx, BlockRecord::mermaid(raw)));

    block.update(cx, |block, _| block.diagram_source_revealed = true);

    let seen: Rc<RefCell<Vec<BlockEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = seen.clone();
    cx.update(|_window, cx| {
        cx.subscribe(&block, move |_block, event: &BlockEvent, _cx| {
            sink.borrow_mut().push(event.clone());
        })
        .detach();
    });

    cx.update(|window, cx| {
        let event = MouseDownEvent {
            button: MouseButton::Left,
            position: point(px(10.0), px(10.0)),
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        };
        block.update(cx, |block, cx| block.on_mouse_down(&event, window, cx));
    });

    let events = seen.borrow();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, BlockEvent::RequestExpandDiagram { .. })),
        "clicking a mermaid diagram with revealed source should not emit an expand request"
    );
}

#[gpui::test]
async fn single_click_with_diagram_reveal_pref_enabled_does_not_emit_expand_request(
    cx: &mut TestAppContext,
) {
    let cx = cx.add_empty_window();
    let raw = "```mermaid\nflowchart LR\nA --> B\n```";
    let block = cx.new(|cx| Block::with_record(cx, BlockRecord::mermaid(raw)));

    cx.update(|_window, cx| {
        crate::config::EditorSettings::set_reveal_diagram_source_on_double_click(cx, true);
    });

    let seen: Rc<RefCell<Vec<BlockEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = seen.clone();
    cx.update(|_window, cx| {
        cx.subscribe(&block, move |_block, event: &BlockEvent, _cx| {
            sink.borrow_mut().push(event.clone());
        })
        .detach();
    });

    cx.update(|window, cx| {
        let event = MouseDownEvent {
            button: MouseButton::Left,
            position: point(px(10.0), px(10.0)),
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        };
        block.update(cx, |block, cx| block.on_mouse_down(&event, window, cx));
    });

    cx.update(|_window, cx| {
        crate::config::EditorSettings::set_reveal_diagram_source_on_double_click(cx, false);
    });

    let events = seen.borrow();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, BlockEvent::RequestExpandDiagram { .. })),
        "single click should not emit an expand request when double-click reveal is enabled"
    );
}

#[gpui::test]
async fn runtime_line_motion_primitives_supersede_projected_editor_selection(
    cx: &mut TestAppContext,
) {
    let cx = cx.add_empty_window();
    let block =
        cx.new(|cx| Block::with_record(cx, BlockRecord::paragraph("hello world selection")));

    // select_to supersedes the editor-owned cross-block projection.
    block.update(cx, |block, _| {
        block.editor_selection_range = Some(0..5);
        block.set_cross_block_selection_active(true);
    });
    block.update(cx, |block, block_cx| block.select_to(8, block_cx));
    block.read_with(cx, |block, _| {
        assert_eq!(block.selected_range, 0..8);
        assert!(
            block.editor_selection_range.is_none(),
            "select_to must clear the projected editor selection range"
        );
        assert!(
            !block.cross_block_selection_active,
            "select_to must clear the cross-block selection flag"
        );
    });

    // assign_collapsed_selection_offset supersedes it too.
    block.update(cx, |block, _| {
        block.editor_selection_range = Some(3..9);
        block.set_cross_block_selection_active(true);
    });
    block.update(cx, |block, _| {
        block.assign_collapsed_selection_offset(
            4,
            super::CollapsedCaretAffinity::Default,
            None,
        );
    });
    block.read_with(cx, |block, _| {
        assert_eq!(block.selected_range, 4..4);
        assert!(
            block.editor_selection_range.is_none(),
            "assign_collapsed_selection_offset must clear the projected editor selection range"
        );
        assert!(
            !block.cross_block_selection_active,
            "assign_collapsed_selection_offset must clear the cross-block selection flag"
        );
    });
}

#[gpui::test]
async fn vertical_motion_degrades_to_hard_lines_when_layout_is_stale(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let block = cx.new(|cx| {
        Block::with_record(cx, BlockRecord::paragraph("first\nsecond\nthird"))
    });

    // The record keeps its three hard lines; derive the expected targets from
    // the same ranges the fallback uses so the assertions are exact.
    let text = block.read_with(cx, |block, _| block.display_text().to_string());
    assert_eq!(text, "first\nsecond\nthird");
    let ranges = super::super::element::hard_line_ranges(&text);
    assert_eq!(ranges, vec![0..5, 6..12, 13..18]);

    // A foreign stale layout: unrelated text whose per-line lengths differ
    // from this block's hard lines, stamped directly so no fresh paint can
    // rescue it.
    let stale_text = "unrelated\nlonger unrelated segment\nanother unrelated segment here";
    let stale_lines: Vec<gpui::WrappedLine> = cx.update(|window, _app| {
        window
            .text_system()
            .shape_text(
                stale_text.to_string().into(),
                px(16.0),
                &[gpui::TextRun {
                    len: stale_text.len(),
                    font: gpui::font(".SystemUIFont"),
                    color: gpui::Hsla::from(gpui::rgba(0xffffffff)),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                }],
                Some(px(160.0)),
                None,
            )
            .expect("the stale fixture must shape")
            .into_vec()
    });
    assert!(
        stale_lines.len() >= 3,
        "the stale fixture must have multiple lines, got {}",
        stale_lines.len()
    );
    block.update(cx, |block, _| block.last_layout = Some(stale_lines));

    // With a stale layout stamped, plain vertical targets degrade to hard
    // line starts instead of no-opping.
    block.update(cx, |block, cx| block.move_to(7, cx));
    assert_eq!(
        block.read_with(cx, |block, _| block.vertical_target_offset(1, px(0.0))),
        Some(ranges[2].start),
        "a stale layout must degrade Down to the next hard line start"
    );
    assert_eq!(
        block.read_with(cx, |block, _| block.vertical_target_offset(-1, px(0.0))),
        Some(ranges[0].start),
        "a stale layout must degrade Up to the previous hard line start"
    );

    // The document's first/last hard lines still return None so the editor
    // can hand off focus across blocks.
    block.update(cx, |block, cx| block.move_to(2, cx));
    assert_eq!(
        block.read_with(cx, |block, _| block.vertical_target_offset(-1, px(0.0))),
        None,
        "the first hard line has no target above"
    );
    block.update(cx, |block, cx| block.move_to(15, cx));
    assert_eq!(
        block.read_with(cx, |block, _| block.vertical_target_offset(1, px(0.0))),
        None,
        "the last hard line has no target below"
    );

    // An absent layout degrades identically.
    block.update(cx, |block, _| block.last_layout = None);
    block.update(cx, |block, cx| block.move_to(7, cx));
    assert_eq!(
        block.read_with(cx, |block, _| block.vertical_target_offset(1, px(0.0))),
        Some(ranges[2].start),
        "an absent layout must degrade Down to the next hard line start"
    );
    assert_eq!(
        block.read_with(cx, |block, _| block.vertical_target_offset(-1, px(0.0))),
        Some(ranges[0].start),
        "an absent layout must degrade Up to the previous hard line start"
    );
}

#[gpui::test]
async fn vertical_up_from_wrap_boundary_with_wide_anchor_moves_the_caret(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let paragraph = "the quick brown fox jumps over the lazy dog while the sun sets slowly \
                     behind distant hills and quiet rivers wind through the sleeping valley \
                     below the misty mountains that guard the sleeping town from the cold \
                     northern winds this evening";
    let block = cx.new(|cx| Block::with_record(cx, BlockRecord::paragraph(paragraph)));
    let display_text = block.read_with(cx, |block, _| block.display_text().to_string());
    let lines: Vec<gpui::WrappedLine> = cx.update(|window, _app| {
        window
            .text_system()
            .shape_text(
                display_text.clone().into(),
                px(16.0),
                &[gpui::TextRun {
                    len: display_text.len(),
                    font: gpui::font(".SystemUIFont"),
                    color: gpui::Hsla::from(gpui::rgba(0xffffffff)),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                }],
                Some(px(160.0)),
                None,
            )
            .expect("the probe fixture must shape")
            .into_vec()
    });
    assert_eq!(lines.len(), 1, "the probe fixture is a single hard line");
    let row_offsets = super::super::element::wrapped_row_offsets(&lines[0]);
    assert!(
        row_offsets.len() >= 4,
        "the probe needs at least three visual rows, got {} (row_offsets={row_offsets:?})",
        row_offsets.len().saturating_sub(1)
    );
    let line_height = px(20.0);
    block.update(cx, |block, _| {
        block.install_test_layout(lines);
        block.last_line_height = line_height;
    });

    // A retained wide anchor is what a Down-then-Up walk leaves behind: the hit
    // test clamps past the end of every row, so it reports the row's end
    // boundary. Park the caret on an interior wrap boundary carrying
    // `Downstream`, i.e. painting the start of the row below the boundary.
    let wide_anchor = px(400.0);
    let boundary = row_offsets[2];
    block.update(cx, |block, _| {
        block.selected_range = boundary..boundary;
        block.caret_wrap_affinity = super::CaretWrapAffinity::Downstream;
        block.vertical_motion_x = Some(wide_anchor);
    });

    let (moved, after, affinity) = cx.update(|_, app| {
        block.update(app, |block, cx| {
            let moved = block.move_cursor_vertically(-1, wide_anchor, cx);
            (moved, block.cursor_offset(), block.caret_wrap_affinity)
        })
    });
    assert!(
        moved,
        "Up from a wrap boundary must claim the key instead of handing off: \
         boundary={boundary} after={after} row_offsets={row_offsets:?}"
    );
    assert_eq!(
        after, boundary,
        "Up from the start of a row lands on the same boundary, now owned by the row above: \
         row_offsets={row_offsets:?}"
    );
    assert_eq!(
        affinity,
        super::CaretWrapAffinity::Upstream,
        "the caret must own the boundary as the end of the row above, otherwise it repaints \
         the same row and the key is swallowed without movement: row_offsets={row_offsets:?}"
    );

    // Those two affinities paint different rows from the same offset, and that
    // difference is the entire movement.
    let (upstream_y, downstream_y) = block.read_with(cx, |block, _| {
        let layout = block.last_layout.as_ref().expect("layout");
        let upstream_y = super::super::element::position_for_offset_with_affinity(
            &layout[0],
            boundary,
            line_height,
            super::CaretWrapAffinity::Upstream,
        )
        .expect("the boundary resolves under Upstream")
        .y;
        let downstream_y = super::super::element::position_for_offset_with_affinity(
            &layout[0],
            boundary,
            line_height,
            super::CaretWrapAffinity::Downstream,
        )
        .expect("the boundary resolves under Downstream")
        .y;
        (upstream_y, downstream_y)
    });
    assert_eq!(
        upstream_y,
        downstream_y - line_height,
        "Upstream must paint the boundary exactly one line higher: \
         downstream_y={downstream_y:?} upstream_y={upstream_y:?} row_offsets={row_offsets:?}"
    );

    // One more Up reaches the first row's end, and must keep painting one row up
    // instead of snapping back to the boundary's row start.
    let (moved, after, affinity) = cx.update(|_, app| {
        block.update(app, |block, cx| {
            let moved = block.move_cursor_vertically(-1, wide_anchor, cx);
            (moved, block.cursor_offset(), block.caret_wrap_affinity)
        })
    });
    assert!(
        moved,
        "the second Up must still move inside the block: row_offsets={row_offsets:?}"
    );
    assert_eq!(
        after, row_offsets[1],
        "the second Up reaches the end of the first visual row: row_offsets={row_offsets:?}"
    );
    assert_eq!(
        affinity,
        super::CaretWrapAffinity::Upstream,
        "a clamped landing must stay on the row it aimed at: row_offsets={row_offsets:?}"
    );
    let second_y = block.read_with(cx, |block, _| {
        let layout = block.last_layout.as_ref().expect("layout");
        super::super::element::position_for_offset_with_affinity(
            &layout[0],
            after,
            line_height,
            super::CaretWrapAffinity::Upstream,
        )
        .expect("the first row's end resolves under Upstream")
        .y
    });
    assert_eq!(
        second_y,
        px(0.0),
        "the caret must paint on the first visual row: after={after} row_offsets={row_offsets:?}"
    );

    // The top row has nothing above it, so the move must be handed to the block
    // above instead of being swallowed.
    let (moved, after) = cx.update(|_, app| {
        block.update(app, |block, cx| {
            let moved = block.move_cursor_vertically(-1, wide_anchor, cx);
            (moved, block.cursor_offset())
        })
    });
    assert!(
        !moved,
        "the first visual row must hand the move off: after={after} row_offsets={row_offsets:?}"
    );
    assert_eq!(
        after,
        row_offsets[1],
        "a handed-off move must leave the caret alone: row_offsets={row_offsets:?}"
    );
}

#[gpui::test]
async fn vertical_up_at_interior_wrap_boundary_is_not_swallowed_by_the_key_handler(
    cx: &mut TestAppContext,
) {
    let cx = cx.add_empty_window();
    let paragraph = "the quick brown fox jumps over the lazy dog while the sun sets slowly \
                     behind distant hills and quiet rivers wind through the sleeping valley \
                     below the misty mountains that guard the sleeping town from the cold \
                     northern winds this evening";
    let block = cx.new(|cx| Block::with_record(cx, BlockRecord::paragraph(paragraph)));
    let display_text = block.read_with(cx, |block, _| block.display_text().to_string());
    let lines: Vec<gpui::WrappedLine> = cx.update(|window, _app| {
        window
            .text_system()
            .shape_text(
                display_text.clone().into(),
                px(16.0),
                &[gpui::TextRun {
                    len: display_text.len(),
                    font: gpui::font(".SystemUIFont"),
                    color: gpui::Hsla::from(gpui::rgba(0xffffffff)),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                }],
                Some(px(160.0)),
                None,
            )
            .expect("the handler fixture must shape")
            .into_vec()
    });
    assert_eq!(
        lines.len(),
        1,
        "the handler fixture is a single hard line"
    );
    let row_offsets = super::super::element::wrapped_row_offsets(&lines[0]);
    assert!(
        row_offsets.len() >= 4,
        "the handler fixture needs at least three visual rows, got {} (row_offsets={row_offsets:?})",
        row_offsets.len().saturating_sub(1)
    );
    let line_height = px(20.0);
    block.update(cx, |block, _| {
        block.install_test_layout(lines);
        block.last_line_height = line_height;
    });

    // Same fixture as `vertical_up_from_wrap_boundary_with_wide_anchor_moves_the_caret`,
    // but driven through the real key handler: `on_focus_prev` emits
    // `RequestFocusPrev` only when the mover reports no movement, so a mover
    // that claims the key without moving shows up here as a swallowed Up.
    let wide_anchor = px(400.0);
    let boundary = row_offsets[2];
    block.update(cx, |block, _| {
        block.selected_range = boundary..boundary;
        block.caret_wrap_affinity = super::CaretWrapAffinity::Downstream;
        block.vertical_motion_x = Some(wide_anchor);
    });

    let seen: Rc<RefCell<Vec<BlockEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = seen.clone();
    cx.update(|_window, cx| {
        cx.subscribe(&block, move |_block, event: &BlockEvent, _cx| {
            sink.borrow_mut().push(event.clone());
        })
        .detach();
    });

    // First Up: the affinity change is real movement, so the handler must keep
    // the key instead of handing focus off to the block above.
    cx.update(|window, app| {
        block.update(app, |block, cx| block.on_focus_prev(&FocusPrev, window, cx));
    });
    let first = seen.borrow().clone();
    let (after, affinity) = block.read_with(cx, |block, _| {
        (block.cursor_offset(), block.caret_wrap_affinity)
    });
    assert_eq!(
        after,
        boundary,
        "the first Up must land on the same boundary it left, now owned by the row above: \
         after={after} row_offsets={row_offsets:?} events={first:?}"
    );
    assert_eq!(
        affinity,
        super::CaretWrapAffinity::Upstream,
        "the first Up must repaint the boundary as the row above's end, otherwise it repaints \
         the same row and the key is swallowed: after={after} row_offsets={row_offsets:?} \
         events={first:?}"
    );
    assert!(
        !first
            .iter()
            .any(|event| matches!(event, BlockEvent::RequestFocusPrev { .. })),
        "the handler must claim the first Up, not hand it off: after={after} \
         row_offsets={row_offsets:?} events={first:?}"
    );

    // Second Up: the caret walks to the first visual row's end.
    cx.update(|window, app| {
        block.update(app, |block, cx| block.on_focus_prev(&FocusPrev, window, cx));
    });
    let second = seen.borrow().clone();
    let (after, affinity) = block.read_with(cx, |block, _| {
        (block.cursor_offset(), block.caret_wrap_affinity)
    });
    assert_eq!(
        after,
        row_offsets[1],
        "the second Up reaches the end of the first visual row: \
         after={after} row_offsets={row_offsets:?} events={second:?}"
    );
    assert_eq!(
        affinity,
        super::CaretWrapAffinity::Upstream,
        "the second Up must stay on the row it aimed at: after={after} \
         row_offsets={row_offsets:?} events={second:?}"
    );
    assert!(
        !second
            .iter()
            .any(|event| matches!(event, BlockEvent::RequestFocusPrev { .. })),
        "the handler must claim the second Up too: after={after} \
         row_offsets={row_offsets:?} events={second:?}"
    );

    // Third Up: the first visual row has nothing above it, so the handler must
    // hand the move off exactly once, preserving the wide anchor.
    cx.update(|window, app| {
        block.update(app, |block, cx| block.on_focus_prev(&FocusPrev, window, cx));
    });
    let third = seen.borrow().clone();
    let handoffs: Vec<f32> = third
        .iter()
        .filter_map(|event| match event {
            BlockEvent::RequestFocusPrev { preferred_x } => preferred_x.as_ref().copied(),
            _ => None,
        })
        .collect();
    let after = block.read_with(cx, |block, _| block.cursor_offset());
    assert_eq!(
        handoffs.len(),
        1,
        "the third Up must hand off exactly once: after={after} \
         row_offsets={row_offsets:?} events={third:?}"
    );
    assert_eq!(
        Some(handoffs[0]),
        Some(f32::from(wide_anchor)),
        "the handoff must preserve the retained anchor: after={after} \
         row_offsets={row_offsets:?} events={third:?}"
    );
    assert_eq!(
        after,
        row_offsets[1],
        "the handoff must leave the caret alone: after={after} \
         row_offsets={row_offsets:?} events={third:?}"
    );
}
