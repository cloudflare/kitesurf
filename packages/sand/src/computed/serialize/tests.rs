use super::*;
use crate::limits::StyleLimits;
use crate::values::calc::{parse_length_or_pct_tree_with, AnchorFunctions, CalcLength, EvalContext};

#[test]
fn stored_custom_property_text_is_already_closed() {
    use crate::cascade::resolve_document;
    use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
    let resolve = |inline: &str, sheet: &str| {
        let mut dom = TestDom::new();
        let node = dom.create_element("div");
        dom.set_attr(node, "style", inline);
        dom.append_child(dom.root(), node);
        let (media, config) = (DefaultMediaEnv::default(), crate::SandConfig::default());
        let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[sheet]);
        let id = styles.style_for(node.as_usize());
        let get = |prop: &str| styles.pool.serialize_property(id, prop);
        (get("--x"), get("width"))
    };
    for (value, expected) in [
        ("a (b) \"c\"", Some("a (b) \"c\"")),
        ("(", Some("()")),
        ("f([{", Some("f([{}])")),
        ("(\"a)", Some("(\"a)\")")),
        ("'a", Some("'a'")),
        ("\"a\\", Some("\"a\\\n\"")),
        ("a /* b", Some("a")),
        ("(a /* b", Some("(a)")),
        ("url(a", Some("url(a)")),
        ("'a\\", Some("'a\\\n'")),
        ("a\\", Some("a\\\u{FFFD}")),
        (")", None),
        ("(]", None),
        ("a ) b", None),
        ("url(a b)", None),
        ("\"a\nb\"", None),
    ] {
        let (text, _) = resolve(&format!("--x: {value}"), "");
        assert_eq!(text.as_deref(), expected, "{value}");
        let Some(expected) = expected else {
            continue;
        };
        let sheet = format!("p {{ --x: {expected}; }} div {{ width: 7px }}");
        assert_eq!(resolve("", &sheet).1.as_deref(), Some("7px"), "{value}");
    }
}

#[test]
fn serialized_custom_property_with_var_cannot_inject_rules() {
    use crate::cascade::resolve_document;
    use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
    let mut dom = TestDom::new();
    let a = dom.create_element("div");
    dom.set_attr(a, "class", "a");
    dom.set_attr(
        a,
        "style",
        "--b: ); --a: (var(--b) } .b { color: rgb(255, 0, 0) }",
    );
    let b = dom.create_element("div");
    dom.set_attr(b, "class", "b");
    dom.append_child(dom.root(), a);
    dom.append_child(dom.root(), b);
    let cfg = crate::SandConfig::default();
    let (media, fonts) = (DefaultMediaEnv::default(), DefaultFontMetrics);
    let first = resolve_document(&dom, &media, &fonts, &cfg, &[]);
    let id = first.style_for(a.as_usize());
    assert_eq!(first.pool.serialize_property(id, "--b"), None);
    assert_eq!(first.pool.serialize_property(id, "--a"), None);
    assert_eq!(
        first.pool.serialize_property(id, "color").as_deref(),
        Some("rgb(0, 0, 0)")
    );
}

#[test]
fn a_deeply_nested_var_result_is_kept() {
    use crate::cascade::resolve_document;
    use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
    let nested = |depth: usize| format!("{}x{}", "(".repeat(depth), ")".repeat(depth));
    let resolve = |inline: &str| {
        let mut dom = TestDom::new();
        let node = dom.create_element("div");
        dom.set_attr(node, "style", inline);
        dom.append_child(dom.root(), node);
        let (media, config) = (DefaultMediaEnv::default(), crate::SandConfig::default());
        let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[]);
        let id = styles.style_for(node.as_usize());
        styles.pool.serialize_property(id, "--a")
    };
    let deep = format!("--b: {}; --a: (var(--b))", nested(300));
    assert_eq!(resolve(&deep), Some(format!("({})", nested(300))));
}

