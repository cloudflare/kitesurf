use super::*;
use std::sync::Arc;
use crate::geometry::Direction;
use crate::sand_style::counter_styles::CounterStyleRef;
use style::properties::ComputedValues;
use style::values::computed::length_percentage::Unpacked;
use style::values::computed::Margin;
use wave_dom::element::NamespaceId;
use wave_dom::Document;
use markup5ever::LocalName;
use wave_text::bidi_segment::WhiteSpaceMode;
use wave_text::fonts::{FontStyle, GenericFamily};

fn assert_close(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 1e-3,
        "expected {expected}, got {actual}"
    );
}

fn calc_of(value: LengthPctAuto) -> (f32, f32) {
    match value {
        LengthPctAuto::Calc { px, pct } => (px, pct),
        other => panic!("unexpected calc value {other:?}"),
    }
}

thread_local! {
    static TEST_CALCS: CalcStore = CalcStore::default();
}

fn style_for(declarations: &str) -> BoxStyle {
    TEST_CALCS.with(|store| {
        let _calcs = store.enter();
        let mut doc = Document::new();
        let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        let attr = LocalName::from("style");
        doc.set_attr(div, attr, NamespaceId::None, None, declarations);
        doc.append_child(doc.root(), div);
        doc.resolve_styles();
        let computed = doc.computed_style(div).expect("computed style");
        extract_box_style(&computed)
    })
}

#[test]
fn length_pct_and_auto_resolution() {
    assert_close(LengthPct::Px(12.5).resolve(200.0), 12.5);
    assert_close(LengthPct::Percent(0.25).resolve(200.0), 50.0);
    let calc = LengthPct::Calc { px: 10.0, pct: 0.5 };
    assert_close(calc.resolve(200.0), 110.0);
    assert_close(calc.resolve_or_zero(Some(200.0)), 110.0);
    assert_close(calc.resolve_or_zero(None), 0.0);
    assert_close(LengthPct::Px(7.0).resolve_or_zero(None), 7.0);
    assert_eq!(LengthPctAuto::Auto.resolve(Some(100.0)), None);
    assert_eq!(LengthPctAuto::MinContent.resolve(Some(100.0)), None);
    assert_eq!(LengthPctAuto::Px(14.0).resolve(None), Some(14.0));
    assert_eq!(
        LengthPctAuto::Percent(0.5).resolve(Some(200.0)),
        Some(100.0)
    );
    assert_eq!(LengthPctAuto::Percent(0.5).resolve(None), None);
    assert_eq!(
        LengthPctAuto::Calc { px: 5.0, pct: 0.25 }.resolve(Some(80.0)),
        Some(25.0)
    );
    assert!(LengthPctAuto::Auto.is_auto());
    assert!(!LengthPctAuto::Px(0.0).is_auto());
    assert!(!LengthPctAuto::MinContent.is_auto());
}

#[test]
fn extracts_initial_stylo_values() {
    let initial = ComputedValues::initial_values_with_font_override(
        style::properties::style_structs::Font::initial_values(),
    );
    assert_eq!(extract_box_style(&initial), BoxStyle::default());
}

