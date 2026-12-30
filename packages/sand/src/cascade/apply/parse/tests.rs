use super::*;
use crate::computed::types::MAX_LENGTH_PX;
use crate::computed::Rgba8;
use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
use crate::limits::SandConfig;

fn ctx() -> EvalContext {
    EvalContext::default()
}

fn limits() -> StyleLimits {
    StyleLimits::default()
}

fn resolve_styles(dom: &TestDom, sheets: &[&str]) -> crate::cascade::DocumentStyles {
    let media = DefaultMediaEnv::default();
    let config = SandConfig::default();
    crate::cascade::resolve_document(dom, &media, &DefaultFontMetrics, &config, sheets)
}

#[test]
fn font_family_names_serialize_as_identifiers_or_strings() {
    for (input, expected) in [
        ("a  b", "a b"),
        ("inherit x", "inherit x"),
        ("\"a  b\"", "\"a  b\""),
        ("\"serif serif\"", "\"serif serif\""),
        ("a\\,b", "\"a,b\""),
        ("\\31 a", "\"1a\""),
        ("\"Foo Bar\"", "Foo Bar"),
        ("\"Arial\"", "Arial"),
        ("\"serif\"", "\"serif\""),
        ("--foo", "\"--foo\""),
        ("math", "math"),
        ("\"math\"", "math"),
        ("emoji monospace", "emoji monospace"),
        ("foo serif", "foo serif"),
        ("-webkit-foo", "-webkit-foo"),
    ] {
        let (names, _, _) = parse_font_family(input).expect(input);
        assert_eq!(names, [expected], "{input}");
    }
    for input in [
        "inherit",
        "1a",
        "a 1b",
        "a\\,b 1",
        "cursive normal",
        "math normal",
        "serif ui-rounded",
        "sans-serif ui-monospace",
        "system-ui ui-serif",
    ] {
        assert!(parse_font_family(input).is_none(), "{input}");
    }
    assert!(!is_valid_counter_ident("revert-rule"));
    assert!(!is_valid_counter_ident("revert"));
    assert!(is_valid_counter_ident("counter"));
}

#[test]
fn font_family_preserves_escaped_and_inner_quotes() {
    let (names, _, _) = parse_font_family("\"foo\\\"\"").unwrap();
    assert_eq!(names, vec!["\"foo\\\"\""]);
    let (names, _, _) = parse_font_family("\"'Arial'\"").unwrap();
    assert_eq!(names, vec!["\"'Arial'\""]);
    let (names, _, _) = parse_font_family("\"Arial\"").unwrap();
    assert_eq!(names, vec!["Arial"]);
}

#[test]
fn container_names_are_custom_identifiers_and_match_queries() {
    assert_eq!(parse_container_name("1px"), None);
    assert_eq!(parse_container_name("\\none"), Some(Vec::new()));
    assert_eq!(
        parse_container_name("\\61  b"),
        Some(vec!["a".to_owned(), "b".to_owned()])
    );
    assert_eq!(parse_container_name("\\31 a"), Some(vec!["1a".to_owned()]));
    assert_eq!(parse_container_name("a\\ b"), Some(vec!["a b".to_owned()]));
    assert_eq!(
        parse_container_name("a\\\0"),
        Some(vec!["a\u{FFFD}".to_owned()])
    );
    let mut dom = TestDom::new();
    let root = dom.root();
    let outer = dom.create_element("div");
    dom.set_attr(outer, "class", "outer");
    let inner = dom.create_element("div");
    dom.set_attr(inner, "class", "inner");
    let b = dom.create_element("b");
    dom.append_child(root, outer);
    dom.append_child(outer, inner);
    dom.append_child(inner, b);
    dom.set_container_size(outer, (800.0, 0.0));
    for (name, query) in [("\\61 b", "ab"), ("ab", "\\61 b"), ("a\\ b", "a\\ b")] {
        let sheet = format!(
            ".outer {{ container-type: inline-size; container-name: {name}; }} \
                 @container {query} (width > 700px) {{ .inner b {{ display: flex; }} }}"
        );
        let styles = resolve_styles(&dom, &[&sheet]);
        let style = styles.pool.get(styles.style_for(b.as_usize()));
        assert_eq!(style.display, DisplayMode::Flex, "{name} / {query}");
    }
}

#[test]
fn text_orientation_aliases_sideways_right() {
    assert_eq!(
        parse_text_orientation("sideways-right"),
        Some(TextOrientation::Sideways)
    );
    assert_eq!(
        parse_text_orientation("SIDEWAYS-RIGHT"),
        Some(TextOrientation::Sideways)
    );
    assert_eq!(
        parse_text_orientation("sideways"),
        Some(TextOrientation::Sideways)
    );
    assert_eq!(
        parse_text_orientation("upright"),
        Some(TextOrientation::Upright)
    );
    assert_eq!(parse_text_orientation("sideways-left"), None);
    assert_eq!(parse_font_size("math", 20.0, &ctx(), &limits()), Some(20.0));
    assert_eq!(parse_font_size("math", 16.0, &ctx(), &limits()), Some(16.0));
    assert_eq!(parse_font_size("math 10px", 16.0, &ctx(), &limits()), None);
}