#[test]
fn serializing_a_dense_custom_property_returns_the_stored_text() {
    let mut pool = StylePool::new();
    let mut style = pool.inherit_from(StyleId::INITIAL);
    let name = pool.intern_atom("--x");
    let value = format!("{}(", "a,".repeat(64 * 1024));
    style.custom_props = pool.set_custom_prop(CustomPropsId(0), name, value.as_str());
    let id = pool.intern_box(style);
    assert_eq!(
        pool.serialize_property(id, "--x").as_deref(),
        Some(value.as_str())
    );
}

fn intern_anchor(pool: &mut StylePool, input: &str) -> Option<CalcExprId> {
    let anchors = AnchorFunctions {
        anchor: true,
        anchor_size: true,
    };
    let tree = parse_length_or_pct_tree_with(
        input,
        &EvalContext::default(),
        &StyleLimits::default(),
        anchors,
    )?;
    match tree {
        CalcLength::Expr(node) => Some(pool.intern_calc_expr(node)),
        _ => None,
    }
}

fn serialize_width(input: &str) -> Option<String> {
    let mut pool = StylePool::new();
    let id = intern_anchor(&mut pool, input)?;
    let mut style = pool.inherit_from(StyleId::INITIAL);
    style.width = LengthPctAuto::Expr(id);
    let sid = pool.intern_box(style);
    pool.serialize_property(sid, "width")
}

fn serialize_left(input: &str) -> Option<String> {
    let mut pool = StylePool::new();
    let id = intern_anchor(&mut pool, input)?;
    let rare_id = pool.intern_rare_layout(RareLayout {
        inset: [
            LengthPctAuto::Auto,
            LengthPctAuto::Auto,
            LengthPctAuto::Auto,
            LengthPctAuto::Expr(id),
        ],
        ..RareLayout::default()
    });
    let mut style = pool.inherit_from(StyleId::INITIAL);
    style.rare_layout = rare_id;
    let sid = pool.intern_box(style);
    pool.serialize_property(sid, "left")
}

#[test]
fn anchor_serialization_matches_stylo() {
    // WPT css-anchor-position/anchor-size-parse-valid.html expected values.
    assert_eq!(
        serialize_width("anchor-size(--foo width)").as_deref(),
        Some("anchor-size(--foo width)")
    );
    assert_eq!(
        serialize_width("anchor-size(width --foo, calc(50% + 1px))").as_deref(),
        Some("anchor-size(--foo width, calc(50% + 1px))")
    );
    assert_eq!(
        serialize_width("anchor-size()").as_deref(),
        Some("anchor-size()")
    );
    assert_eq!(
        serialize_width("anchor-size(10px)").as_deref(),
        Some("anchor-size(10px)")
    );
    assert_eq!(
        serialize_width("anchor-size(--a1)").as_deref(),
        Some("anchor-size(--a1)")
    );
    assert_eq!(
        serialize_width("calc(anchor-size(--a1)*2)").as_deref(),
        Some("calc(2 * anchor-size(--a1))")
    );
    assert_eq!(
        serialize_width("calc((anchor-size(--foo width) + anchor-size(--bar height)) / 2)")
            .as_deref(),
        Some("calc(0.5 * (anchor-size(--foo width) + anchor-size(--bar height)))")
    );
    assert_eq!(
        serialize_width("anchor-size(--foo width, calc(0.5 * anchor-size(--bar height)))")
            .as_deref(),
        Some("anchor-size(--foo width, calc(0.5 * anchor-size(--bar height)))")
    );
    assert_eq!(
        serialize_width("calc(anchor-size(--foo width, 1px) + 10%)").as_deref(),
        Some("calc(10% + anchor-size(--foo width, 1px))")
    );
    // WPT css-anchor-position/anchor-parse-valid.html expected values.
    assert_eq!(
        serialize_left("anchor(calc(50%) --foo)").as_deref(),
        Some("anchor(--foo 50%)")
    );
    assert_eq!(
        serialize_left("anchor(inside, 1px)").as_deref(),
        Some("anchor(inside, 1px)")
    );
    assert_eq!(
        serialize_left("anchor(--foo left, 0)").as_deref(),
        Some("anchor(--foo left, 0px)")
    );
    assert_eq!(
        serialize_left("anchor(--foo top, calc(0.5 * anchor(--bar bottom)))").as_deref(),
        Some("anchor(--foo top, calc(0.5 * anchor(--bar bottom)))")
    );
    assert_eq!(
        serialize_left("anchor(--foo left, anchor(--bar left, anchor(--baz right)))").as_deref(),
        Some("anchor(--foo left, anchor(--bar left, anchor(--baz right)))")
    );
    assert_eq!(
        serialize_left("calc(anchor(--a1 left)*4)").as_deref(),
        Some("calc(4 * anchor(--a1 left))")
    );
    assert_eq!(
        serialize_left("calc((anchor(--foo top) + anchor(--bar bottom)) / 2)").as_deref(),
        Some("calc(0.5 * (anchor(--foo top) + anchor(--bar bottom)))")
    );
    assert_eq!(
        serialize_left("calc(anchor(--foo left, 1px) + 10%)").as_deref(),
        Some("calc(10% + anchor(--foo left, 1px))")
    );
}