#[test]
fn extracts_parsed_css_properties() {
    let style = style_for(
        "display: flex; position: sticky; top: 10px; right: 5%; left: calc(2px + 10%); \
             float: left; clear: both; box-sizing: border-box; direction: rtl; \
             width: calc(50% - 10px); height: 40px; aspect-ratio: 16 / 9; \
             margin: 1px auto 3px 4px; padding: 1px 2px 3px 4px; border: 5px solid; \
             border-left: 7px none; overflow-x: hidden; overflow-y: auto; z-index: 7; \
             opacity: 0.5; transform: translateX(4px); backdrop-filter: blur(2px); order: 3; \
             flex-direction: column-reverse; flex-wrap: wrap; flex-grow: 2; flex-shrink: 0.5; \
             flex-basis: 30%; align-items: center; align-self: flex-end; \
             align-content: space-between; justify-content: space-around; justify-items: end; \
             justify-self: stretch; row-gap: 6px; column-gap: 8%; \
             grid-template-columns: 100px 1fr minmax(10px, 2fr); grid-auto-flow: column dense; \
             grid-column: 2 / span 3; grid-row: -1 / 4; table-layout: fixed; \
             border-collapse: collapse; border-spacing: 2px 4px; caption-side: bottom; \
             font-size: 20px; line-height: 1.5; text-align: right; white-space: pre-wrap; \
             text-indent: 1.5em; tab-size: 4; letter-spacing: 2px; word-spacing: 3px; \
             break-before: page; break-after: avoid; break-inside: avoid;",
    );
    assert_eq!(
        (style.display, style.position),
        (DisplayMode::Flex, PositionKind::Sticky)
    );
    assert_eq!(style.direction, Direction::Rtl);
    assert_eq!(style.float, FloatSide::Left);
    assert_eq!(style.clear, ClearSide::Both);
    assert_eq!(style.padding(), [1.0, 2.0, 3.0, 4.0].map(LengthPct::Px));
    assert_eq!(style.border, [5.0, 5.0, 5.0, 0.0]);
    assert_eq!(style.inset()[0], LengthPctAuto::Px(10.0));
    let (wpx, wpct) = calc_of(style.width);
    let (lpx, lpct) = calc_of(style.inset()[3]);
    assert!((wpx + 10.0).abs() < 1e-3 && (wpct - 0.5).abs() < 1e-3);
    assert!((lpx - 2.0).abs() < 1e-3 && (lpct - 0.1).abs() < 1e-3);
    assert_close(style.aspect_ratio().unwrap_or(0.0), 16.0 / 9.0);
    assert_eq!((style.z_index(), style.order()), (Some(7), 3));
    assert!(style.has_transform() && style.has_backdrop_filter());
    assert_eq!(style.transform(), Some([1.0, 0.0, 0.0, 1.0, 4.0, 0.0]));
    assert_eq!(
        (style.flex_direction(), style.flex_wrap()),
        (FlexDirection::ColumnReverse, FlexWrap::Wrap)
    );
    assert_close(style.flex_grow(), 2.0);
    assert_eq!(style.flex_basis(), LengthPctAuto::Percent(0.3));
    assert_eq!(style.align_items(), AlignValue::Center);
    assert_eq!(style.align_self(), AlignValue::FlexEnd);
    assert_eq!(style.align_content(), AlignValue::SpaceBetween);
    assert_eq!(style.justify_content(), AlignValue::SpaceAround);
    assert_eq!(style.justify_items(), AlignValue::End);
    assert_eq!(style.justify_self(), AlignValue::Stretch);
    assert_eq!(
        style.grid_template_columns(),
        &GridTrackList::Tracks(
            vec![
                TrackSize::Px(100.0),
                TrackSize::Fr(1.0),
                TrackSize::MinMax(Box::new(TrackSize::Px(10.0)), Box::new(TrackSize::Fr(2.0))),
            ]
            .into()
        )
    );
    assert!(style.grid_auto_flow_column() && style.grid_auto_flow_dense());
    assert_eq!(style.grid_column(), (GridLine::Line(2), GridLine::Span(3)));
    assert_eq!(style.grid_row(), (GridLine::Line(-1), GridLine::Line(4)));
    assert_eq!(style.table_layout(), TableLayoutMode::Fixed);
    assert_eq!(style.border_collapse(), BorderCollapse::Collapse);
    assert_close(style.font_size, 20.0);
    assert_eq!(style.line_height, Some(30.0));
    assert_eq!(style.text_align, TextAlign::Right);
    assert_eq!(style.white_space, WhiteSpaceMode::PreWrap);
    assert_close(style.tab_size(), 4.0);
    assert_eq!(style.break_before(), BreakValue::Page);
    assert!(!style.aspect_ratio_auto());
}

#[test]
fn extracts_aspect_ratio_auto_keyword() {
    let auto = style_for("aspect-ratio: auto 16 / 9");
    assert_close(auto.aspect_ratio().unwrap_or(0.0), 16.0 / 9.0);
    assert!(auto.aspect_ratio_auto());
    let explicit = style_for("aspect-ratio: 16 / 9");
    assert_close(explicit.aspect_ratio().unwrap_or(0.0), 16.0 / 9.0);
    assert!(!explicit.aspect_ratio_auto());
    let bare_auto = style_for("aspect-ratio: auto");
    assert_eq!(bare_auto.aspect_ratio(), None);
    assert!(!bare_auto.aspect_ratio_auto());
}