#[test]
fn writing_mode_accepts_legacy_and_webkit_rejects_sideways() {
    assert_eq!(parse_writing_mode("lr-tb"), Some(WritingMode::HorizontalTb));
    assert_eq!(parse_writing_mode("rl-tb"), Some(WritingMode::HorizontalTb));
    assert_eq!(parse_writing_mode("lr"), Some(WritingMode::HorizontalTb));
    assert_eq!(parse_writing_mode("tb-rl"), Some(WritingMode::VerticalRl));
    assert_eq!(parse_writing_mode("tb"), Some(WritingMode::VerticalRl));
    assert_eq!(parse_writing_mode("tb-lr"), None);
    assert_eq!(
        parse_writing_mode("sideways-rl"),
        Some(WritingMode::SidewaysRl)
    );
    assert_eq!(
        parse_webkit_writing_mode("vertical-rl"),
        Some(WritingMode::VerticalRl)
    );
    assert_eq!(parse_webkit_writing_mode("sideways-rl"), None);
    assert_eq!(parse_webkit_writing_mode("lr-tb"), None);
    let kinds = [
        ("-webkit-writing-mode", ALIAS_WEBKIT_WRITING_MODE),
        ("-webkit-background-clip", ALIAS_WEBKIT_BACKGROUND_CLIP),
        ("-webkit-background-origin", ALIAS_WEBKIT_BACKGROUND_ORIGIN),
        ("-webkit-background-size", ALIAS_WEBKIT_BACKGROUND_SIZE),
        ("-webkit-mask-composite", ALIAS_WEBKIT_MASK_COMPOSITE),
        ("-webkit-mask-clip", ALIAS_WEBKIT_MASK_CLIP),
        ("-webkit-mask-origin", ALIAS_WEBKIT_MASK_ORIGIN),
        ("-webkit-line-break", ALIAS_WEBKIT_LINE_BREAK),
    ];
    let mut seen = std::collections::HashSet::from([ALIAS_NONE, ALIAS_PATH_ATTR]);
    for (name, kind) in kinds {
        assert_eq!(alias_kind(name), kind, "{name}");
        assert!(seen.insert(kind), "{name} shares its number");
    }
    assert_eq!(
        parse_webkit_line_break("after-white-space"),
        Some(LineBreakMode::AfterWhiteSpace)
    );
    assert_eq!(
        parse_webkit_line_break("strict"),
        Some(LineBreakMode::Strict)
    );
    assert_eq!(parse_webkit_line_break("anywhere"), None);
}

#[test]
fn container_type_accepts_scroll_state_and_rejects_conflicts() {
    assert_eq!(parse_container_type("normal"), Some(0));
    assert_eq!(parse_container_type("size"), Some(2));
    assert_eq!(parse_container_type("inline-size"), Some(1));
    assert_eq!(parse_container_type("scroll-state"), Some(4));
    assert_eq!(parse_container_type("size scroll-state"), Some(6));
    assert_eq!(parse_container_type("scroll-state size"), Some(6));
    assert_eq!(parse_container_type("inline-size scroll-state"), Some(5));
    assert_eq!(parse_container_type("scroll-state inline-size"), Some(5));
    assert_eq!(parse_container_type("size inline-size"), None);
    assert_eq!(parse_container_type("scroll-state scroll-state"), None);
    assert_eq!(parse_container_type("normal size"), None);
    assert_eq!(parse_container_type(""), None);
}

#[test]
fn font_family_and_container_name_lists_keep_names_above_the_old_cap() {
    let count = 1025;
    let over = vec!["a"; count].join(",");
    let (families, _, _) = parse_font_family(&over).expect("many families");
    assert_eq!(families.len(), count);
    let names_over = vec!["a"; count].join(" ");
    let names = parse_container_name(&names_over).expect("many names");
    assert_eq!(names.len(), count);
}

#[test]
fn font_weight_math_and_plain_range() {
    // WPT css-fonts/parsing/font-weight-computed.html and -invalid.html.
    let c = ctx();
    let l = limits();
    assert_eq!(
        parse_font_weight_ctx("calc(sign(1rem - 1px) * 10)", 400.0, &c, &l),
        Some(10.0)
    );
    assert_eq!(
        parse_font_weight_ctx("calc(-100)", 400.0, &c, &l),
        Some(1.0)
    );
    assert_eq!(
        parse_font_weight_ctx("calc(600 + 700)", 400.0, &c, &l),
        Some(1000.0)
    );
    assert_eq!(parse_font_weight_ctx("0", 400.0, &c, &l), None);
    assert_eq!(parse_font_weight_ctx("1623", 400.0, &c, &l), None);
}

#[test]
fn line_height_stays_finite() {
    let (c, l) = (ctx(), limits());
    let finite = |v: &str| {
        matches!(
            parse_line_height(v, 1000.0, &c, &l),
            Some(LineHeightValue::Px(px)) if px.is_finite()
        )
    };
    assert!(finite("1e37%") && finite("1e38%"));
    assert_eq!(
        parse_line_height("150%", 10.0, &c, &l),
        Some(LineHeightValue::Px(15.0))
    );
    assert_eq!(
        parse_line_height("min(200%, 40px)", 16.0, &c, &l),
        Some(LineHeightValue::Px(32.0))
    );
    assert_eq!(
        parse_line_height("calc(1px + 5%)", 16.0, &c, &l),
        Some(LineHeightValue::Px(1.796875))
    );
    assert_eq!(
        parse_line_height("calc(10px - 5%)", 16.0, &c, &l),
        Some(LineHeightValue::Px(9.1875))
    );
    assert_eq!(
        parse_line_height("5%", 16.0, &c, &l),
        Some(LineHeightValue::Px(0.8))
    );
    let size = parse_font_size("clamp(12px, 80%, 20px)", 16.0, &c, &l).unwrap();
    assert!((size - 12.8).abs() < 1e-3, "{size}");
    assert_eq!(
        parse_line_height("1e40", 1000.0, &c, &l),
        Some(LineHeightValue::Number(f32::MAX))
    );
    assert_eq!(parse_number("1e40", &c, &l), Some(f32::MAX));
    assert_eq!(parse_number("-1e40", &c, &l), Some(f32::MIN));
}

#[test]
fn line_height_math_clamps_negative_results() {
    // WPT css-inline/parsing/line-height-computed.html.
    let c = EvalContext {
        container_width: 100.0,
        ..ctx()
    };
    let l = limits();
    assert_eq!(
        parse_line_height("calc(10px - 0.5em)", 40.0, &c, &l),
        Some(LineHeightValue::Px(0.0))
    );
    assert_eq!(
        parse_line_height("calc(10 + (sign(2cqw - 10px) * 5))", 40.0, &c, &l),
        Some(LineHeightValue::Number(5.0))
    );
    assert_eq!(
        parse_line_height("calc(10% + (sign(2cqw - 10px) * 5%))", 40.0, &c, &l),
        Some(LineHeightValue::Px(2.0))
    );
}

