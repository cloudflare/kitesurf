use super::*;
use super::bidi::{
    compute_edge_ranges, inner_visual_span, place_empty_span_edge, reorder_inline_edges_for_bidi,
    reorder_large, reorder_small,
};
use super::collect::resolve_dom_style;
use super::fonts::{choose_font, RESOLVE_CORE_CALLS};
use super::render::RENDER_LINE_CALLS;
use super::shape::{shape_options, symbol_marker_advance};
use crate::box_tree::BoxTree;
use crate::context::{FloatBandSide, FloatExclusion};
use crate::fragment::{FragmentPayload, FragmentTree, LayoutCache, LineBox, LineItem};
use crate::geometry::{Direction, LogicalPoint, LogicalRect};
use crate::style_extract::{
    DisplayMode, FontFamilyEntry, LengthPct, LengthPctAuto, OverflowMode, OverflowWrap, WordBreak,
};
use smallvec::SmallVec;
use wave_text::bidi_segment::WhiteSpaceMode;
use wave_text::TextContext;
pub(super) fn root(tree: &mut BoxTree, style: BoxStyle) -> BoxId {
    let id = tree.alloc_box_with_style(BoxKind::Block, None, style);
    tree.set_root(id);
    id
}
fn aligned_text(tree: &mut BoxTree, parent: BoxId, value: &str, style: BoxStyle) {
    let id = tree.alloc_box_with_style(BoxKind::Inline, None, style.clone());
    tree.append_child(parent, id);
    text(
        tree,
        id,
        value,
        BoxStyle {
            vertical_align: VerticalAlign::Baseline,
            ..style
        },
    );
}
pub(super) fn text(tree: &mut BoxTree, parent: BoxId, value: &str, style: BoxStyle) {
    let sid = tree.push_style(style);
    let id = tree.alloc_synthetic_text(value.into(), sid);
    tree.append_child(parent, id);
}
fn run(
    tree: &BoxTree,
    root: BoxId,
    width: f32,
    ex: &mut ExclusionSpace,
) -> (FragmentTree, FragmentId) {
    let mut tx = TextContext::new();
    run_with_text(tree, root, width, ex, &mut tx)
}
pub(super) fn run_with_text(
    tree: &BoxTree,
    root: BoxId,
    width: f32,
    ex: &mut ExclusionSpace,
    tx: &mut TextContext,
) -> (FragmentTree, FragmentId) {
    let (mut frags, mut cache) = (FragmentTree::new(), LayoutCache::new());
    let space = ConstraintSpace::for_viewport(
        width,
        300.0,
        WritingMode::HorizontalTb,
        Direction::Ltr,
        false,
    );
    let id = {
        let mut ctx = LayoutCtx::new(None, tree, tx, &mut frags, &mut cache);
        layout_inline(&mut ctx, root, &space, ex)
    };
    (frags, id)
}
pub(super) fn lines(tree: &FragmentTree, root: FragmentId) -> &[LineBox] {
    tree.get(root).map_or(&[], |f| tree.lines_for(f))
}
#[test]
fn content_short_path_matches_full_scan() {
    let full = |text: &str, mode: wave_text::bidi_segment::WhiteSpaceMode| {
        let has_visible = text
            .chars()
            .any(|c| !is_collapsible_space(c) && !is_bidi_control_char(c));
        let has_preserved =
            !mode.collapses_spaces() && text.chars().any(|c| !is_bidi_control_char(c));
        has_visible || has_preserved || text.contains('\n')
    };
    let modes = [
        WhiteSpaceMode::Normal,
        WhiteSpaceMode::Pre,
        WhiteSpaceMode::PreWrap,
    ];
    for text in [
        "a",
        " hi",
        "\u{a0}x",
        "\u{200e}a",
        "\n",
        " ",
        "caf\u{e9}",
        "",
    ] {
        for mode in modes {
            assert_eq!(content(text, mode), full(text, mode), "{text:?} {mode:?}");
        }
    }
}
#[test]
fn symbol_markers_take_their_advance_from_the_font_size() {
    for (ascent, font_size, want) in [
        (14.0, 16.0, 22.0),
        (17.0, 16.0, 23.0),
        (36.0, 40.0, 53.0),
        (9.0, 10.0, 14.0),
        (53.0, 60.0, 79.0),
    ] {
        assert_eq!(
            symbol_marker_advance(ascent, font_size),
            want,
            "{ascent} {font_size}"
        );
    }
}