#[test]
fn extracts_new_typography_and_visibility_properties() {
    let style = style_for(
        "font-family: \"Custom\", monospace; font-weight: 700; font-style: italic; \
             font-stretch: 75%; font-kerning: none; font-variant-ligatures: none; \
             vertical-align: middle; word-break: break-all; overflow-wrap: anywhere; \
             line-break: strict; visibility: hidden; pointer-events: none; \
             list-style-type: circle; list-style-position: inside;",
    );
    assert_eq!(
        &*style.font_families,
        &[
            FontFamilyEntry::Named(Arc::from("Custom")),
            FontFamilyEntry::Generic(GenericFamily::Monospace),
        ]
    );
    assert_eq!(style.generic_family, GenericFamily::Monospace);
    assert_close(style.font_weight, 700.0);
    assert_eq!(style.font_style, FontStyle::Italic);
    assert_close(style.font_stretch(), 75.0);
    assert!(!style.font_kerning());
    assert!(!style.font_ligatures());
    assert_eq!(style.vertical_align, VerticalAlign::Middle);
    assert_eq!(style.word_break, WordBreak::BreakAll);
    assert_eq!(style.overflow_wrap, OverflowWrap::Anywhere);
    assert_eq!(style.line_break, LineBreakStrictnessMode::Strict);
    assert!(style.visibility_hidden());
    assert!(style.pointer_events_none());
    assert_eq!(style.list_style_type(), ListStyleType::Circle);
    assert!(style.list_style_inside());
    assert_eq!(
        style_for("vertical-align: super;").vertical_align,
        VerticalAlign::Super
    );
    assert_eq!(
        style_for("vertical-align: sub;").vertical_align,
        VerticalAlign::Sub
    );
    assert_eq!(
        style_for("vertical-align: 5px;").vertical_align,
        VerticalAlign::Length(5.0)
    );
}

#[test]
fn extracts_stacking_context_and_cb_triggers() {
    let style = style_for(
        "filter: blur(1px); isolation: isolate; mix-blend-mode: multiply; \
             clip-path: inset(0); \
             perspective: 10px; will-change: transform; \
             transform-origin: 25% 75%; content: \"hi\";",
    );
    assert!(style.has_filter());
    assert!(style.has_isolation());
    assert!(style.has_mix_blend_mode());
    assert!(style.has_clip_path());
    assert!(style.has_perspective());
    assert!(style.has_will_change_cb());
    assert!(style.is_abs_cb() && style.is_fixed_cb());
    assert_eq!(style.transform_origin_pct(), [0.25, 0.75]);
    assert_eq!(style.content_text(), Some("hi"));
}

#[test]
fn font_family_order_preserves_generic_before_named() {
    let style = style_for("font-family: monospace, Arial, sans-serif;");
    assert_eq!(
        &*style.font_families,
        &[
            FontFamilyEntry::Generic(GenericFamily::Monospace),
            FontFamilyEntry::Named(Arc::from("Arial")),
            FontFamilyEntry::Generic(GenericFamily::SansSerif),
        ]
    );
    assert_eq!(style.generic_family, GenericFamily::Monospace);
}

#[test]
fn equal_font_families_compare_by_value() {
    let families = || {
        FontFamilies::new(
            vec![FontFamilyEntry::Named(Arc::from("Body"))],
            FontVariantCapsMode::Normal,
            Vec::new(),
        )
    };
    assert_eq!(families(), families());
    let other = FontFamilies::new(
        vec![FontFamilyEntry::Named(Arc::from("Other"))],
        FontVariantCapsMode::Normal,
        Vec::new(),
    );
    assert_ne!(families(), other);
}

#[test]
fn contain_paint_sets_clip_and_containing_block_flags() {
    let paint = style_for("display: block; contain: paint;");
    assert!(paint.clips_paint_contain());
    assert!(paint.has_contain_cb());
    let strict = style_for("display: block; contain: strict;");
    assert!(strict.clips_paint_contain());
    assert!(strict.has_contain_cb());
    let content = style_for("display: block; contain: content;");
    assert!(content.clips_paint_contain());
    assert!(content.has_contain_cb());
    let layout = style_for("display: block; contain: layout;");
    assert!(!layout.clips_paint_contain());
    assert!(layout.has_contain_cb());
    let will_change = style_for("will-change: contain;");
    assert!(will_change.has_contain_cb());
    assert!(!will_change.clips_paint_contain());
}