#[test]
fn integer_math_rounds_like_stylo() {
    // WPT css-multicol/parsing/column-count-computed.html and clamp-integer-computed.html.
    let c = ctx();
    let l = limits();
    assert_eq!(parse_integer("calc(1 + 234)", &c, &l), Some(235));
    assert_eq!(parse_integer("clamp(none, 30, 33)", &c, &l), Some(30));
    assert_eq!(parse_integer("calc(1.5)", &c, &l), Some(2));
    assert_eq!(parse_integer("calc(-1.5)", &c, &l), Some(-1));
    assert_eq!(parse_integer("1.", &c, &l), None);
    assert_eq!(parse_integer("9999999999", &c, &l), Some(i32::MAX));
    assert_eq!(parse_integer("-9999999999", &c, &l), Some(i32::MIN));
    assert_eq!(parse_integer("calc(1e20)", &c, &l), Some(i32::MAX));
    for bad in ["1.5", "1e3", "5px"] {
        assert_eq!(parse_integer(bad, &c, &l), None, "{bad}");
    }
}

#[test]
fn line_clamp_clamps_math_and_refuses_zero_literals() {
    let (c, l) = (ctx(), limits());
    assert_eq!(parse_line_clamp("calc(1 - 2)", &c, &l), Some(1));
    assert_eq!(parse_line_clamp("3", &c, &l), Some(3));
    assert_eq!(parse_line_clamp("0", &c, &l), None);
    assert_eq!(parse_line_clamp("-1", &c, &l), None);
}

#[test]
fn aspect_ratio_math_and_length_clamp() {
    let c = ctx();
    let l = limits();
    // WPT css-sizing/aspect-ratio/sign-function-aspect-ratio.html expects 1 / 1.
    assert_eq!(
        parse_aspect_ratio("sign(1rem - 1px) / sign(1rem - 1px)", &c, &l),
        Some(AspectRatio {
            auto: false,
            ratio: Some((1.0, 1.0))
        })
    );
    assert_eq!(
        parse_aspect_ratio("0 auto", &c, &l),
        Some(AspectRatio {
            auto: true,
            ratio: Some((0.0, 1.0))
        })
    );
    let mut pool = StylePool::new();
    assert_eq!(
        parse_length_pct("calc(10% - 20%)", &c, &l, &mut pool, PropertyId::Width),
        Some(LengthPct::Pct(0.0))
    );
    assert_eq!(
        parse_length_pct("calc(NaN * 1px)", &c, &l, &mut pool, PropertyId::Width),
        Some(LengthPct::Px(0.0))
    );
}

#[test]
fn compat_keywords_accept_and_reject() {
    let c = ctx();
    let l = limits();
    assert_eq!(parse_overflow("overlay"), Some(OverflowMode::Auto));
    assert_eq!(parse_overflow("visible"), Some(OverflowMode::Visible));
    assert_eq!(parse_overflow("bogus"), None);
    assert_eq!(
        font_size_keyword("-webkit-xxx-large"),
        font_size_keyword("xxx-large")
    );
    assert_eq!(parse_aspect_ratio("auto 16 / 9 auto", &c, &l), None);
    assert_eq!(
        parse_aspect_ratio("auto 16 / 9", &c, &l).map(|ratio| ratio.auto),
        Some(true)
    );
    assert_eq!(
        parse_align_for(PropertyId::AlignContent, "last-baseline"),
        None
    );
    assert_eq!(
        parse_align_for(PropertyId::AlignContent, "last baseline"),
        Some(AlignValue::LastBaseline)
    );
    assert_eq!(parse_justify_items("safe normal"), None);
    assert_eq!(parse_justify_items("unsafe stretch"), None);
    assert_eq!(
        parse_justify_items("safe center"),
        Some(AlignValue::SafeCenter)
    );
    assert_eq!(
        parse_justify_items("safe flow-start"),
        Some(AlignValue::SafeFlexStart)
    );
    assert_eq!(
        parse_align_for(PropertyId::JustifyContent, "unsafe end"),
        Some(AlignValue::UnsafeEnd)
    );
    assert_eq!(
        parse_align_for(PropertyId::AlignItems, "safe self-start"),
        Some(AlignValue::SafeSelfStart)
    );
    assert_eq!(
        parse_align_for(PropertyId::JustifyItems, "unsafe right"),
        Some(AlignValue::UnsafeRight)
    );
    assert_eq!(
        parse_align_for(PropertyId::AlignSelf, "safe center"),
        Some(AlignValue::SafeCenter)
    );
    assert_eq!(
        parse_align_for(PropertyId::JustifySelf, "unsafe left"),
        Some(AlignValue::UnsafeLeft)
    );
    assert_eq!(
        parse_align_for(PropertyId::AlignContent, "unsafe flex-start"),
        Some(AlignValue::UnsafeFlexStart)
    );
    assert_eq!(
        parse_align_for(PropertyId::AlignContent, "flow-end"),
        Some(AlignValue::FlexEnd)
    );
    assert_eq!(
        parse_align_compile(PropertyId::AlignContent, "flow-start"),
        Some(AlignValue::FlexStart)
    );
    for (prop, value) in [
        (PropertyId::JustifyItems, "space-between"),
        (PropertyId::JustifyItems, "space-around"),
        (PropertyId::JustifyItems, "space-evenly"),
        (PropertyId::JustifySelf, "space-between"),
        (PropertyId::JustifySelf, "space-around"),
        (PropertyId::JustifySelf, "space-evenly"),
    ] {
        assert_eq!(parse_align_compile(prop, value), None, "{value}");
        assert_eq!(parse_align_for(prop, value), None, "{value}");
    }
    assert_eq!(
        parse_align_compile(PropertyId::AlignContent, "flex-start"),
        Some(AlignValue::FlexStart)
    );
    assert_eq!(AlignValue::FlexStart.as_str(), "flow-start");
    assert_eq!(parse_text_align("-moz-center"), None);
    assert_eq!(
        parse_text_align("-webkit-center"),
        Some(TextAlign::WebkitCenter)
    );
    assert_eq!(
        parse_text_align("-webkit-left"),
        Some(TextAlign::WebkitLeft)
    );
    assert_eq!(
        parse_text_align("-webkit-right"),
        Some(TextAlign::WebkitRight)
    );
    assert_eq!(
        parse_text_align_keyword("-webkit-center"),
        Some(TextAlign::WebkitCenter)
    );
    assert_eq!(parse_text_align("match-parent"), None);
    assert_eq!(parse_text_align("justify-all"), None);
    assert_eq!(parse_text_align("-webkit-auto"), Some(TextAlign::Start));
    assert!(is_match_parent("-webkit-match-parent"));
    assert!(!is_match_parent("match-parent"));
    let mut pool = StylePool::new();
    assert_eq!(
        parse_length_pct(
            "-webkit-calc(100px - 10px)",
            &c,
            &l,
            &mut pool,
            PropertyId::Width
        ),
        Some(LengthPct::Px(90.0))
    );
    for (prop, value, expected) in [
        (
            PropertyId::Width,
            "-webkit-fill-available",
            LengthPctAuto::Stretch,
        ),
        (
            PropertyId::MinWidth,
            "-webkit-max-content",
            LengthPctAuto::MaxContent,
        ),
        (
            PropertyId::Height,
            "-webkit-min-content",
            LengthPctAuto::MinContent,
        ),
        (
            PropertyId::MaxHeight,
            "-webkit-fit-content",
            LengthPctAuto::FitContent,
        ),
    ] {
        assert_eq!(
            parse_length_pct_auto(value, &c, &l, &mut pool, prop),
            Some(expected),
            "{value}"
        );
    }
    assert_eq!(
        parse_length_pct_auto(
            "-webkit-fill-available",
            &c,
            &l,
            &mut pool,
            PropertyId::FlexBasis
        ),
        None
    );
}