#[test]
fn color_scheme_serializes_none_and_only() {
    for (bits, expected) in [
        (0, "normal"),
        (COLOR_SCHEME_NONE, "none"),
        (COLOR_SCHEME_NONE | COLOR_SCHEME_ONLY, "none only"),
        (COLOR_SCHEME_LIGHT | COLOR_SCHEME_ONLY, "light only"),
        (COLOR_SCHEME_LIGHT | COLOR_SCHEME_DARK, "light dark"),
    ] {
        let flags = u32::from(bits) << FLAG_COLOR_SCHEME_SHIFT;
        assert_eq!(
            fmt_color_scheme(&StylePool::new(), flags, FontFamilyId(0)),
            expected
        );
    }
}

#[test]
fn max_sizes_serialize_auto_as_none() {
    let pool = StylePool::new();
    let initial = StyleId::INITIAL;
    let cases = [
        ("max-block-size", "none"),
        ("max-inline-size", "none"),
        ("max-width", "none"),
        ("max-height", "none"),
        ("min-block-size", "auto"),
        ("min-inline-size", "auto"),
        ("min-width", "auto"),
        ("min-height", "auto"),
        ("width", "auto"),
        ("height", "auto"),
    ];
    for (name, expected) in cases {
        assert_eq!(
            pool.serialize_property(initial, name).as_deref(),
            Some(expected),
            "{name}"
        );
    }
}

#[test]
fn serialized_url_cannot_inject_rules_on_reparse() {
    use crate::cascade::resolve_document;
    use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
    use crate::limits::SandConfig;

    let mut dom = TestDom::new();
    let a = dom.create_element("div");
    dom.set_attr(a, "class", "a");
    let b = dom.create_element("div");
    dom.set_attr(b, "class", "b");
    dom.append_child(dom.root(), a);
    dom.append_child(dom.root(), b);
    let css = ".a { background-image: url(\"x\\\n); } .b { color: rgb(255, 0, 0); } .c { /*(\"); }";
    let cfg = SandConfig::default();
    let first = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &cfg,
        &[css],
    );
    let ser = first
        .pool
        .serialize_property(first.style_for(a.as_usize()), "background-image")
        .unwrap();
    assert!(!ser.contains('\n'));
    let reparsed = format!(".a {{ background-image: {ser}; }}");
    let second = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &cfg,
        &[&reparsed],
    );
    assert_eq!(
        second
            .pool
            .serialize_property(second.style_for(b.as_usize()), "color")
            .as_deref(),
        Some("rgb(0, 0, 0)")
    );
    let pool = StylePool::new();
    let plain = fmt_bg_image(
        &BgImage::Url("https://example.com/a.png".into()),
        ColorRef::BLACK,
        &pool,
    );
    assert_eq!(plain, "url(\"https://example.com/a.png\")");
}