#[test]
fn will_change_opacity_is_stacking_but_not_fixed_cb() {
    let opacity = style_for("will-change: opacity;");
    assert!(opacity.has_will_change_stacking());
    assert!(!opacity.has_will_change_fixed_cb());
    assert!(!opacity.is_fixed_cb());
    assert!(opacity.creates_stacking_context(false));
    let transform = style_for("will-change: transform;");
    assert!(transform.has_will_change_stacking());
    assert!(transform.has_will_change_fixed_cb());
    assert!(transform.is_fixed_cb());
}

#[test]
fn three_part_clamp_resolves_every_segment() {
    TEST_CALCS.with(|store| {
        let _calcs = store.enter();
        let style = style_for("width: clamp(20px, 10% + 5px, 80px);");
        assert!(style.width.has_percentage());
        for (basis, expected) in [(100.0, 20.0), (400.0, 45.0), (2000.0, 80.0)] {
            assert_close(
                style.width.resolve(Some(basis)).expect("definite"),
                expected,
            );
        }
        assert_eq!(style.width.resolve(None), None);
    });
}

#[test]
fn calc_interning_reuses_equal_expressions_and_stops_at_the_bound() {
    let calc_for = |px: usize| {
        let mut doc = Document::new();
        let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        let css = format!("margin-left: clamp({px}px, 10% + 5px, 9999px)");
        let attr = LocalName::from("style");
        doc.set_attr(div, attr, NamespaceId::None, None, &css);
        doc.append_child(doc.root(), div);
        doc.resolve_styles();
        let computed = doc.computed_style(div).expect("computed style");
        match &computed.get_margin().margin_left {
            Margin::LengthPercentage(lp) => match lp.unpack() {
                Unpacked::Calc(calc) => calc.clone(),
                _ => panic!("expected a calc"),
            },
            _ => panic!("expected a length-percentage"),
        }
    };
    let store = CalcStore::default();
    let _calcs = store.enter();
    for px in 0..MAX_INTERNED_CALCS {
        let index = intern_calc(&calc_for(px + 10), px as f32, 0.0);
        assert_eq!(index, Some(px as u32));
    }
    assert_eq!(intern_calc(&calc_for(10), 0.0, 0.0), Some(0));
    assert_eq!(intern_calc(&calc_for(5), 1.0, 0.0), None);
    assert_eq!(store.tables.borrow().calcs.len(), MAX_INTERNED_CALCS);
}

#[test]
fn a_full_calc_table_in_one_store_does_not_degrade_another() {
    let store_a = CalcStore::default();
    let store_b = CalcStore::default();
    let attr = LocalName::from("style");
    let mut doc_a = Document::new();
    let container = doc_a.create_element(LocalName::from("div"), NamespaceId::Html, None);
    doc_a.append_child(doc_a.root(), container);
    let mut nodes = Vec::new();
    for px in 0..=MAX_INTERNED_CALCS {
        let div = doc_a.create_element(LocalName::from("div"), NamespaceId::Html, None);
        let css = format!("width: clamp({}px, 10% + 5px, 9999px)", px + 10);
        doc_a.set_attr(div, attr.clone(), NamespaceId::None, None, &css);
        doc_a.append_child(container, div);
        nodes.push(div);
    }
    doc_a.resolve_styles();
    {
        let _calcs = store_a.enter();
        for (index, node) in nodes.into_iter().enumerate() {
            let computed = doc_a.computed_style(node).expect("computed style");
            let style = extract_box_style(&computed);
            if index < MAX_INTERNED_CALCS {
                assert!(matches!(style.width, LengthPctAuto::CalcExpr(_)));
            } else {
                assert!(matches!(style.width, LengthPctAuto::Calc { .. }));
            }
        }
        for px in 0..=MAX_INTERNED_CALCS {
            let data = CalcSizeData {
                basis: CalcSizeBasis::Auto,
                size_coeff: 1.0,
                px: px as f32,
                pct: 0.0,
            };
            assert!(intern_calc_size(data).is_some());
        }
        assert_eq!(store_a.tables.borrow().calcs.len(), MAX_INTERNED_CALCS);
        assert_eq!(store_a.tables.borrow().sizes.len(), MAX_INTERNED_CALCS + 1);
        let mut extra = Document::new();
        let div = extra.create_element(LocalName::from("div"), NamespaceId::Html, None);
        extra.set_attr(
            div,
            attr.clone(),
            NamespaceId::None,
            None,
            "width: clamp(5px, 10% + 5px, 9999px)",
        );
        extra.append_child(extra.root(), div);
        extra.resolve_styles();
        let computed = extra.computed_style(div).expect("computed style");
        let style = extract_box_style(&computed);
        assert!(matches!(style.width, LengthPctAuto::Calc { .. }));
    }
    let mut doc_b = Document::new();
    let div = doc_b.create_element(LocalName::from("div"), NamespaceId::Html, None);
    doc_b.set_attr(
        div,
        attr,
        NamespaceId::None,
        None,
        "width: calc-size(auto, size + 70px); height: clamp(20px, 10% + 5px, 80px);",
    );
    doc_b.append_child(doc_b.root(), div);
    doc_b.resolve_styles();
    let computed = doc_b.computed_style(div).expect("computed style");
    {
        let _calcs = store_b.enter();
        let style = extract_box_style(&computed);
        assert!(matches!(style.width, LengthPctAuto::CalcSize { .. }));
        assert_close(
            style
                .width
                .calc_size_basis(0.0, 0.0, 200.0, None)
                .expect("calc-size"),
            270.0,
        );
        assert_close(style.height.resolve(Some(100.0)).expect("definite"), 20.0);
        assert_close(style.height.resolve(Some(400.0)).expect("definite"), 45.0);
        assert_close(style.height.resolve(Some(2000.0)).expect("definite"), 80.0);
        assert_eq!(store_b.tables.borrow().calcs.len(), 1);
        assert_eq!(store_b.tables.borrow().sizes.len(), 1);
    }
}