#[test]
fn font_style_tab_gap_radius_and_align_types() {
    let c = EvalContext {
        font_size: 40.0,
        container_width: 100.0,
        ..ctx()
    };
    let l = limits();
    // WPT css-fonts/parsing/font-style-computed.html expects oblique 9deg and normal.
    let fs = parse_font_style_ctx("oblique 10grad", &c, &l).unwrap();
    assert_eq!((fs.as_str(), fs.degrees()), ("oblique", 9.0));
    assert_eq!(
        parse_font_style_ctx("oblique calc(10deg - 10deg)", &c, &l),
        Some(FontStyle::Normal)
    );
    assert_eq!(parse_font_style_ctx("oblique 100deg", &c, &l), None);
    // WPT css-text/parsing/tab-size-computed.html expects 30px and 5.
    assert_eq!(
        parse_tab_size("calc(10px + 0.5em)", &c, &l),
        Some(TabSize::Length(30.0))
    );
    assert_eq!(
        parse_tab_size("calc(10 + (sign(2cqw - 10px) * 5))", &c, &l),
        Some(TabSize::Number(5.0))
    );
    // WPT css-align/parsing/gap-valid.html expects normal.
    let mut pool = StylePool::new();
    assert_eq!(
        parse_gap("normal", &c, &l, &mut pool, PropertyId::RowGap),
        Some(GapValue::Normal)
    );
    assert_eq!(
        parse_corner_radius(
            "40px 0px",
            &c,
            &l,
            &mut pool,
            PropertyId::BorderTopLeftRadius
        ),
        Some(CornerRadius {
            x: LengthPct::Px(40.0),
            y: LengthPct::Px(0.0)
        })
    );
    assert_eq!(
        parse_justify_items("legacy left"),
        Some(AlignValue::LegacyLeft)
    );
    assert_eq!(parse_justify_items("auto"), None);
    assert_eq!(parse_flex_wrap("wrap balance"), Some(FlexWrap::Balance));
    assert_eq!(
        parse_flex_wrap("balance wrap-reverse"),
        Some(FlexWrap::WrapReverseBalance)
    );
    assert_eq!(parse_outline_style("auto"), Some(OutlineStyle::Auto));
}

#[test]
fn anchor_functions_gate_by_property() {
    let c = ctx();
    let l = limits();
    let mut pool = StylePool::new();
    // WPT css-anchor-position/anchor-parse-invalid.html: inset only.
    assert!(parse_length_pct("anchor(--foo top)", &c, &l, &mut pool, PropertyId::Top).is_some());
    assert!(parse_length_pct(
        "anchor(--foo top)",
        &c,
        &l,
        &mut pool,
        PropertyId::MarginTop
    )
    .is_none());
    assert!(parse_length_pct("anchor(--foo top)", &c, &l, &mut pool, PropertyId::Width).is_none());
    assert!(
        parse_length_pct("anchor(--foo top)", &c, &l, &mut pool, PropertyId::FontSize).is_none()
    );
    // WPT css-anchor-position/anchor-size-parse-invalid.html: not font-size.
    assert!(parse_length_pct(
        "anchor-size(--foo width)",
        &c,
        &l,
        &mut pool,
        PropertyId::FontSize
    )
    .is_none());
    assert!(parse_length_pct(
        "anchor-size(--foo width)",
        &c,
        &l,
        &mut pool,
        PropertyId::PaddingLeft
    )
    .is_none());
    assert!(parse_length_pct(
        "anchor-size(--foo width)",
        &c,
        &l,
        &mut pool,
        PropertyId::Width
    )
    .is_some());
    assert!(parse_length_pct(
        "anchor-size(--foo width)",
        &c,
        &l,
        &mut pool,
        PropertyId::MarginLeft
    )
    .is_some());
    assert!(parse_length_pct(
        "anchor-size(--foo width)",
        &c,
        &l,
        &mut pool,
        PropertyId::Left
    )
    .is_some());
    assert!(parse_length_pct(
        "calc(anchor-size(--foo width) + 10%)",
        &c,
        &l,
        &mut pool,
        PropertyId::Width
    )
    .is_some());
    assert!(parse_length_pct(
        "calc(anchor(--foo left) + 10px)",
        &c,
        &l,
        &mut pool,
        PropertyId::Left
    )
    .is_some());
    assert!(parse_length_pct(
        "calc(anchor(--foo left) + 10px)",
        &c,
        &l,
        &mut pool,
        PropertyId::Width
    )
    .is_none());
}