#[test]
fn zoom_scaling_keeps_lengths_finite_and_ordinary_values_unchanged() {
    use crate::cascade::resolve_document;
    use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
    use crate::limits::SandConfig;

    let mut dom = TestDom::new();
    let root = dom.root();
    let div = dom.create_element("div");
    dom.append_child(root, div);
    let css = "div { zoom: 1e-40; outline-offset: 1e40px; }";
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &SandConfig::default(),
        &[css],
    );
    let id = styles.style_for(div.as_usize());
    assert_ne!(
        styles
            .pool
            .serialize_property(id, "outline-offset")
            .as_deref(),
        Some("inset")
    );
    assert_eq!(
        styles.pool.serialize_property(id, "padding-top").as_deref(),
        Some("0px")
    );

    let mut dom2 = TestDom::new();
    let r2 = dom2.root();
    let a = dom2.create_element("div");
    let b = dom2.create_element("div");
    dom2.set_attr(a, "class", "z");
    dom2.set_attr(b, "class", "z");
    dom2.append_child(r2, a);
    dom2.append_child(a, b);
    let styles2 = resolve_document(
        &dom2,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &SandConfig::default(),
        &[".z { zoom: 1e20; border-top-style: solid; }"],
    );
    let bid = styles2.style_for(b.as_usize());
    assert!(styles2.pool.effective_zoom(bid).is_finite());
    assert!(styles2.pool.get(bid).font_size.is_finite());
    assert!(styles2.pool.get(bid).border_width[0].is_finite());

    let mut dom3 = TestDom::new();
    let d3 = dom3.create_element("div");
    dom3.append_child(dom3.root(), d3);
    let styles3 = resolve_document(
        &dom3,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &SandConfig::default(),
        &["div { zoom: 2; padding-top: 10px; outline-offset: 4px; }"],
    );
    let id3 = styles3.style_for(d3.as_usize());
    assert_eq!(
        styles3
            .pool
            .serialize_property(id3, "padding-top")
            .as_deref(),
        Some("10px")
    );
    assert_eq!(
        styles3
            .pool
            .serialize_property(id3, "outline-offset")
            .as_deref(),
        Some("4px")
    );
    assert_eq!(clamp_zoom(0.5), 0.5);
}

#[test]
fn font_family_serialization_parses_back() {
    use crate::cascade::resolve_document;
    use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
    let cfg = crate::SandConfig::default();
    let (media, fonts) = (DefaultMediaEnv::default(), DefaultFontMetrics);
    for (input, expected) in [
        ("\"-\"", "\"-\""),
        ("\"-1\"", "\"-1\""),
        ("\"- a\"", "\"- a\""),
        ("\"Times New Roman\"", "Times New Roman"),
        ("Arial, sans-serif", "Arial, sans-serif"),
    ] {
        let mut dom = TestDom::new();
        let node = dom.create_element("div");
        dom.set_attr(node, "style", &format!("font-family: {input}"));
        dom.append_child(dom.root(), node);
        let first = resolve_document(&dom, &media, &fonts, &cfg, &[]);
        let ser = first
            .pool
            .serialize_property(first.style_for(node.as_usize()), "font-family")
            .unwrap();
        assert_eq!(ser, expected, "input {input}");
        let mut again = TestDom::new();
        let node2 = again.create_element("div");
        again.set_attr(node2, "style", &format!("font-family: {ser}"));
        again.append_child(again.root(), node2);
        let second = resolve_document(&again, &media, &fonts, &cfg, &[]);
        assert_eq!(
            second
                .pool
                .serialize_property(second.style_for(node2.as_usize()), "font-family")
                .as_deref(),
            Some(expected),
            "input {input}"
        );
    }
}