#[test]
fn pixel_transform_origin_moves_the_fixed_point() {
    let matrix = style_for("transform: scale(2); transform-origin: 10px 20px;")
        .transform()
        .expect("matrix");
    assert_eq!(matrix, [2.0, 0.0, 0.0, 2.0, -10.0, -20.0]);
    let mixed = style_for("transform: scale(2); transform-origin: calc(50% + 10px) 0;");
    assert_eq!(mixed.transform_origin_pct(), [0.5, 0.0]);
    assert_close(mixed.transform().expect("matrix")[4], -10.0);
}

#[test]
fn grid_track_calc_keeps_both_parts() {
    let style = style_for("grid-template-columns: calc(10px + 25%);");
    assert_eq!(
        style.grid_template_columns(),
        &GridTrackList::Tracks(
            vec![TrackSize::Calc {
                px: 10.0,
                pct: 0.25
            }]
            .into()
        )
    );
}

#[test]
fn content_pieces_extract_counters_and_strings() {
    let style = style_for("content: \"a\" counter(item, upper-roman) \"b\";");
    assert_eq!(
        style.content_pieces(),
        &[
            ContentPiece::String("a".to_string()),
            ContentPiece::Counter {
                name: "item".to_string(),
                style: CounterStyleRef::Name("upper-roman".to_owned()),
            },
            ContentPiece::String("b".to_string()),
        ]
    );
}

#[test]
fn extracts_column_height_and_wrap() {
    let style = style_for("column-height: 45px; column-wrap: wrap;");
    assert_eq!(style.column_height(), Some(45.0));
    assert_eq!(style.column_wrap(), ColumnWrap::Wrap);

    let invalid = style_for("column-height: -1px;");
    assert_eq!(invalid.column_height(), None);

    let defaults = style_for("");
    assert_eq!(defaults.column_height(), None);
    assert_eq!(defaults.column_wrap(), ColumnWrap::Auto);
}

#[test]
fn box_style_rare_fields_clone_share_arc() {
    let style = style_for("transform: translateX(2px); content: \"x\";");
    let cloned = style.clone();
    assert!(Arc::ptr_eq(
        style.rare.as_ref().expect("rare"),
        cloned.rare.as_ref().expect("rare")
    ));
    assert!(
        std::mem::size_of::<BoxStyle>() <= 168,
        "BoxStyle size {}",
        std::mem::size_of::<BoxStyle>()
    );
}