#[test]
fn content_parses_typed_items_and_serializes() {
    let c = ctx();
    let l = limits();
    let mut pool = StylePool::new();
    let parse = |value: &str, pool: &mut StylePool| parse_content(value, &c, &l, pool);
    let Content::Items { items, alt } = parse("\"a\" counter(x) \"b\"", &mut pool).unwrap() else {
        panic!("expected items");
    };
    assert_eq!(items.len(), 3);
    assert_eq!(items[0], ContentItem::Text("a".to_owned()));
    assert_eq!(
        items[1],
        ContentItem::Counter {
            name: "x".to_owned(),
            style: "decimal".to_owned(),
        }
    );
    assert_eq!(items[2], ContentItem::Text("b".to_owned()));
    assert!(alt.is_empty());
    let Content::Items { items, .. } = parse("counters(x, \".\", upper-roman)", &mut pool).unwrap()
    else {
        panic!("expected counters");
    };
    assert_eq!(
        items,
        [ContentItem::Counters {
            name: "x".to_owned(),
            separator: ".".to_owned(),
            style: "upper-roman".to_owned(),
        }]
    );
    assert_eq!(parse("none", &mut pool), Some(Content::None));
    assert_eq!(parse("normal", &mut pool), Some(Content::Normal));
    let Content::Items { alt, .. } = parse("\"x\" / \"alt\"", &mut pool).unwrap() else {
        panic!("expected alt");
    };
    assert_eq!(alt, ["alt".to_owned()]);
    let Content::Items { items, .. } = parse("open-quote", &mut pool).unwrap() else {
        panic!("expected quote");
    };
    assert_eq!(items, [ContentItem::OpenQuote]);
    let Content::Items { items, .. } = parse("'a\\'b'", &mut pool).unwrap() else {
        panic!("expected escaped text");
    };
    assert_eq!(items, [ContentItem::Text("a'b".to_owned())]);
    assert_eq!(
        Content::Items {
            items,
            alt: Vec::new()
        }
        .to_css(),
        "\"a'b\""
    );
    for (input, expected) in [
        ("''", "\"\""),
        ("'a\"b'", "\"a\\\"b\""),
        ("\"a\\\\b\"", "\"a\\\\b\""),
        ("'\\201C'", "\"\u{201c}\""),
        ("'\\a'", "\"\\a \""),
        (
            "'a' counter(x) url(a.png)",
            "\"a\" counter(x) url(\"a.png\")",
        ),
        (
            "linear-gradient(red, blue)",
            "linear-gradient(rgb(255, 0, 0), rgb(0, 0, 255))",
        ),
        ("url(a.png)", "url(\"a.png\")"),
        ("'a' / 'alt'", "\"a\" / \"alt\""),
        ("counter(name, decimal)", "counter(name)"),
        (
            "counter(name, symbols(symbolic \"a\"))",
            "counter(name, symbols(\"a\"))",
        ),
        ("counters(name, \".\", DECIMAL)", "counters(name, \".\")"),
        ("counter(name, lower-roman)", "counter(name, lower-roman)"),
        (
            "open-quote close-quote no-open-quote no-close-quote",
            "open-quote close-quote no-open-quote no-close-quote",
        ),
    ] {
        let content = parse(input, &mut pool).unwrap_or_else(|| panic!("{input}"));
        assert_eq!(content.to_css(), expected, "{input}");
    }
}

#[test]
fn color_scheme_keeps_identifiers_in_order() {
    let names = |v: &str| parse_color_scheme(v).map(|c| c.names.join(" "));
    assert_eq!(names("normal").as_deref(), Some(""));
    assert_eq!(names("only light").as_deref(), Some("light only"));
    assert_eq!(names("only dark light").as_deref(), Some("dark light only"));
    assert_eq!(names("Bar none").as_deref(), Some("Bar none"));
    assert_eq!(names("dark dark").as_deref(), Some("dark dark"));
    assert_eq!(names("Light").as_deref(), Some("light"));
    assert!(parse_color_scheme("only").is_none());
    assert!(parse_color_scheme("light only dark").is_none());
    assert!(parse_color_scheme("normal dark").is_none());
    assert!(parse_color_scheme("1px").is_none());
    assert!(parse_color_scheme("default").is_none());
    assert!(parse_color_scheme("inherit").is_none());
}
#[test]
fn comments_and_shared_scanners_in_value_parsers() {
    let mut pool = StylePool::new();
    let c = ctx();
    let l = limits();
    assert_eq!(
        parse_display("inline/**/flow-root"),
        Some((DisplayMode::InlineBlock, false))
    );
    assert_eq!(parse_display("math"), Some((DisplayMode::Inline, false)));
    assert_eq!(
        parse_display("inline math"),
        Some((DisplayMode::Inline, false))
    );
    assert_eq!(
        parse_display("block math"),
        Some((DisplayMode::Block, false))
    );
    assert_eq!(parse_display("inline/**/block"), None);
    assert_eq!(parse_flex_wrap("wrap/**/balance"), Some(FlexWrap::Balance));
    assert_eq!(parse_flex_wrap("wrap/**/reverse"), None);
    assert_eq!(
        parse_color_scheme("light/**/dark").map(|v| (v.bits, v.names)),
        Some((
            COLOR_SCHEME_LIGHT | COLOR_SCHEME_DARK,
            vec!["light".to_owned(), "dark".to_owned()]
        ))
    );
    assert!(parse_color_scheme("light/**/default").is_none());
    assert_eq!(parse_text_decoration_line("underline/**/overline"), Some(3));
    assert_eq!(
        parse_text_decoration_line("spelling-error/**/overline"),
        None
    );
    assert_eq!(
        parse_align_for(PropertyId::AlignContent, "first/**/baseline"),
        Some(AlignValue::Baseline)
    );
    assert_eq!(
        parse_align_for(PropertyId::AlignContent, "first/**/last baseline"),
        None
    );
    let fs = parse_font_style_ctx("oblique/**/10deg", &c, &l).unwrap();
    assert_eq!((fs.as_str(), fs.degrees()), ("oblique", 10.0));
    assert_eq!(parse_font_style_ctx("oblique/**/10deg extra", &c, &l), None);
    assert_eq!(
        parse_aspect_ratio("16 /* / */ / 9", &c, &l),
        Some(AspectRatio {
            auto: false,
            ratio: Some((16.0, 9.0))
        })
    );
    assert_eq!(parse_aspect_ratio("16 / 9 / 2", &c, &l), None);
    assert_eq!(
        parse_corner_radius(
            "1px/**/2px",
            &c,
            &l,
            &mut pool,
            PropertyId::BorderTopLeftRadius
        ),
        Some(CornerRadius {
            x: LengthPct::Px(1.0),
            y: LengthPct::Px(2.0)
        })
    );
    assert_eq!(
        parse_corner_radius(
            "1px 2px 3px",
            &c,
            &l,
            &mut pool,
            PropertyId::BorderTopLeftRadius
        ),
        None
    );
    assert!(parse_content("\"a\"/* , */\"b\"", &c, &l, &mut pool).is_some());
    assert!(parse_content("counter(a/*x*/)", &c, &l, &mut pool).is_some());
    assert!(parse_content("counter(a/**/b)", &c, &l, &mut pool).is_none());
    let (families, generic, _) = parse_font_family("\"a,b\" /* , */, serif").unwrap();
    assert_eq!(families, vec!["\"a,b\"", "serif"]);
    assert_eq!(generic, GenericFamily::Serif);
    assert!(parse_font_family("\"a,b\" /* , */, ").is_none());
    let (_, flags) = parse_text_indent("2em/**/hanging", &c, &l, &mut pool).unwrap();
    assert_eq!(flags, 1);
    assert!(parse_text_indent("hanging/**/2em/**/extra", &c, &l, &mut pool).is_none());
}