#[test]
fn container_name_serialization_parses_back() {
    use crate::cascade::resolve_document;
    use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
    let cfg = crate::SandConfig::default();
    let (media, fonts) = (DefaultMediaEnv::default(), DefaultFontMetrics);
    for (input, expected) in [
        ("\\31 a", "\\31 a"),
        ("a\\ b", "a\\ b"),
        ("a\\\0", "a\u{FFFD}"),
        ("\\61  b", "a b"),
    ] {
        let mut dom = TestDom::new();
        let node = dom.create_element("div");
        dom.set_attr(node, "style", &format!("container-name: {input}"));
        dom.append_child(dom.root(), node);
        let first = resolve_document(&dom, &media, &fonts, &cfg, &[]);
        let ser = first
            .pool
            .serialize_property(first.style_for(node.as_usize()), "container-name")
            .unwrap();
        assert_eq!(ser, expected, "input {input}");
        let mut again = TestDom::new();
        let node2 = again.create_element("div");
        again.set_attr(node2, "style", &format!("container-name: {ser}"));
        again.append_child(again.root(), node2);
        let second = resolve_document(&again, &media, &fonts, &cfg, &[]);
        assert_eq!(
            second
                .pool
                .serialize_property(second.style_for(node2.as_usize()), "container-name")
                .as_deref(),
            Some(expected),
            "input {input}"
        );
    }
}