#[test]
fn symbol_marker_advance_does_not_overflow_at_a_huge_font_size() {
    let advance = symbol_marker_advance(3.0e9, 3.0e9);
    assert!(advance.is_finite(), "{advance}");
    assert!(advance > 3.9e9 && advance < 4.1e9, "{advance}");
    assert_eq!(symbol_marker_advance(1.0e38, 1.0e38), 1.0e38);
}
#[test]
fn wraps_multi_word_text_narrower_than_wide_space() {
    let mut tree = BoxTree::new();
    let root = root(
        &mut tree,
        BoxStyle {
            font_size: 10.0,
            line_height: Some(12.0),
            ..BoxStyle::default()
        },
    );
    text(
        &mut tree,
        root,
        "one two three four",
        BoxStyle {
            font_size: 10.0,
            ..BoxStyle::default()
        },
    );
    let (small, s) = run(&tree, root, 30.0, &mut ExclusionSpace::new());
    let (wide, w) = run(&tree, root, 100.0, &mut ExclusionSpace::new());
    assert!(lines(&small, s).len() > lines(&wide, w).len());
}
#[test]
fn center_and_right_alignment_shift_text() {
    for (align, want) in [(TextAlign::Center, 47.0), (TextAlign::Right, 94.0)] {
        let mut tree = BoxTree::new();
        let root = root(
            &mut tree,
            BoxStyle {
                font_size: 10.0,
                line_height: Some(12.0),
                text_align: align,
                ..BoxStyle::default()
            },
        );
        text(
            &mut tree,
            root,
            "a",
            BoxStyle {
                font_size: 10.0,
                ..BoxStyle::default()
            },
        );
        let (frags, id) = run(&tree, root, 100.0, &mut ExclusionSpace::new());
        let x = frags
            .line_items(&lines(&frags, id)[0])
            .iter()
            .find_map(|i| {
                if let LineItem::TextRun { x, .. } = i {
                    Some(*x)
                } else {
                    None
                }
            })
            .unwrap_or(-1.0);
        assert!((x - want).abs() < 1e-3);
    }
}
#[test]
fn float_narrows_first_two_lines() {
    let mut tree = BoxTree::new();
    let root = root(
        &mut tree,
        BoxStyle {
            font_size: 10.0,
            line_height: Some(12.0),
            ..BoxStyle::default()
        },
    );
    text(
        &mut tree,
        root,
        "a a a a a a a a a",
        BoxStyle {
            font_size: 10.0,
            ..BoxStyle::default()
        },
    );
    let mut ex = ExclusionSpace::new();
    ex.add_float(FloatExclusion {
        rect: LogicalRect {
            origin: LogicalPoint {
                inline: 0.0,
                block: 0.0,
            },
            size: LogicalSize {
                inline: 20.0,
                block: 24.0,
            },
        },
        side: FloatBandSide::Left,
    });
    let (frags, id) = run(&tree, root, 60.0, &mut ex);
    let output = lines(&frags, id);
    assert!(output.len() >= 3);
    assert!((output[0].rect.width - 40.0).abs() < 1e-3);
    assert!((output[1].rect.width - 40.0).abs() < 1e-3);
    assert!((output[2].rect.width - 60.0).abs() < 1e-3);
}
#[test]
fn line_clamp_truncates_four_lines_to_two() {
    let mut tree = BoxTree::new();
    let ws = WhiteSpaceMode::PreLine;
    let root = root(
        &mut tree,
        BoxStyle {
            font_size: 10.0,
            line_height: Some(12.0),
            white_space: ws,
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.line_clamp = std::num::NonZeroU32::new(2);
        }),
    );
    text(
        &mut tree,
        root,
        "one\ntwo\nthree\nfour",
        BoxStyle {
            font_size: 10.0,
            white_space: ws,
            ..BoxStyle::default()
        },
    );
    let (frags, id) = run(&tree, root, 200.0, &mut ExclusionSpace::new());
    // The lines after the limit stay for the boxes in them, but do not make the box taller.
    assert_eq!(lines(&frags, id).len(), 4);
    assert!(lines(&frags, id)[1].truncated_by_line_clamp);
    assert!((frags.get(id).expect("fragment").border_rect.height - 24.0).abs() < 1e-3);
}
#[test]
fn bidi_control_only_inline_emits_no_lines() {
    let mut tree = BoxTree::new();
    let root = root(&mut tree, BoxStyle::default());
    let inline = tree.alloc_box_with_style(BoxKind::Inline, None, BoxStyle::default());
    tree.append_child(root, inline);
    text(
        &mut tree,
        inline,
        "\u{200E}\u{2066}\u{2069}",
        BoxStyle::default(),
    );
    let (frags, id) = run(&tree, root, 100.0, &mut ExclusionSpace::new());
    assert!(lines(&frags, id).is_empty());
}
#[test]
fn intrinsic_min_content_is_at_most_max_content() {
    let mut tree = BoxTree::new();
    let root = root(
        &mut tree,
        BoxStyle {
            font_size: 10.0,
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.text_indent = LengthPct::Px(3.0);
        }),
    );
    text(
        &mut tree,
        root,
        "two words",
        BoxStyle {
            font_size: 10.0,
            ..BoxStyle::default()
        },
    );
    let (mut tx, mut frags, mut cache) =
        (TextContext::new(), FragmentTree::new(), LayoutCache::new());
    let space = ConstraintSpace::for_viewport(
        100.0,
        100.0,
        WritingMode::HorizontalTb,
        Direction::Ltr,
        false,
    );
    let mut ctx = LayoutCtx::new(None, &tree, &mut tx, &mut frags, &mut cache);
    let sizes = measure_inline(&mut ctx, root, &space);
    assert!(sizes.min_content <= sizes.max_content);
}
#[test]
fn coalesces_adjacent_ltr_text_runs_on_same_line() {
    let mut tree = BoxTree::new();
    let root = root(
        &mut tree,
        BoxStyle {
            font_size: 10.0,
            line_height: Some(12.0),
            ..BoxStyle::default()
        },
    );
    text(
        &mut tree,
        root,
        "one two three four five",
        BoxStyle {
            font_size: 10.0,
            ..BoxStyle::default()
        },
    );
    let (frags, id) = run(&tree, root, 200.0, &mut ExclusionSpace::new());
    let items = frags.line_items(&lines(&frags, id)[0]);
    assert_eq!(items.len(), 1);
    let LineItem::TextRun {
        glyph_start,
        glyph_len,
        width,
        ..
    } = items[0]
    else {
        panic!("expected coalesced text run")
    };
    assert_eq!(glyph_len, 23);
    assert!((width - 138.0).abs() < 1e-3);
    let glyphs = &frags.glyphs()[glyph_start as usize..(glyph_start + glyph_len) as usize];
    assert_eq!(glyphs.len(), 23);
    for (index, (glyph, byte)) in glyphs.iter().zip(b"one two three four five").enumerate() {
        assert_eq!(glyph.glyph_id, u32::from(*byte));
        assert_eq!(
            glyph.cluster,
            u32::try_from(index).expect("cluster fits u32")
        );
    }
    let advance: f32 = glyphs.iter().map(|glyph| glyph.advance).sum();
    assert!((advance - width).abs() < 1e-3);
}
#[test]
fn justified_gaps_prevent_text_run_coalescing() {
    let mut tree = BoxTree::new();
    let root = root(
        &mut tree,
        BoxStyle {
            font_size: 10.0,
            line_height: Some(12.0),
            text_align: TextAlign::Justify,
            ..BoxStyle::default()
        },
    );
    text(
        &mut tree,
        root,
        "one two three four five",
        BoxStyle {
            font_size: 10.0,
            ..BoxStyle::default()
        },
    );
    let (frags, id) = run(&tree, root, 75.0, &mut ExclusionSpace::new());
    let output = lines(&frags, id);
    assert!(output.len() >= 2);
    let items = frags.line_items(&output[0]);
    assert_eq!(items.len(), 2);
    let widths: Vec<f32> = items
        .iter()
        .map(|item| {
            if let LineItem::TextRun { width, .. } = item {
                *width
            } else {
                0.0
            }
        })
        .collect();
    assert!(widths[0] > 24.0);
    assert!((widths.iter().sum::<f32>() - output[0].rect.width).abs() < 1e-3);
}
#[test]
fn nowrap_line_keeps_runs_past_u16_max() {
    let mut tree = BoxTree::new();
    let style = BoxStyle {
        font_size: 10.0,
        line_height: Some(12.0),
        white_space: WhiteSpaceMode::Nowrap,
        ..BoxStyle::default()
    };
    let root = root(&mut tree, style.clone());
    let value = "a\u{05D0}".repeat(35_000);
    text(&mut tree, root, &value, style);
    let (frags, id) = run(&tree, root, 1_000_000.0, &mut ExclusionSpace::new());
    let output = lines(&frags, id);
    assert_eq!(output.len(), 1);
    let items = frags.line_items(&output[0]);
    let total: f32 = items
        .iter()
        .map(|item| {
            if let LineItem::TextRun { width, .. } = item {
                *width
            } else {
                0.0
            }
        })
        .sum();
    assert!((total - 420_000.0).abs() < 1e-2, "{total}");
    let last = items.iter().find_map(|item| match item {
        LineItem::TextRun {
            source_start,
            width,
            glyph_len,
            ..
        } if *source_start == 104_998 => Some((*width, *glyph_len)),
        _ => None,
    });
    assert!(
        last.is_some_and(|(width, glyph_len)| (width - 6.0).abs() < 1e-3 && glyph_len == 1),
        "{last:?}"
    );
}
pub(super) fn real_font_bytes(name: &str) -> Vec<u8> {
    let path = format!(
        "{}/../engine/public/fonts/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read(&path)
        .or_else(|_| std::fs::read(format!("packages/engine/public/fonts/{name}")))
        .unwrap_or_else(|err| panic!("{path}: {err}"))
}
#[test]
fn default_font_cache_matches_per_char_resolution() {
    use wave_text::fonts::{FontStyle, GenericFamily};
    let bytes = real_font_bytes("Arimo.ttf");
    let style = BoxStyle {
        generic_family: GenericFamily::SansSerif,
        ..BoxStyle::default()
    };
    let choose = |cache: &mut FontChoices, fonts: &wave_text::fonts::FontRegistry, ch: char| {
        cache.sync(fonts);
        choose_font(
            cache,
            fonts,
            style.font_choice_key(),
            &style,
            ch.encode_utf8(&mut [0; 4]),
            None,
        )
        .map(|(font, _)| font)
    };
    let direct = |registry: &wave_text::fonts::FontRegistry, ch: char| {
        registry
            .resolve_detailed(
                &[],
                GenericFamily::SansSerif,
                400.0,
                FontStyle::Normal,
                100.0,
                Some(ch),
            )
            .map(|resolved| resolved.id)
    };
    let empty_registry = wave_text::fonts::FontRegistry::new();
    let mut empty_cache = FontChoices::default();
    assert_eq!(
        choose(&mut empty_cache, &empty_registry, 'a'),
        direct(&empty_registry, 'a')
    );
    let mut single = wave_text::fonts::FontRegistry::new();
    single
        .register_font_bytes(bytes.clone(), Some("Only"), Vec::new())
        .expect("font registers");
    single.set_generic_family(GenericFamily::SansSerif, "Only");
    let mut single_cache = FontChoices::default();
    for ch in ['a', 'b', ' ', 'a', 'b', ' '] {
        assert_eq!(
            choose(&mut single_cache, &single, ch),
            direct(&single, ch),
            "single char={ch:?}"
        );
    }
    let mut multi = wave_text::fonts::FontRegistry::new();
    multi
        .register_font_bytes(
            bytes.clone(),
            Some("Sans"),
            vec![wave_text::fonts::UnicodeRange {
                start: 0x61,
                end: 0x61,
            }],
        )
        .expect("font registers");
    multi
        .register_font_bytes(
            bytes,
            Some("Sans"),
            vec![wave_text::fonts::UnicodeRange {
                start: 0x62,
                end: 0x62,
            }],
        )
        .expect("font registers");
    multi.set_generic_family(GenericFamily::SansSerif, "Sans");
    let mut cache = FontChoices::default();
    for ch in ['a', 'b', ' ', 'a', 'b', ' '] {
        assert_eq!(
            choose(&mut cache, &multi, ch),
            direct(&multi, ch),
            "multi char={ch:?}"
        );
    }
    assert_eq!(choose(&mut cache, &multi, 'a').map(FontId::index), Some(0));
    assert_eq!(choose(&mut cache, &multi, 'b').map(FontId::index), Some(1));
    assert_eq!(choose(&mut cache, &multi, ' ').map(FontId::index), None);
    assert_eq!(choose(&mut cache, &multi, 'c').map(FontId::index), None);
}
#[test]
fn font_choices_pick_the_face_for_each_font_style_field() {
    use wave_text::fonts::{FontFaceDescriptors, FontStyle, FontRegistry};
    let bytes = real_font_bytes("Arimo.ttf");
    let mut fonts = FontRegistry::new();
    let faces = [
        FontFaceDescriptors {
            family: Some("Mix".into()),
            ..Default::default()
        },
        FontFaceDescriptors {
            family: Some("Mix".into()),
            weight_min: Some(700.0),
            weight_max: Some(700.0),
            ..Default::default()
        },
        FontFaceDescriptors {
            family: Some("Mix".into()),
            style: Some(FontStyle::Italic),
            ..Default::default()
        },
        FontFaceDescriptors {
            family: Some("Mix".into()),
            stretch: Some(75.0),
            ..Default::default()
        },
        FontFaceDescriptors {
            family: Some("Other".into()),
            ..Default::default()
        },
    ];
    for face in faces {
        fonts
            .register_font_with_descriptors(bytes.clone(), face)
            .expect("face");
    }
    let named = |name: &str| BoxStyle {
        font_families: vec![FontFamilyEntry::Named(std::sync::Arc::from(name))].into(),
        ..BoxStyle::default()
    };
    let base = named("Mix");
    let mut choices = FontChoices::default();
    let mut pick = |style: &BoxStyle| {
        choices.sync(&fonts);
        choose_font(
            &mut choices,
            &fonts,
            style.font_choice_key(),
            style,
            "word",
            None,
        )
        .map(|(font, _)| font.index())
    };
    assert_eq!(pick(&base), Some(0));
    assert_eq!(
        pick(&BoxStyle {
            font_weight: 700.0,
            ..base.clone()
        }),
        Some(1)
    );
    assert_eq!(
        pick(&BoxStyle {
            font_style: FontStyle::Italic,
            ..base.clone()
        }),
        Some(2)
    );
    assert_eq!(
        pick(&BoxStyle { ..base.clone() }.with_rare_field(|rare| {
            rare.font_stretch = 75.0;
        })),
        Some(3)
    );
    assert_eq!(pick(&named("Other")), Some(4));
    assert_eq!(pick(&base), Some(0));
}
#[test]
fn registering_a_face_after_layout_changes_the_next_choice() {
    let bytes = real_font_bytes("Arimo.ttf");
    let style = BoxStyle {
        font_size: 10.0,
        line_height: Some(12.0),
        font_families: vec![FontFamilyEntry::Named(std::sync::Arc::from("Later"))].into(),
        ..BoxStyle::default()
    };
    let mut tree = BoxTree::new();
    let root = root(&mut tree, style.clone());
    text(&mut tree, root, "abc", style);
    let mut tx = TextContext::new();
    tx.fonts
        .register_font_bytes(bytes.clone(), Some("Later"), Vec::new())
        .expect("font");
    let font_of = |tx: &mut TextContext| {
        let (frags, id) = run_with_text(&tree, root, 100.0, &mut ExclusionSpace::new(), tx);
        frags
            .line_items(&lines(&frags, id)[0])
            .iter()
            .find_map(|item| {
                if let LineItem::TextRun { font_id, .. } = item {
                    Some(*font_id)
                } else {
                    None
                }
            })
    };
    assert_eq!(font_of(&mut tx), Some(0));
    tx.fonts
        .register_font_bytes(bytes, Some("Later"), Vec::new())
        .expect("font");
    assert_eq!(
        font_of(&mut tx),
        Some(1),
        "a later face of the family wins at the next layout"
    );
}
#[test]
fn one_style_paragraphs_resolve_the_font_a_fixed_number_of_times() {
    use wave_text::fonts::GenericFamily;
    let bytes = real_font_bytes("Arimo.ttf");
    let style = BoxStyle {
        font_size: 10.0,
        line_height: Some(12.0),
        font_families: vec![FontFamilyEntry::Named(std::sync::Arc::from("Body"))].into(),
        ..BoxStyle::default()
    };
    let line = "word ".repeat(60);
    let mut tree = BoxTree::new();
    let root = root(&mut tree, style.clone());
    for _ in 0..200 {
        text(&mut tree, root, &line, style.clone());
    }
    let mut tx = TextContext::new();
    tx.fonts
        .register_font_bytes(bytes, Some("Body"), Vec::new())
        .expect("font");
    tx.fonts.set_generic_family(GenericFamily::Serif, "Body");
    RESOLVE_CORE_CALLS.with(|calls| calls.set(0));
    let (frags, id) = run_with_text(&tree, root, 400.0, &mut ExclusionSpace::new(), &mut tx);
    let calls = RESOLVE_CORE_CALLS.with(|calls| calls.get());
    assert!(!lines(&frags, id).is_empty());
    assert!(
        calls > 0 && calls <= 32,
        "resolve_core ran {calls} times for 200 paragraphs in one style"
    );
}
#[test]
fn font_choices_do_not_leak_between_styles_languages_or_registries() {
    use wave_text::fonts::GenericFamily;
    let bytes = real_font_bytes("Arimo.ttf");
    let mut fonts = wave_text::fonts::FontRegistry::new();
    for name in ["One", "Two"] {
        fonts
            .register_font_bytes(bytes.clone(), Some(name), Vec::new())
            .expect("font registers");
    }
    let named = |name: &str| BoxStyle {
        generic_family: GenericFamily::SansSerif,
        font_families: vec![FontFamilyEntry::Named(std::sync::Arc::from(name))].into(),
        ..BoxStyle::default()
    };
    let (one, two) = (named("One"), named("Two"));
    let mut choices = FontChoices::default();
    let mut choose = |fonts: &wave_text::fonts::FontRegistry, style: &BoxStyle| {
        choices.sync(fonts);
        choose_font(
            &mut choices,
            fonts,
            style.font_choice_key(),
            style,
            "word",
            None,
        )
        .map(|(font, _)| font.index())
    };
    assert_eq!(
        [
            choose(&fonts, &one),
            choose(&fonts, &two),
            choose(&fonts, &one)
        ],
        [Some(0), Some(1), Some(0)]
    );
    fonts
        .register_font_bytes(bytes, Some("One"), Vec::new())
        .expect("font registers");
    assert_eq!(
        choose(&fonts, &one),
        Some(2),
        "a later face of the family must win"
    );
    for changed in [
        BoxStyle {
            font_weight: 700.0,
            ..one.clone()
        },
        BoxStyle { ..one.clone() }.with_rare_field(|rare| {
            rare.font_stretch = 75.0;
        }),
        BoxStyle {
            font_style: wave_text::fonts::FontStyle::Italic,
            ..one.clone()
        },
        BoxStyle {
            generic_family: GenericFamily::Monospace,
            ..one.clone()
        },
    ] {
        assert_ne!(changed.font_choice_key(), one.font_choice_key());
    }
    assert_eq!(
        BoxStyle {
            font_size: 40.0,
            ..one.clone()
        }
        .font_choice_key(),
        one.font_choice_key()
    );
}
#[test]
fn different_nodes_or_font_sizes_do_not_coalesce() {
    let mut tree = BoxTree::new();
    let node_root = root(
        &mut tree,
        BoxStyle {
            font_size: 10.0,
            line_height: Some(12.0),
            ..BoxStyle::default()
        },
    );
    let style = BoxStyle {
        font_size: 10.0,
        ..BoxStyle::default()
    };
    let first_style = tree.push_style(style.clone());
    let second_style = tree.push_style(style);
    let first = tree.alloc_synthetic_text("one ".into(), first_style);
    if let Some(node) = tree.get_mut(first) {
        node.node_id = NodeId::from_index(0);
    }
    tree.append_child(node_root, first);
    let second = tree.alloc_synthetic_text("two".into(), second_style);
    if let Some(node) = tree.get_mut(second) {
        node.node_id = NodeId::from_index(1);
    }
    tree.append_child(node_root, second);
    let (frags, id) = run(&tree, node_root, 200.0, &mut ExclusionSpace::new());
    let items = frags.line_items(&lines(&frags, id)[0]);
    assert_eq!(items.len(), 2);
    let nodes: Vec<Option<NodeId>> = items
        .iter()
        .filter_map(|item| {
            if let LineItem::TextRun { node_id, .. } = item {
                Some(*node_id)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(nodes, [NodeId::from_index(0), NodeId::from_index(1)]);
    let mut size_tree = BoxTree::new();
    let size_root = root(
        &mut size_tree,
        BoxStyle {
            font_size: 10.0,
            line_height: Some(12.0),
            ..BoxStyle::default()
        },
    );
    text(
        &mut size_tree,
        size_root,
        "one ",
        BoxStyle {
            font_size: 10.0,
            ..BoxStyle::default()
        },
    );
    text(
        &mut size_tree,
        size_root,
        "two",
        BoxStyle {
            font_size: 20.0,
            ..BoxStyle::default()
        },
    );
    let (frags, id) = run(&size_tree, size_root, 200.0, &mut ExclusionSpace::new());
    let items = frags.line_items(&lines(&frags, id)[0]);
    assert_eq!(items.len(), 2);
    assert!(
        matches!(items[0], LineItem::TextRun { font_size_px, .. } if font_size_px.to_bits() == 10.0f32.to_bits())
    );
    assert!(
        matches!(items[1], LineItem::TextRun { font_size_px, .. } if font_size_px.to_bits() == 20.0f32.to_bits())
    );
}
fn find_frag(frags: &FragmentTree, root: FragmentId, box_id: BoxId) -> Option<FragmentId> {
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if frags
            .get(id)
            .is_some_and(|fragment| fragment.box_id == box_id)
        {
            return Some(id);
        }
        stack.extend(frags.children(id));
    }
    None
}
#[test]
fn font_selection_uses_style_family_and_weight() {
    use wave_text::fonts::FontFaceDescriptors;
    let bytes = real_font_bytes("Arimo.ttf");
    for (weight, expected) in [(400.0, 0u32), (700.0, 1u32)] {
        let mut fonts = wave_text::fonts::FontRegistry::new();
        let regular = FontFaceDescriptors {
            family: Some("Pick".into()),
            weight_min: Some(400.0),
            weight_max: Some(400.0),
            ..Default::default()
        };
        let bold = FontFaceDescriptors {
            family: Some("Pick".into()),
            weight_min: Some(700.0),
            weight_max: Some(700.0),
            ..Default::default()
        };
        fonts
            .register_font_with_descriptors(bytes.clone(), regular)
            .expect("regular");
        fonts
            .register_font_with_descriptors(bytes.clone(), bold)
            .expect("bold");
        let mut tree = BoxTree::new();
        let style = BoxStyle {
            font_size: 10.0,
            line_height: Some(12.0),
            font_families: vec![FontFamilyEntry::Named(std::sync::Arc::from("Pick"))].into(),
            font_weight: weight,
            ..BoxStyle::default()
        };
        let root_id = root(&mut tree, style.clone());
        text(&mut tree, root_id, "hello", style);
        let mut tx = TextContext::new();
        tx.fonts = fonts;
        let (frags, id) = run_with_text(&tree, root_id, 200.0, &mut ExclusionSpace::new(), &mut tx);
        let items = frags.line_items(&lines(&frags, id)[0]);
        let font_id = items
            .iter()
            .find_map(|item| {
                if let LineItem::TextRun { font_id, .. } = item {
                    Some(*font_id)
                } else {
                    None
                }
            })
            .expect("text run");
        assert_eq!(font_id, expected, "weight={weight}");
    }
}
#[test]
fn centered_inline_only_block_solves_auto_margins_and_min_height() {
    let mut tree = BoxTree::new();
    let style = BoxStyle {
        display: crate::style_extract::DisplayMode::Block,
        width: LengthPctAuto::Px(100.0),
        margin: [
            LengthPctAuto::Px(0.0),
            LengthPctAuto::Auto,
            LengthPctAuto::Px(0.0),
            LengthPctAuto::Auto,
        ],
        font_size: 10.0,
        line_height: Some(12.0),
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.min_height = LengthPctAuto::Px(50.0);
    });
    let root_id = root(&mut tree, style.clone());
    text(&mut tree, root_id, "hi", style);
    let (frags, id) = run(&tree, root_id, 300.0, &mut ExclusionSpace::new());
    let fragment = frags.get(id).expect("fragment");
    let margin = fragment.margin(&frags);
    assert!((margin.left - 100.0).abs() < 1e-3);
    assert!((margin.right - 100.0).abs() < 1e-3);
    assert!((fragment.border_rect.height - 50.0).abs() < 1e-3);
}
#[test]
fn multi_line_inline_block_keeps_auto_height() {
    let mut tree = BoxTree::new();
    let root_id = root(
        &mut tree,
        BoxStyle {
            font_size: 10.0,
            line_height: Some(12.0),
            ..BoxStyle::default()
        },
    );
    let sid = tree.push_style(BoxStyle {
        display: crate::style_extract::DisplayMode::InlineBlock,
        width: LengthPctAuto::Px(80.0),
        font_size: 10.0,
        line_height: Some(12.0),
        ..BoxStyle::default()
    });
    let inline_block = tree.alloc_box_with_style(
        BoxKind::InlineBlock,
        None,
        BoxStyle {
            display: crate::style_extract::DisplayMode::InlineBlock,
            width: LengthPctAuto::Px(80.0),
            font_size: 10.0,
            line_height: Some(12.0),
            ..BoxStyle::default()
        },
    );
    let text_sid = tree.push_style(BoxStyle {
        font_size: 10.0,
        line_height: Some(12.0),
        ..BoxStyle::default()
    });
    let text_id = tree.alloc_synthetic_text("one two three four five".into(), text_sid);
    tree.append_child(inline_block, text_id);
    tree.append_child(root_id, inline_block);
    let _ = sid;
    let (frags, id) = run(&tree, root_id, 200.0, &mut ExclusionSpace::new());
    let atomic = find_frag(&frags, id, inline_block).expect("atomic fragment");
    let fragment = frags.get(atomic).expect("fragment");
    assert!(
        fragment.border_rect.height > 12.0,
        "height={}",
        fragment.border_rect.height
    );
    assert!(frags.lines_for(fragment).len() >= 2);
}
#[test]
fn vertical_align_baseline_places_atomic_bottom_on_text_baseline() {
    let mut tree = BoxTree::new();
    let root_id = root(
        &mut tree,
        BoxStyle {
            font_size: 16.0,
            line_height: Some(20.0),
            ..BoxStyle::default()
        },
    );
    let image = tree.alloc_box_with_style(
        BoxKind::Replaced,
        None,
        BoxStyle {
            width: LengthPctAuto::Px(10.0),
            height: LengthPctAuto::Px(10.0),
            ..BoxStyle::default()
        },
    );
    tree.append_child(root_id, image);
    text(
        &mut tree,
        root_id,
        "hello",
        BoxStyle {
            font_size: 16.0,
            line_height: Some(20.0),
            ..BoxStyle::default()
        },
    );
    let (frags, id) = run(&tree, root_id, 200.0, &mut ExclusionSpace::new());
    let line = lines(&frags, id)[0];
    let atomic = find_frag(&frags, id, image).expect("atomic fragment");
    let fragment = frags.get(atomic).expect("fragment");
    assert!(
        fragment.border_rect.y > 0.5,
        "atomic y={}",
        fragment.border_rect.y
    );
    assert!(
        (fragment.border_rect.y + fragment.border_rect.height - line.baseline).abs() < 1e-3,
        "y={} h={} baseline={}",
        fragment.border_rect.y,
        fragment.border_rect.height,
        line.baseline
    );
}
#[test]
fn word_break_and_overflow_wrap_split_long_words() {
    for (label, style) in [
        (
            "normal",
            BoxStyle {
                font_size: 10.0,
                line_height: Some(12.0),
                ..BoxStyle::default()
            },
        ),
        (
            "break-all",
            BoxStyle {
                font_size: 10.0,
                line_height: Some(12.0),
                word_break: WordBreak::BreakAll,
                ..BoxStyle::default()
            },
        ),
        (
            "anywhere",
            BoxStyle {
                font_size: 10.0,
                line_height: Some(12.0),
                overflow_wrap: OverflowWrap::Anywhere,
                ..BoxStyle::default()
            },
        ),
        (
            "break-word",
            BoxStyle {
                font_size: 10.0,
                line_height: Some(12.0),
                overflow_wrap: OverflowWrap::BreakWord,
                ..BoxStyle::default()
            },
        ),
    ] {
        let mut tree = BoxTree::new();
        let root_id = root(
            &mut tree,
            BoxStyle {
                font_size: 10.0,
                line_height: Some(12.0),
                ..BoxStyle::default()
            },
        );
        text(&mut tree, root_id, "abcdefghij", style);
        let (frags, id) = run(&tree, root_id, 25.0, &mut ExclusionSpace::new());
        let count = lines(&frags, id).len();
        if label == "normal" {
            assert_eq!(count, 1, "normal should not split");
        } else {
            assert!(count > 1, "{label} lines={count}");
        }
    }
}
#[test]
fn float_wrap_advances_below_float_when_first_item_does_not_fit() {
    let mut tree = BoxTree::new();
    let root_id = root(
        &mut tree,
        BoxStyle {
            font_size: 10.0,
            line_height: Some(12.0),
            ..BoxStyle::default()
        },
    );
    let item = tree.alloc_box_with_style(
        BoxKind::InlineBlock,
        None,
        BoxStyle {
            display: crate::style_extract::DisplayMode::InlineBlock,
            width: LengthPctAuto::Px(50.0),
            height: LengthPctAuto::Px(10.0),
            ..BoxStyle::default()
        },
    );
    tree.append_child(root_id, item);
    let mut ex = ExclusionSpace::new();
    ex.add_float(FloatExclusion {
        rect: LogicalRect {
            origin: LogicalPoint {
                inline: 0.0,
                block: 0.0,
            },
            size: LogicalSize {
                inline: 60.0,
                block: 24.0,
            },
        },
        side: FloatBandSide::Left,
    });
    let (frags, id) = run(&tree, root_id, 100.0, &mut ex);
    let atomic = find_frag(&frags, id, item).expect("atomic fragment");
    let fragment = frags.get(atomic).expect("fragment");
    assert!(
        fragment.border_rect.y >= 24.0 - 1e-3,
        "y={}",
        fragment.border_rect.y
    );
}
#[test]
fn text_box_is_self_contained() {
    let mut tree = BoxTree::new();
    let sid = tree.push_style(BoxStyle {
        font_size: 10.0,
        line_height: Some(12.0),
        ..BoxStyle::default()
    });
    let root_id = tree.alloc_synthetic_text("hello".into(), sid);
    tree.set_root(root_id);
    let (frags, id) = run(&tree, root_id, 100.0, &mut ExclusionSpace::new());
    assert_eq!(lines(&frags, id).len(), 1);
    assert!(!frags.glyphs().is_empty());
}
#[test]
fn line_height_normal_uses_font_metrics() {
    let mut tree = BoxTree::new();
    let root_id = root(
        &mut tree,
        BoxStyle {
            font_size: 10.0,
            line_height: None,
            ..BoxStyle::default()
        },
    );
    text(
        &mut tree,
        root_id,
        "hi",
        BoxStyle {
            font_size: 10.0,
            line_height: None,
            ..BoxStyle::default()
        },
    );
    let (frags, id) = run(&tree, root_id, 100.0, &mut ExclusionSpace::new());
    assert!((lines(&frags, id)[0].rect.height - 10.0).abs() < 1e-3);
}
#[test]
fn soft_hyphen_breaks_and_renders_hyphen() {
    let bytes = real_font_bytes("Arimo.ttf");
    let mut tree = BoxTree::new();
    let style = BoxStyle {
        font_size: 10.0,
        line_height: Some(12.0),
        font_families: vec![FontFamilyEntry::Named(std::sync::Arc::from("Arimo"))].into(),
        ..BoxStyle::default()
    };
    let root_id = root(&mut tree, style.clone());
    text(&mut tree, root_id, "abcdefgh\u{00AD}ijkl", style);
    let mut tx = TextContext::new();
    tx.fonts
        .register_font_bytes(bytes, Some("Arimo"), Vec::new())
        .expect("font");
    let (frags, id) = run_with_text(&tree, root_id, 50.0, &mut ExclusionSpace::new(), &mut tx);
    let output = lines(&frags, id);
    assert!(output.len() >= 2, "lines={}", output.len());
    let first = frags.line_items(&output[0]);
    assert!(first.len() >= 2, "first line items={}", first.len());
}
#[test]
fn vertical_align_super_shifts_text_run() {
    let mut tree = BoxTree::new();
    let root_id = root(
        &mut tree,
        BoxStyle {
            font_size: 16.0,
            line_height: Some(20.0),
            ..BoxStyle::default()
        },
    );
    let sup_style = BoxStyle {
        display: DisplayMode::Inline,
        font_size: 10.0,
        line_height: Some(12.0),
        vertical_align: VerticalAlign::Super,
        ..BoxStyle::default()
    };
    aligned_text(&mut tree, root_id, "x", sup_style);
    let (frags, _id) = run(&tree, root_id, 100.0, &mut ExclusionSpace::new());
    let glyph = frags.glyphs()[0];
    assert!(glyph.y_offset < 0.0, "y_offset={}", glyph.y_offset);
}
fn layout_document(html: &str) -> (wave_dom::Document, crate::LayoutEngine) {
    let (doc, engine, _) = layout_document_with_text(html);
    (doc, engine)
}
fn layout_document_with_text(html: &str) -> (wave_dom::Document, crate::LayoutEngine, TextContext) {
    let mut doc = wave_dom::Document::from_html(html);
    doc.resolve_styles();
    let mut engine = crate::LayoutEngine::new();
    let mut tx = TextContext::new();
    engine.layout_document(&doc, &mut tx);
    (doc, engine, tx)
}
fn query(doc: &wave_dom::Document, selector: &str) -> NodeId {
    doc.query_selector(doc.root(), selector)
        .expect("selector")
        .expect("node")
}
fn line_count(doc: &wave_dom::Document, engine: &crate::LayoutEngine, selector: &str) -> usize {
    let frag_id = *engine
        .fragments()
        .fragments_for_node(query(doc, selector))
        .first()
        .expect("root fragment");
    let frag = engine.fragments().get(frag_id).expect("fragment");
    engine.fragments().lines_for(frag).len()
}
#[test]
fn direct_dom_restyled_span_stays_in_layout() {
    let mut doc = wave_dom::Document::from_html(
        "<div id='root' style='width:200px'><span id='sp'>hello</span></div>",
    );
    doc.resolve_styles();
    let mut engine = crate::LayoutEngine::new();
    let mut tx = TextContext::new();
    engine.layout_document_incremental(&mut doc, &mut tx);
    let span = query(&doc, "#sp");
    let before = engine.bounding_client_rect(span).expect("span before");
    assert!(before.height > 0.0, "height={}", before.height);
    let text_node = doc
        .links(span)
        .and_then(|links| links.first_child())
        .expect("text child");
    assert!(doc.set_text(text_node, "hello world"));
    doc.resolve_styles();
    engine.layout_document_incremental(&mut doc, &mut tx);
    let after = engine
        .bounding_client_rect(span)
        .expect("span after restyle");
    assert!(after.height > 0.0, "height={}", after.height);
    assert!(
        after.width > before.width,
        "before={} after={}",
        before.width,
        after.width
    );
}
#[test]
fn inline_root_child_percentages_resolve_against_root_content() {
    let (doc, engine) = layout_document("<div id='root' style='width:200px;height:100px'><span id='ib' style='display:inline-block;width:50%;height:50%'></span></div>");
    let rect = engine
        .bounding_client_rect(query(&doc, "#ib"))
        .expect("inline block rect");
    assert!((rect.width - 100.0).abs() < 1e-3, "width={}", rect.width);
    assert!((rect.height - 50.0).abs() < 1e-3, "height={}", rect.height);
    let (doc, engine) = layout_document("<div id='root' style='width:200px'><span id='ib' style='display:inline-block;width:50%;height:50%'></span></div>");
    let rect = engine
        .bounding_client_rect(query(&doc, "#ib"))
        .expect("inline block rect");
    assert!((rect.width - 100.0).abs() < 1e-3, "width={}", rect.width);
    assert!(
        (rect.height - 292.0).abs() < 1e-3,
        "quirks auto height resolves against the body in the viewport: {}",
        rect.height
    );
}
#[test]
fn inline_bfc_root_ignores_caller_exclusions_but_clip_does_not() {
    let mut ex = ExclusionSpace::new();
    ex.add_float(FloatExclusion {
        rect: LogicalRect {
            origin: LogicalPoint {
                inline: 0.0,
                block: 0.0,
            },
            size: LogicalSize {
                inline: 60.0,
                block: 24.0,
            },
        },
        side: FloatBandSide::Left,
    });
    let mut tree = BoxTree::new();
    let root_id = root(
        &mut tree,
        BoxStyle {
            display: DisplayMode::Block,
            overflow_y: OverflowMode::Hidden,
            font_size: 10.0,
            line_height: Some(12.0),
            ..BoxStyle::default()
        },
    );
    text(
        &mut tree,
        root_id,
        "a a a a a",
        BoxStyle {
            font_size: 10.0,
            line_height: Some(12.0),
            ..BoxStyle::default()
        },
    );
    let (frags, id) = run(&tree, root_id, 100.0, &mut ex);
    assert!(
        (lines(&frags, id)[0].rect.width - 100.0).abs() < 1e-3,
        "bfc width={}",
        lines(&frags, id)[0].rect.width
    );
    let mut tree = BoxTree::new();
    let root_id = root(
        &mut tree,
        BoxStyle {
            display: DisplayMode::Block,
            overflow_x: OverflowMode::Clip,
            font_size: 10.0,
            line_height: Some(12.0),
            ..BoxStyle::default()
        },
    );
    text(
        &mut tree,
        root_id,
        "a a a a a",
        BoxStyle {
            font_size: 10.0,
            line_height: Some(12.0),
            ..BoxStyle::default()
        },
    );
    let (frags, id) = run(&tree, root_id, 100.0, &mut ex);
    assert!(
        (lines(&frags, id)[0].rect.width - 40.0).abs() < 1e-3,
        "clip width={}",
        lines(&frags, id)[0].rect.width
    );
}
#[test]
fn per_line_height_uses_only_that_lines_items() {
    let mut tree = BoxTree::new();
    let root_id = root(
        &mut tree,
        BoxStyle {
            font_size: 10.0,
            line_height: Some(12.0),
            ..BoxStyle::default()
        },
    );
    text(
        &mut tree,
        root_id,
        "big",
        BoxStyle {
            font_size: 30.0,
            line_height: Some(40.0),
            ..BoxStyle::default()
        },
    );
    text(
        &mut tree,
        root_id,
        "\n",
        BoxStyle {
            font_size: 10.0,
            line_height: Some(12.0),
            white_space: WhiteSpaceMode::PreLine,
            ..BoxStyle::default()
        },
    );
    text(
        &mut tree,
        root_id,
        "small",
        BoxStyle {
            font_size: 10.0,
            line_height: Some(12.0),
            ..BoxStyle::default()
        },
    );
    let (frags, id) = run(&tree, root_id, 200.0, &mut ExclusionSpace::new());
    let output = lines(&frags, id);
    assert_eq!(output.len(), 2);
    assert!(
        (output[0].rect.height - 40.0).abs() < 1e-3,
        "first height={}",
        output[0].rect.height
    );
    assert!(
        (output[1].rect.height - 12.0).abs() < 1e-3,
        "second height={}",
        output[1].rect.height
    );
}
#[test]
fn vertical_align_top_does_not_double_line_height() {
    let mut tree = BoxTree::new();
    let root_id = root(
        &mut tree,
        BoxStyle {
            font_size: 16.0,
            line_height: Some(20.0),
            ..BoxStyle::default()
        },
    );
    text(
        &mut tree,
        root_id,
        "x",
        BoxStyle {
            font_size: 10.0,
            line_height: Some(12.0),
            vertical_align: VerticalAlign::Top,
            ..BoxStyle::default()
        },
    );
    let (frags, id) = run(&tree, root_id, 100.0, &mut ExclusionSpace::new());
    assert!(
        (lines(&frags, id)[0].rect.height - 20.0).abs() < 1e-3,
        "height={}",
        lines(&frags, id)[0].rect.height
    );
    let mut tree = BoxTree::new();
    let root_id = root(
        &mut tree,
        BoxStyle {
            font_size: 16.0,
            line_height: Some(20.0),
            ..BoxStyle::default()
        },
    );
    let item = tree.alloc_box_with_style(
        BoxKind::InlineBlock,
        None,
        BoxStyle {
            display: DisplayMode::InlineBlock,
            width: LengthPctAuto::Px(10.0),
            height: LengthPctAuto::Px(60.0),
            vertical_align: VerticalAlign::Top,
            ..BoxStyle::default()
        },
    );
    tree.append_child(root_id, item);
    text(
        &mut tree,
        root_id,
        "x",
        BoxStyle {
            font_size: 16.0,
            line_height: Some(20.0),
            ..BoxStyle::default()
        },
    );
    let (frags, id) = run(&tree, root_id, 100.0, &mut ExclusionSpace::new());
    let line = lines(&frags, id)[0];
    assert!(
        (line.rect.height - 60.0).abs() < 1e-3,
        "height={}",
        line.rect.height
    );
    let atomic = find_frag(&frags, id, item).expect("atomic");
    assert!(frags.get(atomic).expect("frag").border_rect.y.abs() < 1e-3);
}
#[test]
fn inline_block_baselines_follow_overflow_and_last_line() {
    let mut tree = BoxTree::new();
    let root_id = root(
        &mut tree,
        BoxStyle {
            font_size: 10.0,
            line_height: Some(12.0),
            ..BoxStyle::default()
        },
    );
    let ib_style = BoxStyle {
        display: DisplayMode::InlineBlock,
        width: LengthPctAuto::Px(40.0),
        font_size: 10.0,
        line_height: Some(12.0),
        ..BoxStyle::default()
    };
    let ib = tree.alloc_box_with_style(BoxKind::InlineBlock, None, ib_style);
    let inner = BoxStyle {
        font_size: 10.0,
        line_height: Some(12.0),
        ..BoxStyle::default()
    };
    text(&mut tree, ib, "one two three four five", inner.clone());
    tree.append_child(root_id, ib);
    let (frags, id) = run(&tree, root_id, 200.0, &mut ExclusionSpace::new());
    let line = lines(&frags, id)[0];
    let atomic = find_frag(&frags, id, ib).expect("atomic");
    let frag = frags.get(atomic).expect("fragment");
    let last = frag.last_baseline().expect("last baseline");
    assert!(last > frag.first_baseline().unwrap_or(0.0));
    assert!(
        (frag.border_rect.y + last - line.baseline).abs() < 1e-3,
        "y={} last={} baseline={}",
        frag.border_rect.y,
        last,
        line.baseline
    );
    let mut tree = BoxTree::new();
    let root_id = root(
        &mut tree,
        BoxStyle {
            font_size: 10.0,
            line_height: Some(12.0),
            ..BoxStyle::default()
        },
    );
    let hidden_style = BoxStyle {
        display: DisplayMode::InlineBlock,
        width: LengthPctAuto::Px(40.0),
        height: LengthPctAuto::Px(30.0),
        overflow_x: OverflowMode::Hidden,
        margin: [
            LengthPctAuto::Px(0.0),
            LengthPctAuto::Px(0.0),
            LengthPctAuto::Px(5.0),
            LengthPctAuto::Px(0.0),
        ],
        font_size: 10.0,
        line_height: Some(12.0),
        ..BoxStyle::default()
    };
    let hidden = tree.alloc_box_with_style(BoxKind::InlineBlock, None, hidden_style);
    text(&mut tree, hidden, "one two", inner.clone());
    tree.append_child(root_id, hidden);
    let (frags, id) = run(&tree, root_id, 200.0, &mut ExclusionSpace::new());
    let line = lines(&frags, id)[0];
    let atomic = find_frag(&frags, id, hidden).expect("atomic");
    let frag = frags.get(atomic).expect("fragment");
    assert!(
        (frag.border_rect.y + frag.border_rect.height + 5.0 - line.baseline).abs() < 1e-3,
        "y={} h={} baseline={}",
        frag.border_rect.y,
        frag.border_rect.height,
        line.baseline
    );
}
#[test]
fn replaced_atom_baseline_is_bottom_margin_edge() {
    let mut tree = BoxTree::new();
    let root_id = root(
        &mut tree,
        BoxStyle {
            font_size: 16.0,
            line_height: Some(20.0),
            ..BoxStyle::default()
        },
    );
    let image = tree.alloc_box_with_style(
        BoxKind::Replaced,
        None,
        BoxStyle {
            width: LengthPctAuto::Px(10.0),
            height: LengthPctAuto::Px(10.0),
            margin: [
                LengthPctAuto::Px(0.0),
                LengthPctAuto::Px(0.0),
                LengthPctAuto::Px(4.0),
                LengthPctAuto::Px(0.0),
            ],
            ..BoxStyle::default()
        },
    );
    tree.append_child(root_id, image);
    let (frags, id) = run(&tree, root_id, 100.0, &mut ExclusionSpace::new());
    let line = lines(&frags, id)[0];
    let atomic = find_frag(&frags, id, image).expect("atomic");
    let frag = frags.get(atomic).expect("fragment");
    assert!(
        (frag.border_rect.y + frag.border_rect.height + 4.0 - line.baseline).abs() < 1e-3,
        "y={} h={} baseline={}",
        frag.border_rect.y,
        frag.border_rect.height,
        line.baseline
    );
}
#[test]
fn hidden_soft_hyphen_width_is_zero_until_break() {
    let bytes = real_font_bytes("Arimo.ttf");
    let mut tree = BoxTree::new();
    let style = BoxStyle {
        font_size: 10.0,
        line_height: Some(12.0),
        font_families: vec![FontFamilyEntry::Named(std::sync::Arc::from("Arimo"))].into(),
        ..BoxStyle::default()
    };
    let root_id = root(&mut tree, style.clone());
    text(&mut tree, root_id, "abcdefgh\u{00AD}ijkl", style.clone());
    let mut plain = BoxTree::new();
    let plain_root = root(&mut plain, style.clone());
    text(&mut plain, plain_root, "abcdefghijkl", style.clone());
    let mut plain_short = BoxTree::new();
    let short_root = root(&mut plain_short, style.clone());
    text(&mut plain_short, short_root, "abcdefgh", style.clone());
    let mut tx = TextContext::new();
    tx.fonts
        .register_font_bytes(bytes, Some("Arimo"), Vec::new())
        .expect("font");
    let (frags, id) = run_with_text(&tree, root_id, 200.0, &mut ExclusionSpace::new(), &mut tx);
    let line = lines(&frags, id)[0];
    let width: f32 = frags
        .line_items(&line)
        .iter()
        .filter_map(|item| {
            if let LineItem::TextRun { width, .. } = item {
                Some(*width)
            } else {
                None
            }
        })
        .sum();
    let glyphs: u32 = frags
        .line_items(&line)
        .iter()
        .filter_map(|item| {
            if let LineItem::TextRun { glyph_len, .. } = item {
                Some(*glyph_len)
            } else {
                None
            }
        })
        .sum();
    let (plain_frags, plain_id) = run_with_text(
        &plain,
        plain_root,
        200.0,
        &mut ExclusionSpace::new(),
        &mut tx,
    );
    let plain_line = lines(&plain_frags, plain_id)[0];
    let plain_width: f32 = plain_frags
        .line_items(&plain_line)
        .iter()
        .filter_map(|item| {
            if let LineItem::TextRun { width, .. } = item {
                Some(*width)
            } else {
                None
            }
        })
        .sum();
    assert!(
        (width - plain_width).abs() < 1e-3,
        "width={} plain={}",
        width,
        plain_width
    );
    assert_eq!(glyphs, 12, "hidden hyphen must not render");
    let (short_frags, short_id) = run_with_text(
        &plain_short,
        short_root,
        200.0,
        &mut ExclusionSpace::new(),
        &mut tx,
    );
    let short_line = lines(&short_frags, short_id)[0];
    let short_width: f32 = short_frags
        .line_items(&short_line)
        .iter()
        .filter_map(|item| {
            if let LineItem::TextRun { width, .. } = item {
                Some(*width)
            } else {
                None
            }
        })
        .sum();
    let (frags, id) = run_with_text(
        &tree,
        root_id,
        short_width + 1.0,
        &mut ExclusionSpace::new(),
        &mut tx,
    );
    let output = lines(&frags, id);
    assert!(output.len() >= 2, "lines={}", output.len());
    let first_width: f32 = frags
        .line_items(&output[0])
        .iter()
        .filter_map(|item| {
            if let LineItem::TextRun { width, .. } = item {
                Some(*width)
            } else {
                None
            }
        })
        .sum();
    let first_glyphs: u32 = frags
        .line_items(&output[0])
        .iter()
        .filter_map(|item| {
            if let LineItem::TextRun { glyph_len, .. } = item {
                Some(*glyph_len)
            } else {
                None
            }
        })
        .sum();
    assert!(
        first_width > short_width,
        "hyphen advance should be added: {} <= {}",
        first_width,
        short_width
    );
    assert_eq!(first_glyphs, 9, "hyphen should render when line breaks");
}
#[test]
fn no_spurious_break_at_inline_and_text_boundaries() {
    let mut tree = BoxTree::new();
    let root_id = root(
        &mut tree,
        BoxStyle {
            font_size: 10.0,
            line_height: Some(12.0),
            ..BoxStyle::default()
        },
    );
    let inline = tree.alloc_box_with_style(
        BoxKind::Inline,
        None,
        BoxStyle {
            font_size: 10.0,
            ..BoxStyle::default()
        },
    );
    text(
        &mut tree,
        inline,
        "foo",
        BoxStyle {
            font_size: 10.0,
            ..BoxStyle::default()
        },
    );
    tree.append_child(root_id, inline);
    text(
        &mut tree,
        root_id,
        "bar",
        BoxStyle {
            font_size: 10.0,
            ..BoxStyle::default()
        },
    );
    let (frags, id) = run(&tree, root_id, 30.0, &mut ExclusionSpace::new());
    assert_eq!(lines(&frags, id).len(), 1, "span boundary must not break");
    let mut tree = BoxTree::new();
    let root_id = root(
        &mut tree,
        BoxStyle {
            font_size: 10.0,
            line_height: Some(12.0),
            ..BoxStyle::default()
        },
    );
    text(
        &mut tree,
        root_id,
        "foo bar",
        BoxStyle {
            font_size: 10.0,
            ..BoxStyle::default()
        },
    );
    let (frags, id) = run(&tree, root_id, 30.0, &mut ExclusionSpace::new());
    assert!(lines(&frags, id).len() >= 2, "space must still break");
    let (doc, engine) = layout_document(
        "<div id='root' style='width:30px;font-size:10px;line-height:12px'>foo<!-- -->bar</div>",
    );
    let rect = engine
        .bounding_client_rect(query(&doc, "#root"))
        .expect("root rect");
    assert!(
        rect.height <= 12.0 + 1e-3,
        "comment boundary broke: {}",
        rect.height
    );
}
#[test]
fn inline_span_decoration_is_one_full_span_box() {
    let (doc, engine) = layout_document("<div id='root' style='width:200px;font-size:10px;line-height:12px'><span id='sp' style='padding:0 5px'>hi</span></div>");
    let span = query(&doc, "#sp");
    let frag_id = engine
        .fragments()
        .inline_fragment_for_node(span)
        .expect("inline fragment");
    let fragment = engine.fragments().get(frag_id).expect("fragment");
    let decorations: Vec<_> = engine.fragments().lines_for(fragment).iter().flat_map(|line| engine.fragments().line_items(line)).filter(|item| matches!(item, LineItem::InlineBoxDecoration { node_id: Some(node), .. } if *node == span)).collect();
    assert_eq!(decorations.len(), 1, "decorations={decorations:?}");
    let LineItem::InlineBoxDecoration { rect, .. } = decorations[0] else {
        panic!("decoration")
    };
    assert!((rect.width - 22.0).abs() < 1e-3, "width={}", rect.width);
}
#[test]
fn ordered_font_families_and_mixed_script_fallback() {
    use std::sync::Arc;
    use wave_text::fonts::{FontRegistry, GenericFamily};
    let bytes = real_font_bytes("Arimo.ttf");
    let mut fonts = FontRegistry::new();
    fonts
        .register_font_bytes(bytes.clone(), Some("Mono"), Vec::new())
        .expect("mono");
    fonts
        .register_font_bytes(bytes.clone(), Some("Arial"), Vec::new())
        .expect("arial");
    fonts.set_generic_family(GenericFamily::Monospace, "Mono");
    let style = BoxStyle {
        font_size: 10.0,
        line_height: Some(12.0),
        font_families: vec![
            FontFamilyEntry::Generic(GenericFamily::Monospace),
            FontFamilyEntry::Named(Arc::from("Arial")),
        ]
        .into(),
        ..BoxStyle::default()
    };
    let mut tree = BoxTree::new();
    let root_id = root(&mut tree, style.clone());
    text(&mut tree, root_id, "abc", style);
    let mut tx = TextContext::new();
    tx.fonts = fonts;
    let (frags, id) = run_with_text(&tree, root_id, 200.0, &mut ExclusionSpace::new(), &mut tx);
    let font_id = frags
        .line_items(&lines(&frags, id)[0])
        .iter()
        .find_map(|item| {
            if let LineItem::TextRun { font_id, .. } = item {
                Some(*font_id)
            } else {
                None
            }
        })
        .expect("text run");
    assert_eq!(font_id, 0, "generic monospace must win over Arial");
    let mut fonts = FontRegistry::new();
    let latin = vec![wave_text::fonts::UnicodeRange {
        start: 0x00,
        end: 0x7F,
    }];
    let accent = vec![wave_text::fonts::UnicodeRange {
        start: 0xE9,
        end: 0xE9,
    }];
    fonts
        .register_font_bytes(bytes.clone(), Some("Latin"), latin)
        .expect("latin");
    fonts
        .register_font_bytes(bytes, Some("Accent"), accent)
        .expect("accent");
    let style = BoxStyle {
        font_size: 10.0,
        line_height: Some(12.0),
        font_families: vec![
            FontFamilyEntry::Named(Arc::from("Latin")),
            FontFamilyEntry::Named(Arc::from("Accent")),
        ]
        .into(),
        ..BoxStyle::default()
    };
    let mut tree = BoxTree::new();
    let root_id = root(&mut tree, style.clone());
    text(&mut tree, root_id, "a\u{00E9}", style);
    let mut tx = TextContext::new();
    tx.fonts = fonts;
    let (frags, id) = run_with_text(&tree, root_id, 200.0, &mut ExclusionSpace::new(), &mut tx);
    let ids: Vec<u32> = frags
        .line_items(&lines(&frags, id)[0])
        .iter()
        .filter_map(|item| {
            if let LineItem::TextRun { font_id, .. } = item {
                Some(*font_id)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(ids, vec![0, 1], "mixed script should split by font");
}
#[test]
fn mixed_ascii_word_uses_the_font_of_each_letter() {
    use std::sync::Arc;
    use wave_text::fonts::{FontRegistry, GenericFamily, UnicodeRange};
    let bytes = real_font_bytes("Arimo.ttf");
    let mut fonts = FontRegistry::new();
    fonts
        .register_font_bytes(
            bytes.clone(),
            Some("Digits"),
            vec![UnicodeRange {
                start: 0x30,
                end: 0x39,
            }],
        )
        .expect("digits");
    fonts
        .register_font_bytes(
            bytes,
            Some("Letters"),
            vec![UnicodeRange {
                start: 0x61,
                end: 0x7A,
            }],
        )
        .expect("letters");
    let style = BoxStyle {
        font_size: 10.0,
        line_height: Some(12.0),
        generic_family: GenericFamily::SansSerif,
        font_families: vec![
            FontFamilyEntry::Named(Arc::from("Digits")),
            FontFamilyEntry::Named(Arc::from("Letters")),
        ]
        .into(),
        ..BoxStyle::default()
    };
    let ids = |fonts: FontRegistry, content: &str| {
        let mut tree = BoxTree::new();
        let root_id = root(&mut tree, style.clone());
        text(&mut tree, root_id, content, style.clone());
        let mut tx = TextContext::new();
        tx.fonts = fonts;
        let (frags, id) = run_with_text(&tree, root_id, 200.0, &mut ExclusionSpace::new(), &mut tx);
        frags
            .line_items(&lines(&frags, id)[0])
            .iter()
            .filter_map(|item| {
                if let LineItem::TextRun { font_id, .. } = item {
                    Some(*font_id)
                } else {
                    None
                }
            })
            .collect::<Vec<u32>>()
    };
    assert_eq!(
        ids(fonts.clone(), "1a"),
        vec![0, 1],
        "mixed ASCII should split by font"
    );
    assert_eq!(
        ids(fonts, "12"),
        vec![0],
        "a covered ASCII word keeps one run"
    );
}
#[test]
fn measure_inline_applies_root_width_bounds() {
    let mut tree = BoxTree::new();
    let root_id = root(
        &mut tree,
        BoxStyle {
            width: LengthPctAuto::Px(80.0),
            font_size: 10.0,
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.min_width = LengthPctAuto::Px(90.0);
            rare.max_width = LengthPctAuto::Px(120.0);
        }),
    );
    text(
        &mut tree,
        root_id,
        "hello world",
        BoxStyle {
            font_size: 10.0,
            ..BoxStyle::default()
        },
    );
    let (mut tx, mut frags, mut cache) =
        (TextContext::new(), FragmentTree::new(), LayoutCache::new());
    let space = ConstraintSpace::for_viewport(
        200.0,
        100.0,
        WritingMode::HorizontalTb,
        Direction::Ltr,
        false,
    );
    let mut ctx = LayoutCtx::new(None, &tree, &mut tx, &mut frags, &mut cache);
    let sizes = measure_inline(&mut ctx, root_id, &space);
    assert!(
        (sizes.min_content - 90.0).abs() < 1e-3,
        "min={}",
        sizes.min_content
    );
    assert!(
        (sizes.max_content - 90.0).abs() < 1e-3,
        "max={}",
        sizes.max_content
    );
}
#[test]
fn inline_root_text_resets_vertical_align_and_atoms_set_inline_level() {
    let (_doc, engine) = layout_document("<div id='root' style='width:200px;vertical-align:middle;font-size:10px;line-height:12px'>hi</div>");
    let glyph = engine.fragments().glyphs()[0];
    assert!(glyph.y_offset.abs() < 1e-6, "y_offset={}", glyph.y_offset);
    let (doc2, engine2) = layout_document("<div id='root' style='width:200px'><span id='ib' style='display:inline-block'>x</span><span id='if' style='display:inline-flex'>y</span></div>");
    for selector in ["#ib", "#if"] {
        let node = query(&doc2, selector);
        let frag_id = *engine2
            .fragments()
            .fragments_for_node(node)
            .first()
            .expect("fragment");
        assert!(
            engine2
                .fragments()
                .get(frag_id)
                .expect("frag")
                .is_inline_level(),
            "{selector} inline level"
        );
    }
}
#[test]
fn inline_block_aspect_ratio_transfers_content_axis() {
    let (doc, engine) = layout_document("<div id='root' style='width:200px'><span id='ib' style='display:inline-block;width:50px;aspect-ratio:2'>x</span></div>");
    let rect = engine
        .bounding_client_rect(query(&doc, "#ib"))
        .expect("rect");
    assert!((rect.width - 50.0).abs() < 1e-3, "width={}", rect.width);
    assert!((rect.height - 25.0).abs() < 1e-3, "height={}", rect.height);
    let (doc, engine) = layout_document("<div id='root' style='width:200px'><span id='ib' style='display:inline-block;height:60px;aspect-ratio:2'>x</span></div>");
    let rect = engine
        .bounding_client_rect(query(&doc, "#ib"))
        .expect("rect");
    assert!((rect.width - 120.0).abs() < 1e-3, "width={}", rect.width);
    assert!((rect.height - 60.0).abs() < 1e-3, "height={}", rect.height);
}
#[test]
fn lang_attribute_detects_ja_zh_locale() {
    let mut doc = wave_dom::Document::from_html("<html lang='ja'><body><span id='zh' lang='zh-CN'>x</span><span id='en' lang='en'>y</span></body></html>");
    doc.resolve_styles();
    assert!(lang_is_ja_zh(Some(&doc), Some(query(&doc, "#zh"))));
    assert!(!lang_is_ja_zh(Some(&doc), Some(query(&doc, "#en"))));
    let body_text = doc
        .links(query(&doc, "#en"))
        .and_then(|links| links.first_child());
    assert!(!lang_is_ja_zh(Some(&doc), body_text));
    let html = query(&doc, "html");
    assert!(lang_is_ja_zh(Some(&doc), Some(html)));
}
#[test]
fn ja_zh_lang_enables_locale_line_breaks() {
    let measure = |lang: &str| {
        let html = format!("<div id='root' lang='{lang}' style='width:8px;font-size:10px;line-height:12px'>\u{3042}\u{301c}\u{3044}</div>");
        let (doc, engine) = layout_document(&html);
        let node = query(&doc, "#root");
        let frag_id = *engine
            .fragments()
            .fragments_for_node(node)
            .first()
            .expect("root fragment");
        let frag = engine.fragments().get(frag_id).expect("fragment");
        let lines = engine.fragments().lines_for(frag);
        let width: f32 = engine
            .fragments()
            .line_items(&lines[0])
            .iter()
            .filter_map(|item| {
                if let LineItem::TextRun { width, .. } = item {
                    Some(*width)
                } else {
                    None
                }
            })
            .sum();
        (lines.len(), width)
    };
    let (ja_lines, ja_width) = measure("ja");
    let (en_lines, en_width) = measure("en");
    assert_eq!((ja_lines, en_lines), (3, 2), "ja breaks after wave dash");
    assert!((ja_width - 10.0).abs() < 1e-3, "ja first width={ja_width}");
    assert!((en_width - 20.0).abs() < 1e-3, "en first width={en_width}");
}
#[test]
fn paragraphs_keep_their_own_lang_across_a_pass() {
    let html = "<div id='ja' lang='ja' style='width:8px;font-size:10px;line-height:12px'>\u{3042}\u{301c}\u{3044}</div><div id='en' lang='en' style='width:8px;font-size:10px;line-height:12px'>\u{3042}\u{301c}\u{3044}</div>";
    let (doc, engine) = layout_document(html);
    assert_eq!(line_count(&doc, &engine, "#ja"), 3);
    assert_eq!(line_count(&doc, &engine, "#en"), 2);
}
#[test]
fn lang_change_between_passes_updates_breaks() {
    let mut doc = wave_dom::Document::from_html("<div id='root' lang='en' style='width:8px;font-size:10px;line-height:12px'>\u{3042}\u{301c}\u{3044}</div>");
    doc.resolve_styles();
    let (mut engine, mut tx) = (crate::LayoutEngine::new(), TextContext::new());
    engine.layout_document(&doc, &mut tx);
    assert_eq!(line_count(&doc, &engine, "#root"), 2);
    let root = query(&doc, "#root");
    assert!(doc.set_attr(
        root,
        markup5ever::LocalName::from("lang"),
        wave_dom::element::NamespaceId::None,
        None,
        "ja",
    ));
    doc.resolve_styles();
    engine.layout_document(&doc, &mut tx);
    assert_eq!(line_count(&doc, &engine, "#root"), 3);
}
#[test]
fn root_only_lang_answers_flat_subtree_and_detached_nodes_get_none() {
    let mut doc = wave_dom::Document::from_html(
        "<html lang='ja'><body><div id='host'><b id='slotted'>x</b></div></body></html>",
    );
    let host = query(&doc, "#host");
    let slotted = query(&doc, "#slotted");
    let shadow = doc
        .attach_shadow(host, wave_dom::ShadowRootMode::Open)
        .expect("shadow");
    let plain = doc.create_element(markup5ever::LocalName::from("i"), NamespaceId::Html, None);
    let slot = doc.create_element(
        markup5ever::LocalName::from("slot"),
        NamespaceId::Html,
        None,
    );
    doc.append_child(shadow, slot);
    doc.append_child(shadow, plain);
    doc.flush_slot_assignments();
    doc.resolve_styles();
    let lang = markup5ever::LocalName::from("lang");
    let mut cache = LanguageCache::default();
    for node in [
        query(&doc, "html"),
        query(&doc, "body"),
        host,
        slotted,
        plain,
        slot,
    ] {
        assert_eq!(
            find_language(Some(&doc), Some(node), &lang, &mut cache),
            Some("ja")
        );
    }
    let detached = doc.create_element(markup5ever::LocalName::from("div"), NamespaceId::Html, None);
    assert_eq!(
        find_language(Some(&doc), Some(detached), &lang, &mut cache),
        None
    );
}
#[test]
fn lang_empty_value_xml_lang_and_unknown_values_keep_their_results() {
    let mut doc = wave_dom::Document::from_html(
        "<html lang=' ja '><body lang=''><div id='a'>x</div><span id='x' xml:lang='en'>y</span></body></html>",
    );
    doc.resolve_styles();
    assert_eq!(node_language(Some(&doc), Some(query(&doc, "#a"))), None);
    assert_eq!(node_language(Some(&doc), Some(query(&doc, "#x"))), None);
    let lang = markup5ever::LocalName::from("lang");
    let mut cache = LanguageCache::default();
    assert_eq!(
        find_language(Some(&doc), Some(query(&doc, "#a")), &lang, &mut cache),
        None
    );
    assert_eq!(
        find_language(Some(&doc), Some(query(&doc, "html")), &lang, &mut cache),
        Some("ja")
    );
    let mut doc = wave_dom::Document::from_html(
        "<html lang='en'><body lang='zh-CN'><p id='a'>x</p></body><div id='b' lang='xx'>y</div></html>",
    );
    doc.resolve_styles();
    assert_eq!(
        node_language(Some(&doc), Some(query(&doc, "#a"))),
        Some("zh-CN")
    );
    assert_eq!(
        node_language(Some(&doc), Some(query(&doc, "#b"))),
        Some("xx")
    );
    assert!(lang_is_ja_zh(Some(&doc), Some(query(&doc, "#a"))));
    assert!(!lang_is_ja_zh(Some(&doc), Some(query(&doc, "#b"))));
}
#[test]
fn span_edges_preserve_space_break_opportunity() {
    let (doc, engine) = layout_document("<div id='root' style='width:20px;font-size:10px;line-height:12px'><span>foo</span> <span>bar</span></div>");
    let node = query(&doc, "#root");
    let frag_id = *engine
        .fragments()
        .fragments_for_node(node)
        .first()
        .expect("root frag");
    let frag = engine.fragments().get(frag_id).expect("frag");
    assert!(
        engine.fragments().lines_for(frag).len() >= 2,
        "span edges must keep the space break"
    );
    let (doc, engine) = layout_document("<div id='root' style='width:30px;font-size:10px;line-height:12px'><span>foo</span>bar</div>");
    let node = query(&doc, "#root");
    let frag_id = *engine
        .fragments()
        .fragments_for_node(node)
        .first()
        .expect("root frag");
    let frag = engine.fragments().get(frag_id).expect("frag");
    assert_eq!(
        engine.fragments().lines_for(frag).len(),
        1,
        "span edge must not create a break"
    );
}
#[test]
fn all_whitespace_text_node_preserves_prior_space() {
    let (doc, engine) = layout_document("<div id='root' style='width:200px;font-size:10px;line-height:12px'><span>a </span>   <span> b</span></div>");
    let node = query(&doc, "#root");
    let frag_id = *engine
        .fragments()
        .fragments_for_node(node)
        .first()
        .expect("root frag");
    let frag = engine.fragments().get(frag_id).expect("frag");
    let glyphs: u32 = engine
        .fragments()
        .lines_for(frag)
        .iter()
        .flat_map(|line| engine.fragments().line_items(line))
        .filter_map(|item| {
            if let LineItem::TextRun { glyph_len, .. } = item {
                Some(*glyph_len)
            } else {
                None
            }
        })
        .sum();
    assert_eq!(glyphs, 3, "whitespace-only node must not reset prior_space");
}
#[test]
fn font_cache_reports_face_clamped_weight() {
    use wave_text::fonts::{FontFaceDescriptors, FontRegistry};
    let bytes = real_font_bytes("Arimo.ttf");
    let mut fonts = FontRegistry::new();
    for (min, max) in [(400.0, 500.0), (600.0, 700.0)] {
        let face = FontFaceDescriptors {
            family: Some("Clamp".into()),
            weight_min: Some(min),
            weight_max: Some(max),
            ..Default::default()
        };
        fonts
            .register_font_with_descriptors(bytes.clone(), face)
            .expect("face");
    }
    let style = BoxStyle {
        font_size: 10.0,
        font_families: vec![FontFamilyEntry::Named(std::sync::Arc::from("Clamp"))].into(),
        font_weight: 750.0,
        ..BoxStyle::default()
    };
    let mut cache = FontChoices::default();
    cache.sync(&fonts);
    let (_, weight) = choose_font(
        &mut cache,
        &fonts,
        style.font_choice_key(),
        &style,
        "a",
        None,
    )
    .expect("font");
    assert!((weight - 700.0).abs() < 1e-3, "weight={weight}");
    let (_, cached) = choose_font(
        &mut cache,
        &fonts,
        style.font_choice_key(),
        &style,
        "a",
        None,
    )
    .expect("font");
    assert!((cached - 700.0).abs() < 1e-3, "cached weight={cached}");
    assert!((shape_options(&style, weight).weight - 700.0).abs() < 1e-3);
}
#[test]
fn shaping_registered_face_uses_font_blob_path() {
    use wave_text::fonts::FontRegistry;
    let bytes = real_font_bytes("Arimo.ttf");
    let mut fonts = FontRegistry::new();
    fonts
        .register_font_bytes(bytes, Some("Blob"), Vec::new())
        .expect("font");
    let style = BoxStyle {
        font_size: 10.0,
        line_height: Some(12.0),
        font_families: vec![FontFamilyEntry::Named(std::sync::Arc::from("Blob"))].into(),
        ..BoxStyle::default()
    };
    let mut tree = BoxTree::new();
    let root_id = root(&mut tree, style.clone());
    text(&mut tree, root_id, "abc", style);
    let mut tx = TextContext::new();
    tx.fonts = fonts;
    let (frags, id) = run_with_text(&tree, root_id, 100.0, &mut ExclusionSpace::new(), &mut tx);
    let line = lines(&frags, id)[0];
    assert!(frags
        .line_items(&line)
        .iter()
        .any(|item| matches!(item, LineItem::TextRun { glyph_len, .. } if *glyph_len > 0)));
}
#[test]
fn dom_style_pointer_cache_validates_style_equality() {
    let mut doc = wave_dom::Document::from_html(
        "<div id='root'><span id='sp' style='padding:10px'>x</span></div>",
    );
    doc.resolve_styles();
    let span = query(&doc, "#sp");
    let key = doc
        .with_computed_style(span, |cv| cv as *const _ as usize)
        .expect("computed");
    let mut boxes = BoxTree::new();
    let wrong = boxes.push_style(BoxStyle::default());
    boxes.cache_computed_style(key, wrong);
    let mut s = InlineScratch::default();
    let (mut tx, mut frags, mut cache) =
        (TextContext::new(), FragmentTree::new(), LayoutCache::new());
    let mut ctx = LayoutCtx::new(Some(&doc), &boxes, &mut tx, &mut frags, &mut cache);
    let id = resolve_dom_style(&mut ctx, &mut s, span).expect("style");
    let style = style_by_id(&boxes, &s.dom_styles, id);
    assert!(
        (style.padding()[0].resolve(100.0) - 10.0).abs() < 1e-3,
        "padding={:?}",
        style.padding()
    );
}
#[test]
fn inline_block_aspect_ratio_grows_to_auto_content_min_height() {
    let (doc, engine) = layout_document("<div id='root' style='width:200px;font-size:10px;line-height:12px'><span id='ib' style='display:inline-block;width:10px;aspect-ratio:2'>foo bar baz</span></div>");
    let rect = engine
        .bounding_client_rect(query(&doc, "#ib"))
        .expect("rect");
    assert!(rect.height > 12.0, "height={}", rect.height);
    let (doc, engine) = layout_document("<div id='root' style='width:200px;font-size:10px;line-height:12px'><span id='ib' style='display:inline-block;width:10px;aspect-ratio:2;max-height:10px'>foo bar baz</span></div>");
    let rect = engine
        .bounding_client_rect(query(&doc, "#ib"))
        .expect("rect");
    assert!((rect.height - 10.0).abs() < 1e-3, "height={}", rect.height);
}
fn inline_decoration_rect(html: &str) -> PhysicalRect {
    let (doc, engine) = layout_document(html);
    let span = query(&doc, "#sp");
    let frag_id = engine
        .fragments()
        .inline_fragment_for_node(span)
        .expect("inline fragment");
    let fragment = engine.fragments().get(frag_id).expect("fragment");
    let decorations: Vec<_> = engine
        .fragments()
        .lines_for(fragment)
        .iter()
        .flat_map(|line| engine.fragments().line_items(line))
        .filter_map(|item| {
            if let LineItem::InlineBoxDecoration {
                node_id: Some(node),
                rect,
                ..
            } = item
            {
                (*node == span).then_some(*rect)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(decorations.len(), 1, "decorations={decorations:?}");
    decorations[0]
}
#[test]
fn rtl_inline_span_decoration_covers_full_width() {
    let ltr = inline_decoration_rect("<div id='root' style='width:200px;font-size:10px;line-height:12px'><span id='sp' style='padding:0 10px;border:1px solid'>abc</span></div>");
    let rtl = inline_decoration_rect("<div id='root' style='width:200px;font-size:10px;line-height:12px'><span id='sp' style='direction:rtl;padding:0 10px;border:1px solid'>abc</span></div>");
    assert!(
        (ltr.width - rtl.width).abs() < 1e-3,
        "ltr={} rtl={}",
        ltr.width,
        rtl.width
    );
    assert!(rtl.width > 20.0, "width={}", rtl.width);
}
#[test]
fn vertical_align_grows_plan_height_for_following_lines() {
    let mut tree = BoxTree::new();
    let ws = WhiteSpaceMode::PreLine;
    let root_id = root(
        &mut tree,
        BoxStyle {
            font_size: 16.0,
            line_height: Some(20.0),
            white_space: ws,
            ..BoxStyle::default()
        },
    );
    aligned_text(
        &mut tree,
        root_id,
        "x\n",
        BoxStyle {
            display: DisplayMode::Inline,
            font_size: 16.0,
            line_height: Some(20.0),
            white_space: ws,
            vertical_align: VerticalAlign::Super,
            ..BoxStyle::default()
        },
    );
    text(
        &mut tree,
        root_id,
        "y",
        BoxStyle {
            font_size: 16.0,
            line_height: Some(20.0),
            white_space: ws,
            ..BoxStyle::default()
        },
    );
    let (frags, id) = run(&tree, root_id, 200.0, &mut ExclusionSpace::new());
    let output = lines(&frags, id);
    assert_eq!(output.len(), 2);
    assert!(
        output[0].rect.height > 20.0,
        "height={}",
        output[0].rect.height
    );
    assert!(
        output[1].rect.y >= output[0].rect.y + output[0].rect.height - 1e-3,
        "first={:?} second={:?}",
        output[0].rect,
        output[1].rect
    );
}
#[test]
fn inline_root_sets_ink_overflow_for_lines_and_atomics() {
    let (doc, engine) = layout_document("<div id='root' style='height:0;overflow:visible;font-size:10px;line-height:12px'>visible</div>");
    let node = query(&doc, "#root");
    let frag_id = *engine
        .fragments()
        .fragments_for_node(node)
        .first()
        .expect("frag");
    let frag = engine.fragments().get(frag_id).expect("frag");
    assert!(frag.border_rect.height.abs() < 1e-3);
    let ink = frag.ink_overflow(engine.fragments());
    assert!(ink.height >= 12.0 - 1e-3, "ink={ink:?}");
    let (doc, engine) = layout_document("<div id='root' style='height:0;overflow:visible'><span id='ib' style='display:inline-block;width:10px;height:30px'></span></div>");
    let node = query(&doc, "#root");
    let frag_id = *engine
        .fragments()
        .fragments_for_node(node)
        .first()
        .expect("frag");
    let frag = engine.fragments().get(frag_id).expect("frag");
    let ink = frag.ink_overflow(engine.fragments());
    assert!(ink.height >= 30.0 - 1e-3, "ink={ink:?}");
}
#[test]
fn inline_root_auto_margins_use_containing_block_direction() {
    let (doc, engine) = layout_document("<div id='parent' style='width:300px'><div id='child' style='direction:rtl;width:100px;margin:0'>x</div></div>");
    let parent = engine
        .bounding_client_rect(query(&doc, "#parent"))
        .expect("parent rect");
    let rect = engine
        .bounding_client_rect(query(&doc, "#child"))
        .expect("rect");
    assert!(
        (rect.x - parent.x).abs() < 1e-3,
        "parent={} child={}",
        parent.x,
        rect.x
    );
}
#[test]
fn inline_root_clips_paint_contain_sets_clips_overflow() {
    let (doc, engine) = layout_document("<div id='root' style='contain:paint'>x</div>");
    let node = query(&doc, "#root");
    let frag_id = *engine
        .fragments()
        .fragments_for_node(node)
        .first()
        .expect("frag");
    assert!(engine
        .fragments()
        .get(frag_id)
        .expect("frag")
        .clips_overflow());
}
#[test]
fn rtl_inline_container_mirrors_visual_order() {
    let html = "<div id='root' style='width:100px;direction:rtl'><span id='a' style='display:inline-block;width:20px;height:10px'></span><span id='b' style='display:inline-block;width:20px;height:10px'></span></div>";
    let (doc, engine) = layout_document(html);
    let root_x = engine
        .bounding_client_rect(query(&doc, "#root"))
        .expect("root rect")
        .x;
    let a = engine
        .bounding_client_rect(query(&doc, "#a"))
        .expect("a rect");
    let b = engine
        .bounding_client_rect(query(&doc, "#b"))
        .expect("b rect");
    assert!(
        (a.x - (root_x + 80.0)).abs() < 1e-3,
        "a.x={} root_x={}",
        a.x,
        root_x
    );
    assert!(
        (b.x - (root_x + 60.0)).abs() < 1e-3,
        "b.x={} root_x={}",
        b.x,
        root_x
    );
    let ltr = "<div id='root' style='width:100px'><span id='a' style='display:inline-block;width:20px;height:10px'></span><span id='b' style='display:inline-block;width:20px;height:10px'></span></div>";
    let (doc, engine) = layout_document(ltr);
    let root_x = engine
        .bounding_client_rect(query(&doc, "#root"))
        .expect("root rect")
        .x;
    let a = engine
        .bounding_client_rect(query(&doc, "#a"))
        .expect("a rect");
    let b = engine
        .bounding_client_rect(query(&doc, "#b"))
        .expect("b rect");
    assert!((a.x - root_x).abs() < 1e-3, "a.x={} root_x={}", a.x, root_x);
    assert!(
        (b.x - (root_x + 20.0)).abs() < 1e-3,
        "b.x={} root_x={}",
        b.x,
        root_x
    );
}
fn bidi_line(container: &str, content: &str) -> (Vec<f32>, Vec<bool>, f32) {
    let (doc, engine) = layout_document(&format!("<!doctype html><html><head><style>#root{{width:400px;font:16px monospace}}b{{display:inline-block;width:20px;height:10px}}.l{{direction:ltr}}.r{{direction:rtl}}</style></head><body><div id='root' style='{container}'>{content}</div></body></html>"));
    let frags = engine.fragments();
    let root = frags
        .fragments_for_node(query(&doc, "#root"))
        .first()
        .and_then(|id| frags.get(*id))
        .expect("root fragment");
    let items: Vec<&LineItem> = frags
        .lines_for(root)
        .iter()
        .flat_map(|line| frags.line_items(line))
        .collect();
    let atom_x = |node: NodeId| {
        items.iter().find_map(|item| match item {
            LineItem::AtomicBox { fragment_id, x, .. }
                if frags
                    .get(*fragment_id)
                    .is_some_and(|atom| atom.node_id == Some(node)) =>
            {
                Some(*x)
            }
            _ => None,
        })
    };
    let atoms = doc
        .query_selector_all(doc.root(), "b")
        .expect("selector")
        .into_iter()
        .map(|node| atom_x(node).expect("atomic item"))
        .collect();
    let (mut rtl_runs, mut text) = (Vec::new(), 0.0f32);
    for item in &items {
        if item.is_newline() {
            continue;
        }
        if let LineItem::TextRun { width, is_rtl, .. } = item {
            rtl_runs.push(*is_rtl);
            text += *width;
        }
    }
    (atoms, rtl_runs, text)
}
fn assert_atom_x(container: &str, content: &str, base: f32, text_ratio: f32) {
    let (atoms, _, text) = bidi_line(container, content);
    let (x, want) = (atoms[0], base + text_ratio * text);
    assert!(
        (x - want).abs() < 1.0 / 32.0,
        "{container}: {content}: x={x} want={want} text={text}"
    );
}
fn assert_atom_x_from_end(container: &str, content: &str, text_ratio: f32) {
    let (atoms, _, text) = bidi_line(container, content);
    let want = 400.0 - 20.0 - text + text_ratio * text;
    assert!(
        (atoms[0] - want).abs() < 1e-2,
        "{container}: {content}: x={} want={want} text={text}",
        atoms[0]
    );
}
#[test]
fn rtl_paragraph_resolves_atomic_level_from_its_text() {
    for (content, text_on_right) in [
        ("<b></b>item", 0.0),
        ("<b class='l'></b>item", 0.0),
        ("<b class='l' style='display:inline-flex'></b>item", 0.0),
        ("<b class='l' style='display:inline-grid'></b>item", 0.0),
        ("item<b></b>", 1.0),
        ("item<b class='l'></b>", 1.0),
        ("ab<b></b>cd", 0.5),
        ("ab<b class='l'></b>cd", 0.5),
        ("<b></b>12", 0.0),
        ("<b class='l'></b>\u{05D0}\u{05D1}", 0.0),
        ("1<b></b>234", 0.25),
        ("a<b></b>234", 0.75),
        ("\u{0661}<b></b>\u{0662}\u{0663}\u{0664}", 0.25),
    ] {
        assert_atom_x("direction:rtl", content, 380.0, -text_on_right);
    }
    assert_atom_x(
        "direction:rtl",
        "<b class='l' style='width:0'></b>item",
        400.0,
        0.0,
    );
    assert_eq!(
        bidi_line("direction:rtl", "<b class='l'></b><b class='l'></b>").0,
        [380.0, 360.0]
    );
}
#[test]
fn ltr_paragraph_resolves_atomic_level_from_its_text() {
    for (content, text_on_left) in [
        ("<b class='r'></b>item", 0.0),
        ("item<b class='r'></b>", 1.0),
        ("ab<b class='r'></b>cd", 0.5),
        ("<b class='r'></b>\u{05D0}\u{05D1}", 0.0),
        ("\u{05D0}\u{05D1}<b class='r'></b>", 1.0),
        ("\u{05D0}<b></b>\u{05D1}\u{05D2}\u{05D3}", 0.75),
        ("\u{05D0}<b></b>123", 0.75),
    ] {
        assert_atom_x("", content, 0.0, text_on_left);
    }
    assert_eq!(
        bidi_line("", "<b class='r'></b><b class='r'></b>").0,
        [0.0, 20.0]
    );
}
#[test]
fn atomic_level_follows_isolates_overrides_and_plaintext() {
    assert_atom_x(
        "direction:rtl",
        "a<span style='direction:ltr;unicode-bidi:isolate'><b></b>bcd</span>",
        380.0,
        -1.0,
    );
    assert_atom_x(
        "",
        "a<span style='direction:rtl;unicode-bidi:isolate'><b></b>bcd</span>",
        0.0,
        1.0,
    );
    assert_atom_x(
        "",
        "<span style='direction:rtl;unicode-bidi:bidi-override'>a<b></b>bcd</span>",
        0.0,
        0.75,
    );
    assert_atom_x(
        "unicode-bidi:plaintext;text-align:left",
        "<b></b>\u{05D0}\u{05D1}",
        0.0,
        1.0,
    );
    assert_atom_x(
        "unicode-bidi:plaintext;text-align:left",
        "\u{05D0}\u{05D1}<br><b></b>cd",
        0.0,
        0.0,
    );
}
#[test]
fn root_bidi_override_orders_its_own_content() {
    assert_atom_x(
        "unicode-bidi:bidi-override;direction:ltr",
        "&#x5D0;&#x5D1;&#x5D2;<b></b>&#x5D3;",
        0.0,
        0.75,
    );
    assert_atom_x(
        "unicode-bidi:isolate-override;direction:ltr",
        "&#x5D0;&#x5D1;&#x5D2;<b></b>&#x5D3;",
        0.0,
        0.75,
    );
    assert_atom_x(
        "unicode-bidi:bidi-override;direction:ltr",
        "a<b></b>&#x5D0;bc",
        0.0,
        0.25,
    );
    assert_atom_x_from_end(
        "unicode-bidi:isolate-override;direction:rtl",
        "abcde<b></b>f",
        1.0 / 6.0,
    );
    assert_atom_x_from_end(
        "unicode-bidi:bidi-override;direction:rtl",
        "abc<b></b>&#x5D0;",
        0.25,
    );
    assert_atom_x(
        "direction:ltr",
        "&#x5D0;&#x5D1;&#x5D2;<b></b>&#x5D3;",
        0.0,
        0.25,
    );
}
#[test]
fn plaintext_paragraph_direction_drives_start_alignment() {
    assert_atom_x_from_end(
        "unicode-bidi:plaintext;text-align:start",
        "&#x5D0;&#x5D1;&#x5D2;<b></b>&#x5D3;",
        0.25,
    );
    assert_atom_x(
        "unicode-bidi:plaintext;text-align:start",
        "abcde<b></b>f",
        0.0,
        5.0 / 6.0,
    );
    assert_atom_x_from_end(
        "unicode-bidi:plaintext;direction:rtl;text-align:end",
        "abcde<b></b>f",
        5.0 / 6.0,
    );
    assert_atom_x(
        "unicode-bidi:plaintext;text-align:left",
        "&#x5D0;&#x5D1;&#x5D2;<b></b>&#x5D3;",
        0.0,
        0.25,
    );
}
#[test]
fn block_isolate_and_embed_keep_normal_boxes() {
    for container in ["unicode-bidi:isolate", "unicode-bidi:embed"] {
        for content in ["&#x5D0;&#x5D1;&#x5D2;<b></b>&#x5D3;", "abc<b></b>def"] {
            assert_eq!(
                bidi_line(container, content),
                bidi_line("", content),
                "{container}: {content}"
            );
        }
    }
}
#[test]
fn plaintext_aligns_each_paragraph_by_its_own_direction() {
    let (doc, engine) = layout_document("<!doctype html><html><head><style>#root{width:400px;font:16px monospace}</style></head><body><div id='root' style='unicode-bidi:plaintext;text-align:start'>abc<br>&#x5D0;&#x5D1;&#x5D2;</div></body></html>");
    let frags = engine.fragments();
    let root = frags
        .fragments_for_node(query(&doc, "#root"))
        .first()
        .and_then(|id| frags.get(*id))
        .expect("root fragment");
    let runs: Vec<(f32, f32)> = frags
        .lines_for(root)
        .iter()
        .flat_map(|line| frags.line_items(line))
        .filter(|item| !item.is_newline())
        .filter_map(|item| match item {
            LineItem::TextRun { x, width, .. } => Some((*x, *width)),
            _ => None,
        })
        .collect();
    assert_eq!(runs.len(), 2, "runs={runs:?}");
    assert!(runs[0].0.abs() < 1e-2, "first paragraph x={}", runs[0].0);
    let right = runs[1].0 + runs[1].1;
    assert!(
        (right - 400.0).abs() < 1.0 / 32.0,
        "second paragraph right={right}"
    );
}
#[test]
fn plain_latin_paragraph_keeps_one_text_run() {
    let (doc, engine) = layout_document("<!doctype html><html><head><style>#root{width:400px;font:16px monospace}</style></head><body><div id='root'>abcdef</div></body></html>");
    let frags = engine.fragments();
    let root = frags
        .fragments_for_node(query(&doc, "#root"))
        .first()
        .and_then(|id| frags.get(*id))
        .expect("root fragment");
    let runs: Vec<(u32, u32)> = frags
        .lines_for(root)
        .iter()
        .flat_map(|line| frags.line_items(line))
        .filter_map(|item| match item {
            LineItem::TextRun {
                source_start,
                source_end,
                ..
            } => Some((*source_start, *source_end)),
            _ => None,
        })
        .collect();
    assert_eq!(runs, [(0, 6)], "runs={runs:?}");
}
#[test]
fn root_override_markers_keep_text_source_offsets() {
    let (doc, engine) = layout_document("<!doctype html><html><head><style>#root{width:400px;font:16px monospace}</style></head><body><div id='root' style='unicode-bidi:bidi-override;direction:ltr'>&#x5D1;-&#x5D0;</div></body></html>");
    let frags = engine.fragments();
    let root = frags
        .fragments_for_node(query(&doc, "#root"))
        .first()
        .and_then(|id| frags.get(*id))
        .expect("root fragment");
    let runs: Vec<(u32, u32)> = frags
        .lines_for(root)
        .iter()
        .flat_map(|line| frags.line_items(line))
        .filter_map(|item| match item {
            LineItem::TextRun {
                source_start,
                source_end,
                ..
            } => Some((*source_start, *source_end)),
            _ => None,
        })
        .collect();
    assert_eq!(runs.first().map(|run| run.0), Some(0), "runs={runs:?}");
    assert_eq!(runs.iter().map(|run| run.1).max(), Some(5), "runs={runs:?}");
}
#[test]
fn forced_breaks_bound_bidi_paragraphs_and_keep_overrides() {
    assert_atom_x("direction:rtl", "item<b></b><br>item", 380.0, -0.5);
    assert_atom_x(
        "direction:rtl;white-space:pre",
        "item<b></b>\nitem",
        380.0,
        -0.5,
    );
    assert_atom_x(
        "",
        "<span style='direction:rtl;unicode-bidi:bidi-override'>ab<br>a<b></b>bcd</span>",
        0.0,
        0.5,
    );
    assert_eq!(
        bidi_line(
            "",
            "<span style='direction:rtl;unicode-bidi:bidi-override'>ab<br>cd</span>"
        )
        .1,
        [true, true]
    );
    assert_eq!(
        bidi_line("direction:rtl", "ab!<br>cd").1,
        [true, false, false]
    );
}
#[test]
fn atomic_separates_numbers_and_trailing_spaces_around_it() {
    assert_eq!(
        bidi_line("direction:rtl", "1.<b></b>2").1,
        [false, true, false]
    );
    assert_atom_x(
        "direction:rtl;width:70px",
        "ab<u> </u><b></b> cd",
        50.0,
        0.0,
    );
}
#[test]
fn atomic_margins_stay_on_their_physical_sides() {
    assert_atom_x(
        "direction:rtl",
        "<b class='l' style='margin-left:30px'></b>item",
        380.0,
        0.0,
    );
    assert_atom_x(
        "direction:rtl",
        "item<b class='l' style='margin-left:30px'></b>",
        380.0,
        -1.0,
    );
    assert_atom_x(
        "direction:rtl",
        "ab<b style='margin-left:30px'></b>cd",
        380.0,
        -0.5,
    );
    assert_atom_x(
        "direction:rtl",
        "<span style='padding:0 5px'><b class='l'></b></span>item",
        375.0,
        0.0,
    );
    assert_atom_x(
        "",
        "<b class='r' style='margin-left:30px'></b>item",
        30.0,
        0.0,
    );
    assert_atom_x(
        "",
        "<b class='r' style='margin-right:30px'></b>item",
        0.0,
        0.0,
    );
    let (doc, engine) = layout_document("<div id='root' style='writing-mode:sideways-lr;width:100px;height:100px'><span id='a' style='display:inline-block;width:10px;height:20px;margin-bottom:30px'></span></div>");
    let root = engine
        .bounding_client_rect(query(&doc, "#root"))
        .expect("root rect");
    let atom = engine
        .bounding_client_rect(query(&doc, "#a"))
        .expect("atomic rect");
    assert!(
        (atom.y - root.y - 50.0).abs() < 1e-3,
        "y={} root_y={}",
        atom.y,
        root.y
    );
}
#[test]
fn rtl_text_align_positions_line_horizontally() {
    for (align, want) in [
        (TextAlign::Left, 0.0),
        (TextAlign::Right, 180.0),
        (TextAlign::Center, 90.0),
    ] {
        let mut tree = BoxTree::new();
        let root_id = root(
            &mut tree,
            BoxStyle {
                width: LengthPctAuto::Px(200.0),
                direction: Direction::Rtl,
                text_align: align,
                ..BoxStyle::default()
            },
        );
        let atom = tree.alloc_box_with_style(
            BoxKind::InlineBlock,
            None,
            BoxStyle {
                display: DisplayMode::InlineBlock,
                width: LengthPctAuto::Px(20.0),
                height: LengthPctAuto::Px(10.0),
                direction: Direction::Rtl,
                ..BoxStyle::default()
            },
        );
        tree.append_child(root_id, atom);
        let (frags, id) = run(&tree, root_id, 200.0, &mut ExclusionSpace::new());
        let x = find_frag(&frags, id, atom)
            .and_then(|fragment| frags.get(fragment))
            .map(|fragment| fragment.border_rect.x)
            .unwrap_or(-1.0);
        assert!((x - want).abs() < 1e-3, "align={align:?} x={x} want={want}");
    }
}
#[test]
fn overflow_wrap_anywhere_splits_on_grapheme_clusters() {
    let mut tree = BoxTree::new();
    let root_id = root(
        &mut tree,
        BoxStyle {
            font_size: 10.0,
            line_height: Some(12.0),
            ..BoxStyle::default()
        },
    );
    let style = BoxStyle {
        font_size: 10.0,
        line_height: Some(12.0),
        overflow_wrap: OverflowWrap::Anywhere,
        ..BoxStyle::default()
    };
    text(&mut tree, root_id, "👨‍👩‍👧‍👦👨‍👩‍👧‍👦", style);
    let (frags, id) = run(&tree, root_id, 10.0, &mut ExclusionSpace::new());
    let starts: Vec<u32> = lines(&frags, id)
        .iter()
        .flat_map(|line| frags.line_items(line))
        .filter_map(|item| {
            if let LineItem::TextRun { source_start, .. } = item {
                Some(*source_start)
            } else {
                None
            }
        })
        .collect();
    assert!(starts.contains(&0), "starts={starts:?}");
    assert!(starts.contains(&25), "starts={starts:?}");
    assert!(!starts.contains(&29), "starts={starts:?}");
}
#[test]
fn wrapped_rtl_inline_span_decorations_have_positive_width() {
    let (doc, engine) = layout_document("<div id='root' style='width:30px;font-size:10px;line-height:12px'><span id='sp' style='direction:rtl;padding:0 2px;border:1px solid'>abc def</span></div>");
    let span = query(&doc, "#sp");
    let frag_id = engine
        .fragments()
        .inline_fragment_for_node(span)
        .expect("inline fragment");
    let fragment = engine.fragments().get(frag_id).expect("fragment");
    let rects: Vec<PhysicalRect> = engine
        .fragments()
        .lines_for(fragment)
        .iter()
        .flat_map(|line| engine.fragments().line_items(line))
        .filter_map(|item| {
            if let LineItem::InlineBoxDecoration {
                node_id: Some(node),
                rect,
                ..
            } = item
            {
                (*node == span).then_some(*rect)
            } else {
                None
            }
        })
        .collect();
    assert!(rects.len() >= 2, "rects={rects:?}");
    for rect in &rects {
        assert!(rect.width > 0.0, "rect={rect:?}");
    }
}
#[test]
fn inline_layout_aspect_ratio_border_box_uses_border_edges() {
    let (doc, engine) = layout_document("<div id='root' style='width:200px'><div id='c' style='width:100px;border:20px solid;box-sizing:border-box;aspect-ratio:2/1;overflow:hidden'>x</div></div>");
    let rect = engine
        .bounding_client_rect(query(&doc, "#c"))
        .expect("rect");
    assert!((rect.width - 100.0).abs() < 1e-3, "width={}", rect.width);
    assert!((rect.height - 50.0).abs() < 1e-3, "height={}", rect.height);
    let (doc, engine) = layout_document("<div id='root' style='width:200px'><div id='c' style='width:100px;border:20px solid;box-sizing:border-box;aspect-ratio:auto 2/1;overflow:hidden'>x</div></div>");
    let rect = engine
        .bounding_client_rect(query(&doc, "#c"))
        .expect("rect");
    assert!((rect.width - 100.0).abs() < 1e-3, "width={}", rect.width);
    assert!((rect.height - 70.0).abs() < 1e-3, "height={}", rect.height);
    let (doc, engine) = layout_document("<div id='root' style='width:200px'><span id='ib' style='display:inline-block;width:100px;border:20px solid;box-sizing:border-box;aspect-ratio:2/1;overflow:hidden'>x</span></div>");
    let rect = engine
        .bounding_client_rect(query(&doc, "#ib"))
        .expect("rect");
    assert!((rect.width - 100.0).abs() < 1e-3, "width={}", rect.width);
    assert!((rect.height - 50.0).abs() < 1e-3, "height={}", rect.height);
}
#[test]
fn inline_layout_ratio_auto_block_min_honors_overflow() {
    let layout_height = |extra: &str| {
        let html = format!("<div id='root' style='width:200px'><div id='c' style='width:100px;aspect-ratio:1/1;{extra}'><span style='display:inline-block;width:10px;height:600px'></span></div></div>");
        let (doc, engine) = layout_document(&html);
        engine
            .bounding_client_rect(query(&doc, "#c"))
            .expect("rect")
            .height
    };
    assert!((layout_height("overflow:hidden") - 100.0).abs() < 1e-3);
    assert!((layout_height("min-height:0") - 100.0).abs() < 1e-3);
    assert!((layout_height("overflow:visible") - 600.0).abs() < 1e-3);
}
#[test]
fn inline_layout_ratio_inline_auto_min_honors_overflow_x() {
    let layout_width = |extra: &str| {
        let html = format!("<div id='root' style='width:800px'><div id='c' style='height:100px;aspect-ratio:1/1;{extra}'><span style='display:inline-block;width:600px;height:10px'></span></div></div>");
        let (doc, engine) = layout_document(&html);
        engine
            .bounding_client_rect(query(&doc, "#c"))
            .expect("rect")
            .width
    };
    assert!((layout_width("overflow:hidden") - 100.0).abs() < 1e-3);
    assert!((layout_width("overflow:visible") - 600.0).abs() < 1e-3);
}
#[test]
fn inline_root_block_derives_inline_from_height_and_centers_margins() {
    let (doc, engine) = layout_document("<div id='root' style='width:200px'><div id='c' style='height:100px;aspect-ratio:1/1;margin:auto'>x</div></div>");
    let root_x = engine
        .bounding_client_rect(query(&doc, "#root"))
        .expect("root rect")
        .x;
    let rect = engine
        .bounding_client_rect(query(&doc, "#c"))
        .expect("rect");
    assert!(
        (rect.x - (root_x + 50.0)).abs() < 1e-3,
        "x={} root_x={}",
        rect.x,
        root_x
    );
    assert!((rect.width - 100.0).abs() < 1e-3, "width={}", rect.width);
    assert!((rect.height - 100.0).abs() < 1e-3, "height={}", rect.height);
    let (doc, engine) = layout_document("<div id='root' style='width:200px'><div id='c' style='height:100px;aspect-ratio:1/1'>x</div></div>");
    let root_x = engine
        .bounding_client_rect(query(&doc, "#root"))
        .expect("root rect")
        .x;
    let rect = engine
        .bounding_client_rect(query(&doc, "#c"))
        .expect("rect");
    assert!(
        (rect.x - root_x).abs() < 1e-3,
        "x={} root_x={}",
        rect.x,
        root_x
    );
    assert!((rect.width - 100.0).abs() < 1e-3, "width={}", rect.width);
}
#[test]
fn inline_root_transfers_max_height_to_intrinsic_width() {
    let (doc, engine) = layout_document("<div id='root' style='width:200px'><div id='c' style='width:max-content;max-height:100px;aspect-ratio:1/1'><span style='display:inline-block;width:200px;height:10px'></span></div></div>");
    let rect = engine
        .bounding_client_rect(query(&doc, "#c"))
        .expect("rect");
    assert!((rect.width - 100.0).abs() < 1e-3, "width={}", rect.width);
    assert!((rect.height - 100.0).abs() < 1e-3, "height={}", rect.height);
}
#[test]
fn calc_size_resolves_the_basis_before_adding_the_sum() {
    let spans = "<span style='display:inline-block;width:20px;height:10px'></span><span style='display:inline-block;width:20px;height:10px'></span>";
    let html = format!("<!doctype html><style>body{{margin:0}}</style>\
            <div style='width:100px'><div id=a style='width:fit-content;height:100px'><div id=b style='width:calc-size(fit-content, size + 70px)'>{spans}</div></div></div>\
            <div style='width:100px'><div id=c style='width:calc-size(max-content, size + 70px)'>{spans}</div></div>\
            <div style='width:100px'><div id=d style='width:calc-size(min-content, size + 70px)'>{spans}</div></div>\
            <div style='width:100px'><div id=e style='width:calc-size(auto, size + 70px)'>{spans}</div></div>\
            <div style='width:100px'><div id=f style='width:calc-size(60px, size + 70px)'></div></div>");
    let (doc, engine) = layout_document(&html);
    for (id, want) in [
        ("a", 100.0),
        ("b", 110.0),
        ("c", 110.0),
        ("d", 90.0),
        ("e", 170.0),
        ("f", 130.0),
    ] {
        let rect = engine
            .bounding_client_rect(query(&doc, &format!("#{id}")))
            .expect("rect");
        assert!(
            (rect.width - want).abs() < 1e-2,
            "{id}: width={} want={want}",
            rect.width
        );
    }
}
#[test]
fn reorder_inline_edges_matches_old_algorithm() {
    fn edge(node: Option<NodeId>, start: bool, rtl: bool) -> Edge {
        Edge {
            node_id: node,
            is_ruby: false,
            generated_by: None,
            width: 0.0,
            margin: 0.0,
            opacity: 1.0,
            level: 0,
            break_after: false,
            start,
            rtl,
            offset_x: 0.0,
            offset_y: 0.0,
            border: 0.0,
            clone: false,
            other_width: 0.0,
            ascent: 0.0,
            descent: 0.0,
            extents: BoxExtents::default(),
            base: BaselineShift::default(),
            cut_start: false,
            cut_end: false,
            plain: false,
            stand_in: false,
            counts_up: false,
            has_margin: false,
        }
    }
    fn visual(item: Visual) -> VisualItem {
        VisualItem {
            level: 0,
            width: 1.0,
            extra: 0.0,
            trim_trailing: false,
            item,
        }
    }
    fn push_edge(pool: &mut Vec<Edge>, edge: Edge) -> u32 {
        let index = u32::try_from(pool.len()).unwrap_or(u32::MAX);
        pool.push(edge);
        index
    }
    fn old_range(items: &[Item], pool: &[Edge], idx: usize, edge: Edge) -> (usize, usize) {
        let Some(target) = edge.node_id else {
            return (idx, idx);
        };
        let found = |item: &Item, start: bool| matches!(item, Item::Edge(i) if pool.get(*i as usize).is_some_and(|e| e.start == start && e.node_id == Some(target)));
        if edge.start {
            (
                idx,
                items[idx + 1..]
                    .iter()
                    .position(|item| found(item, false))
                    .map_or(items.len(), |off| idx + 1 + off),
            )
        } else {
            (
                items[..idx]
                    .iter()
                    .rposition(|item| found(item, true))
                    .unwrap_or(0),
                idx,
            )
        }
    }
    fn old_reorder(items: &[Item], pool: &[Edge], visuals: &[VisualItem], order: &mut Vec<usize>) {
        let mut edges: SmallVec<[(usize, usize, usize, usize, usize, bool); 8]> = SmallVec::new();
        for (visual_idx, entry) in visuals.iter().enumerate() {
            let Visual::Edge(item_idx) = entry.item else {
                continue;
            };
            let Some(Item::Edge(index)) = items.get(item_idx).copied() else {
                continue;
            };
            let Some(edge) = pool.get(index as usize) else {
                continue;
            };
            if edge.node_id.is_none() {
                continue;
            }
            let (lo, hi) = old_range(items, pool, item_idx, *edge);
            edges.push((
                hi.saturating_sub(lo),
                item_idx,
                visual_idx,
                lo,
                hi,
                edge.is_line_left(),
            ));
        }
        crate::sort::sort_keyed(&mut edges, &mut |edge| (edge.0, edge.1));
        for (_, item_idx, visual_idx, lo, hi, line_left) in edges {
            let Some((min_pos, max_pos)) = inner_visual_span(items, &[], visuals, order, lo, hi)
            else {
                let partner = if item_idx == lo { hi } else { lo };
                place_empty_span_edge(visuals, order, visual_idx, partner, line_left);
                continue;
            };
            let Some(cur_pos) = order.iter().position(|&v| v == visual_idx) else {
                continue;
            };
            order.remove(cur_pos);
            let target = if line_left {
                if cur_pos < min_pos {
                    min_pos - 1
                } else {
                    min_pos
                }
            } else {
                if cur_pos < max_pos {
                    max_pos
                } else {
                    max_pos + 1
                }
            };
            order.insert(target, visual_idx);
        }
    }
    let mut cases = Vec::new();
    let (mut items, mut pool, mut visuals) = (Vec::new(), Vec::new(), Vec::new());
    for k in 0..24u32 {
        let node = NodeId::from_index(k + 1).unwrap();
        items.push(Item::Edge(push_edge(
            &mut pool,
            edge(Some(node), true, k % 2 == 0),
        )));
        visuals.push(visual(Visual::Edge(items.len() - 1)));
        if k % 3 == 0 {
            items.push(Item::Edge(push_edge(&mut pool, edge(None, true, false))));
            visuals.push(visual(Visual::Atomic(items.len() - 1)));
        }
    }
    for k in (0..24u32).rev() {
        let node = NodeId::from_index(k + 1).unwrap();
        items.push(Item::Edge(push_edge(
            &mut pool,
            edge(Some(node), false, k % 2 == 0),
        )));
        visuals.push(visual(Visual::Edge(items.len() - 1)));
    }
    let order: Vec<usize> = (0..visuals.len()).rev().collect();
    cases.push((items, pool, visuals, order));
    let mut seed = 0x9e3779b97f4a7c15u64;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..12 {
        let n = 40 + (rnd() % 25) as usize;
        let mut pool = vec![edge(None, true, false)];
        let mut items = vec![Item::Edge(0); n];
        let mut content = vec![true; n];
        for _ in 0..30 {
            let node = NodeId::from_index((rnd() % 12 + 1) as u32).unwrap();
            let (a, b) = ((rnd() as usize) % n, (rnd() as usize) % n);
            let (s, e) = if a <= b { (a, b) } else { (b, a) };
            let rtl = rnd() & 1 == 0;
            items[s] = Item::Edge(push_edge(&mut pool, edge(Some(node), true, rtl)));
            items[e] = Item::Edge(push_edge(&mut pool, edge(Some(node), false, rtl)));
            content[s] = false;
            content[e] = false;
        }
        let mut visuals = Vec::new();
        for i in 0..n {
            if content[i] && rnd() % 3 != 0 {
                visuals.push(visual(Visual::Atomic(i)));
            } else if let Item::Edge(index) = items[i] {
                if pool
                    .get(index as usize)
                    .is_some_and(|e| e.node_id.is_some())
                {
                    visuals.push(visual(Visual::Edge(i)));
                }
            }
        }
        let mut order: Vec<usize> = (0..visuals.len()).collect();
        for i in (1..order.len()).rev() {
            let j = (rnd() as usize) % (i + 1);
            order.swap(i, j);
        }
        cases.push((items, pool, visuals, order));
    }
    for (items, pool, visuals, order) in cases {
        let (mut old, mut new) = (order.clone(), order.clone());
        old_reorder(&items, &pool, &visuals, &mut old);
        let mut ranges = Vec::new();
        compute_edge_ranges(&items, &pool, &mut ranges);
        reorder_inline_edges_for_bidi(
            &items,
            &[],
            &pool,
            &visuals,
            &mut new,
            (0, items.len()),
            &ranges,
        );
        assert_eq!(new, old);
    }
}
#[test]
fn reorder_inline_edges_small_matches_large_on_generated_levels() {
    let mut seed = 0x9e3779b97f4a7c15u64;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..32 {
        let n = 24 + (rnd() % 24) as usize;
        let items = vec![Item::Atomic(0); n];
        let mut visuals = Vec::with_capacity(n);
        let mut levels = Vec::with_capacity(n);
        for item_idx in 0..n {
            let level = (rnd() % 4) as u8;
            levels.push(level);
            let item = if rnd() % 3 == 0 {
                Visual::Edge(item_idx)
            } else {
                Visual::Atomic(item_idx)
            };
            visuals.push(VisualItem {
                level,
                width: 1.0,
                extra: 0.0,
                trim_trailing: false,
                item,
            });
        }
        let mut order = Vec::new();
        wave_text::bidi_segment::visual_reorder_levels_into(&levels, &mut order);
        let edge_visuals: Vec<(usize, usize)> = visuals
            .iter()
            .enumerate()
            .filter_map(|(visual, entry)| match entry.item {
                Visual::Edge(item_idx) => Some((visual, item_idx)),
                _ => None,
            })
            .collect();
        let mut edges = Vec::new();
        for _ in 0..edge_visuals.len().min(40).saturating_sub(1) {
            let (visual_idx, item_idx) = edge_visuals[(rnd() as usize) % edge_visuals.len()];
            let (_, partner) = edge_visuals[(rnd() as usize) % edge_visuals.len()];
            let (lo, hi) = if item_idx <= partner {
                (item_idx, partner)
            } else {
                (partner, item_idx)
            };
            edges.push((hi - lo, item_idx, visual_idx, lo, hi, rnd() & 1 == 0));
        }
        let (mut small, mut large) = (order.clone(), order.clone());
        reorder_small(&items, &[], &visuals, &mut small, &edges);
        reorder_large(&items, &[], &visuals, &mut large, (0, n), &edges);
        assert_eq!(small, large);
    }
}
fn evicted_page(
    body: &str,
    width: f32,
    height: f32,
) -> (wave_dom::Document, TextContext, crate::LayoutEngine) {
    let mut doc = wave_dom::Document::from_html(&format!("<!doctype html><html><head><style>body,p{{margin:0}}</style></head><body>{body}</body></html>"));
    doc.set_viewport(wave_dom::Viewport {
        width,
        height,
        hidpi_scale: 1.0,
    });
    doc.resolve_styles();
    let (mut text, mut engine) = (TextContext::new(), crate::LayoutEngine::new());
    engine.set_inline_eviction_enabled(true);
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    (doc, text, engine)
}
fn qnode(doc: &wave_dom::Document, sel: &str) -> NodeId {
    doc.query_selector(doc.root(), sel)
        .expect("selector")
        .expect("node")
}
fn qtext(doc: &wave_dom::Document, node: NodeId) -> NodeId {
    doc.links(node)
        .and_then(|l| l.first_child())
        .expect("text child")
}
fn qrect(doc: &wave_dom::Document, engine: &crate::LayoutEngine, sel: &str) -> PhysicalRect {
    engine.bounding_client_rect(qnode(doc, sel)).expect("rect")
}
/// Shape the evicted text around `node`, as a rect read does before it asks for a place.
fn qshape(
    doc: &wave_dom::Document,
    engine: &mut crate::LayoutEngine,
    text: &mut TextContext,
    node: NodeId,
) {
    let mut current = Some(node);
    while let Some(id) = current {
        let evicted = engine
            .fragments()
            .fragments_for_node(id)
            .first()
            .copied()
            .filter(|&frag| {
                matches!(
                    engine.fragments().get(frag).map(|f| f.payload()),
                    Some(FragmentPayload::EvictedInline { .. })
                )
            });
        if let Some(frag) = evicted {
            engine.ensure_inline_shaped(doc, text, frag);
            return;
        }
        current = doc.links(id).and_then(|links| links.parent);
    }
}
fn qfresh(doc: &wave_dom::Document) -> crate::LayoutEngine {
    let mut fresh = crate::LayoutEngine::new();
    fresh.set_inline_eviction_enabled(false);
    let _ = fresh.layout_document(doc, &mut TextContext::new());
    fresh
}
fn qevicted(engine: &crate::LayoutEngine, sel_node: NodeId) -> bool {
    engine
        .fragments()
        .fragments_for_node(sel_node)
        .first()
        .and_then(|&id| engine.fragments().get(id))
        .is_some_and(|f| matches!(f.payload(), FragmentPayload::EvictedInline { .. }))
}
#[test]
fn evicted_edit_while_ineligible_then_resize() {
    let (mut doc, mut text, mut engine) = evicted_page("<div style='height:200px'></div><p id='p' style='width:150px'>one two three four five six seven eight nine ten</p>", 800.0, 400.0);
    let p = qnode(&doc, "#p");
    let tn = qtext(&doc, p);
    assert!(!qevicted(&engine, p));
    assert!(doc.set_text(tn, "alpha beta gamma delta epsilon zeta eta theta"));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    doc.set_viewport(wave_dom::Viewport {
        width: 160.0,
        height: 60.0,
        hidpi_scale: 1.0,
    });
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    assert!(qevicted(&engine, p));
    let fresh = qfresh(&doc);
    assert_eq!(qrect(&doc, &engine, "#p"), qrect(&doc, &fresh, "#p"));
}
#[test]
fn evicted_offscreen_link_keeps_its_rects() {
    let (doc, mut text, mut engine) = evicted_page(
        "<div style='height:3000px'></div><p id='p'>read <a id='a' href='#'>the link</a> now</p>",
        800.0,
        720.0,
    );
    let p = qnode(&doc, "#p");
    let a = qnode(&doc, "#a");
    assert!(qevicted(&engine, p));
    assert!(
        engine.fragments().fragments_for_node(a).is_empty(),
        "a plain link keeps no stand-in"
    );
    let fresh = qfresh(&doc);
    assert_eq!(qrect(&doc, &engine, "#p"), qrect(&doc, &fresh, "#p"));
    qshape(&doc, &mut engine, &mut text, a);
    assert_eq!(qrect(&doc, &engine, "#a"), qrect(&doc, &fresh, "#a"));
}
#[test]
fn evicted_in_place_text_edit_after_evicted_layout() {
    let (mut doc, mut text, mut engine) = evicted_page("<div style='height:3000px'></div><p id='p' style='width:150px'>word word word word word word word word</p>", 800.0, 720.0);
    let p = qnode(&doc, "#p");
    let tn = qtext(&doc, p);
    assert!(qevicted(&engine, p));
    let frag = engine.fragments().fragments_for_node(p)[0];
    assert!(
        engine
            .fragments()
            .inline_fragments_for_node(tn)
            .any(|id| id == frag),
        "eviction registers the text node"
    );
    assert!(doc.set_text(tn, "new words that wrap over more than one line here"));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let p2 = qnode(&doc, "#p");
    let tn2 = qtext(&doc, p2);
    let frag2 = engine.fragments().fragments_for_node(p2)[0];
    assert!(
        engine
            .fragments()
            .inline_fragments_for_node(tn2)
            .any(|id| id == frag2),
        "edited text node stays registered"
    );
    let fresh = qfresh(&doc);
    assert_eq!(qrect(&doc, &engine, "#p"), qrect(&doc, &fresh, "#p"));
}
#[test]
fn evicted_plain_elements_match_full_layout() {
    let (doc, mut text, mut engine) = evicted_page("<div style='height:3000px'></div><p id='p' style='width:120px'>read <a id='a' href='#'>the link</a> and <code id='c'>code()</code> then <span id='s'>a span</span> end</p>", 800.0, 720.0);
    let p = qnode(&doc, "#p");
    assert!(qevicted(&engine, p));
    for sel in ["#a", "#c", "#s"] {
        let node = qnode(&doc, sel);
        assert!(
            engine.fragments().fragments_for_node(node).is_empty(),
            "{sel} keeps no stand-in"
        );
        let frag = engine.fragments().fragments_for_node(p)[0];
        assert!(
            engine
                .fragments()
                .inline_fragments_for_node(node)
                .any(|id| id == frag),
            "{sel} is registered"
        );
    }
    let fresh = qfresh(&doc);
    for sel in ["#p", "#a", "#c", "#s"] {
        qshape(&doc, &mut engine, &mut text, qnode(&doc, sel));
        assert_eq!(qrect(&doc, &engine, sel), qrect(&doc, &fresh, sel), "{sel}");
    }
}
#[test]
fn evicted_width_resize_keeps_evicted_rects() {
    let (mut doc, mut text, mut engine) = evicted_page(
        "<div style='height:3000px'></div><p id='p'>short single line</p>",
        800.0,
        720.0,
    );
    let p = qnode(&doc, "#p");
    assert!(qevicted(&engine, p));
    for width in [760.0, 800.0] {
        doc.set_viewport(wave_dom::Viewport {
            width,
            height: 720.0,
            hidpi_scale: 1.0,
        });
        doc.resolve_styles();
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
        let p2 = qnode(&doc, "#p");
        assert!(
            qevicted(&engine, p2),
            "width {width} keeps the evicted fragment"
        );
        let fresh = qfresh(&doc);
        assert_eq!(
            qrect(&doc, &engine, "#p"),
            qrect(&doc, &fresh, "#p"),
            "width {width}"
        );
    }
}
#[test]
fn evicted_edit_inside_link_invalidates() {
    let (mut doc, mut text, mut engine) = evicted_page("<div style='height:3000px'></div><p id='p' style='width:150px'>before <a id='a' href='#'>the link</a> after</p>", 800.0, 720.0);
    let p = qnode(&doc, "#p");
    let a = qnode(&doc, "#a");
    let tn = qtext(&doc, a);
    assert!(qevicted(&engine, p));
    assert!(doc.set_text(tn, "a much longer link text that wraps"));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let p2 = qnode(&doc, "#p");
    let a2 = qnode(&doc, "#a");
    assert!(qevicted(&engine, p2));
    let frag = engine.fragments().fragments_for_node(p2)[0];
    assert!(
        engine
            .fragments()
            .inline_fragments_for_node(a2)
            .any(|id| id == frag),
        "edited link stays registered"
    );
    let fresh = qfresh(&doc);
    for sel in ["#p", "#a"] {
        qshape(&doc, &mut engine, &mut text, qnode(&doc, sel));
        assert_eq!(qrect(&doc, &engine, sel), qrect(&doc, &fresh, sel), "{sel}");
    }
}
#[test]
fn evicted_paragraphs_match_full_layout() {
    let (doc, mut text, mut engine) = evicted_page("<div style='height:3000px'></div><p id='center' style='text-align:center'>centered words in a paragraph</p><p id='wide'>ascii then 中文 then more words</p><p id='link'>a <b id='b'>bold</b> word</p>", 800.0, 720.0);
    let fresh = qfresh(&doc);
    let p = qnode(&doc, "#link");
    assert!(qevicted(&engine, p));
    for sel in ["#center", "#wide", "#link"] {
        assert_eq!(qrect(&doc, &engine, sel), qrect(&doc, &fresh, sel), "{sel}");
    }
    qshape(&doc, &mut engine, &mut text, qnode(&doc, "#b"));
    assert_eq!(qrect(&doc, &engine, "#b"), qrect(&doc, &fresh, "#b"), "#b");
}
#[test]
fn evicted_space_all_matches_layout_without_eviction() {
    let (doc, _text, engine) = evicted_page("<div style='height:3000px'></div><p id='p' style='width:120px;text-spacing-trim:space-all'>，，，，，，，，，，，，，，，，，，，，</p>", 800.0, 720.0);
    let p = qnode(&doc, "#p");
    assert!(qevicted(&engine, p));
    let mut fresh = crate::LayoutEngine::new();
    fresh.set_inline_eviction_enabled(false);
    let _ = fresh.layout_document(&doc, &mut TextContext::new());
    assert_eq!(qrect(&doc, &engine, "#p"), qrect(&doc, &fresh, "#p"));
}
#[test]
fn closed_dialog_in_dom_direct_inline_does_not_recurse() {
    let (doc, _t, engine) = evicted_page("<style>.box{width:100px;height:100px}.hidden{content-visibility:hidden}</style><div id='c' class='box hidden'>content<dialog id='d'>dialog<div id='inner'></div></dialog></div>text", 800.0, 600.0);
    assert!(qrect(&doc, &engine, "#c").width >= 100.0);
    let (doc2, _t2, engine2) = evicted_page(
        "<body>\n  <dialog id='target'></dialog>\n</body>",
        800.0,
        600.0,
    );
    let _ = qrect(&doc2, &engine2, "body");
    let (doc3, _t3, engine3) = evicted_page("<dialog id='open' open>shown</dialog>", 800.0, 600.0);
    assert!(qrect(&doc3, &engine3, "#open").height > 0.0);
}
#[test]
fn evicted_mixed_inlines_match_full_layout() {
    let mut body = String::from("<div style='height:3000px'></div>");
    for i in 0..8 {
        body.push_str(&format!("<p id='p{i}' style='width:150px'>plain <a id='a{i}' href='#'>link text wraps over lines</a> <b id='b{i}'><i id='i{i}'>nest</i></b><span id='e{i}'></span><br>tail</p>"));
        body.push_str(&format!("<p id='q{i}' style='width:150px'>code <code id='c{i}' style='padding:2px;background:#eee'>x = y()</code> wraps over more lines here</p>"));
    }
    body.push_str("<p id='pi' style='width:150px'>img <a id='wi' href='#'><img id='m' width='20' height='40'> link</a> tail</p>");
    let (doc, mut text, mut engine) = evicted_page(&body, 800.0, 720.0);
    let fresh = qfresh(&doc);
    let mut sels: Vec<String> = Vec::new();
    let mut paras: Vec<String> = Vec::new();
    for i in 0..8 {
        for prefix in ["p", "a", "b", "i", "e", "q", "c"] {
            sels.push(format!("#{prefix}{i}"));
        }
        paras.push(format!("#p{i}"));
        paras.push(format!("#q{i}"));
    }
    for sel in ["#pi", "#wi", "#m"] {
        sels.push(sel.to_string());
    }
    paras.push("#pi".to_string());
    for sel in &paras {
        let node = qnode(&doc, sel);
        let (a, b) = (
            engine.fragments().fragments_for_node(node)[0],
            fresh.fragments().fragments_for_node(node)[0],
        );
        let (fa, fb) = (
            engine.fragments().get(a).expect("frag"),
            fresh.fragments().get(b).expect("fresh frag"),
        );
        assert_eq!(fa.border_rect.height, fb.border_rect.height, "{sel} height");
        assert_eq!(
            fa.first_baseline(),
            fb.first_baseline(),
            "{sel} first baseline"
        );
        assert_eq!(
            fa.last_baseline(),
            fb.last_baseline(),
            "{sel} last baseline"
        );
        assert_eq!(
            engine.scroll_metrics(node),
            fresh.scroll_metrics(node),
            "{sel} scroll"
        );
    }
    for sel in &sels {
        qshape(&doc, &mut engine, &mut text, qnode(&doc, sel));
        assert_eq!(qrect(&doc, &engine, sel), qrect(&doc, &fresh, sel), "{sel}");
    }
}
#[test]
fn evicted_plain_links_skip_line_rendering() {
    let mut body = String::from("<div style='height:3000px'></div>");
    for i in 0..8 {
        body.push_str(&format!("<p id='p{i}' style='width:150px'><a id='a{i}' href='#'>plain link text that wraps over lines</a> <em>em</em></p>"));
    }
    let mut doc = wave_dom::Document::from_html(&format!("<!doctype html><html><head><style>body,p{{margin:0}}</style></head><body>{body}</body></html>"));
    doc.set_viewport(wave_dom::Viewport {
        width: 800.0,
        height: 720.0,
        hidpi_scale: 1.0,
    });
    doc.resolve_styles();
    let (mut text, mut engine) = (TextContext::new(), crate::LayoutEngine::new());
    engine.set_inline_eviction_enabled(true);
    RENDER_LINE_CALLS.with(|count| count.set(0));
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    assert!(qevicted(&engine, qnode(&doc, "#p7")));
    assert_eq!(RENDER_LINE_CALLS.with(|count| count.get()), 0);
}
fn snap(f: impl Fn() -> String) -> String {
    let run = |on| {
        SHORT_PATHS.with(|v| v.set(on));
        let out = f();
        SHORT_PATHS.with(|v| v.set(true));
        out
    };
    let (on, off) = (run(true), run(false));
    assert_eq!(on, off);
    on
}
fn doc_snapshot(html: &str) -> String {
    snap(|| {
        let mut doc = wave_dom::Document::from_html(html);
        doc.resolve_styles();
        let mut engine = crate::LayoutEngine::new();
        engine.layout_document(&doc, &mut TextContext::new());
        let mut out = String::new();
        for node in doc.query_selector_all(doc.root(), "*").expect("all") {
            out.push_str(&format!("{:?}\n", engine.bounding_client_rect(node)));
            for &id in engine.fragments().fragments_for_node(node) {
                let Some(fragment) = engine.fragments().get(id) else {
                    continue;
                };
                out.push_str(&format!("{:?}\n", fragment.border_rect));
                for line in engine.fragments().lines_for(fragment) {
                    out.push_str(&format!(
                        "{:?} {:?}\n",
                        line,
                        engine.fragments().line_items(line)
                    ));
                }
            }
        }
        format!("{out}{:?}\n", engine.fragments().glyphs())
    })
}
#[test]
fn single_line_fast_path_matches_general_path() {
    let (mut doc, mut engine) = (wave_dom::Document::from_html("<!doctype html><div style='font-size:10px;line-height:12px'><span id='s'>hello</span></div>"), crate::LayoutEngine::new());
    doc.resolve_styles();
    engine.layout_document(&doc, &mut TextContext::new());
    let width = engine
        .bounding_client_rect(query(&doc, "#s"))
        .expect("span")
        .width;
    doc_snapshot(&format!("<!doctype html><div id='r' style='width:{width:?}px;font-size:10px;line-height:12px'>hello</div>"));
    doc_snapshot(&format!("<!doctype html><div id='r' style='width:{:?}px;font-size:10px;line-height:12px'>hello</div>", width - 0.01));
    let style = "font-size:10px;line-height:12px";
    doc_snapshot(&format!("<!doctype html><div id='r' style='width:200px;{style};white-space:pre-wrap'>hello   </div>"));
    for ws in ["pre", "nowrap"] {
        doc_snapshot(&format!(
            "<!doctype html><div id='r' style='width:200px;{style};white-space:{ws}'>one two</div>"
        ));
    }
    doc_snapshot(&format!(
        "<!doctype html><div id='r' style='width:200px;{style};text-indent:20px'>hello</div>"
    ));
    doc_snapshot(&format!("<!doctype html><div id='r' style='width:200px;{style}'>small<span style='font-size:20px;line-height:24px'>BIG</span></div>"));
    doc_snapshot(&format!("<!doctype html><div id='r' style='width:200px;{style}'>a<span style='vertical-align:super'>x</span></div>"));
    doc_snapshot(&format!("<!doctype html><div id='r' style='width:200px;{style}'>a<span style='padding:0 5px'>bc</span>d</div>"));
    doc_snapshot(&format!(
        "<!doctype html><div id='r' style='width:200px;{style}'>ab\u{00AD}cd</div>"
    ));
    doc_snapshot(&format!(
        "<!doctype html><div id='r' style='width:10px;{style}'>ab\u{00AD}cd</div>"
    ));
    doc_snapshot(&format!(
        "<!doctype html><div id='r' dir='rtl' style='width:200px;{style}'>שלום עולם</div>"
    ));
    doc_snapshot(&format!("<!doctype html><div id='r' style='width:100px;{style}'><div style='float:left;width:60px;height:24px'></div>hi</div>"));
    doc_snapshot(&format!(
        "<!doctype html><div id='r' style='width:200px;{style}'>hello<br>world</div>"
    ));
}
#[test]
fn short_paths_are_used_for_short_paragraphs() {
    FAST_PLAN_HITS.with(|c| c.set(0));
    BIDI_SKIP_HITS.with(|c| c.set(0));
    let mut body = String::new();
    for i in 0..8 {
        body.push_str(&format!("<p id='p{i}'><a href='#'>link</a> short text</p>"));
    }
    let _ = doc_snapshot(&format!("<!doctype html><body>{body}</body>"));
    assert!(FAST_PLAN_HITS.with(|c| c.get()) >= 8 && BIDI_SKIP_HITS.with(|c| c.get()) >= 8);
}
#[test]
fn kerning_across_spaces_matches_expected_widths() {
    let bytes = real_font_bytes("Arimo.ttf");
    let mut fonts = wave_text::fonts::FontRegistry::new();
    fonts
        .register_font_bytes(bytes, Some("Arimo"), Vec::new())
        .expect("font");
    let cases = [
        ("A V", 24.90625),
        ("T A", 23.71875),
        ("L T", 22.234375),
        ("Y a", 23.734375),
        ("To A Very Tall AVATAR", 157.703125),
        ("ALPHA BETA GAMMA DELTA", 213.40625),
        ("A ", 14.234375),
        (" A", 14.234375),
    ];
    for (value, expected) in cases {
        for per_word in [false, true] {
            let style = BoxStyle {
                font_size: 16.0,
                line_height: Some(20.0),
                font_families: vec![FontFamilyEntry::Named(std::sync::Arc::from("Arimo"))].into(),
                white_space: WhiteSpaceMode::Pre,
                ..BoxStyle::default()
            };
            let mut tree = BoxTree::new();
            let root_id = root(&mut tree, style.clone());
            if per_word {
                let mut words = value.split(' ');
                aligned_text(
                    &mut tree,
                    root_id,
                    words.next().unwrap_or(""),
                    style.clone(),
                );
                for word in words {
                    text(&mut tree, root_id, " ", style.clone());
                    aligned_text(&mut tree, root_id, word, style.clone());
                }
            } else {
                text(&mut tree, root_id, value, style);
            }
            let mut tx = TextContext::new();
            tx.fonts = fonts.clone();
            let (frags, id) =
                run_with_text(&tree, root_id, 1.0e7, &mut ExclusionSpace::new(), &mut tx);
            let width: f32 = lines(&frags, id).first().map_or(0.0, |line| {
                frags
                    .line_items(line)
                    .iter()
                    .filter_map(|item| match item {
                        LineItem::TextRun { width, .. } => Some(*width),
                        _ => None,
                    })
                    .sum()
            });
            assert!(
                (width - expected).abs() < 0.02,
                "{value} per_word={per_word}: {width} != {expected}"
            );
        }
    }
}

#[test]
fn kerning_across_spaces_is_gated_by_face_and_kerning() {
    for (name, kerns) in [("Arimo.ttf", true), ("NotoSans.ttf", false)] {
        let mut fonts = wave_text::fonts::FontRegistry::new();
        fonts
            .register_font_bytes(real_font_bytes(name), Some("Test"), Vec::new())
            .expect("font");
        for kerning in [true, false] {
            let mut style = BoxStyle {
                font_size: 16.0,
                font_families: vec![FontFamilyEntry::Named(std::sync::Arc::from("Test"))].into(),
                white_space: WhiteSpaceMode::Pre,
                ..BoxStyle::default()
            };
            style.set_font_kerning(kerning);
            let width = |value: &str, per_word: bool| {
                let mut tree = BoxTree::new();
                let root_id = root(&mut tree, style.clone());
                if per_word {
                    for (index, word) in value.split(' ').enumerate() {
                        if index > 0 {
                            text(&mut tree, root_id, " ", style.clone());
                        }
                        aligned_text(&mut tree, root_id, word, style.clone());
                    }
                } else {
                    text(&mut tree, root_id, value, style.clone());
                }
                let mut tx = TextContext::new();
                tx.fonts = fonts.clone();
                let (frags, id) =
                    run_with_text(&tree, root_id, 1.0e7, &mut ExclusionSpace::new(), &mut tx);
                lines(&frags, id).first().map_or(0.0, |line| {
                    frags
                        .line_items(line)
                        .iter()
                        .filter_map(|item| match item {
                            LineItem::TextRun { width, .. } => Some(*width),
                            _ => None,
                        })
                        .sum()
                })
            };
            let (whole, split) = (width("A V", false), width("A V", true));
            assert!(
                (whole - split).abs() < 0.02,
                "{name} kerning={kerning}: {whole} != {split}"
            );
            let parts = width("A", false) + width(" ", false) + width("V", false);
            if kerns && kerning {
                assert!(
                    whole < parts - 0.01,
                    "{name}: expected kerning across space"
                );
            } else {
                assert!(
                    (whole - parts).abs() < 0.02,
                    "{name} kerning={kerning}: {whole} != {parts}"
                );
            }
        }
    }
}

#[test]
fn nested_inline_containing_blocks_carry_to_absolute_descendants() {
    let (doc, engine) = layout_document(
        "<!doctype html><style>body{margin:0}</style><div id='root' style='margin-left:30px;width:200px'>\
         <span id='outer' style='position:relative;left:5px'>a<span id='inner' style='position:relative;left:10px'>b\
         <span style='display:contents'><i id='abs' style='position:absolute;left:0;width:4px;height:4px'></i></span></span></span>\
         <span id='filtered' style='filter:opacity(0.5)'>c<i id='fabs' style='position:absolute;left:0;width:4px;height:4px'></i></span></div>",
    );
    let rect = |id: &str| engine.bounding_client_rect(query(&doc, id)).expect("rect");
    let (outer, inner, abs) = (rect("#outer"), rect("#inner"), rect("#abs"));
    assert!(inner.x > outer.x, "outer={outer:?} inner={inner:?}");
    assert!((abs.x - inner.x).abs() < 0.5, "inner={inner:?} abs={abs:?}");
    let (filtered, fabs) = (rect("#filtered"), rect("#fabs"));
    assert!(
        (fabs.x - filtered.x).abs() < 0.5,
        "filtered={filtered:?} fabs={fabs:?}"
    );
}

#[test]
fn padded_unbreakable_span_beside_float_moves_below_it() {
    let css = "<!doctype html><style>body{margin:0;font:16px monospace}#c{width:100px}#f{float:left;width:60px;height:24px}</style>";
    let text_rects = |body: &str| {
        let (doc, engine) = layout_document(&format!("{css}{body}"));
        let span = query(&doc, "#s");
        let text = doc.links(span).and_then(|l| l.first_child()).expect("text");
        engine.client_rects(text)
    };
    let padded = text_rects(
        "<div id=c><div id=f></div><span id=s style='padding-left:5px'>WIDE</span></div>",
    );
    assert!(!padded.is_empty(), "padded rect");
    assert!(
        padded[0].y >= 24.0 - 1e-3,
        "span stays beside float: {:?}",
        padded[0]
    );
    assert!(
        padded[0].x < 10.0,
        "span starts at the box edge: {:?}",
        padded[0]
    );
    let fits = text_rects("<div id=c><div id=f></div><span id=s>WIDE</span></div>");
    assert!(!fits.is_empty(), "control rect");
    assert!(
        fits[0].y.abs() < 1e-3 && fits[0].x >= 60.0 - 1e-3,
        "control beside float: {:?}",
        fits[0]
    );
    let narrow =
        text_rects("<div id=c><div id=f></div><span id=s style='padding-left:5px'>WI</span></div>");
    assert!(!narrow.is_empty(), "narrow rect");
    assert!(
        narrow[0].y.abs() < 1e-3 && narrow[0].x >= 60.0 - 1e-3,
        "narrow beside float: {:?}",
        narrow[0]
    );
}

#[test]
fn first_line_style_beside_an_outer_float_uses_the_float_band() {
    let css = "<!doctype html><style>body{margin:0}#c{width:200px;font:16px monospace}p{margin:0}p::first-line{font-size:32px}#f{float:left;width:80px;height:100px}</style>";
    let lines = |body: &str| {
        let (doc, engine) = layout_document(&format!("{css}{body}"));
        let p = query(&doc, "#p");
        let id = *engine
            .fragments()
            .fragments_for_node(p)
            .first()
            .expect("p fragment");
        let frag = engine.fragments().get(id).expect("fragment");
        engine
            .fragments()
            .lines_for(frag)
            .iter()
            .map(|line| {
                let runs: Vec<(f32, f32, f32)> = engine
                    .fragments()
                    .line_items(line)
                    .iter()
                    .filter_map(|item| match item {
                        LineItem::TextRun {
                            x,
                            width,
                            font_size_px,
                            ..
                        } => Some((*x, *width, *font_size_px)),
                        _ => None,
                    })
                    .collect();
                (line.rect, runs)
            })
            .collect::<Vec<_>>()
    };
    let with_float =
        lines("<div id=c><div id=f></div><p id=p>aaaa bbbb cccc dddd eeee ffff gggg</p></div>");
    assert!(with_float.len() >= 2, "lines={with_float:?}");
    let width = |line: &(crate::geometry::PhysicalRect, Vec<(f32, f32, f32)>)| {
        line.1.iter().map(|(_, width, _)| *width).sum::<f32>()
    };
    assert!(
        width(&with_float[0]) <= 120.0 + 1.0,
        "first line stays in the float band: {:?}",
        with_float[0]
    );
    assert!(
        with_float[0].1.iter().all(|(x, _, _)| *x >= 80.0 - 1e-3),
        "first line starts beside float: {:?}",
        with_float[0].1
    );
    assert!(
        with_float[0].1.iter().any(|(_, _, size)| *size > 20.0),
        "first line uses the larger font: {:?}",
        with_float[0].1
    );
    assert!(
        with_float[1].1.iter().all(|(_, _, size)| *size < 20.0),
        "second line is not first-line styled: {:?}",
        with_float[1].1
    );
    let alone = lines("<div id=c><p id=p>aaaa bbbb cccc dddd eeee ffff gggg</p></div>");
    assert!(
        width(&alone[0]) > 120.0,
        "no float fits more on the first line: {:?}",
        alone[0]
    );
    assert!(
        alone[0].1.iter().all(|(x, _, _)| *x < 1.0),
        "no float starts at the box: {:?}",
        alone[0].1
    );
    assert!(alone[0].1.iter().any(|(_, _, size)| *size > 20.0));
}

#[test]
fn plaintext_trailing_spaces_take_the_paragraph_base_direction() {
    let css = "<!doctype html><style>body{margin:0;font:16px monospace}#c{width:200px;unicode-bidi:plaintext;text-align:left;white-space:pre}</style>";
    let trailing_x = |dir: &str, content: &str| {
        let (doc, engine, tx) =
            layout_document_with_text(&format!("{css}<div id=c style='{dir}'>{content}</div>"));
        let c = query(&doc, "#c");
        let text = doc.links(c).and_then(|l| l.first_child()).expect("text");
        let len = doc.text(text).expect("text").chars().count();
        let rects = engine.text_rects(&doc, &tx, text, len - 3..len);
        assert!(!rects.is_empty(), "trailing space rect {dir} {content}");
        rects[0].x
    };
    let hebrew = "\u{05D0}\u{05D1}\u{05D2}   ";
    let plaintext_rtl = trailing_x("", hebrew);
    let explicit_rtl = trailing_x("direction:rtl", hebrew);
    let plaintext_ltr = trailing_x("", "abc   ");
    assert!(
        (plaintext_rtl - explicit_rtl).abs() < 0.5,
        "plaintext {plaintext_rtl} explicit {explicit_rtl}"
    );
    assert!(
        plaintext_ltr > plaintext_rtl + 10.0,
        "ltr {plaintext_ltr} rtl {plaintext_rtl}"
    );
}