#[test]
fn content_rejects_bad_strings_and_escapes_nul_and_controls() {
    let c = ctx();
    let l = limits();
    let mut pool = StylePool::new();
    let css = |value: &str, pool: &mut StylePool| {
        parse_content(value, &c, &l, pool).map(|content| content.to_css())
    };
    assert!(parse_content("\"a\x0cb\"", &c, &l, &mut pool).is_none());
    assert!(parse_content("\"a\nb\"", &c, &l, &mut pool).is_none());
    assert!(parse_content("counter(a/*)", &c, &l, &mut pool).is_none());
    assert_eq!(
        css("\"a\0b\"", &mut pool).as_deref(),
        Some("\"a\u{FFFD}b\"")
    );
    assert_eq!(
        css("counters(x, \"a\0b\")", &mut pool).as_deref(),
        Some("counters(x, \"a\u{FFFD}b\")")
    );
    assert!(parse_content("\"a'b\"", &c, &l, &mut pool).is_some());
}

#[test]
fn content_counter_prefix_handles_multibyte_tokens() {
    let c = ctx();
    let l = limits();
    let mut pool = StylePool::new();
    assert!(parse_content("你好世界", &c, &l, &mut pool).is_none());
    assert!(parse_content("🦀🦀🦀", &c, &l, &mut pool).is_none());
    assert!(parse_content("counter(x)", &c, &l, &mut pool).is_some());
    assert!(parse_content("counters(x, '.')", &c, &l, &mut pool).is_some());
    assert!(parse_content("counter(x", &c, &l, &mut pool).is_none());
}

#[test]
fn content_counter_accepts_escaped_identifiers() {
    let c = ctx();
    let l = limits();
    let mut pool = StylePool::new();
    for value in [
        "counter(\\})",
        "counters(\\}, \".\")",
        "counter(\\}) / \"alt text\"",
        "counters(\\}, \".\") / \"alt text\"",
    ] {
        assert!(parse_content(value, &c, &l, &mut pool).is_some(), "{value}");
    }
    assert!(parse_content("counter(1st)", &c, &l, &mut pool).is_none());
}

#[test]
fn content_counter_skips_escaped_delimiters() {
    let c = ctx();
    let l = limits();
    let mut pool = StylePool::new();
    let cases = [
        ("counter(\\))", true),
        ("counters(a\\,b, \".\")", true),
        ("counter(\\})", true),
        ("counter(a)", true),
        ("counter(\\)", false),
        ("counter(a, b, c)", false),
    ];
    for (value, expected) in cases {
        assert_eq!(
            parse_content(value, &c, &l, &mut pool).is_some(),
            expected,
            "{value}"
        );
    }
}

#[test]
fn wpt_keyword_tables_accept_and_reject() {
    // WPT css-align, css-text, css-color-adjust and css-contain parsing tests.
    for prop in [PropertyId::AlignSelf, PropertyId::JustifySelf] {
        for value in ["anchor-center", "safe anchor-center"] {
            let parsed = parse_align_for(prop, value);
            assert_eq!(parsed, Some(AlignValue::AnchorCenter), "{value}");
        }
        assert_eq!(parse_align_for(prop, "anchor-center safe"), None);
    }
    assert_eq!(parse_word_break("auto-phrase"), Some(WordBreak::AutoPhrase));
    assert_eq!(parse_word_break("manual"), Some(WordBreak::Manual));
    let bits = |v: &str| parse_color_scheme(v).map(|c| c.bits);
    assert_eq!(bits("none"), Some(COLOR_SCHEME_NONE));
    assert_eq!(
        bits("only none"),
        Some(COLOR_SCHEME_NONE | COLOR_SCHEME_ONLY)
    );
    let light_only = Some(COLOR_SCHEME_LIGHT | COLOR_SCHEME_ONLY);
    assert_eq!(bits("only light"), light_only);
    assert_eq!(bits("light only"), light_only);
    assert_eq!(
        bits("light none"),
        Some(COLOR_SCHEME_LIGHT | COLOR_SCHEME_NONE)
    );
    assert_eq!(bits("only"), None);
    assert_eq!(
        bits("light dark"),
        Some(COLOR_SCHEME_LIGHT | COLOR_SCHEME_DARK)
    );
    assert_eq!(bits("light default"), None);
    assert_eq!(bits("light only dark"), None);
    assert_eq!(parse_flex_wrap("wrap"), Some(FlexWrap::Wrap));
    assert_eq!(parse_flex_wrap("wrap wrap"), None);
    assert_eq!(parse_flex_wrap("balance balance"), None);
    assert_eq!(
        parse_text_decoration_line("underline overline"),
        Some(1 | 2)
    );
    assert_eq!(parse_text_decoration_line("spelling-error overline"), None);
    assert_eq!(
        parse_text_decoration_line("spelling-error grammar-error"),
        None
    );
    assert_eq!(
        parse_text_decoration_line("blink underline line-through grammar-error"),
        None
    );
    assert_eq!(parse_container_name("1px"), None);
    assert_eq!(
        parse_container_name("a b"),
        Some(vec!["a".to_owned(), "b".to_owned()])
    );
    let l = limits();
    for value in ["1px", "10px / inline-size"] {
        let expand = crate::properties::expand_shorthand;
        assert!(expand(crate::properties::ShorthandId::Container, value, &l).is_none());
    }
}