#[test]
fn gradient_position_with_side_offsets_round_trips() {
    use crate::cascade::resolve_document;
    use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
    let cfg = crate::SandConfig::default();
    let (media, fonts) = (DefaultMediaEnv::default(), DefaultFontMetrics);
    for (declaration, expected) in [
        (
            "radial-gradient(at left 10px top 20px, red, blue)",
            "radial-gradient(at 10px 20px, rgb(255, 0, 0), rgb(0, 0, 255))",
        ),
        (
            "conic-gradient(from 45deg at right 30% bottom 10px, red, blue)",
            "conic-gradient(from 45deg at 70% calc(100% - 10px), rgb(255, 0, 0), rgb(0, 0, 255))",
        ),
    ] {
        let mut dom = TestDom::new();
        let node = dom.create_element("div");
        dom.append_child(dom.root(), node);
        let sheet = format!("div {{ background-image: {declaration} }}");
        let first = resolve_document(&dom, &media, &fonts, &cfg, &[&sheet]);
        let ser = first
            .pool
            .serialize_property(first.style_for(node.as_usize()), "background-image")
            .unwrap();
        assert_eq!(ser, expected);
        let second = resolve_document(
            &dom,
            &media,
            &fonts,
            &cfg,
            &[&format!("div {{ background-image: {ser} }}")],
        );
        assert_eq!(
            second
                .pool
                .serialize_property(second.style_for(node.as_usize()), "background-image")
                .as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn custom_list_style_names_and_span_names_serialize() {
    use crate::cascade::resolve_document;
    use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
    let cfg = crate::SandConfig::default();
    let (media, fonts) = (DefaultMediaEnv::default(), DefaultFontMetrics);
    let get = |decl: &str, prop: &str| {
        let mut dom = TestDom::new();
        let node = dom.create_element("div");
        dom.set_attr(node, "style", decl);
        dom.append_child(dom.root(), node);
        let styles = resolve_document(&dom, &media, &fonts, &cfg, &[]);
        styles
            .pool
            .serialize_property(styles.style_for(node.as_usize()), prop)
    };
    assert_eq!(
        get("list-style-type: foo", "list-style-type").as_deref(),
        Some("foo")
    );
    assert_eq!(
        get("list-style: foo", "list-style-type").as_deref(),
        Some("foo")
    );
    for (input, expected) in [
        ("disc", "disc"),
        ("lower-latin", "lower-latin"),
        ("'a\\'b'", "\"a'b\""),
        ("\\66oo", "foo"),
        ("disc; list-style-type: \"a\"b\"", "disc"),
    ] {
        let got = get(&format!("list-style-type: {input}"), "list-style-type");
        assert_eq!(got.as_deref(), Some(expected), "{input}");
    }
    assert_eq!(
        get("grid-row-start: span foo", "grid-row-start").as_deref(),
        Some("span foo")
    );
    assert_eq!(
        get("grid-row-start: span 2 foo", "grid-row-start").as_deref(),
        Some("span 2 foo")
    );
    let repeated = "1px [a] repeat(1, [b] 2px [c]) [d] 3px";
    for (property, input, expected) in [
        ("grid-template-columns", "[a] 1px [b]", "[a] 1px [b]"),
        ("grid-template-columns", repeated, repeated),
        ("grid-template-areas", "\"first ...\"", "\"first .\""),
        ("grid-template-areas", "\"a\" \".\"", "\"a\" \".\""),
        ("grid-auto-flow", "row dense", "dense"),
        ("grid-auto-flow", "dense row", "dense"),
    ] {
        let got = get(&format!("{property}: {input}"), property);
        assert_eq!(got.as_deref(), Some(expected), "{property}: {input}");
    }
}

#[test]
fn serialized_font_url_ident_and_string_values_round_trip() {
    use crate::cascade::resolve_document;
    use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
    let cfg = crate::SandConfig::default();
    let (media, fonts) = (DefaultMediaEnv::default(), DefaultFontMetrics);
    let serialize = |prop: &str, value: &str| {
        let mut dom = TestDom::new();
        let node = dom.create_element("div");
        dom.set_attr(node, "style", &format!("{prop}: {value}"));
        dom.append_child(dom.root(), node);
        let styles = resolve_document(&dom, &media, &fonts, &cfg, &[]);
        styles
            .pool
            .serialize_property(styles.style_for(node.as_usize()), prop)
            .unwrap()
    };
    let cases = [
        ("font-family", "\"Times New Roman\"", "serif"),
        ("font-family", "\"a\\\"b\"", "serif"),
        ("font-family", "\"a\\\\b\"", "serif"),
        ("font-family", "\"a\\a b\"", "serif"),
        ("font-family", "\"a\\\nb\"", "serif"),
        ("font-family", "\"inherit foo\"", "serif"),
        ("font-family", "\"revert-rule\"", "serif"),
        ("font-family", "\"default foo\"", "serif"),
        ("font-family", "\"serif sans-serif\"", "serif"),
        ("background-image", "url(\"a\\\"b.png\")", "none"),
        ("background-image", "url(\"a\\a b.png\")", "none"),
        ("background-image", "url(\"a\\\nb.png\")", "none"),
        ("container-name", "\\31 a", "none"),
        ("container-name", "a\\ b", "none"),
        ("container-name", "a\\a b", "none"),
        ("hyphenate-character", "\"a\\\"b\"", "auto"),
        ("hyphenate-character", "\"a\\a b\"", "auto"),
        ("hyphenate-character", "\"a\\\nb\"", "auto"),
    ];
    for (prop, input, initial) in cases {
        let ser = serialize(prop, input);
        assert_ne!(ser, initial, "{prop}: {input}");
        assert_eq!(serialize(prop, &ser), ser, "{prop}: {input} -> {ser}");
    }
}

#[test]
fn huge_grid_repeat_serializes_compact() {
    let pool = crate::computed::StylePool::new();
    let list = GridTrackList::Tracks(vec![TrackListItem::Repeat(
        TrackRepeatCount::Count(10_000_000),
        vec![TrackSize::Single(GridTrackBreadth::Px(10.0))],
    )]);
    assert_eq!(fmt_grid_tracks(&pool, &list, &[]), "repeat(10000000, 10px)");
}

#[test]
fn content_none_serializes_as_none() {
    use crate::cascade::resolve_document;
    use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
    let mut dom = TestDom::new();
    let none = dom.create_element("div");
    dom.set_attr(none, "style", "content: none");
    dom.append_child(dom.root(), none);
    let normal = dom.create_element("div");
    dom.set_attr(normal, "style", "content: normal");
    dom.append_child(dom.root(), normal);
    let (media, config) = (DefaultMediaEnv::default(), crate::SandConfig::default());
    let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[]);
    let get = |node: crate::dom::NodeId, prop: &str| {
        styles
            .pool
            .serialize_property(styles.style_for(node.as_usize()), prop)
    };
    assert_eq!(get(none, "content").as_deref(), Some("none"));
    assert_eq!(get(normal, "content").as_deref(), Some("normal"));
}