#[test]
fn extracts_auto_repeat_grid_tracks() {
    let style = style_for("grid-template-columns: 20px repeat(auto-fill, 30px 40px) 50px;");
    assert_eq!(
        style.grid_template_columns(),
        &GridTrackList::AutoRepeat {
            auto_fit: false,
            before: vec![TrackSize::Px(20.0)].into(),
            repeated: vec![TrackSize::Px(30.0), TrackSize::Px(40.0)].into(),
            after: vec![TrackSize::Px(50.0)].into(),
        }
    );
    let fit = style_for("grid-template-columns: repeat(auto-fit, 10px);");
    assert!(matches!(
        fit.grid_template_columns(),
        GridTrackList::AutoRepeat { auto_fit: true, .. }
    ));
}

#[test]
fn safe_and_unsafe_align_keywords_keep_their_value() {
    let style = style_for(
        "align-items: safe center; justify-content: unsafe center; \
             align-self: safe flex-end;",
    );
    assert_eq!(style.align_items(), AlignValue::Center);
    assert_eq!(style.justify_content(), AlignValue::Center);
    assert_eq!(style.align_self(), AlignValue::FlexEnd);
}

#[test]
fn box_alignment_keywords_keep_distinct_variants() {
    let style = style_for(
        "align-self: self-end; justify-self: left; align-content: last baseline; \
             justify-content: flex-start;",
    );
    assert_eq!(style.align_self(), AlignValue::SelfEnd);
    assert_eq!(style.justify_self(), AlignValue::Left);
    assert_eq!(style.align_content(), AlignValue::LastBaseline);
    assert_eq!(style.justify_content(), AlignValue::FlexStart);
    assert_eq!(std::mem::size_of::<AlignValue>(), 1);
}

#[test]
fn extracts_anchor_functions_and_names() {
    let style = style_for(
        "position: absolute; anchor-name: --a, --b; anchor-scope: --a; \
             position-anchor: --a; position-area: bottom right; \
             justify-self: anchor-center; left: anchor(--a right, 12px); \
             top: anchor(--b 25%); width: anchor-size(--a width); \
             margin-left: anchor-size(--a height, 7px);",
    );
    let anchor = style.anchor_rare().expect("anchor style");
    assert_eq!(
        anchor
            .names
            .iter()
            .map(|n| n.to_string())
            .collect::<Vec<_>>(),
        ["--a", "--b"]
    );
    assert_eq!(
        anchor
            .scope
            .iter()
            .map(|n| n.to_string())
            .collect::<Vec<_>>(),
        ["--a"]
    );
    assert_eq!(anchor.default_anchor.as_deref(), Some("--a"));
    assert_eq!(
        anchor.area,
        Some(AnchorArea {
            inline_track: AreaTrack::End,
            block_track: AreaTrack::End,
        })
    );
    assert!(anchor.justify_anchor_center && !anchor.align_anchor_center);
    let left = anchor.insets[3].as_ref().expect("left anchor()");
    assert_eq!(left.name.as_deref(), Some("--a"));
    assert_eq!(left.kind, AnchorFnKind::Side(AnchorSide::Right));
    assert_eq!(left.fallback, Some(LengthPctAuto::Px(12.0)));
    let top = anchor.insets[0].as_ref().expect("top anchor()");
    assert_eq!(top.kind, AnchorFnKind::Side(AnchorSide::Percent(0.25)));
    assert_eq!(top.fallback, None);
    let width = anchor.sizes[0].as_ref().expect("width anchor-size()");
    assert_eq!(width.kind, AnchorFnKind::Size(AnchorSizeKind::Width));
    let margin = anchor.margins[3].as_ref().expect("margin anchor-size()");
    assert_eq!(margin.kind, AnchorFnKind::Size(AnchorSizeKind::Height));
    assert_eq!(margin.fallback, Some(LengthPctAuto::Px(7.0)));
    // A box with no anchor property allocates nothing.
    assert!(style_for("position: absolute; left: 10px")
        .anchor_rare()
        .is_none());
}

#[test]
fn z_index_only_creates_stacking_context_when_applicable() {
    let static_z = style_for("z-index: 5;");
    assert!(!static_z.creates_stacking_context(false));
    assert!(static_z.creates_stacking_context(true));
    let positioned_z = style_for("position: relative; z-index: 5;");
    assert!(positioned_z.creates_stacking_context(false));
    let sticky = style_for("position: sticky;");
    assert!(sticky.creates_stacking_context(false));
}