#[test]
fn color_values_resolve_palette_inside_expressions() {
    // WPT css-color/parsing/color-computed-contrast-color-function.html.
    let (c, l) = (ctx(), limits());
    let mut pool = StylePool::new();
    let cases = "contrast-color(buttonface)|0|0,0,0,255\ncontrast-color(buttonface)|1|255,255,255,255\ncontrast-color(white)|0|0,0,0,255\ncontrast-color(black)|0|255,255,255,255\nalpha(from red / 0.5)|0|255,0,0,128\nred|0|255,0,0,255\ncurrentcolor|0|none\nnotacolor|0|invalid";
    for line in cases.lines() {
        let mut parts = line.split('|');
        let input = parts.next().unwrap();
        let dark = parts.next().unwrap() == "1";
        let expected = match parts.next().unwrap() {
            "none" => Some(None),
            "invalid" => None,
            rgba => {
                let channels: Vec<u8> = rgba.split(',').map(|v| v.parse().unwrap()).collect();
                Some(Some(Rgba8([
                    channels[0],
                    channels[1],
                    channels[2],
                    channels[3],
                ])))
            }
        };
        let got = resolve_color_ref(input, dark, ColorRef::TRANSPARENT, &c, &l, &mut pool);
        let got = got.map(|color| {
            if color.is_current() {
                None
            } else {
                Some(pool.color_rgba8(color))
            }
        });
        assert_eq!(got, expected, "input: {input}");
    }
}

#[test]
fn infinite_calc_lengths_clamp_to_finite_range() {
    let c = ctx();
    let l = limits();
    let mut pool = StylePool::new();
    for (input, expected) in [
        (
            "calc(infinity * 1px - infinity * 1%)",
            Some(LengthPct::Calc {
                px: MAX_LENGTH_PX,
                pct: f32::MIN,
            }),
        ),
        ("calc(infinity * 1px)", Some(LengthPct::Px(MAX_LENGTH_PX))),
        ("calc(infinity * 1%)", Some(LengthPct::Pct(f32::MAX))),
        ("calc(NaN * 1px)", Some(LengthPct::Px(0.0))),
        ("calc(NaN * 1%)", Some(LengthPct::Pct(0.0))),
        (
            "calc(10px + 5%)",
            Some(LengthPct::Calc { px: 10.0, pct: 5.0 }),
        ),
        ("calc(1px * 1px)", None),
    ] {
        assert_eq!(
            parse_length_pct(input, &c, &l, &mut pool, PropertyId::Width),
            expected,
            "{input}"
        );
    }
}

#[test]
fn tab_size_rejects_percentages() {
    let c = ctx();
    let l = limits();
    for (input, expected) in [
        ("8", Some(TabSize::Number(8.0))),
        ("calc(10 + 5)", Some(TabSize::Number(15.0))),
        ("calc(10px + 0.5em)", Some(TabSize::Length(18.0))),
        ("calc(1px * sign(1px))", Some(TabSize::Length(1.0))),
        ("calc(1px * sign(10%))", None),
        ("calc(1px * sign(-10%))", None),
        ("calc(10px + 10%)", None),
        ("10%", None),
    ] {
        assert_eq!(parse_tab_size(input, &c, &l), expected, "{input}");
    }
}

#[test]
fn percentage_calc_computed_text_and_clamped_expressions() {
    let c = ctx();
    let l = limits();
    let cases: &[(PropertyId, &str, &str, f32)] = &[
        (
            PropertyId::Width,
            "calc(100% - 32px)",
            "calc(100% - 32px)",
            -32.0,
        ),
        (
            PropertyId::MaxWidth,
            "min(calc(100% - 32px), 722px)",
            "min(calc(100% - 32px), 722px)",
            0.0,
        ),
        (
            PropertyId::Height,
            "min(calc(100% - 32px), 722px)",
            "min(calc(100% - 32px), 722px)",
            0.0,
        ),
        (
            PropertyId::MinHeight,
            "min(calc(100% - 32px), 722px)",
            "min(calc(100% - 32px), 722px)",
            0.0,
        ),
        (
            PropertyId::PaddingLeft,
            "min(calc(100% - 32px), 722px)",
            "min(calc(100% - 32px), 722px)",
            0.0,
        ),
        (
            PropertyId::FlexBasis,
            "min(calc(100% - 32px), 722px)",
            "min(calc(100% - 32px), 722px)",
            0.0,
        ),
        (
            PropertyId::RowGap,
            "min(calc(100% - 32px), 722px)",
            "min(calc(100% - 32px), 722px)",
            0.0,
        ),
        (
            PropertyId::MarginLeft,
            "min(calc(100% - 32px), 722px)",
            "min(calc(100% - 32px), 722px)",
            -32.0,
        ),
        (
            PropertyId::Top,
            "calc(100% - 32px)",
            "calc(100% - 32px)",
            -32.0,
        ),
    ];
    for &(prop, input, expected, at_zero) in cases {
        let mut pool = StylePool::new();
        let value = parse_length_pct(input, &c, &l, &mut pool, prop).unwrap();
        let mut out = String::new();
        crate::computed::serialize::write_length(&pool, value, &mut out);
        assert_eq!(out, expected, "{prop:?}: {input}");
        let resolved = match value {
            LengthPct::Px(px) => px,
            LengthPct::Pct(_) => 0.0,
            LengthPct::Calc { px, .. } => px,
            LengthPct::Expr(id) => pool.resolve_calc_expr(id, 0.0),
        };
        assert_eq!(resolved, at_zero, "{prop:?}: {input}");
    }
}

#[test]
fn nested_currentcolor_uses_the_elements_own_color() {
    let mut dom = TestDom::new();
    let parent = dom.create_element("div");
    let child = dom.create_element("div");
    dom.set_attr(parent, "style", "color: rgb(0, 255, 0)");
    dom.set_attr(
        child,
        "style",
        "background-color: color-mix(in srgb, currentcolor, rgb(255, 0, 0))",
    );
    dom.append_child(dom.root(), parent);
    dom.append_child(parent, child);
    let styles = resolve_styles(&dom, &[]);
    let id = styles.style_for(child.as_usize());
    assert_eq!(
        styles
            .pool
            .serialize_property(id, "background-color")
            .as_deref(),
        Some("color(srgb 0.5 0.5 0)"),
    );
}

#[test]
fn nested_currentcolor_sees_color_declared_after_background() {
    let mut dom = TestDom::new();
    let node = dom.create_element("div");
    dom.append_child(dom.root(), node);
    let css = "div { background-color: color-mix(in srgb, currentcolor, rgb(255, 0, 0)); \
                   color: rgb(0, 255, 0); }";
    let styles = resolve_styles(&dom, &[css]);
    let id = styles.style_for(node.as_usize());
    assert_eq!(
        styles
            .pool
            .serialize_property(id, "background-color")
            .as_deref(),
        Some("color(srgb 0.5 0.5 0)"),
    );
    assert_eq!(
        styles.pool.serialize_property(id, "color").as_deref(),
        Some("rgb(0, 255, 0)"),
    );
}

#[test]
fn nested_currentcolor_sees_color_declared_before_background() {
    let mut dom = TestDom::new();
    let node = dom.create_element("div");
    dom.append_child(dom.root(), node);
    let css = "div { color: rgb(0, 255, 0); \
                   background-color: color-mix(in srgb, currentcolor, rgb(255, 0, 0)); }";
    let styles = resolve_styles(&dom, &[css]);
    let id = styles.style_for(node.as_usize());
    assert_eq!(
        styles
            .pool
            .serialize_property(id, "background-color")
            .as_deref(),
        Some("color(srgb 0.5 0.5 0)"),
    );
}

#[test]
fn nested_currentcolor_is_not_shared_across_same_class_siblings() {
    let mut dom = TestDom::new();
    let green_parent = dom.create_element("div");
    let blue_parent = dom.create_element("div");
    let green = dom.create_element("span");
    let blue = dom.create_element("span");
    dom.set_attr(green_parent, "style", "color: rgb(0, 255, 0)");
    dom.set_attr(blue_parent, "style", "color: rgb(0, 0, 255)");
    dom.set_attr(green, "class", "shared");
    dom.set_attr(blue, "class", "shared");
    dom.append_child(dom.root(), green_parent);
    dom.append_child(dom.root(), blue_parent);
    dom.append_child(green_parent, green);
    dom.append_child(blue_parent, blue);
    let css = ".shared { background-color: color-mix(in srgb, currentcolor, rgb(255, 0, 0)); }";
    let styles = resolve_styles(&dom, &[css]);
    let bg = |node: crate::dom::NodeId| {
        styles
            .pool
            .serialize_property(styles.style_for(node.as_usize()), "background-color")
    };
    assert_eq!(bg(green).as_deref(), Some("color(srgb 0.5 0.5 0)"));
    assert_eq!(bg(blue).as_deref(), Some("color(srgb 0.5 0 0.5)"));
}

#[test]
fn nested_currentcolor_in_gradient_stop_and_shadow() {
    let mut dom = TestDom::new();
    let node = dom.create_element("div");
    dom.set_attr(
            node,
            "style",
            "color: rgb(0, 255, 0); \
             background-image: linear-gradient(color-mix(in srgb, currentcolor, rgb(255, 0, 0)), blue); \
             box-shadow: 1px 2px color-mix(in srgb, currentcolor, rgb(255, 0, 0))",
        );
    dom.append_child(dom.root(), node);
    let styles = resolve_styles(&dom, &[]);
    let id = styles.style_for(node.as_usize());
    assert_eq!(
        styles
            .pool
            .serialize_property(id, "background-image")
            .as_deref(),
        Some("linear-gradient(color(srgb 0.5 0.5 0), rgb(0, 0, 255))"),
    );
    assert_eq!(
        styles.pool.serialize_property(id, "box-shadow").as_deref(),
        Some("color(srgb 0.5 0.5 0) 1px 2px 0px 0px"),
    );
}

#[test]
fn bare_currentcolor_and_color_pin_already_correct_semantics() {
    let mut dom = TestDom::new();
    let parent = dom.create_element("div");
    let bare = dom.create_element("div");
    let own = dom.create_element("div");
    dom.set_attr(parent, "style", "color: rgb(0, 255, 0)");
    dom.set_attr(bare, "style", "background-color: currentcolor");
    dom.set_attr(
        own,
        "style",
        "color: color-mix(in srgb, currentcolor, rgb(255, 0, 0))",
    );
    dom.append_child(dom.root(), parent);
    dom.append_child(parent, bare);
    dom.append_child(parent, own);
    let styles = resolve_styles(&dom, &[]);
    assert_eq!(
        styles
            .pool
            .serialize_property(styles.style_for(bare.as_usize()), "background-color")
            .as_deref(),
        Some("rgb(0, 255, 0)"),
    );
    assert_eq!(
        styles
            .pool
            .serialize_property(styles.style_for(own.as_usize()), "color")
            .as_deref(),
        Some("color(srgb 0.5 0.5 0)"),
    );
}