#[test]
fn inherited_for_anonymous_resets_non_inherited_properties() {
    let parent = style_for(
        "width: 100px; height: 50px; margin: 10px; padding: 5px; border: 2px solid; \
             opacity: 0.5; z-index: 3; position: relative; display: block; \
             font-size: 21px; line-height: 1.5; font-weight: 700; \
             text-align: center; visibility: hidden; pointer-events: none;",
    );
    let anonymous = BoxStyle::inherited_for_anonymous(&parent, DisplayMode::Block);
    assert_eq!(anonymous.display, DisplayMode::Block);
    assert_eq!(anonymous.width, LengthPctAuto::Auto);
    assert_eq!(anonymous.height, LengthPctAuto::Auto);
    assert_eq!(anonymous.margin, [LengthPctAuto::Px(0.0); 4]);
    assert_eq!(anonymous.padding(), [LengthPct::Px(0.0); 4]);
    assert_eq!(anonymous.border, [0.0; 4]);
    assert_eq!(anonymous.opacity(), 1.0);
    assert_eq!(anonymous.z_index(), None);
    assert_eq!(anonymous.position, PositionKind::Static);
    assert!(!anonymous.has_inline_edges());
    assert_close(anonymous.font_size, 21.0);
    assert_eq!(anonymous.line_height, Some(31.5));
    assert_close(anonymous.font_weight, 700.0);
    assert_eq!(anonymous.text_align, TextAlign::Center);
    assert!(anonymous.visibility_hidden());
    assert!(anonymous.pointer_events_none());
}

#[test]
fn deferred_transforms_compare_and_hash_by_coefficients() {
    let first = style_for("transform: translateX(10%);");
    let same = style_for("transform: translateX(10%);");
    let other = style_for("transform: translateX(20%);");
    assert_eq!(first, same);
    assert_eq!(first.hash64(), same.hash64());
    assert_ne!(first, other);
    assert_ne!(first.hash64(), other.hash64());
}

/// A style and its memo key from one document.
fn style_and_key(declarations: &str) -> (BoxStyle, StyleKey) {
    TEST_CALCS.with(|store| {
        let _calcs = store.enter();
        let mut doc = Document::new();
        let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        let attr = LocalName::from("style");
        doc.set_attr(div, attr, NamespaceId::None, None, declarations);
        doc.append_child(doc.root(), div);
        doc.resolve_styles();
        let computed = doc.computed_style(div).expect("computed style");
        (extract_box_style(&computed), style_key(&computed))
    })
}

#[test]
fn a_style_that_differs_in_one_field_gets_another_key_and_style() {
    let base_declarations = "padding: 1px; opacity: 0.5; min-width: 3px";
    let (base, base_key) = style_and_key(base_declarations);
    for declarations in [
        "padding: 1px; opacity: 0.5; min-width: 4px",
        "padding: 1px; opacity: 0.25; min-width: 3px",
        "padding: 2px; opacity: 0.5; min-width: 3px",
        "padding: 1px; opacity: 0.5; min-width: 3px; border: 2px solid",
        "padding: 1px; opacity: 0.5; min-width: 3px; display: flex",
        "padding: 1px; opacity: 0.5; min-width: 3px; content: 'x'",
        "padding: 1px; opacity: 0.5; min-width: 3px; z-index: 2",
        "padding: 1px; opacity: 0.5; min-width: 3px; font-size: 20px",
        "padding: 1px; opacity: 0.5; min-width: 3px; visibility: hidden",
    ] {
        let (other, other_key) = style_and_key(declarations);
        assert_ne!(base_key, other_key, "{declarations} kept the key");
        assert_ne!(base, other, "{declarations} kept the style");
    }
}

#[test]
fn a_second_extraction_of_one_style_reads_no_fields() {
    TEST_CALCS.with(|store| {
        let _calcs = store.enter();
        let mut doc = Document::new();
        let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        let attr = LocalName::from("style");
        let declarations = "padding: 2px; opacity: 0.5";
        doc.set_attr(div, attr, NamespaceId::None, None, declarations);
        doc.append_child(doc.root(), div);
        doc.resolve_styles();
        let computed = doc.computed_style(div).expect("computed style");
        let first = extract_box_style(&computed);
        let extracted = EXTRACTIONS.with(|count| count.get());
        let again = extract_box_style(&computed);
        assert_eq!(first, again);
        assert_eq!(EXTRACTIONS.with(|count| count.get()), extracted);
    });
}
