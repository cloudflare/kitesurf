use super::*;
use std::cell::Cell;

use crate::computed::{
    ComputedBox, Direction, DisplayMode, FloatSide, GenericFamily, LengthPct, LengthPctAuto, Rgba8,
    TextAlign, TextOrientation, WritingMode,
};
use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, NamespaceId, TestDom};

fn element(dom: &mut TestDom, parent: NodeId, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
    let node = dom.create_element(tag);
    for (name, value) in attrs {
        dom.set_attr(node, name, value);
    }
    dom.append_child(parent, node);
    node
}

fn resolve(dom: &TestDom, ua: &str, sheets: &[&str]) -> DocumentStyles {
    let config = SandConfig {
        ua_stylesheet: ua.to_owned(),
        ..SandConfig::default()
    };
    let media = DefaultMediaEnv::default();
    resolve_document(dom, &media, &DefaultFontMetrics, &config, sheets)
}

fn computed(styles: &DocumentStyles, node: NodeId) -> ComputedBox {
    *styles.pool.get(styles.style_for(node.as_usize()))
}

fn color_of(styles: &DocumentStyles, node: NodeId) -> Rgba8 {
    let boxed = computed(styles, node);
    styles
        .pool
        .color_rgba8(styles.pool.paint(boxed.paint).color)
}

fn ext_text(styles: &DocumentStyles, node: NodeId, prop: &str) -> Option<String> {
    styles
        .pool
        .serialize_property(styles.style_for(node.as_usize()), prop)
}

#[test]
fn equal_svg_attributes_share_a_style() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let attrs: [&[(&str, &str)]; 6] = [
        &[("d", "M 0 0"), ("fill", "red")],
        &[("fill", "red"), ("d", "M 0 0"), ("title", "x")],
        &[("d", "M 1 1"), ("fill", "red")],
        &[("d", "M 0 0"), ("fill", "blue")],
        &[("d", "M 0 0")],
        &[],
    ];
    let paths = attrs.map(|attrs| {
        let path = element(&mut dom, root, "path", attrs);
        dom.set_namespace(path, crate::dom::NamespaceId::Svg);
        path
    });
    let plain = element(&mut dom, root, "path", attrs[0]);
    let styles = resolve(&dom, "", &[""]);
    let ids = paths.map(|path| styles.style_for(path.as_usize()));
    assert_eq!(ids[0], ids[1]);
    for (index, id) in ids.iter().enumerate().skip(2) {
        assert_ne!(ids[0], *id, "{index}");
    }
    assert_eq!(styles.style_for(plain.as_usize()), ids[5]);
    // A structural rule turns the first level of sharing off.
    let structural = "path:nth-child(even) { color: red } path:last-child { width: 1px }";
    let styles = resolve(&dom, "", &[structural]);
    for (index, path) in paths.iter().enumerate() {
        let id = styles.style_for(path.as_usize());
        let expected = attrs[index].iter().find(|attr| attr.0 == "d");
        let expected = expected.map_or("none".to_owned(), |(_, text)| format!("path(\"{text}\")"));
        assert_eq!(ext_text(&styles, *path, "d"), Some(expected), "{index}");
        assert_eq!(
            id == styles.style_for(paths[0].as_usize()),
            index == 0,
            "{index}"
        );
    }
    let circles = [("5", "5px"), ("5", "5px"), ("6", "6px")].map(|(r, expected)| {
        let circle = element(&mut dom, root, "circle", &[("r", r)]);
        dom.set_namespace(circle, crate::dom::NamespaceId::Svg);
        (circle, expected)
    });
    let styles = resolve(&dom, "", &[""]);
    for (circle, expected) in circles {
        assert_eq!(ext_text(&styles, circle, "r").as_deref(), Some(expected));
    }
}

#[test]
fn svg_presentation_attributes_substitute_vars() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let host = element(&mut dom, root, "div", &[("style", "--c: red")]);
    let rect = element(&mut dom, host, "rect", &[("fill", "var(--c)")]);
    dom.set_namespace(rect, NamespaceId::Svg);
    let styles = resolve(&dom, "", &[]);
    assert_eq!(
        ext_text(&styles, rect, "fill").as_deref(),
        Some("rgb(255, 0, 0)")
    );
}

#[test]
fn equal_html_hint_attributes_share_a_style() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let images = ["10", "10", "20"]
        .map(|width| element(&mut dom, root, "img", &[("width", width), ("height", "10")]));
    let styles = resolve(&dom, "", &["span:nth-child(even) { color: red }"]);
    assert_eq!(
        styles.style_for(images[0].as_usize()),
        styles.style_for(images[1].as_usize())
    );
    assert_ne!(
        styles.style_for(images[0].as_usize()),
        styles.style_for(images[2].as_usize())
    );
    assert_eq!(
        ext_text(&styles, images[0], "width").as_deref(),
        Some("10px")
    );
    assert_eq!(
        ext_text(&styles, images[2], "width").as_deref(),
        Some("20px")
    );
    let cells = ["1", "9"].map(|padding| {
        let table = element(&mut dom, root, "table", &[("cellpadding", padding)]);
        element(&mut dom, table, "td", &[])
    });
    let styles = resolve(&dom, "", &["span:nth-child(even) { color: red }"]);
    assert_eq!(
        ext_text(&styles, cells[0], "padding-left").as_deref(),
        Some("1px")
    );
    assert_eq!(
        ext_text(&styles, cells[1], "padding-left").as_deref(),
        Some("9px")
    );
}

#[test]
fn path_attribute_computes_like_chrome() {
    let cases = [
        ("M0,0L10,10,20,20z", "path(\"M 0 0 L 10 10 L 20 20 Z\")"),
        ("M0 0 L 10 10 x", "path(\"M 0 0 L 10 10\")"),
        ("M 0 0 L 5", "path(\"M 0 0\")"),
        ("garbage", "none"),
        ("path(\"M 0 0\")", "none"),
        ("inherit", "none"),
        ("none", "none"),
        ("", "none"),
    ];
    for (attr, expected) in cases {
        let mut dom = TestDom::new();
        let root = dom.root();
        let path = element(&mut dom, root, "path", &[("d", attr)]);
        dom.set_namespace(path, crate::dom::NamespaceId::Svg);
        let styles = resolve(&dom, "", &[""]);
        assert_eq!(
            ext_text(&styles, path, "d").as_deref(),
            Some(expected),
            "{attr}"
        );
        let styles = resolve(&dom, "", &["path { d: path('M 1 1') }"]);
        let authored = Some("path(\"M 1 1\")");
        assert_eq!(ext_text(&styles, path, "d").as_deref(), authored, "{attr}");
    }
}

#[test]
fn math_depth_resolves_against_its_parent() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let normal = element(&mut dom, root, "div", &[("class", "normal")]);
    let compact = element(&mut dom, root, "div", &[("class", "compact")]);
    let first = element(&mut dom, normal, "span", &[("class", "child")]);
    let second = element(&mut dom, compact, "span", &[("class", "child")]);
    let inherited = element(&mut dom, first, "b", &[]);
    let css = ".normal { math-depth: 2 } .compact { math-depth: 2; math-style: compact } .child { math-depth: auto-add }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(
        ext_text(&styles, normal, "math-depth").as_deref(),
        Some("2")
    );
    assert_eq!(
        ext_text(&styles, compact, "math-depth").as_deref(),
        Some("2")
    );
    assert_eq!(ext_text(&styles, first, "math-depth").as_deref(), Some("2"));
    assert_eq!(
        ext_text(&styles, second, "math-depth").as_deref(),
        Some("3")
    );
    assert_eq!(
        ext_text(&styles, inherited, "math-depth").as_deref(),
        Some("2")
    );
    assert_eq!(
        ext_text(&styles, normal, "math-style").as_deref(),
        Some("normal")
    );
    assert_eq!(
        ext_text(&styles, second, "math-style").as_deref(),
        Some("compact")
    );
}

#[test]
fn emphasis_style_inherits_parent_shape() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let vertical = element(&mut dom, root, "div", &[("class", "v")]);
    let inherited = element(&mut dom, vertical, "span", &[("class", "h")]);
    let own = element(&mut dom, vertical, "span", &[("class", "own")]);
    let css = ".v { writing-mode: vertical-rl; text-emphasis-style: filled } .h { writing-mode: horizontal-tb } .own { writing-mode: horizontal-tb; text-emphasis-style: filled }";
    let styles = resolve(&dom, "", &[css]);
    let emphasis = |node| ext_text(&styles, node, "text-emphasis-style");
    assert_eq!(emphasis(vertical).as_deref(), Some("sesame"));
    assert_eq!(emphasis(inherited).as_deref(), Some("sesame"));
    assert_eq!(emphasis(own).as_deref(), Some("circle"));
}

#[test]
fn attributes_share_by_the_tests_they_pass() {
    let mut css = String::from("[class^=\"x-\"] b { color: red } ");
    for i in 0..80 {
        css.push_str(&format!("[data-k=\"{i}\"] {{ color: red }} "));
    }
    let index = index_of(&css);
    assert!(index.attr_key_hashed);
    let mut dom = TestDom::new();
    let root = dom.root();
    let mut key = |attrs: &[(&str, &str)]| {
        let node = element(&mut dom, root, "p", attrs);
        let mut memo = AttrMemo::default();
        let scan = scan_node_attrs(&mut memo, &dom, &index, node, false, false);
        let first = scan.attr_key.expect("no structural attributes");
        let again = scan_node_attrs(&mut memo, &dom, &index, node, false, false);
        assert_eq!(again.attr_key, Some(first));
        (node, first)
    };
    let (plain, plain_key) = key(&[("class", "one")]);
    let (other, other_key) = key(&[("class", "two"), ("data-k", "none")]);
    let (icon, icon_key) = key(&[("class", "x-icon")]);
    let (menu, menu_key) = key(&[("class", "x-menu")]);
    assert_eq!((plain_key, other_key), (0, 0));
    assert_eq!(icon_key, menu_key);
    assert_ne!(icon_key, 0);
    assert!(same_referenced_attrs(&dom, &index, plain, other));
    assert!(same_referenced_attrs(&dom, &index, icon, menu));
    assert!(!same_referenced_attrs(&dom, &index, icon, plain));
    assert!(!same_referenced_attrs(&dom, &index, plain, icon));
}

#[test]
fn substring_attr_tests_do_not_merge_styles() {
    for css in [
        "[data-a=\"1\"]{color:rgb(255,0,0)}[data-b*=\"foo\" i]{color:rgb(0,0,255)}",
        "[data-b*=\"foo\" i]{color:rgb(0,0,255)}[data-a=\"1\"]{color:rgb(255,0,0)}",
    ] {
        let mut dom = TestDom::new();
        let root = dom.root();
        let first = element(&mut dom, root, "p", &[("data-b", "bar")]);
        let second = element(&mut dom, root, "p", &[("data-a", "1"), ("data-b", "bar")]);
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(color_of(&styles, first), Rgba8::BLACK, "{css}");
        assert_eq!(color_of(&styles, second), Rgba8([255, 0, 0, 255]), "{css}");
    }
    let mut dom = TestDom::new();
    let root = dom.root();
    let first = element(&mut dom, root, "p", &[("data-b", "bar")]);
    let first_i = element(&mut dom, first, "i", &[]);
    let second = element(&mut dom, root, "p", &[("data-a", "1"), ("data-b", "bar")]);
    let second_i = element(&mut dom, second, "i", &[]);
    let css = "[data-a=\"1\"] i { color: rgb(255, 0, 0) } \
                   [data-b*=\"foo\" i] { color: rgb(0, 0, 255) }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(color_of(&styles, first_i), Rgba8::BLACK);
    assert_eq!(color_of(&styles, second_i), Rgba8([255, 0, 0, 255]));
}

#[test]
fn quirks_mode_scope_matches_classes_case_insensitively() {
    let mut dom = TestDom::new();
    dom.quirks_mode = true;
    let root = dom.root();
    let scope = element(&mut dom, root, "div", &[("class", "foo")]);
    let child = element(&mut dom, scope, "p", &[]);
    let css = "@scope (.Foo) { p { color: rgb(255, 0, 0) } }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(color_of(&styles, child), Rgba8([255, 0, 0, 255]));
}

#[test]
fn quirks_value_rewrites_apply_to_sheets_and_style_attributes() {
    let css = "div { margin: 0 10; color: 123; border: 5 solid }";
    let mut standards = TestDom::new();
    let root = standards.root();
    let sheet_node = element(&mut standards, root, "div", &[]);
    let inline_node = element(
        &mut standards,
        root,
        "p",
        &[("style", "margin:0 10;color:123")],
    );
    let styles = resolve(&standards, "", &[css]);
    assert_eq!(color_of(&styles, sheet_node), Rgba8::BLACK);
    assert_eq!(color_of(&styles, inline_node), Rgba8::BLACK);
    assert_ne!(
        computed(&styles, sheet_node).margin[1],
        LengthPctAuto::Px(10.0)
    );
    assert_eq!(computed(&styles, sheet_node).border_width[0], 0.0);

    let mut quirks = TestDom::new();
    quirks.quirks_mode = true;
    let root = quirks.root();
    let sheet_node = element(&mut quirks, root, "div", &[]);
    let inline_node = element(
        &mut quirks,
        root,
        "p",
        &[("style", "margin:0 10;color:123")],
    );
    let styles = resolve(&quirks, "", &[css]);
    let expected = Rgba8([0, 1, 0x23, 255]);
    assert_eq!(color_of(&styles, sheet_node), expected);
    assert_eq!(color_of(&styles, inline_node), expected);
    assert_eq!(
        computed(&styles, sheet_node).margin[1],
        LengthPctAuto::Px(10.0)
    );
    assert_eq!(
        computed(&styles, inline_node).margin[1],
        LengthPctAuto::Px(10.0)
    );
    assert_eq!(computed(&styles, sheet_node).border_width[0], 0.0);
}

#[test]
fn url_values_resolve_from_sheet_dom_and_custom_properties() {
    let mut dom = TestDom::new();
    dom.resolve_base = Some("https://ex.com".into());
    let root = dom.root();
    let from_sheet = element(&mut dom, root, "div", &[]);
    let from_inline = element(
        &mut dom,
        root,
        "p",
        &[("style", "background-image: url(inline.png)")],
    );
    let from_var = element(&mut dom, root, "span", &[]);
    let css = "div { background-image: url(a.png) } \
                   span { --u: url(custom.png); background-image: var(--u) }";
    let resolve_url = |url: &str| Some(format!("https://sheet.example/{url}"));
    let resolve_url: UrlResolver<'_> = &resolve_url;
    let sheets = [AuthorSheet {
        css,
        owner: None,
        resolve_url: Some(resolve_url),
    }];
    let config = SandConfig::default();
    let media = DefaultMediaEnv::default();
    let styles = resolve_document_with_owners(&dom, &media, &DefaultFontMetrics, &config, &sheets);
    let image = |node| ext_text(&styles, node, "background-image");
    assert_eq!(
        image(from_sheet).as_deref(),
        Some("url(\"https://sheet.example/a.png\")")
    );
    assert_eq!(
        image(from_inline).as_deref(),
        Some("url(\"https://ex.com/inline.png\")")
    );
    assert_eq!(
        image(from_var).as_deref(),
        Some("url(\"https://sheet.example/custom.png\")")
    );
}

fn index_of(css: &str) -> RuleIndex {
    let media = DefaultMediaEnv::default();
    build_rule_index("", &[css], &media, &StyleLimits::default())
}

/// Attribute indices whose mixed hashes XOR to zero, so any split of them collides.
fn xor_dependent_attrs(names: &[String]) -> Vec<usize> {
    let mut basis: Vec<(u64, u128)> = Vec::new();
    for index in 0..names.len() {
        let mut value = 0u64;
        mix_attr_hash(&mut value, attr_test_hash(index as u32));
        value &= !1;
        let mut members = 1u128 << index;
        for &(other, other_members) in &basis {
            if value ^ other < value {
                value ^= other;
                members ^= other_members;
            }
        }
        if value == 0 {
            return (0..names.len()).filter(|i| members >> i & 1 == 1).collect();
        }
        basis.push((value, members));
    }
    Vec::new()
}

#[test]
fn colliding_overflow_attrs_do_not_share_descendant_styles() {
    let names: Vec<String> = (0..80).map(|i| format!("data-a{i}")).collect();
    let dependent = xor_dependent_attrs(&names);
    let (&lone, rest) = dependent.split_first().expect("80 values in 63 bits");
    let mut dom = TestDom::new();
    let document = dom.root();
    let root = element(&mut dom, document, "html", &[]);
    let attrs = |keep: &dyn Fn(usize) -> bool| -> Vec<(&str, &str)> {
        let kept = names.iter().enumerate().filter(|(i, _)| keep(*i));
        kept.map(|(_, name)| (name.as_str(), "")).collect()
    };
    element(&mut dom, root, "p", &attrs(&|_| true));
    let first = element(&mut dom, root, "div", &attrs(&|i| i == lone));
    let first_span = element(&mut dom, first, "span", &[]);
    let second = element(&mut dom, root, "div", &attrs(&|i| rest.contains(&i)));
    let second_span = element(&mut dom, second, "span", &[]);
    let mut css = String::new();
    for (i, name) in names.iter().enumerate() {
        let red = if i == lone { 255 } else { 0 };
        css.push_str(&format!("[{name}] span {{ color: rgb({red}, 0, 0) }} "));
    }
    let styles = resolve(&dom, "", &[&css]);
    assert_eq!(color_of(&styles, first_span), Rgba8([255, 0, 0, 255]));
    assert_eq!(color_of(&styles, second_span), Rgba8::BLACK);
}

#[test]
fn origins_layers_scope_and_conditions() {
    let mut dom = TestDom::new();
    let document = dom.root();
    let root = element(&mut dom, document, "html", &[]);
    let plain = element(&mut dom, root, "div", &[]);
    let inline = element(&mut dom, root, "div", &[("style", "display: grid")]);
    let styles = resolve(&dom, "div { display: block; }", &["div { display: flex; }"]);
    assert_eq!(computed(&styles, plain).display, DisplayMode::Flex);
    assert_eq!(computed(&styles, inline).display, DisplayMode::Grid);
    let styles = resolve(&dom, "", &["div { display: flex !important; }"]);
    assert_eq!(computed(&styles, inline).display, DisplayMode::Flex);
    let ua_imp = "div { display: block !important; }";
    let author_imp = "div { display: flex !important; }";
    let styles = resolve(&dom, ua_imp, &[author_imp]);
    assert_eq!(computed(&styles, plain).display, DisplayMode::Block);
    let id = element(&mut dom, root, "div", &[("id", "x"), ("class", "c")]);
    let sheets = ["div { display: block } .c { display: flex } #x { display: grid }"];
    assert_eq!(
        computed(&resolve(&dom, "", &sheets), id).display,
        DisplayMode::Grid
    );
    let sheets = ["div { display: block !important; display: flex; }"];
    assert_eq!(
        computed(&resolve(&dom, "", &sheets), id).display,
        DisplayMode::Block
    );
    let layered = "@layer base, theme; @layer base { div { display: block } } \
                       @layer theme { div { display: flex } }";
    assert_eq!(
        computed(&resolve(&dom, "", &[layered]), plain).display,
        DisplayMode::Flex
    );
    let important = "@layer base, theme; @layer base { div { display: grid !important } } \
                         @layer theme { div { display: flex !important } }";
    let styles = resolve(&dom, "", &[important]);
    assert_eq!(computed(&styles, plain).display, DisplayMode::Grid);
    let outer = element(&mut dom, root, "div", &[("class", "outer")]);
    let inner = element(&mut dom, outer, "div", &[("class", "inner")]);
    let span = element(&mut dom, inner, "span", &[]);
    let scoped = "@scope (.outer) { span { display: block } } \
                      @scope (.inner) { span { display: flex } }";
    let styles = resolve(&dom, "", &[scoped]);
    assert_eq!(computed(&styles, span).display, DisplayMode::Flex);
    let limited = "@scope (.outer) to (.inner) { span { display: grid } }";
    assert_eq!(
        computed(&resolve(&dom, "", &[limited]), span).display,
        DisplayMode::Inline
    );
    let css = "@media (min-width: 1000px) { div { display: flex } } \
                   @media (prefers-color-scheme: dark) { div { color: rgb(255, 255, 255) } } \
                   @supports (display: grid) { div { width: 10px } }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(computed(&styles, plain).display, DisplayMode::Flex);
    assert_eq!(computed(&styles, plain).width, LengthPctAuto::Px(10.0));
    assert_eq!(color_of(&styles, plain), Rgba8::BLACK);
    let media = DefaultMediaEnv {
        width: 800.0,
        dark: true,
        ..Default::default()
    };
    let config = SandConfig::default();
    let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[css]);
    assert_eq!(computed(&styles, plain).display, DisplayMode::Inline);
    assert_eq!(color_of(&styles, plain), Rgba8::WHITE);
}

#[test]
fn vars_calc_and_borders() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let node = element(&mut dom, root, "div", &[]);
    let css = "div { --accent: rgb(1, 2, 3); color: var(--accent); \
                   background-color: var(--missing, rgb(0, 0, 255)); }";
    let styles = resolve(&dom, "", &[css]);
    let boxed = computed(&styles, node);
    assert_eq!(color_of(&styles, node), Rgba8::rgba(1, 2, 3, 255));
    assert_eq!(
        styles
            .pool
            .color_rgba8(styles.pool.paint(boxed.paint).background_color),
        Rgba8::rgba(0, 0, 255, 255)
    );
    let cycle = "div { color: rgb(0, 0, 255); color: var(--x); \
                     --x: var(--y); --y: var(--x); }";
    assert_eq!(color_of(&resolve(&dom, "", &[cycle]), node), Rgba8::BLACK);
    let units = "div { font-size: 20px; width: calc(10px + 50%); height: 2em; \
                     margin-top: 2rem; padding-left: 10vw; }";
    let styles = resolve(&dom, "", &[units]);
    let boxed = computed(&styles, node);
    assert_eq!(
        boxed.width,
        LengthPctAuto::Calc {
            px: 10.0,
            pct: 50.0
        }
    );
    assert_eq!(boxed.height, LengthPctAuto::Px(40.0));
    assert_eq!(boxed.margin[0], LengthPctAuto::Px(40.0));
    assert_eq!(boxed.padding[3], LengthPct::Px(128.0));
    let solid = element(&mut dom, root, "div", &[("class", "solid")]);
    let none = element(&mut dom, root, "div", &[("class", "none")]);
    let mixed = element(&mut dom, root, "div", &[("class", "mixed")]);
    let border = ".solid { border-width: 5px; border-style: solid; } \
                      .none { border-width: 5px; border-style: none; } \
                      .mixed { border-width: 4px; border-style: solid none solid none; }";
    let styles = resolve(&dom, "", &[border]);
    assert_eq!(computed(&styles, solid).border_width, [5.0; 4]);
    let none_box = computed(&styles, none);
    assert_eq!(none_box.border_width, [0.0; 4]);
    assert_eq!(computed(&styles, mixed).border_width, [4.0, 0.0, 4.0, 0.0]);
}

#[test]
fn rem_uses_computed_root_font_size() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let html = element(&mut dom, root, "html", &[]);
    let div = element(&mut dom, html, "div", &[]);
    let css = "html { font-size: 62.5%; } div { width: 2rem; }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(computed(&styles, div).width, LengthPctAuto::Px(20.0));
    let css = "html { font-size: 3rem; width: 2rem; line-height: 2rem; }";
    let styles = resolve(&dom, "", &[css]);
    let root_box = computed(&styles, html);
    assert_eq!(root_box.font_size, 48.0);
    assert_eq!(root_box.width, LengthPctAuto::Px(96.0));
    assert_eq!(root_box.line_height_px(1.0), Some(96.0));
}

#[test]
fn hints_inheritance_and_logical() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let cell = element(&mut dom, root, "td", &[("width", "50%")]);
    let parent = element(&mut dom, root, "div", &[]);
    let child = element(&mut dom, parent, "span", &[]);
    let reset = element(&mut dom, parent, "span", &[("class", "reset")]);
    let css = "div { color: rgb(10, 20, 30); font-size: 20px; \
                   background-color: rgb(1, 2, 3); } \
                   .reset { font-size: initial; color: inherit; }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(computed(&styles, cell).width, LengthPctAuto::Pct(50.0));
    let child_box = computed(&styles, child);
    assert_eq!(color_of(&styles, child), Rgba8::rgba(10, 20, 30, 255));
    assert_eq!(child_box.font_size, 20.0);
    assert_eq!(
        styles
            .pool
            .color_rgba8(styles.pool.paint(child_box.paint).background_color),
        Rgba8::TRANSPARENT
    );
    assert_eq!(computed(&styles, reset).font_size, 16.0);
    let styles = resolve(&dom, "", &["td { width: 80px; }"]);
    assert_eq!(computed(&styles, cell).width, LengthPctAuto::Px(80.0));
    let ltr = element(&mut dom, root, "div", &[("class", "ltr")]);
    let rtl = element(&mut dom, root, "div", &[("class", "rtl")]);
    let logical = ".ltr { margin-inline-start: 10px; padding-inline-end: 4px; } \
                       .rtl { direction: rtl; margin-inline-start: 10px; \
                       padding-inline-end: 4px; }";
    let styles = resolve(&dom, "", &[logical]);
    let ltr_box = computed(&styles, ltr);
    assert_eq!(ltr_box.margin[3], LengthPctAuto::Px(10.0));
    let ltr_pad = ltr_box.padding[1];
    assert_eq!(ltr_pad, LengthPct::Px(4.0));
    let rtl_box = computed(&styles, rtl);
    assert_eq!(rtl_box.direction, Direction::Rtl);
    assert_eq!(rtl_box.margin[1], LengthPctAuto::Px(10.0));
    let rtl_pad = rtl_box.padding[3];
    assert_eq!(rtl_pad, LengthPct::Px(4.0));
}

#[test]
fn style_sharing_and_restyle() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = element(&mut dom, root, "div", &[]);
    let first = element(&mut dom, parent, "span", &[("class", "a")]);
    let second = element(&mut dom, parent, "span", &[("class", "a")]);
    let third = element(&mut dom, parent, "span", &[("class", "b")]);
    let inline = element(
        &mut dom,
        parent,
        "span",
        &[("class", "a"), ("style", "display: block")],
    );
    let css = ".a { display: flex; color: rgb(1, 2, 3); } .b { display: grid; }";
    let styles = resolve(&dom, "", &[css]);
    let shared = styles.style_for(second.as_usize());
    assert_eq!(styles.style_for(first.as_usize()), shared);
    assert_ne!(styles.style_for(third.as_usize()), shared);
    assert_eq!(computed(&styles, first).display, DisplayMode::Flex);
    assert_eq!(computed(&styles, inline).display, DisplayMode::Block);
    let structural = ".a { display: flex; } span:first-child { color: rgb(9, 9, 9); }";
    let styles = resolve(&dom, "", &[structural]);
    assert_eq!(color_of(&styles, first), Rgba8::rgba(9, 9, 9, 255));
    assert_eq!(color_of(&styles, second), Rgba8::BLACK);
    let row = element(&mut dom, root, "tr", &[]);
    let hinted = element(&mut dom, row, "td", &[("width", "50%")]);
    let plain = element(&mut dom, row, "td", &[]);
    let styles = resolve(&dom, "", &[]);
    assert_eq!(computed(&styles, hinted).width, LengthPctAuto::Pct(50.0));
    assert_eq!(computed(&styles, plain).width, LengthPctAuto::Auto);
    let container = element(&mut dom, root, "div", &[("class", "box")]);
    let a = element(&mut dom, container, "span", &[("class", "a")]);
    let b = element(&mut dom, container, "span", &[("class", "b")]);
    let sheets = [".box { color: rgb(10, 20, 30); } .a { display: flex; } \
                       .b { display: grid; } span { width: 10px; }"];
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let config = SandConfig::default();
    let mut styles = resolve_document(&dom, &media, &fonts, &config, &sheets);
    dom.set_attr(a, "class", "b");
    dom.set_attr(b, "style", "display: block");
    let index = build_rule_index(&config.ua_stylesheet, &sheets, &media, &config.limits);
    restyle_subtree(
        &dom,
        container,
        &mut styles,
        &media,
        &fonts,
        &index,
        &config,
    );
    let fresh = resolve_document(&dom, &media, &fonts, &config, &sheets);
    for index in 0..dom.node_count() {
        let left = computed(&styles, NodeId(index as u32));
        let right = computed(&fresh, NodeId(index as u32));
        assert_eq!(left.display, right.display, "node {index} display");
        assert_eq!(left.width, right.width, "node {index} width");
        let left_color = styles.pool.color_rgba8(styles.pool.paint(left.paint).color);
        let right_color = fresh.pool.color_rgba8(fresh.pool.paint(right.paint).color);
        assert_eq!(left_color, right_color, "node {index} color");
    }
}

#[test]
fn sharing_keys_separate_languages() {
    let red = Rgba8::rgba(255, 0, 0, 255);
    let mut dom = TestDom::new();
    let root = dom.root();
    let container = element(&mut dom, root, "div", &[]);
    let fr = element(&mut dom, container, "div", &[("lang", "fr")]);
    let en = element(&mut dom, container, "div", &[("lang", "en")]);
    let fr_child = element(&mut dom, fr, "p", &[]);
    let en_child = element(&mut dom, en, "p", &[]);
    let css = "div:lang(fr), p:lang(fr) { color: rgb(255, 0, 0); }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(color_of(&styles, fr), red);
    assert_eq!(color_of(&styles, en), Rgba8::BLACK);
    assert_eq!(color_of(&styles, fr_child), red);
    assert_eq!(color_of(&styles, en_child), Rgba8::BLACK);
}

#[test]
fn sharing_keys_separate_class_and_style_attributes() {
    let red = Rgba8::rgba(255, 0, 0, 255);
    let mut dom = TestDom::new();
    let root = dom.root();
    let container = element(&mut dom, root, "div", &[]);
    let empty = element(&mut dom, container, "p", &[("class", "")]);
    let absent = element(&mut dom, container, "p", &[]);
    let styles = resolve(&dom, "", &["[class] { color: rgb(255, 0, 0); }"]);
    assert_eq!(color_of(&styles, empty), red);
    assert_eq!(color_of(&styles, absent), Rgba8::BLACK);
    let mut dom = TestDom::new();
    let root = dom.root();
    let container = element(&mut dom, root, "div", &[]);
    let single = element(&mut dom, container, "p", &[("class", "a b")]);
    let double = element(&mut dom, container, "p", &[("class", "a  b")]);
    let styles = resolve(&dom, "", &["[class=\"a b\"] { color: rgb(255, 0, 0); }"]);
    assert_eq!(color_of(&styles, single), red);
    assert_eq!(color_of(&styles, double), Rgba8::BLACK);
    let mut dom = TestDom::new();
    let root = dom.root();
    let container = element(&mut dom, root, "div", &[]);
    let styled = element(&mut dom, container, "div", &[("style", "")]);
    let plain = element(&mut dom, container, "div", &[]);
    let a = element(&mut dom, styled, "span", &[]);
    let b = element(&mut dom, plain, "span", &[]);
    let styles = resolve(&dom, "", &["div[style] span { color: rgb(255, 0, 0); }"]);
    assert_eq!(color_of(&styles, a), red);
    assert_eq!(color_of(&styles, b), Rgba8::BLACK);
}

#[test]
fn sharing_keys_separate_namespaces() {
    let red = Rgba8::rgba(255, 0, 0, 255);
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = element(&mut dom, root, "div", &[]);
    let html = element(&mut dom, parent, "title", &[]);
    let svg = element(&mut dom, parent, "title", &[]);
    dom.set_namespace(svg, NamespaceId::Svg);
    let ua = "@namespace url(http://www.w3.org/1999/xhtml); title { display: none; }";
    let styles = resolve(&dom, ua, &[]);
    assert_eq!(computed(&styles, html).display, DisplayMode::None);
    assert_eq!(computed(&styles, svg).display, DisplayMode::Inline);
    let mut dom = TestDom::new();
    let root = dom.root();
    let container = element(&mut dom, root, "div", &[]);
    let html_wrap = element(&mut dom, container, "div", &[]);
    let svg_wrap = element(&mut dom, container, "div", &[]);
    let html_a = element(&mut dom, html_wrap, "a", &[]);
    let svg_a = element(&mut dom, svg_wrap, "a", &[]);
    dom.set_namespace(svg_a, NamespaceId::Svg);
    let html_span = element(&mut dom, html_a, "span", &[]);
    let svg_span = element(&mut dom, svg_a, "span", &[]);
    let css = "@namespace s url(http://www.w3.org/2000/svg); s|a span { color: rgb(255, 0, 0); }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(color_of(&styles, html_span), Rgba8::BLACK);
    assert_eq!(color_of(&styles, svg_span), red);
}

#[test]
fn document_sheet_ignores_host_context_even_with_hosts() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let container = element(&mut dom, root, "div", &[]);
    let dark = element(&mut dom, container, "div", &[("class", "dark")]);
    let light = element(&mut dom, container, "div", &[("class", "light")]);
    let a = element(&mut dom, dark, "span", &[("class", "b")]);
    let b = element(&mut dom, light, "span", &[("class", "b")]);
    dom.test_hosts = vec![a, b];
    let css = ":host-context(.dark).b { color: rgb(255, 0, 0); }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(color_of(&styles, a), Rgba8::BLACK);
    assert_eq!(color_of(&styles, b), Rgba8::BLACK);

    // Only the :host branch fails: the rest of the selector still applies to hosts.
    let red = Rgba8::rgba(255, 0, 0, 255);
    for css in [
        ".b:not(:host) { color: rgb(255, 0, 0) }",
        ":is(:host, .b) { color: rgb(255, 0, 0) }",
        "@scope (:is(:host, .dark, .light)) { .b { color: rgb(255, 0, 0) } }",
    ] {
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(color_of(&styles, a), red, "{css}");
        assert_eq!(color_of(&styles, b), red, "{css}");
    }
    let css = "@scope (:host) { :scope { color: rgb(255, 0, 0) } }";
    assert_eq!(color_of(&resolve(&dom, "", &[css]), a), Rgba8::BLACK);

    // Document sheets have no shadow-tree scope, so :host() and ::slotted() match nothing.
    let css = ":host(.dark) { color: rgb(255, 0, 0) } \
                   ::slotted(.b) { color: rgb(255, 0, 0) } \
                   ::slotted(.b)::before { content: \"x\" }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(color_of(&styles, a), Rgba8::BLACK);
    assert_eq!(color_of(&styles, b), Rgba8::BLACK);
    assert!(styles
        .pseudo_style_for(a.as_usize(), PseudoElement::Before)
        .is_none());
}

#[test]
fn escaped_layer_names_do_not_alias_anonymous_or_nested_layers() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let x = element(&mut dom, root, "div", &[("class", "x")]);
    let green = Rgba8::rgba(0, 128, 0, 255);
    let anon_alias = "@layer { .x { color: rgb(255, 0, 0); } } \
                          @layer mid { .x { color: rgb(0, 0, 255); } } \
                          @layer \\#0 { .x { color: rgb(0, 128, 0); } }";
    assert_eq!(color_of(&resolve(&dom, "", &[anon_alias]), x), green);
    let dot_alias = "@layer a\\.b { .x { color: rgb(255, 0, 0); } } \
                         @layer mid { .x { color: rgb(0, 0, 255); } } \
                         @layer a.b { .x { color: rgb(0, 128, 0); } }";
    assert_eq!(color_of(&resolve(&dom, "", &[dot_alias]), x), green);
}

#[test]
fn scope_specificity_precedes_proximity() {
    let red = Rgba8::rgba(255, 0, 0, 255);
    let blue = Rgba8::rgba(0, 0, 255, 255);
    let mut dom = TestDom::new();
    let root = dom.root();
    let card = element(&mut dom, root, "div", &[("class", "card")]);
    let inside = element(&mut dom, card, "span", &[("id", "x")]);
    let outside = element(&mut dom, root, "span", &[("id", "x")]);
    let css = "@scope (.card) { #x { color: rgb(255, 0, 0); } } \
                   span { color: rgb(0, 0, 255); }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(color_of(&styles, inside), red);
    assert_eq!(color_of(&styles, outside), blue);
    let mut dom = TestDom::new();
    let root = dom.root();
    let card = element(&mut dom, root, "div", &[("class", "card")]);
    let child = element(&mut dom, card, "span", &[]);
    let css = "@scope (.card) { span { color: rgb(255, 0, 0); } } \
                   span { color: rgb(0, 0, 255); }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(color_of(&styles, child), red);
}

#[test]
fn scope_donut_and_scope_limit_use_active_root() {
    let red = Rgba8::rgba(255, 0, 0, 255);
    let mut dom = TestDom::new();
    let root = dom.root();
    let outer = element(&mut dom, root, "div", &[("class", "card")]);
    let p_outer = element(&mut dom, outer, "p", &[]);
    let inner = element(&mut dom, outer, "div", &[("class", "card")]);
    let p_inner = element(&mut dom, inner, "p", &[]);
    let outside = element(&mut dom, root, "p", &[]);
    let css = "@scope (.card) to (.card) { p { color: rgb(255, 0, 0); } }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(color_of(&styles, p_outer), red);
    assert_eq!(color_of(&styles, p_inner), red);
    assert_eq!(color_of(&styles, outside), Rgba8::BLACK);
    let mut dom = TestDom::new();
    let root = dom.root();
    let card = element(&mut dom, root, "div", &[("class", "card")]);
    let stop = element(&mut dom, card, "div", &[("class", "stop")]);
    let stopped_p = element(&mut dom, stop, "p", &[]);
    let deep = element(&mut dom, card, "div", &[]);
    let deep_p = element(&mut dom, deep, "p", &[]);
    let css = "@scope (.card) to (:scope > .stop) { p { color: rgb(255, 0, 0); } }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(color_of(&styles, stopped_p), Rgba8::BLACK);
    assert_eq!(color_of(&styles, deep_p), red);
    let mut dom = TestDom::new();
    let root = dom.root();
    let outer = element(&mut dom, root, "div", &[("class", "card")]);
    let inner = element(&mut dom, outer, "div", &[("class", "card")]);
    let stop = element(&mut dom, inner, "div", &[("class", "stop")]);
    let stopped = element(&mut dom, stop, "p", &[]);
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(color_of(&styles, stopped), red);
}

#[test]
fn seen_buckets_dedup_repeated_buckets_past_limit() {
    let arena: Vec<u32> = (0..10u32).flat_map(|i| [i, 100 + i]).collect();
    let buckets: Vec<&[u32]> = (0..10).map(|i| &arena[i * 2..i * 2 + 2]).collect();
    let mut out = Candidates::new();
    let mut epoch = Vec::new();
    let mut seen = SeenBuckets::new(&mut epoch, 1, &arena);
    for &bucket in &buckets[..9] {
        seen.add(&mut out, bucket);
    }
    for _ in 0..1000 {
        seen.add(&mut out, buckets[8]);
    }
    seen.add(&mut out, buckets[9]);
    assert_eq!(out.len(), 20);
    assert!(seen.overflow);
}

#[test]
fn targeted_restyle_skips_unused_class_and_unrelated_trees() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let toggle = element(&mut dom, root, "div", &[("class", "toggle")]);
    let panel = element(&mut dom, toggle, "div", &[("class", "panel")]);
    let other = element(&mut dom, root, "div", &[("class", "other")]);
    let leaf = element(&mut dom, other, "span", &[]);
    let css = ".panel { display: flex; } .open .panel { display: block; }";
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let limits = StyleLimits::default();
    let index = build_rule_index("", &[css], &media, &limits);
    let mut styles = resolve(&dom, "", &[css]);
    let leaf_style = styles.style_for(leaf.as_usize());
    assert_eq!(computed(&styles, panel).display, DisplayMode::Flex);
    let env = resolve_env(&media, &fonts);
    let unused = styles.restyle_for_class_change(&dom, &index, toggle, "unused", env, &limits);
    assert_eq!(unused, 0);
    dom.set_attr(toggle, "class", "toggle open");
    let count = styles.restyle_for_class_change(&dom, &index, toggle, "open", env, &limits);
    assert_eq!(count, 2);
    assert_eq!(computed(&styles, panel).display, DisplayMode::Block);
    assert_eq!(styles.style_for(leaf.as_usize()), leaf_style);
}

#[test]
fn non_inherited_class_change_prunes_descendants() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let card = element(&mut dom, root, "div", &[("class", "card")]);
    let child = element(&mut dom, card, "div", &[("class", "child")]);
    let css = ".card.open { background-color: rgb(30, 41, 59); }";
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let limits = StyleLimits::default();
    let index = build_rule_index("", &[css], &media, &limits);
    let mut styles = resolve(&dom, "", &[css]);
    let child_style = styles.style_for(child.as_usize());
    dom.set_attr(card, "class", "card open");
    let env = resolve_env(&media, &fonts);
    let count = styles.restyle_for_class_change(&dom, &index, card, "open", env, &limits);
    assert_eq!(count, 1);
    assert_eq!(styles.style_for(child.as_usize()), child_style);
}

#[test]
fn inherit_keyword_and_inline_inherit_block_pruning() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let card = element(&mut dom, root, "div", &[("class", "card")]);
    let child = element(
        &mut dom,
        card,
        "div",
        &[("style", "background-color: inherit")],
    );
    let css = ".card.open { background-color: rgb(10, 20, 30); }";
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let limits = StyleLimits::default();
    let index = build_rule_index("", &[css], &media, &limits);
    assert!(index_of(".child { background-color: inherit }").has_non_inherited_inherit_keyword);
    let mut styles = resolve(&dom, "", &[css]);
    dom.set_attr(card, "class", "card open");
    let env = resolve_env(&media, &fonts);
    let count = styles.restyle_for_class_change(&dom, &index, card, "open", env, &limits);
    assert!(count > 1);
    let paint = styles.pool.paint(computed(&styles, child).paint);
    assert_eq!(
        styles.pool.color_rgba8(paint.background_color),
        Rgba8([10, 20, 30, 255])
    );
}

#[test]
fn pass_counters_reset_between_restyles() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let node = element(&mut dom, root, "div", &[]);
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let config = SandConfig::default();
    let mut styles = resolve_document(&dom, &media, &fonts, &config, &[]);
    let css1 = "div { --base: 1234; --x: var(--base) var(--base) }";
    let index = build_rule_index(&config.ua_stylesheet, &[css1], &media, &config.limits);
    restyle_subtree(&dom, root, &mut styles, &media, &fonts, &index, &config);
    let Some(atom) = styles.pool.lookup_atom("--x") else {
        panic!("atom");
    };
    let value = |styles: &DocumentStyles| {
        let id = styles.style_for(node.as_usize());
        let custom = styles.pool.get(id).custom_props;
        styles.pool.get_custom_prop(custom, atom).map(str::to_owned)
    };
    assert_eq!(value(&styles).as_deref(), Some("1234 1234"));
    let css2 = "div { --base: 5678; --x: var(--base) var(--base) }";
    let index = build_rule_index(&config.ua_stylesheet, &[css2], &media, &config.limits);
    restyle_subtree(&dom, root, &mut styles, &media, &fonts, &index, &config);
    assert_eq!(value(&styles).as_deref(), Some("5678 5678"));
}

#[test]
fn document_index_resolve_matches_unfiltered_index() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let card = element(&mut dom, root, "div", &[("class", "card")]);
    let child = element(&mut dom, card, "p", &[]);
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let config = SandConfig::default();
    let sheets = [
        ".card p { color: rgb(1, 2, 3) }",
        ".missing { color: rgb(4, 5, 6) }",
        ".ghost .other { display: flex }",
    ];
    let filtered = DocumentIndex::build(&dom, &media, &config, &sheets);
    let stats = filtered.stats();
    let index = build_rule_index(&config.ua_stylesheet, &sheets, &media, &config.limits);
    assert!(
        stats.rules < index.rules.len(),
        "presence drops absent rules"
    );
    let through = filtered.resolve(&fonts);
    let direct = resolve_document_with_index(&dom, &index, &media, &fonts, &config);
    for node in 0..dom.node_count() {
        let id = NodeId(node as u32);
        let left = computed(&through, id);
        let right = computed(&direct, id);
        assert_eq!(left.display, right.display, "node {node} display");
        assert_eq!(left.width, right.width, "node {node} width");
        assert_eq!(color_of(&through, id), color_of(&direct, id), "node {node}");
    }
    assert_eq!(color_of(&through, child), Rgba8::rgba(1, 2, 3, 255));
}

#[test]
fn restyle_subtree_reuses_index_media_queries() {
    struct CountMedia {
        inner: DefaultMediaEnv,
        width_calls: Cell<usize>,
    }
    impl MediaEnv for CountMedia {
        fn viewport_width(&self) -> f32 {
            self.width_calls.set(self.width_calls.get() + 1);
            self.inner.viewport_width()
        }
        fn viewport_height(&self) -> f32 {
            self.inner.viewport_height()
        }
    }
    let mut dom = TestDom::new();
    let root = dom.root();
    let div = element(&mut dom, root, "div", &[("class", "a")]);
    let css: String = (0..50)
        .map(|i| format!("@media (min-width: {}px) {{ .a {{ color: red }} }}", i + 1))
        .collect();
    let config = SandConfig::default();
    let media = CountMedia {
        inner: DefaultMediaEnv::default(),
        width_calls: Cell::new(0),
    };
    let index = build_rule_index(
        &config.ua_stylesheet,
        &[css.as_str()],
        &media,
        &config.limits,
    );
    let mut styles =
        resolve_document_with_index(&dom, &index, &media, &DefaultFontMetrics, &config);
    dom.set_attr(div, "class", "b");
    restyle_subtree(
        &dom,
        dom.root(),
        &mut styles,
        &media,
        &DefaultFontMetrics,
        &index,
        &config,
    );
    let after_first = media.width_calls.get();
    restyle_subtree(
        &dom,
        dom.root(),
        &mut styles,
        &media,
        &DefaultFontMetrics,
        &index,
        &config,
    );
    // Each restyle reads the viewport twice in resolve_env; the preludes stay in the index.
    let extra = media.width_calls.get() - after_first;
    assert!(extra <= 2, "restyle re-evaluated {extra} media preludes");
}

#[test]
fn long_adjacent_var_values_resolve_for_every_element() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let host = element(&mut dom, root, "div", &[("class", "host")]);
    let mut css = String::from(":root { --b0: xxxxxxxxxxxxxxxx;");
    for i in 1..=14 {
        css.push_str(&format!("--b{i}: var(--b{})var(--b{});", i - 1, i - 1));
    }
    css.push_str("} span { font-family: var(--b14) }");
    let mut kids = Vec::new();
    for i in 0..20 {
        kids.push(element(
            &mut dom,
            host,
            "span",
            &[("class", &format!("c{i}"))],
        ));
    }
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let config = SandConfig::default();
    let index = build_rule_index("", &[css.as_str()], &media, &config.limits);
    let mut styles = resolve_document_with_index(&dom, &index, &media, &fonts, &config);
    restyle_subtree(&dom, host, &mut styles, &media, &fonts, &index, &config);
    let resolved = kids
        .iter()
        .filter(|&&kid| computed(&styles, kid).font_family != FontFamilyId(0))
        .count();
    assert_eq!(resolved, kids.len());
}

#[test]
fn full_color_table_survives_restyle() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let node = element(&mut dom, root, "div", &[("class", "a")]);
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let config = SandConfig::default();
    let css1 = ".a { color: rgba(0, 0, 0, 0.293); }";
    let css2 = ".a { color: rgba(0, 0, 0, 0.293); background-color: red; }";
    let mut styles = resolve_document(&dom, &media, &fonts, &config, &[css1]);
    let index = build_rule_index(&config.ua_stylesheet, &[css2], &media, &config.limits);
    let id = styles.style_for(node.as_usize());
    let before = styles.pool.paint(computed(&styles, node).paint).color;
    assert!(before.is_full());
    let expected = Some("rgba(0, 0, 0, 0.293)");
    assert_eq!(
        styles.pool.serialize_property(id, "color").as_deref(),
        expected
    );
    restyle_subtree(&dom, root, &mut styles, &media, &fonts, &index, &config);
    let id = styles.style_for(node.as_usize());
    let after = styles.pool.paint(computed(&styles, node).paint).color;
    assert_eq!(after, before);
    assert_eq!(
        styles.pool.serialize_property(id, "color").as_deref(),
        expected
    );
    assert_eq!(
        styles
            .pool
            .serialize_property(id, "background-color")
            .as_deref(),
        Some("rgb(255, 0, 0)")
    );
}

#[test]
fn pseudo_element_before_style() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let btn = element(&mut dom, root, "div", &[("class", "btn")]);
    let css = ".btn::before { content: \"hi\"; color: #ff0000; display: inline-block; }";
    let styles = resolve(&dom, "", &[css]);
    let before = styles
        .pseudo_style_for(btn.as_usize(), PseudoElement::Before)
        .unwrap();
    let boxed = *styles.pool.get(before);
    assert_eq!(boxed.display, DisplayMode::InlineBlock);
    assert_eq!(color_of(&styles, btn), Rgba8::BLACK);
    let color = styles
        .pool
        .color_rgba8(styles.pool.paint(boxed.paint).color);
    assert_eq!(color, Rgba8::rgba(255, 0, 0, 255));
    let rare = styles.pool.rare_layout(boxed.rare_layout);
    assert_eq!(styles.pool.content(rare.content).to_css(), "\"hi\"");
    assert_ne!(styles.style_for(btn.as_usize()), before);
    assert!(styles
        .pseudo_style_for(btn.as_usize(), PseudoElement::After)
        .is_none());
}

#[test]
fn registered_non_inheriting_property_uses_initial_value() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = element(&mut dom, root, "div", &[("class", "parent")]);
    let child = element(&mut dom, parent, "div", &[("class", "child")]);
    let css = "@property --accent { syntax: \"<color>\"; inherits: false; \
                   initial-value: #ff0000; } \
                   .parent { --accent: #00ff00; } .child { color: var(--accent); }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(color_of(&styles, child), Rgba8::rgba(255, 0, 0, 255));
}

#[test]
fn pseudo_gating_skips_rules_without_content() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let div = element(&mut dom, root, "div", &[]);
    let styles = resolve(&dom, "", &["*, ::before, ::after { color: red; }"]);
    assert!(styles.pseudo_styles.is_empty());
    assert_eq!(color_of(&styles, div), Rgba8::rgba(255, 0, 0, 255));
}

#[test]
fn pseudo_and_element_matching_agree() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let div = element(&mut dom, root, "div", &[("class", "x")]);
    let css = ".x, .x::before { color: #ff0000; } .x::before { content: \"hi\"; }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(color_of(&styles, div), Rgba8::rgba(255, 0, 0, 255));
    let before = styles
        .pseudo_style_for(div.as_usize(), PseudoElement::Before)
        .unwrap();
    let boxed = *styles.pool.get(before);
    assert_eq!(
        styles
            .pool
            .color_rgba8(styles.pool.paint(boxed.paint).color),
        Rgba8::rgba(255, 0, 0, 255)
    );
}

#[test]
fn pseudo_element_rule_prunes_by_ancestor_mask() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let here = element(&mut dom, root, "div", &[("class", "here")]);
    let p_here = element(&mut dom, here, "p", &[]);
    let other = element(&mut dom, root, "div", &[("class", "other")]);
    let p_other = element(&mut dom, other, "p", &[]);
    let css = ".missing p::before { content: \"no\"; color: #ff0000; } \
                   .here p::before { content: \"yes\"; color: #00ff00; }";
    let styles = resolve(&dom, "", &[css]);
    assert!(styles
        .pseudo_style_for(p_other.as_usize(), PseudoElement::Before)
        .is_none());
    let before = styles
        .pseudo_style_for(p_here.as_usize(), PseudoElement::Before)
        .unwrap();
    let boxed = *styles.pool.get(before);
    assert_eq!(
        styles
            .pool
            .color_rgba8(styles.pool.paint(boxed.paint).color),
        Rgba8::rgba(0, 255, 0, 255)
    );
}

#[test]
fn pseudo_without_content_is_dropped_after_the_shared_match() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let p = element(&mut dom, root, "p", &[]);
    let styles = resolve(&dom, "", &["p { } p::before { color: #ff0000; }"]);
    assert!(styles
        .pseudo_style_for(p.as_usize(), PseudoElement::Before)
        .is_none());
    let styles = resolve(
        &dom,
        "",
        &["p { } p::before { content: \"hi\"; color: #ff0000; }"],
    );
    let before = styles
        .pseudo_style_for(p.as_usize(), PseudoElement::Before)
        .unwrap();
    let boxed = *styles.pool.get(before);
    assert_eq!(
        styles
            .pool
            .color_rgba8(styles.pool.paint(boxed.paint).color),
        Rgba8::rgba(255, 0, 0, 255)
    );
}

#[test]
fn post_and_pseudo_caches_do_not_alias() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let node = element(&mut dom, root, "p", &[]);
    let matched = [(1u32, 2u16)];
    let mut post = MatchTable::default();
    post.prepare(4);
    let mut pseudo = MatchTable::default();
    pseudo.prepare(4);
    let post_key = MatchKey {
        hash: 9,
        extra: 0,
        container_chain: 0,
        parent_style: StyleId::INITIAL,
        node,
        flags: match_flags(ParentFacts::PLAIN, false, 0, 0),
        matched: &matched,
    };
    post.store(post_key, StyleId(7));
    assert_eq!(pseudo.lookup(&dom, &post_key), None);
    let pseudo_key = MatchKey {
        flags: match_flags(ParentFacts::PLAIN, false, 1, 0),
        ..post_key
    };
    pseudo.store(pseudo_key, StyleId(8));
    assert_eq!(post.lookup(&dom, &post_key), Some(StyleId(7)));
    assert_eq!(pseudo.lookup(&dom, &pseudo_key), Some(StyleId(8)));
}

#[test]
fn zero_hash_keys_miss_empty_caches() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let node = element(&mut dom, root, "div", &[]);
    let media = DefaultMediaEnv::default();
    let limits = StyleLimits::default();
    let index = build_rule_index("", &[], &media, &limits);
    let env = resolve_env(&media, &DefaultFontMetrics);
    let presence = scan_doc_presence(&dom);
    let mut resolver = Resolver::new_with_presence(&dom, &index, &limits, env, false, presence);
    let key = ShareKey {
        ctx: ContextKey {
            parent_equiv: 0,
            parent_facts: ParentFacts::PLAIN,
            state: ElementState::EMPTY,
            lang_hash: 0,
            attr_hash: 0,
            pos_bits: 0,
            container_chain: 0,
        },
        parent_style: StyleId::INITIAL,
        fingerprint: 0,
        inline_hash: 0,
    };
    assert_eq!(share_slot(&key), 0);
    let mut styles = DocumentStyles::default();
    assert_eq!(
        resolver.lookup_share(0, &key, node, false, &mut styles),
        u64::MAX
    );
    let len = resolver.cache.share_cache.len();
    reset_cache_slots(&mut resolver.cache.share_cache, len, None);
    assert_eq!(
        resolver.lookup_share(0, &key, node, false, &mut styles),
        u64::MAX
    );
    let first = resolver.equiv_for(node, &key, StyleId::INITIAL);
    let len = resolver.cache.equiv_cache.len();
    reset_cache_slots(&mut resolver.cache.equiv_cache, len, None);
    assert_eq!(resolver.equiv_for(node, &key, StyleId::INITIAL), first + 1);
    let matched: &[(u32, u16)] = &[];
    let match_key = MatchKey {
        hash: 0,
        extra: 0,
        container_chain: 0,
        parent_style: StyleId::INITIAL,
        node,
        flags: match_flags(ParentFacts::PLAIN, false, 0, 0),
        matched,
    };
    for mut table in [MatchTable::default(), MatchTable::default()] {
        table.prepare(4);
        assert_eq!(table.lookup(&dom, &match_key), None);
        table.store(match_key, StyleId(7));
        assert_eq!(table.lookup(&dom, &match_key), Some(StyleId(7)));
        table.reset();
        assert_eq!(table.lookup(&dom, &match_key), None);
    }
}

#[test]
fn nested_container_queries_keep_grouping_and_names() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let outer = element(&mut dom, root, "div", &[("class", "o")]);
    let inner = element(&mut dom, outer, "div", &[("class", "i")]);
    let target = element(&mut dom, inner, "span", &[("class", "x")]);
    dom.set_container_size(outer, (1200.0, 0.0));
    dom.set_container_size(inner, (300.0, 0.0));
    let red = Rgba8::rgba(255, 0, 0, 255);
    let css_or = ".o { container-type: inline-size; } \
                      @container (min-width: 1000px) or (min-width: 100px) { \
                        @container (min-width: 2000px) { .x { color: rgb(255, 0, 0); } } \
                      }";
    assert_eq!(
        color_of(&resolve(&dom, "", &[css_or]), target),
        Rgba8::BLACK
    );
    let css_named = ".o { container: outer / inline-size; } \
                         .i { container: inner / inline-size; } \
                         @container outer (min-width: 500px) { \
                           @container inner (min-width: 200px) { .x { color: rgb(255, 0, 0); } } \
                         }";
    assert_eq!(color_of(&resolve(&dom, "", &[css_named]), target), red);
    let css_mixed = ".o { container: outer / inline-size; } \
                         .i { container-type: inline-size; } \
                         @container outer (min-width: 500px) { \
                           @container (min-width: 200px) { .x { color: rgb(255, 0, 0); } } \
                         }";
    dom.set_container_size(inner, (100.0, 0.0));
    assert_eq!(
        color_of(&resolve(&dom, "", &[css_mixed]), target),
        Rgba8::BLACK
    );
}

#[test]
fn container_query_uses_layout_size_of_ancestor() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let n = element(&mut dom, root, "div", &[("id", "n")]);
    let b = element(&mut dom, n, "b", &[]);
    let css = "#n { container-type: inline-size; } \
                   @container (width < 720px) { #n b { display: flex; } }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(computed(&styles, b).display, DisplayMode::Inline);
    dom.set_container_size(n, (500.0, 0.0));
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(computed(&styles, b).display, DisplayMode::Flex);
    dom.set_container_size(n, (800.0, 0.0));
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(computed(&styles, b).display, DisplayMode::Inline);
}

#[test]
fn container_query_uses_nearest_ancestor_container() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let outer = element(&mut dom, root, "div", &[("class", "outer")]);
    let inner = element(&mut dom, outer, "div", &[("class", "inner")]);
    let b = element(&mut dom, inner, "b", &[]);
    dom.set_container_size(outer, (800.0, 0.0));
    dom.set_container_size(inner, (100.0, 0.0));
    let css = ".outer, .inner { container-type: inline-size; } \
                   @container (width > 700px) { .inner b { display: flex; } } \
                   @container (width < 200px) { .inner b { display: grid; } }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(computed(&styles, b).display, DisplayMode::Grid);
}

#[test]
fn named_container_query_skips_unnamed_nearer_container() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let outer = element(&mut dom, root, "div", &[("class", "outer")]);
    let inner = element(&mut dom, outer, "div", &[("class", "inner")]);
    let b = element(&mut dom, inner, "b", &[]);
    dom.set_container_size(outer, (800.0, 0.0));
    dom.set_container_size(inner, (100.0, 0.0));
    let css = ".outer { container: card / inline-size; } \
                   .inner { container-type: inline-size; } \
                   @container card (width > 700px) { .inner b { display: flex; } }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(computed(&styles, b).display, DisplayMode::Flex);
}
#[test]
fn named_style_query_reads_the_selected_container() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let card = element(
        &mut dom,
        root,
        "div",
        &[("style", "container-name: card; --theme: dark")],
    );
    let inner = element(&mut dom, card, "div", &[("style", "--theme: light")]);
    let hit = element(&mut dom, inner, "span", &[]);
    let miss = element(
        &mut dom,
        root,
        "div",
        &[("style", "container-name: card; --theme: light")],
    );
    let miss_inner = element(&mut dom, miss, "div", &[("style", "--theme: dark")]);
    let cold = element(&mut dom, miss_inner, "span", &[]);
    let css = "@container card style(--theme: dark) { span { color: rgb(255, 0, 0); } }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(color_of(&styles, hit), Rgba8::rgba(255, 0, 0, 255));
    assert_eq!(color_of(&styles, cold), Rgba8::BLACK);
}

#[test]
fn scroll_state_query_selects_scroll_state_ancestor() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let scroll = element(
        &mut dom,
        root,
        "div",
        &[("style", "container-type: scroll-state")],
    );
    let size = element(
        &mut dom,
        scroll,
        "div",
        &[("style", "container-type: size")],
    );
    let hit = element(&mut dom, size, "span", &[]);
    let css = "@container scroll-state(stuck: top) { span { color: rgb(255, 0, 0); } } \
                   @container not scroll-state(stuck: top) { span { background-color: rgb(0, 0, 255); } }";
    let styles = resolve(&dom, "", &[css]);
    let boxed = computed(&styles, hit);
    let background = styles
        .pool
        .color_rgba8(styles.pool.paint(boxed.paint).background_color);
    assert_eq!(background, Rgba8::rgba(0, 0, 255, 255));
}

#[test]
fn named_container_lookup_uses_nearest_and_restores_on_pop() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let outer = element(
        &mut dom,
        root,
        "div",
        &[("style", "container-type: inline-size; container-name: a")],
    );
    let inner = element(
        &mut dom,
        outer,
        "div",
        &[("style", "container-type: inline-size; container-name: a")],
    );
    let deep = element(&mut dom, inner, "span", &[]);
    let sib = element(&mut dom, outer, "span", &[]);
    dom.set_container_size(outer, (200.0, 50.0));
    dom.set_container_size(inner, (50.0, 50.0));
    let css = "@container a (min-width: 100px) { span { width: 7px; } }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(computed(&styles, sib).width, LengthPctAuto::Px(7.0));
    assert_eq!(computed(&styles, deep).width, LengthPctAuto::Auto);
}

#[test]
fn height_units_skip_inline_size_container() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let outer = element(&mut dom, root, "div", &[("class", "outer")]);
    let inner = element(&mut dom, outer, "div", &[("class", "inner")]);
    let b = element(&mut dom, inner, "b", &[]);
    dom.set_container_size(outer, (100.0, 300.0));
    dom.set_container_size(inner, (800.0, 50.0));
    let css = ".outer { container-type: size; } .inner { container-type: inline-size; } \
                   b { width: 10cqw; height: 10cqh; }";
    let styles = resolve(&dom, "", &[css]);
    let style = computed(&styles, b);
    assert_eq!(style.width, LengthPctAuto::Px(80.0));
    assert_eq!(style.height, LengthPctAuto::Px(30.0));
}

#[test]
fn cq_units_disable_container_sharing_and_pruning() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let a = element(&mut dom, root, "div", &[("class", "box")]);
    let b = element(&mut dom, root, "div", &[("class", "box")]);
    dom.set_container_size(a, (200.0, 100.0));
    dom.set_container_size(b, (400.0, 100.0));
    let css = ".box { container-type: inline-size; } \
                   .box::before { content: \"\"; width: 50cqw; }";
    let styles = resolve(&dom, "", &[css]);
    let before = |node: NodeId| {
        let id = styles
            .pseudo_style_for(node.as_usize(), PseudoElement::Before)
            .unwrap();
        styles.pool.get(id).width
    };
    assert_eq!(before(a), LengthPctAuto::Px(100.0));
    assert_eq!(before(b), LengthPctAuto::Px(200.0));
    let mut dom = TestDom::new();
    let root = dom.root();
    let card = element(&mut dom, root, "div", &[("class", "box")]);
    let child = element(&mut dom, card, "div", &[("class", "child")]);
    dom.set_container_size(card, (200.0, 100.0));
    let css = ".box.c { container-type: inline-size; } .child { width: 50cqw; }";
    let media = DefaultMediaEnv::default();
    let config = SandConfig::default();
    let index = build_rule_index(&config.ua_stylesheet, &[css], &media, &config.limits);
    let mut styles =
        resolve_document_with_index(&dom, &index, &media, &DefaultFontMetrics, &config);
    dom.set_attr(card, "class", "box c");
    let env = resolve_env(&media, &DefaultFontMetrics);
    styles.restyle_for_class_change(&dom, &index, card, "c", env, &config.limits);
    assert_eq!(computed(&styles, child).width, LengthPctAuto::Px(100.0));
}

#[test]
fn height_query_skips_inline_size_container() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let outer = element(&mut dom, root, "div", &[("class", "outer")]);
    let inner = element(&mut dom, outer, "div", &[("class", "inner")]);
    let b = element(&mut dom, inner, "b", &[]);
    dom.set_container_size(outer, (100.0, 300.0));
    dom.set_container_size(inner, (800.0, 0.0));
    let css = ".outer { container-type: size; } \
                   .inner { container-type: inline-size; } \
                   @container (height > 200px) { .inner b { display: flex; } }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(computed(&styles, b).display, DisplayMode::Flex);
}

#[test]
fn container_query_needs_an_ancestor_container() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let html = element(&mut dom, root, "html", &[]);
    let bare = element(&mut dom, html, "div", &[("id", "bare")]);
    let b = element(&mut dom, bare, "b", &[]);
    let n = element(&mut dom, html, "div", &[("id", "n")]);
    let css = "#n { container-type: inline-size; } \
                   @container (width < 720px) { #bare b { display: flex; } #n { display: flex; } }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(computed(&styles, b).display, DisplayMode::Inline);
    assert_eq!(computed(&styles, n).display, DisplayMode::Inline);
}

#[test]
fn equal_subtrees_under_different_containers_do_not_share() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let first = element(&mut dom, root, "div", &[("class", "box")]);
    let item_a = element(&mut dom, first, "span", &[("class", "item")]);
    let second = element(&mut dom, root, "div", &[("class", "box")]);
    let item_b = element(&mut dom, second, "span", &[("class", "item")]);
    dom.set_container_size(first, (100.0, 0.0));
    dom.set_container_size(second, (900.0, 0.0));
    let css = ".box { container-type: inline-size; } \
                   @container (width < 500px) { .item { display: flex; } }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(computed(&styles, item_a).display, DisplayMode::Flex);
    assert_eq!(computed(&styles, item_b).display, DisplayMode::Inline);
}

#[test]
fn contents_child_blockifies_only_under_flex_or_grid() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let flex = element(&mut dom, root, "div", &[("class", "flex")]);
    let pic1 = element(&mut dom, flex, "picture", &[("class", "c")]);
    let src1 = element(&mut dom, pic1, "source", &[]);
    let inherited = element(&mut dom, pic1, "span", &[("class", "inh")]);
    let block = element(&mut dom, root, "div", &[("class", "block")]);
    let pic2 = element(&mut dom, block, "picture", &[("class", "c")]);
    let src2 = element(&mut dom, pic2, "source", &[]);
    let css = ".flex { display: flex; } .block { display: block; } \
                   .c { display: contents; } .inh { display: inherit; }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(computed(&styles, pic1).display, DisplayMode::Contents);
    assert_eq!(computed(&styles, pic2).display, DisplayMode::Contents);
    assert_eq!(computed(&styles, src1).display, DisplayMode::Block);
    assert_eq!(computed(&styles, inherited).display, DisplayMode::Contents);
    assert_eq!(computed(&styles, src2).display, DisplayMode::Inline);
}

#[test]
fn ua_namespace_rules_respect_declared_and_default_namespaces() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let html = element(&mut dom, root, "html", &[]);
    let html_title = element(&mut dom, html, "title", &[]);
    let svg = element(&mut dom, html, "svg", &[]);
    dom.set_namespace(svg, NamespaceId::Svg);
    let svg_title = element(&mut dom, svg, "title", &[]);
    dom.set_namespace(svg_title, NamespaceId::Svg);
    let math = element(&mut dom, html, "math", &[]);
    dom.set_namespace(math, NamespaceId::MathMl);
    let quoted = element(&mut dom, html, "div", &[("data-x", "*|svg")]);
    let ua = "@namespace url(http://www.w3.org/1999/xhtml); \
                  @namespace mathml url(http://www.w3.org/1998/Math/MathML); \
                  title { display: none; } *|svg { display: inline-block; } \
                  mathml|math { display: grid; }";
    let styles = resolve(&dom, ua, &[]);
    assert_eq!(computed(&styles, html_title).display, DisplayMode::None);
    assert_eq!(computed(&styles, svg_title).display, DisplayMode::Inline);
    assert_eq!(computed(&styles, svg).display, DisplayMode::InlineBlock);
    assert_eq!(computed(&styles, math).display, DisplayMode::Grid);
    let author = ["title { display: block; } [data-x=\"*|svg\"] { display: grid; }"];
    let styles = resolve(&dom, ua, &author);
    assert_eq!(computed(&styles, svg_title).display, DisplayMode::Block);
    assert_eq!(computed(&styles, quoted).display, DisplayMode::Grid);
}

#[test]
fn th_internal_center_inherits_non_initial_parent_text_align() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let table = element(&mut dom, root, "table", &[]);
    let tr = element(&mut dom, table, "tr", &[("style", "text-align: left")]);
    let th = element(&mut dom, tr, "th", &[]);
    let th_var = element(
        &mut dom,
        tr,
        "th",
        &[("style", "--t: -moz-center-or-inherit; text-align: var(--t)")],
    );
    let table2 = element(&mut dom, root, "table", &[]);
    let tr2 = element(&mut dom, table2, "tr", &[]);
    let th2 = element(&mut dom, tr2, "th", &[]);
    let styles = resolve(&dom, crate::ua_defaults::DEFAULT_HTML_UA_CSS, &[]);
    assert_eq!(computed(&styles, th).text_align, TextAlign::Left);
    assert_eq!(computed(&styles, th_var).text_align, TextAlign::Left);
    assert_eq!(computed(&styles, th2).text_align, TextAlign::Center);
}

#[test]
fn text_align_match_parent_uses_parent() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let mut child = |parent: &str, child: &str| {
        let p = element(&mut dom, root, "div", &[("style", parent)]);
        let c = element(&mut dom, p, "div", &[("style", child)]);
        let styles = resolve(&dom, "", &[]);
        computed(&styles, c).text_align
    };
    let start = "text-align:start";
    let mp = "text-align:-webkit-match-parent";
    let rtl_parent = "direction:rtl;text-align:start";
    let rtl_child = "direction:rtl;text-align:-webkit-match-parent";
    assert_eq!(child(start, mp), TextAlign::Left);
    assert_eq!(child(rtl_parent, mp), TextAlign::Right);
    assert_eq!(child("text-align:end", mp), TextAlign::Right);
    assert_eq!(child("text-align:center", mp), TextAlign::Center);
    assert_eq!(child(start, rtl_child), TextAlign::Left);
    assert_eq!(
        child(start, "text-align:inherit;text-align:-webkit-match-parent"),
        TextAlign::Left
    );
    assert_eq!(child(start, "text-align:match-parent"), TextAlign::Start);
    let html = element(&mut dom, root, "html", &[("style", rtl_child)]);
    let justify = element(
        &mut dom,
        root,
        "div",
        &[("style", "text-align:justify-all")],
    );
    let auto = element(
        &mut dom,
        root,
        "div",
        &[("style", "text-align:-webkit-auto")],
    );
    let styles = resolve(&dom, "", &[]);
    assert_eq!(computed(&styles, html).text_align, TextAlign::Start);
    assert_eq!(computed(&styles, justify).text_align, TextAlign::Start);
    assert_eq!(computed(&styles, auto).text_align, TextAlign::Start);
}

#[test]
fn no_element_resolves_to_the_initial_style() {
    // Root checks compare the parent with StyleId::INITIAL; finish marks
    // every resolved box so no element interns to it.
    let mut dom = TestDom::new();
    let root = dom.root();
    let html = element(&mut dom, root, "html", &[]);
    let child = element(&mut dom, html, "span", &[]);
    let grandchild = element(&mut dom, child, "span", &[]);
    let styles = resolve(&dom, "", &[]);
    for node in [html, child, grandchild] {
        assert_ne!(styles.style_for(node.as_usize()), StyleId::INITIAL);
    }
}

#[test]
fn nested_scope_requires_enclosing_scope_root() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let inner = element(&mut dom, root, "div", &[("class", "inner")]);
    let p = element(&mut dom, inner, "p", &[]);
    let css = "@scope (.outer) { @scope (.inner) { p { color: rgb(255, 0, 0); } } }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(color_of(&styles, p), Rgba8::BLACK);
    let outer = element(&mut dom, root, "div", &[("class", "outer")]);
    let inner2 = element(&mut dom, outer, "div", &[("class", "inner")]);
    let p2 = element(&mut dom, inner2, "p", &[]);
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(color_of(&styles, p2), Rgba8::rgba(255, 0, 0, 255));
}

#[test]
fn nested_scope_ends_when_its_enclosing_scope_is_limited() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let outer = element(&mut dom, root, "div", &[("class", "outer")]);
    let inner = element(&mut dom, outer, "div", &[("class", "inner")]);
    let stop = element(&mut dom, inner, "div", &[("class", "stop")]);
    let outer2 = element(&mut dom, stop, "div", &[("class", "outer")]);
    let p = element(&mut dom, outer2, "p", &[]);
    let css = "@scope (.outer) to (.stop) { @scope (.inner) { p { color: rgb(255, 0, 0); } } }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(color_of(&styles, p), Rgba8::BLACK);
}

#[test]
fn scope_selectors_are_relative_to_scope_root() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let scope_root = element(&mut dom, root, "div", &[("class", "m")]);
    let child = element(&mut dom, scope_root, "div", &[]);
    let outer = element(&mut dom, root, "div", &[("class", "n")]);
    let inner_root = element(&mut dom, outer, "div", &[("class", "n")]);
    let inner_child = element(&mut dom, inner_root, "div", &[]);
    let s_root = element(&mut dom, root, "div", &[("class", "s")]);
    let a_root = element(&mut dom, root, "div", &[("class", "a")]);
    let css = "@scope (.m) { div { margin-top: 1px } } \
                   @scope (.n) { div { margin-top: 2px } } \
                   @scope (.s) { :scope { margin-top: 3px } } \
                   @scope (.a) { & { margin-top: 4px } }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(
        computed(&styles, scope_root).margin[0],
        LengthPctAuto::Px(0.0)
    );
    assert_eq!(computed(&styles, child).margin[0], LengthPctAuto::Px(1.0));
    assert_eq!(
        computed(&styles, inner_root).margin[0],
        LengthPctAuto::Px(2.0)
    );
    assert_eq!(
        computed(&styles, inner_child).margin[0],
        LengthPctAuto::Px(2.0)
    );
    assert_eq!(computed(&styles, s_root).margin[0], LengthPctAuto::Px(3.0));
    assert_eq!(computed(&styles, a_root).margin[0], LengthPctAuto::Px(4.0));
}

fn resolve_owned(dom: &TestDom, css: &str, owner: NodeId) -> DocumentStyles {
    let config = SandConfig::default();
    let media = DefaultMediaEnv::default();
    let sheets = [AuthorSheet {
        css,
        owner: Some(owner),
        resolve_url: None,
    }];
    resolve_document_with_owners(dom, &media, &DefaultFontMetrics, &config, &sheets)
}

#[test]
fn implicit_scope_uses_owner_node_and_nesting() {
    let red = Rgba8::rgba(255, 0, 0, 255);
    let mut dom = TestDom::new();
    let root = dom.root();
    let section = element(&mut dom, root, "section", &[]);
    let inside = element(&mut dom, section, "div", &[("id", "x")]);
    let outside = element(&mut dom, root, "div", &[("id", "x")]);
    let css = "@scope { #x { color: rgb(255, 0, 0); } }";
    let styles = resolve_owned(&dom, css, section);
    assert_eq!(color_of(&styles, inside), red);
    assert_eq!(color_of(&styles, outside), Rgba8::BLACK);
    let mut dom = TestDom::new();
    let root = dom.root();
    let section = element(&mut dom, root, "section", &[]);
    let outer = element(&mut dom, section, "div", &[("class", "outer")]);
    let child = element(&mut dom, outer, "div", &[]);
    let css = "@scope (.outer) { @scope { div { color: rgb(255, 0, 0) } } }";
    let styles = resolve_owned(&dom, css, section);
    assert_eq!(color_of(&styles, child), Rgba8::BLACK);
    let mut dom = TestDom::new();
    let root = dom.root();
    let outer = element(&mut dom, root, "div", &[("class", "outer")]);
    let section = element(&mut dom, outer, "section", &[]);
    let child = element(&mut dom, section, "div", &[]);
    assert_eq!(color_of(&resolve_owned(&dom, css, section), child), red);
}

#[test]
fn scope_limit_selectors_are_relative_to_scope_root() {
    let red = Rgba8::rgba(255, 0, 0, 255);
    let mut dom = TestDom::new();
    let root = dom.root();
    let scope = element(&mut dom, root, "div", &[("class", "a")]);
    let child = element(&mut dom, scope, "div", &[]);
    let css = "@scope (.a) to (:scope) { :scope { color: rgb(255, 0, 0) } }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(color_of(&styles, scope), Rgba8::BLACK);
    assert_eq!(color_of(&styles, child), Rgba8::BLACK);
    let mut dom = TestDom::new();
    let root = dom.root();
    let ancestor = element(&mut dom, root, "div", &[("class", "x")]);
    let scope = element(&mut dom, ancestor, "div", &[("class", "a")]);
    let target = element(&mut dom, scope, "div", &[("class", "y")]);
    let css = "@scope (.a) to (.x .y) { div { color: rgb(255, 0, 0) } }";
    assert_eq!(color_of(&resolve(&dom, "", &[css]), target), red);
}

#[test]
fn scope_limit_blocks_outer_roots_but_not_new_inner_root() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let m1 = element(&mut dom, root, "div", &[("class", "m")]);
    let stop1 = element(&mut dom, m1, "div", &[("class", "stop")]);
    let b1 = element(&mut dom, stop1, "b", &[]);
    let m2 = element(&mut dom, root, "div", &[("class", "m")]);
    let stop2 = element(&mut dom, m2, "div", &[("class", "stop")]);
    let m3 = element(&mut dom, stop2, "div", &[("class", "m")]);
    let b2 = element(&mut dom, m3, "b", &[]);
    let css = "@scope (.m) to (.stop) { b { margin-top: 1px } }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(computed(&styles, b1).margin[0], LengthPctAuto::Px(0.0));
    assert_eq!(computed(&styles, b2).margin[0], LengthPctAuto::Px(1.0));
}

#[test]
fn empty_var_substitution_is_unset_but_custom_property_stays_empty() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = element(&mut dom, root, "div", &[("class", "p")]);
    let button = element(&mut dom, parent, "button", &[]);
    let custom = element(&mut dom, root, "div", &[("class", "c")]);
    let longer = element(&mut dom, root, "div", &[("class", "l")]);
    let ua = "button { font-family: sans-serif; }";
    let css = ".p { font-family: system-ui; } \
                   button { --e: ; font-family: var(--e); } \
                   .c { --e: ; --a: var(--e); background-color: rgb(1, 2, 3); \
                        background-color: var(--a, rgb(255, 0, 0)); } \
                   .l { --e: ; color: var(--e) rgb(1, 2, 3); }";
    let styles = resolve(&dom, ua, &[css]);
    assert_eq!(
        computed(&styles, button).generic_family,
        GenericFamily::SystemUi
    );
    let custom_box = computed(&styles, custom);
    assert_eq!(
        styles
            .pool
            .color_rgba8(styles.pool.paint(custom_box.paint).background_color),
        Rgba8::TRANSPARENT
    );
    assert_eq!(color_of(&styles, longer), Rgba8::rgba(1, 2, 3, 255));
}

#[test]
fn custom_property_names_resolve_through_decl_ids() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let wrap = element(&mut dom, root, "div", &[]);
    let styled = element(&mut dom, wrap, "p", &[]);
    let inline = element(&mut dom, wrap, "p", &[("style", "--bg: red")]);
    let css = "p { --accent: blue; --bg: green } div { p { --pad: 4px } }";
    let styles = resolve(&dom, "", &[css]);
    let pool = &styles.pool;
    let accent = pool.lookup_atom("--accent").expect("accent atom");
    let bg = pool.lookup_atom("--bg").expect("bg atom");
    let pad = pool.lookup_atom("--pad").expect("pad atom");
    let pa = computed(&styles, styled).custom_props;
    let pb = computed(&styles, inline).custom_props;
    assert_eq!(pool.get_custom_prop(pa, accent), Some("blue"));
    assert_eq!(pool.get_custom_prop(pa, bg), Some("green"));
    assert_eq!(pool.get_custom_prop(pa, pad), Some("4px"));
    assert_eq!(pool.get_custom_prop(pb, bg), Some("red"));
    assert_eq!(pool.get_custom_prop(pb, accent), Some("blue"));
    assert_eq!(pool.get_custom_prop(pb, pad), Some("4px"));
}

#[test]
fn uncached_inline_styles_keep_the_decl_arena_bounded() {
    const COUNT: usize = 400;
    let mut dom = TestDom::new();
    let root = dom.root();
    let html = element(&mut dom, root, "html", &[]);
    let mut last = html;
    for i in 0..COUNT {
        let style = format!("--v{i}: {i}; color: rgb(255, 0, 0)");
        last = element(&mut dom, html, "div", &[("style", &style)]);
    }
    let media = DefaultMediaEnv::default();
    let index = index_of("");
    let limits = StyleLimits::default();
    let env = resolve_env(&media, &DefaultFontMetrics);
    let presence = scan_doc_presence(&dom);
    let mut resolver = Resolver::new_with_presence(&dom, &index, &limits, env, false, presence);
    let styles = resolver.resolve_whole_document(dom.node_count(), dom.root());
    assert_eq!(color_of(&styles, last), Rgba8([255, 0, 0, 255]));
    let atom = styles.pool.lookup_atom("--v399").expect("custom atom");
    let custom = computed(&styles, last).custom_props;
    assert_eq!(styles.pool.get_custom_prop(custom, atom), Some("399"));
    assert!(resolver.cache.inline_cache.len() <= INLINE_CACHE_SLOTS);
    assert!(resolver.cache.lazy_custom_names.len() <= INLINE_CACHE_SLOTS);
    assert!(resolver.cache.decl_arena.len() <= INLINE_ARENA_CAP);
}

#[test]
fn single_branch_lists_resolve_like_longer_lists() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let wrap = element(&mut dom, root, "div", &[("class", "wrap")]);
    let hit = element(&mut dom, wrap, "span", &[("class", "hit")]);
    let miss = element(&mut dom, wrap, "span", &[("class", "miss")]);
    let css = ":where(.wrap > .hit) { margin-top: 1px } \
                   span:is(.hit) { margin-right: 3px } \
                   span:not(.hit) { margin-bottom: 2px }";
    let styles = resolve(&dom, "", &[css]);
    let hit_box = computed(&styles, hit);
    assert_eq!(hit_box.margin[0], LengthPctAuto::Px(1.0));
    assert_eq!(hit_box.margin[1], LengthPctAuto::Px(3.0));
    assert_eq!(hit_box.margin[2], LengthPctAuto::Px(0.0));
    let miss_box = computed(&styles, miss);
    assert_eq!(miss_box.margin[0], LengthPctAuto::Px(0.0));
    assert_eq!(miss_box.margin[1], LengthPctAuto::Px(0.0));
    assert_eq!(miss_box.margin[2], LengthPctAuto::Px(2.0));
}

#[test]
fn canonical_matched_sorts_and_dedups_rule_indexes() {
    let mixed_items = [(7u32, 0u16), (2, 1), (7, 0), (5, 2)];
    let mut mixed: Vec<(u32, u16)> = mixed_items.into_iter().collect();
    canonical_matched(&mut mixed);
    assert_eq!(mixed.as_slice(), &[(2u32, 1u16), (5, 2), (7, 0)][..]);
    let ascending_items = [(1u32, 0u16), (1, 0), (3, 2)];
    let mut ascending: Vec<(u32, u16)> = ascending_items.into_iter().collect();
    canonical_matched(&mut ascending);
    assert_eq!(ascending.as_slice(), &[(1u32, 0u16), (3, 2)][..]);
    let mut empty: Vec<(u32, u16)> = Vec::new();
    canonical_matched(&mut empty);
    assert!(empty.is_empty());
}

#[test]
fn equal_specificity_rules_resolve_to_the_last_rule_across_buckets() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let el = element(&mut dom, root, "div", &[("id", "i"), ("class", "c b a")]);
    let css = "* { margin-top: 1px; } \
                   div { margin-top: 2px; } \
                   .a { margin-top: 3px; } \
                   #i { margin-top: 4px; } \
                   .b { margin-top: 5px; } \
                   .c { margin-top: 6px; } \
                   * { padding-top: 1px; } \
                   div { padding-top: 2px; } \
                   .a { padding-top: 3px; } \
                   .b { padding-top: 4px; } \
                   .c { padding-top: 5px; }";
    let styles = resolve(&dom, "", &[css]);
    let boxed = computed(&styles, el);
    assert_eq!(boxed.margin[0], LengthPctAuto::Px(4.0));
    let padding = boxed.padding;
    assert_eq!(padding[0], LengthPct::Px(5.0));
}

#[test]
fn repeated_class_tokens_match_each_rule_once() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let plain = element(&mut dom, root, "div", &[("class", "a b")]);
    let repeated = element(&mut dom, root, "div", &[("class", "a b a b a b a b")]);
    let tokens = format!("a b {}", "a b ".repeat(64));
    let long = element(&mut dom, root, "div", &[("class", tokens.trim())]);
    let css = ".a { color: #ff0000; } \
                   .b { color: #00ff00; } \
                   :is(.a, .b) { margin-top: 7px; }";
    let styles = resolve(&dom, "", &[css]);
    for node in [plain, repeated, long] {
        assert_eq!(color_of(&styles, node), Rgba8::rgba(0, 255, 0, 255));
        assert_eq!(computed(&styles, node).margin[0], LengthPctAuto::Px(7.0));
    }
}

#[test]
fn many_distinct_class_buckets_still_dedup_candidates() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let names: Vec<String> = (0..12).map(|i| format!("c{i}")).collect();
    let tokens = format!("{} c0 c1", names.join(" "));
    let el = element(&mut dom, root, "div", &[("class", tokens.as_str())]);
    let css = names
        .iter()
        .enumerate()
        .map(|(i, name)| format!(".{name} {{ margin-top: {i}px; }}"))
        .collect::<Vec<String>>()
        .join(" ");
    let styles = resolve(&dom, "", &[css.as_str()]);
    assert_eq!(computed(&styles, el).margin[0], LengthPctAuto::Px(11.0));
}

#[test]
fn pseudo_element_keeps_source_order_with_repeated_class_tokens() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let el = element(&mut dom, root, "div", &[("class", "x btn x btn")]);
    let css = ".btn::before { content: \"a\"; color: #ff0000; } \
                   .x::before { content: \"b\"; color: #00ff00; }";
    let styles = resolve(&dom, "", &[css]);
    let before = styles
        .pseudo_style_for(el.as_usize(), PseudoElement::Before)
        .unwrap();
    let boxed = *styles.pool.get(before);
    let color = styles
        .pool
        .color_rgba8(styles.pool.paint(boxed.paint).color);
    assert_eq!(color, Rgba8::rgba(0, 255, 0, 255));
    let rare = styles.pool.rare_layout(boxed.rare_layout);
    assert_eq!(styles.pool.content(rare.content).to_css(), "\"b\"");
}

#[test]
fn ancestors_named_inside_lists_keep_look_alike_elements_apart() {
    let red = Rgba8::rgba(255, 0, 0, 255);
    for (selector, in_a, in_c) in [
        (":where(.a > .b)", true, false),
        (":is(.a .b)", true, false),
        (".b:not(.c > .b)", true, false),
        (":is(:where(.a) > .b)", true, false),
        (":where(.a, .c) > .b", true, true),
        (".b:not(.z .b)", true, true),
    ] {
        let mut dom = TestDom::new();
        let root = dom.root();
        let body = element(&mut dom, root, "body", &[]);
        let a = element(&mut dom, body, "div", &[("class", "a")]);
        let c = element(&mut dom, body, "div", &[("class", "c")]);
        let a_b = element(&mut dom, a, "span", &[("class", "b")]);
        let c_b = element(&mut dom, c, "span", &[("class", "b")]);
        let css = format!("{selector} {{ color: #ff0000 }}");
        let styles = resolve(&dom, "", &[css.as_str()]);
        assert_eq!(color_of(&styles, a_b) == red, in_a, "{selector} in .a");
        assert_eq!(color_of(&styles, c_b) == red, in_c, "{selector} in .c");
    }
}

#[test]
fn winner_entries_keep_declaration_and_rollback_order() {
    assert!(std::mem::size_of::<WinnerEntry>() <= 32);
    let mut dom = TestDom::new();
    let root = dom.root();
    let tied = element(&mut dom, root, "p", &[]);
    let layered = element(&mut dom, root, "p", &[("class", "l")]);
    let plain = element(&mut dom, root, "p", &[("class", "r")]);
    let css = "p { color: rgb(1, 2, 3); color: rgb(4, 5, 6); } \
                   @layer base { .l { color: rgb(7, 8, 9); } } \
                   .l { color: revert-layer; } .r { color: revert-layer; }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(color_of(&styles, tied), Rgba8::rgba(4, 5, 6, 255));
    assert_eq!(color_of(&styles, layered), Rgba8::rgba(7, 8, 9, 255));
    assert_eq!(color_of(&styles, plain), Rgba8::BLACK);
}

#[test]
fn long_winner_lists_share_one_buffer_between_elements() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let big = element(&mut dom, root, "div", &[("class", "big")]);
    let small = element(&mut dom, root, "div", &[("class", "small")]);
    let mut css = String::from(".big { color: rgb(1, 2, 3);");
    for i in 0..600 {
        css.push_str(&format!(" margin-top: {i}px;"));
    }
    css.push_str(" } .small { color: rgb(4, 5, 6); margin-top: 7px; }");
    let styles = resolve(&dom, "", &[css.as_str()]);
    assert_eq!(color_of(&styles, big), Rgba8::rgba(1, 2, 3, 255));
    assert_eq!(computed(&styles, big).margin[0], LengthPctAuto::Px(599.0));
    assert_eq!(color_of(&styles, small), Rgba8::rgba(4, 5, 6, 255));
    assert_eq!(computed(&styles, small).margin[0], LengthPctAuto::Px(7.0));
}

#[test]
fn hint_inline_and_pseudo_winners_resolve_through_sources() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let table = element(&mut dom, root, "table", &[]);
    let cell = element(
        &mut dom,
        table,
        "td",
        &[
            ("width", "50%"),
            ("style", "--pad: 3px; margin-top: 2px; margin-top: 5px"),
        ],
    );
    let css = "td { width: 80px; color: rgb(9, 8, 7); color: rgb(6, 5, 4); } \
                   td::before { content: \"a\"; color: rgb(1, 1, 1); color: rgb(2, 2, 2); }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(computed(&styles, cell).width, LengthPctAuto::Px(80.0));
    assert_eq!(color_of(&styles, cell), Rgba8::rgba(6, 5, 4, 255));
    assert_eq!(computed(&styles, cell).margin[0], LengthPctAuto::Px(5.0));
    let pool = &styles.pool;
    let pad = pool.lookup_atom("--pad").expect("pad atom");
    let custom = computed(&styles, cell).custom_props;
    assert_eq!(pool.get_custom_prop(custom, pad), Some("3px"));
    let before = styles
        .pseudo_style_for(cell.as_usize(), PseudoElement::Before)
        .expect("before style");
    let boxed = *styles.pool.get(before);
    let before_color = styles
        .pool
        .color_rgba8(styles.pool.paint(boxed.paint).color);
    assert_eq!(before_color, Rgba8::rgba(2, 2, 2, 255));
}

#[test]
fn is_branch_with_ancestors_matches_when_no_rule_requires_them() {
    for css in [
        ":is(.z, .a .b) { color: rgb(1, 2, 3); }",
        ":not(:not(:is(.z, .a .b))) { color: rgb(1, 2, 3); }",
        ":is(.z, .a .b) { & { color: rgb(1, 2, 3); } }",
        ".z, .a .b { &.b { color: rgb(1, 2, 3); } }",
    ] {
        let mut dom = TestDom::new();
        let root = dom.root();
        let outer = element(&mut dom, root, "div", &[("class", "a")]);
        let inner = element(&mut dom, outer, "p", &[("class", "b")]);
        let lone = element(&mut dom, root, "p", &[("class", "b")]);
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(color_of(&styles, inner), Rgba8::rgba(1, 2, 3, 255), "{css}");
        assert_eq!(color_of(&styles, lone), Rgba8::BLACK, "{css}");
    }
}

#[test]
fn early_presence_and_ancestor_filters_match_selector_semantics() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let outer = element(&mut dom, root, "div", &[("class", "a")]);
    let inner = element(&mut dom, outer, "div", &[("class", "b")]);
    let lone = element(&mut dom, root, "div", &[("class", "b")]);
    let hover = element(&mut dom, outer, "span", &[("class", "h")]);
    let css = ".a .b { color: rgb(1, 2, 3); } \
                   .h:hover { color: rgb(4, 5, 6); } \
                   .b { display: flex; }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(color_of(&styles, inner), Rgba8::rgba(1, 2, 3, 255));
    assert_eq!(color_of(&styles, lone), Rgba8::BLACK);
    assert_eq!(computed(&styles, inner).display, DisplayMode::Flex);
    assert_eq!(computed(&styles, lone).display, DisplayMode::Flex);
    assert_eq!(color_of(&styles, hover), Rgba8::BLACK);
    dom.set_state(hover, ElementState::HOVER);
    let hovered = resolve(&dom, "", &[css]);
    assert_eq!(color_of(&hovered, hover), Rgba8::rgba(4, 5, 6, 255));
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let config = SandConfig::default();
    let index = build_rule_index(&config.ua_stylesheet, &[css], &media, &config.limits);
    let via_index = resolve_document_with_index(&dom, &index, &media, &fonts, &config);
    for node in [inner, lone, hover] {
        assert_eq!(
            computed(&via_index, node).display,
            computed(&hovered, node).display
        );
        assert_eq!(color_of(&via_index, node), color_of(&hovered, node));
    }
}

#[test]
fn contains_sibling_func_matches_names_only() {
    assert!(contains_sibling_func("calc(10px * sibling-index())"));
    assert!(contains_sibling_func("calc(10px * SIBLING-COUNT())"));
    assert!(contains_sibling_func("sibling-index("));
    assert!(contains_sibling_func("sibling-\\69 ndex()"));
    for (text, attr) in [
        ("a\\74 tr(x)", true),
        ("content: \"\\f101\"; color: rgb(0, 0, 0)", false),
        ("width: calc(1px); width: 1px\\9", false),
    ] {
        let funcs = scan_decl_funcs(text);
        assert_eq!((funcs.sibling, funcs.attr), (false, attr), "{text}");
    }
    assert!(!contains_sibling_func("sibling-index"));
    assert!(!contains_sibling_func(""));
    assert!(!contains_sibling_func("color: red"));
    assert!(!contains_sibling_func("calc(10px * other-index())"));
    assert!(!contains_sibling_func("background-color: red"));
    let long = format!("color: {}red", "a".repeat(80));
    assert!(!contains_sibling_func(&long));
    let second = format!("calc({} + sibling-count())", "(1px)".repeat(12));
    assert!(contains_sibling_func(&second));
    let deep = format!("width: calc({}px)", "(".repeat(40));
    assert!(!contains_sibling_func(&deep));
}

#[test]
fn sibling_index_and_count_skip_text_nodes() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = element(&mut dom, root, "div", &[]);
    let lead = dom.create_text("lead");
    dom.append_child(parent, lead);
    let first = element(&mut dom, parent, "span", &[("class", "a")]);
    let second = element(&mut dom, parent, "span", &[("class", "b")]);
    let mid = dom.create_text("mid");
    dom.append_child(parent, mid);
    let third = element(&mut dom, parent, "span", &[("class", "c")]);
    let css = "span { width: calc(10px * sibling-index()); \
                   height: calc(10px * sibling-count()); } \
                   .a { z-index: 1; } .b { z-index: 2; } .c { z-index: 3; }";
    let styles = resolve(&dom, "", &[css]);
    for (node, px) in [(first, 10.0), (second, 20.0), (third, 30.0)] {
        assert_eq!(computed(&styles, node).width, LengthPctAuto::Px(px));
        assert_eq!(computed(&styles, node).height, LengthPctAuto::Px(30.0));
    }
}

#[test]
fn random_styles_are_stable_and_differ_per_element() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = element(&mut dom, root, "div", &[]);
    let first = element(&mut dom, parent, "span", &[]);
    let second = element(&mut dom, parent, "span", &[]);
    let css = "span { width: random(1px, 100px); }";
    let styles = resolve(&dom, "", &[css]);
    let a = computed(&styles, first).width;
    let b = computed(&styles, second).width;
    assert_ne!(a, b);
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let config = SandConfig::default();
    let index = build_rule_index(&config.ua_stylesheet, &[css], &media, &config.limits);
    let mut restyled = resolve_document(&dom, &media, &fonts, &config, &[css]);
    restyle_subtree(&dom, first, &mut restyled, &media, &fonts, &index, &config);
    assert_eq!(computed(&restyled, first).width, a);
}

#[test]
fn identical_siblings_do_not_share_sibling_index_styles() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = element(&mut dom, root, "div", &[]);
    let first = element(&mut dom, parent, "span", &[]);
    let second = element(&mut dom, parent, "span", &[]);
    let third = element(&mut dom, parent, "span", &[]);
    let css = "span { width: calc(10px * sibling-index()); \
                   height: calc(10px * sibling-count()); }";
    let styles = resolve(&dom, "", &[css]);
    for (node, px) in [(first, 10.0), (second, 20.0), (third, 30.0)] {
        assert_eq!(computed(&styles, node).width, LengthPctAuto::Px(px));
        assert_eq!(computed(&styles, node).height, LengthPctAuto::Px(30.0));
    }
}

#[test]
fn inline_sibling_index_styles_do_not_share() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = element(&mut dom, root, "div", &[]);
    let style = [("style", "width: calc(10px * sibling-index())")];
    let first = element(&mut dom, parent, "span", &style);
    let second = element(&mut dom, parent, "span", &style);
    let styles = resolve(&dom, "", &[]);
    assert_eq!(computed(&styles, first).width, LengthPctAuto::Px(10.0));
    assert_eq!(computed(&styles, second).width, LengthPctAuto::Px(20.0));
}

#[test]
fn restyle_from_non_first_sibling_keeps_sibling_index() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = element(&mut dom, root, "div", &[]);
    let lead = dom.create_text("lead");
    dom.append_child(parent, lead);
    element(&mut dom, parent, "span", &[]);
    let second = element(&mut dom, parent, "span", &[("class", "target")]);
    let tail = dom.create_text("tail");
    dom.append_child(parent, tail);
    element(&mut dom, parent, "span", &[]);
    let css = "span { width: calc(10px * sibling-index()); \
                   height: calc(10px * sibling-count()); } \
                   span:nth-child(2) { color: rgb(7, 7, 7); }";
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let config = SandConfig::default();
    let mut styles = resolve_document(&dom, &media, &fonts, &config, &[css]);
    let index = build_rule_index(&config.ua_stylesheet, &[css], &media, &config.limits);
    restyle_subtree(&dom, second, &mut styles, &media, &fonts, &index, &config);
    let fresh = resolve_document(&dom, &media, &fonts, &config, &[css]);
    assert_eq!(computed(&styles, second).width, LengthPctAuto::Px(20.0));
    assert_eq!(computed(&styles, second).height, LengthPctAuto::Px(30.0));
    assert_eq!(
        computed(&styles, second).width,
        computed(&fresh, second).width
    );
    assert_eq!(
        computed(&styles, second).height,
        computed(&fresh, second).height
    );
}

#[test]
fn atom_bucket_caches_hit_and_match_string_lookup() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let html = element(&mut dom, root, "html", &[]);
    let body = element(&mut dom, html, "body", &[]);
    let upper = element(&mut dom, body, "DIV", &[("class", "card hot")]);
    let lower = element(&mut dom, body, "div", &[("class", "card")]);
    let missing = element(&mut dom, body, "p", &[("class", "absent")]);
    let css = "div { color: rgb(1, 2, 3); } .card { width: 10px; } \
                   .hot { color: rgb(7, 8, 9); } p { color: rgb(10, 11, 12); }";
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let limits = StyleLimits::default();
    let presence = scan_doc_presence(&dom);
    let index =
        build_rule_index_with_presence("", &[css], &media, &limits, Some(&presence), false, None);
    let mut resolver = Resolver::new_with_presence(
        &dom,
        &index,
        &limits,
        resolve_env(&media, &fonts),
        false,
        presence,
    );
    let styles = resolver.resolve_whole_document(dom.node_count(), dom.root());
    assert_eq!(color_of(&styles, upper), Rgba8::rgba(7, 8, 9, 255));
    assert_eq!(color_of(&styles, lower), Rgba8::rgba(1, 2, 3, 255));
    assert_eq!(color_of(&styles, missing), Rgba8::rgba(10, 11, 12, 255));
    assert_eq!(computed(&styles, lower).width, LengthPctAuto::Px(10.0));
    let div_atom = dom.tag_atom(upper).expect("div tag atom");
    assert_eq!(Some(div_atom), dom.tag_atom(lower));
    let div_range = index.normal.tag_range_for(&index.atoms, "div");
    assert_ne!(div_range, (0, 0));
    let div_cached = resolver
        .cache
        .tag_bucket_cache
        .get(div_atom.as_u32() as usize);
    assert_eq!(div_cached.copied(), Some(div_range));
    let class_atom = |node: NodeId, name: &str| {
        let mut found = None;
        dom.for_each_class_atom(node, &mut |atom, class| {
            if class == name {
                found = Some(atom);
            }
        });
        found.expect("class atom")
    };
    let card_atom = class_atom(lower, "card");
    let card_range = index.normal.class_range_for(&index.atoms, "card");
    assert_ne!(card_range, (0, 0));
    let card_cached = resolver
        .cache
        .class_bucket_cache
        .get(card_atom.as_u32() as usize);
    assert_eq!(card_cached.copied(), Some(card_range));
    let absent_atom = class_atom(missing, "absent");
    let absent_cached = resolver
        .cache
        .class_bucket_cache
        .get(absent_atom.as_u32() as usize)
        .copied();
    assert_eq!(absent_cached, Some((0, 0)));
    let (mut tag_cache, mut class_cache) = (Vec::new(), Vec::new());
    for node in [upper, lower, missing] {
        let query = BucketQuery {
            dom: &dom,
            atoms: &index.atoms,
            buckets: &index.normal,
            node,
            filter: AncestorFilter::new(),
            is_root: false,
        };
        let (mut cached_out, mut uncached_out) = (Candidates::new(), Candidates::new());
        let (mut tag_buf, mut epoch, mut gen) = (String::new(), Vec::new(), 0);
        gather_bucket_candidates(
            &query,
            &mut cached_out,
            &mut tag_buf,
            &mut epoch,
            &mut gen,
            Some(&mut tag_cache),
            Some(&mut class_cache),
        );
        gather_bucket_candidates(
            &query,
            &mut uncached_out,
            &mut tag_buf,
            &mut epoch,
            &mut gen,
            None,
            None,
        );
        assert_eq!(cached_out, uncached_out);
    }
}

#[test]
fn root_font_size_change_invalidates_post_cache() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let html = element(&mut dom, root, "html", &[]);
    let div = element(&mut dom, html, "div", &[]);
    let first = element(&mut dom, div, "span", &[]);
    let body = element(&mut dom, root, "body", &[]);
    let body_div = element(&mut dom, body, "div", &[]);
    let second = element(&mut dom, body_div, "span", &[]);
    let css = "html { font-size: 10px; } body { font-size: 40px; } \
                   div { font-size: 12px; line-height: 20px; color: rgb(1, 2, 3); } \
                   span { width: 2rem; } span:nth-child(2) { color: rgb(7, 7, 7); }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(
        styles.style_for(div.as_usize()),
        styles.style_for(body_div.as_usize())
    );
    assert_eq!(computed(&styles, first).width, LengthPctAuto::Px(20.0));
    assert_eq!(computed(&styles, second).width, LengthPctAuto::Px(80.0));
}

#[test]
fn nested_rule_above_flatten_limit_matches_with_is_specificity() {
    let mut parents = vec!["#high".to_owned()];
    for i in 0..39 {
        parents.push(format!(".p{i}"));
    }
    let children: Vec<String> = (0..30).map(|i| format!("& .c{i}")).collect();
    let css = format!(
        "{} {{ {} {{ color: rgb(1, 2, 3) }} }} .p0 .c0 {{ color: rgb(9, 9, 9) }}",
        parents.join(", "),
        children.join(", "),
    );
    let mut dom = TestDom::new();
    let root = dom.root();
    let high = element(&mut dom, root, "div", &[("id", "high")]);
    let inner = element(&mut dom, high, "span", &[("class", "c0")]);
    let low = element(&mut dom, root, "div", &[("class", "p0")]);
    let low_child = element(&mut dom, low, "span", &[("class", "c0")]);
    let late = element(&mut dom, root, "div", &[("class", "p38")]);
    let last = element(&mut dom, late, "span", &[("class", "c29")]);
    let styles = resolve(&dom, "", &[css.as_str()]);
    let nested = Rgba8::rgba(1, 2, 3, 255);
    assert_eq!(color_of(&styles, inner), nested);
    assert_eq!(color_of(&styles, low_child), nested);
    assert_eq!(color_of(&styles, last), nested);
}

#[test]
fn nested_selectors_follow_css_nesting() {
    type Attrs = &'static [(&'static str, &'static str)];
    type Path = &'static [(&'static str, Attrs)];
    let (red, black) = (Rgba8::rgba(255, 0, 0, 255), Rgba8::BLACK);
    let cases: &[(&str, Path, Rgba8)] = &[
        (
            ".a { &-foo { color: red } }",
            &[("div", &[("class", "a-foo")])],
            black,
        ),
        (
            ".a { &, &-foo { color: red } }",
            &[("div", &[("class", "a")])],
            black,
        ),
        (
            "#a, .b { & .c { color: red } } .b .c { color: rgb(1, 2, 3) }",
            &[("div", &[("class", "b")]), ("span", &[("class", "c")])],
            red,
        ),
        (
            ".a .b { .x & { color: red } }",
            &[
                ("div", &[("class", "a")]),
                ("div", &[("class", "x")]),
                ("div", &[("class", "b")]),
            ],
            red,
        ),
        (
            "div { .x& { color: red } }",
            &[("div", &[("class", "x")])],
            red,
        ),
        (
            ".a::before, .b { & .c { color: red } }",
            &[("div", &[("class", "b")]), ("span", &[("class", "c")])],
            red,
        ),
        (
            ".a .b { && { color: red } }",
            &[("div", &[("class", "a")]), ("div", &[("class", "b")])],
            red,
        ),
        (
            ".a .b { & > & { color: red } }",
            &[
                ("div", &[("class", "a")]),
                ("div", &[("class", "b")]),
                ("div", &[("class", "b")]),
            ],
            red,
        ),
        (
            r#".a { [href*="a&b"] { color: red } }"#,
            &[("div", &[("class", "a")]), ("span", &[("href", "a&b")])],
            red,
        ),
        (
            "#a, .b { & .c { & .d { color: red } } } .b .c .d { color: rgb(1, 2, 3) }",
            &[
                ("div", &[("class", "b")]),
                ("span", &[("class", "c")]),
                ("i", &[("class", "d")]),
            ],
            red,
        ),
    ];
    for &(css, path, expected) in cases {
        let mut dom = TestDom::new();
        let mut node = dom.root();
        for &(tag, attrs) in path {
            node = element(&mut dom, node, tag, attrs);
        }
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(color_of(&styles, node), expected, "{css}");
    }
}

fn width_of(styles: &DocumentStyles, node: NodeId) -> LengthPctAuto {
    computed(styles, node).width
}

fn content_of(styles: &DocumentStyles, node: NodeId, pseudo: PseudoElement) -> String {
    let id = styles
        .pseudo_style_for(node.as_usize(), pseudo)
        .expect("pseudo style");
    let boxed = *styles.pool.get(id);
    let rare = styles.pool.rare_layout(boxed.rare_layout);
    styles.pool.content(rare.content).to_css()
}

fn custom_of(styles: &DocumentStyles, node: NodeId, name: &str) -> Option<String> {
    let custom = styles
        .pool
        .get(styles.style_for(node.as_usize()))
        .custom_props;
    let atom = styles.pool.lookup_atom(name)?;
    styles.pool.get_custom_prop(custom, atom).map(str::to_owned)
}

fn has_background_image(styles: &DocumentStyles, node: NodeId) -> bool {
    let boxed = computed(styles, node);
    let paint = styles.pool.paint(boxed.paint);
    !styles
        .pool
        .effects(paint.effects)
        .background_images
        .is_empty()
}

#[test]
fn attr_length_type_falls_back_on_missing_or_wrong_type() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let ok = element(&mut dom, root, "div", &[("data-w", "20px")]);
    let missing = element(&mut dom, root, "div", &[]);
    let wrong = element(&mut dom, root, "div", &[("data-w", "abc")]);
    let css = "div { width: attr(data-w type(<length>), 10px) }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(width_of(&styles, ok), LengthPctAuto::Px(20.0));
    assert_eq!(width_of(&styles, missing), LengthPctAuto::Px(10.0));
    assert_eq!(width_of(&styles, wrong), LengthPctAuto::Px(10.0));
    let css = "div { width: attr(data-w type(<length>)) }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(width_of(&styles, ok), LengthPctAuto::Px(20.0));
    assert_eq!(width_of(&styles, wrong), LengthPctAuto::Auto);
}

#[test]
fn attr_resolves_without_a_sheet_gate() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let inline = element(
        &mut dom,
        root,
        "div",
        &[("data-w", "30"), ("style", "width: attr(data-w px)")],
    );
    let second = element(&mut dom, root, "div", &[("class", "a"), ("data-w", "50")]);
    let sheets = ["div { color: red }", ".a { width: attr(data-w px) }"];
    let styles = resolve(&dom, "", &sheets);
    assert_eq!(width_of(&styles, inline), LengthPctAuto::Px(30.0));
    assert_eq!(width_of(&styles, second), LengthPctAuto::Px(50.0));
}

#[test]
fn attr_unit_appends_to_a_number_attribute() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let number = element(&mut dom, root, "div", &[("data-w", "20")]);
    let with_unit = element(&mut dom, root, "div", &[("data-w", "20px")]);
    let styles = resolve(&dom, "", &["div { width: attr(data-w px) }"]);
    assert_eq!(width_of(&styles, number), LengthPctAuto::Px(20.0));
    assert_eq!(width_of(&styles, with_unit), LengthPctAuto::Auto);
    let styles = resolve(&dom, "", &["div { width: attr(data-w %) }"]);
    assert_eq!(width_of(&styles, number), LengthPctAuto::Pct(20.0));
}

#[test]
fn attr_without_type_quotes_the_attribute_value() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let has = element(&mut dom, root, "div", &[("data-x", "hi")]);
    let missing = element(&mut dom, root, "div", &[]);
    let styles = resolve(&dom, "", &["div { --x: attr(data-x) }"]);
    assert_eq!(custom_of(&styles, has, "--x").as_deref(), Some("\"hi\""));
    assert_eq!(custom_of(&styles, missing, "--x").as_deref(), Some("\"\""));
}

#[test]
fn attr_color_type_braced_fallback_is_not_unwrapped() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let el = element(&mut dom, root, "div", &[]);
    let css = "div { color: attr(data-missing type(<color>), {rgb(1, 2, 3)}) }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(color_of(&styles, el), Rgba8::BLACK);
}

#[test]
fn attr_values_substitute_and_cycles_leave_the_property_unset() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let var_value = element(&mut dom, root, "div", &[("data-w", "var(--a)")]);
    let css = "div { --a: 20px; --b: attr(data-w type(<length>)); width: var(--b) }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(width_of(&styles, var_value), LengthPctAuto::Px(20.0));
    let cycle = element(&mut dom, root, "div", &[("data-a", "var(--a)")]);
    let css = "div { --a: attr(data-a); width: var(--a, 7px) }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(custom_of(&styles, cycle, "--a"), None);
    assert_eq!(width_of(&styles, cycle), LengthPctAuto::Px(7.0));
}

#[test]
fn attr_never_becomes_a_url() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let url = element(&mut dom, root, "div", &[("data-u", "url(x)")]);
    let plain = element(&mut dom, root, "div", &[("data-u", "a.png")]);
    let css = "div { background-image: attr(data-u type(<url>)) }";
    let styles = resolve(&dom, "", &[css]);
    assert!(!has_background_image(&styles, url));
    let css = "div { background-image: attr(data-u type(<url>), url(a.png)) }";
    let styles = resolve(&dom, "", &[css]);
    assert!(!has_background_image(&styles, url));
    // `type(<url>)` is a syntax error, so the fallback does not apply either.
    assert!(!has_background_image(&styles, plain));
    let css = "div { --u: attr(data-u type(*)); background-image: var(--u) }";
    let styles = resolve(&dom, "", &[css]);
    assert!(!has_background_image(&styles, url));
    let css = "div { background-image: attr(data-u type(*)) }";
    let styles = resolve(&dom, "", &[css]);
    assert!(!has_background_image(&styles, url));
    assert!(!has_background_image(&styles, plain));
}

#[test]
fn attr_tainted_strings_are_rejected_in_url_functions() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let quoted = element(&mut dom, root, "div", &[("data-x", "a.png")]);
    let exprs = [
        "url(attr(data-x))",
        "src(attr(data-x))",
        "image-set(attr(data-x))",
        "image-set(attr(data-x type(<string>)) 1x)",
        "-webkit-image-set(attr(data-x))",
        "image(attr(data-x))",
        "cross-fade(attr(data-x))",
        "IMAGE-SET(attr(data-x))",
        "image\\-set(attr(data-x))",
    ];
    for expr in exprs {
        let css = format!("div {{ --u: {expr} }}");
        let styles = resolve(&dom, "", &[css.as_str()]);
        assert_eq!(custom_of(&styles, quoted, "--u"), None, "{expr}");
    }
    let direct = [
        "image-set(attr(data-x))",
        "image-set(attr(data-x type(<string>)) 1x)",
        "IMAGE-SET(attr(data-x))",
        "image\\-set(attr(data-x))",
    ];
    for expr in direct {
        let css = format!("div {{ background-image: {expr} }}");
        let styles = resolve(&dom, "", &[css.as_str()]);
        assert!(!has_background_image(&styles, quoted), "{expr}");
    }
    let css = "div { --u: attr(data-x); background-image: image-set(var(--u)) }";
    let styles = resolve(&dom, "", &[css]);
    assert!(!has_background_image(&styles, quoted));
    let css = "div::before { content: attr(data-x) } div::after { content: \"a\" attr(data-x) }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(
        content_of(&styles, quoted, PseudoElement::Before),
        "\"a.png\""
    );
    assert_eq!(
        content_of(&styles, quoted, PseudoElement::After),
        "\"a\" \"a.png\""
    );
}

#[test]
fn attr_taint_survives_spaced_commented_and_escaped_function_names() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let quoted = element(&mut dom, root, "div", &[("data-x", "a.png")]);
    for func in [
        "image-set",
        "image",
        "url",
        "src",
        "-webkit-image-set",
        "cross-fade",
    ] {
        for sep in [" ", "/**/", "\\ ", "\\"] {
            let expr = format!("{func}{sep}(attr(data-x type(<string>)))");
            let css = format!("div {{ background-image: {expr} }}");
            let styles = resolve(&dom, "", &[css.as_str()]);
            assert!(!has_background_image(&styles, quoted), "{expr}");
        }
    }
    let css = "div { background-image: image-set(url(a.png) 1x) }";
    let styles = resolve(&dom, "", &[css]);
    assert!(has_background_image(&styles, quoted));
}

#[test]
fn attr_custom_property_stays_per_element() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = element(&mut dom, root, "div", &[("class", "p"), ("data-w", "20px")]);
    let child = element(&mut dom, parent, "span", &[]);
    let first = element(&mut dom, root, "div", &[("class", "p"), ("data-w", "10px")]);
    let second = element(&mut dom, root, "div", &[("class", "p"), ("data-w", "30px")]);
    let css = ".p { --w: attr(data-w type(<length>)); width: var(--w) } span { width: var(--w) }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(width_of(&styles, parent), LengthPctAuto::Px(20.0));
    assert_eq!(width_of(&styles, first), LengthPctAuto::Px(10.0));
    assert_eq!(width_of(&styles, second), LengthPctAuto::Px(30.0));
    assert_eq!(width_of(&styles, child), LengthPctAuto::Px(20.0));
}

#[test]
fn siblings_with_different_attributes_get_different_pseudo_content() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let one = element(
        &mut dom,
        root,
        "div",
        &[("class", "x"), ("data-label", "one")],
    );
    let two = element(
        &mut dom,
        root,
        "div",
        &[("class", "x"), ("data-label", "two")],
    );
    let three = element(
        &mut dom,
        root,
        "div",
        &[("class", "x"), ("data-label", "3")],
    );
    let css = ".x::before { content: attr(data-label) } .x::after { content: attr(data-label) }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(content_of(&styles, one, PseudoElement::Before), "\"one\"");
    assert_eq!(content_of(&styles, two, PseudoElement::Before), "\"two\"");
    assert_eq!(content_of(&styles, three, PseudoElement::Before), "\"3\"");
    assert_eq!(content_of(&styles, one, PseudoElement::After), "\"one\"");
    assert_eq!(content_of(&styles, three, PseudoElement::After), "\"3\"");
}

#[test]
fn siblings_with_different_attributes_get_different_widths() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let a = element(&mut dom, root, "div", &[("class", "x"), ("data-w", "10px")]);
    let b = element(&mut dom, root, "div", &[("class", "x"), ("data-w", "30px")]);
    let c = element(&mut dom, root, "div", &[("class", "x"), ("data-w", "30px")]);
    let css = ".x { width: attr(data-w type(<length>)) }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(width_of(&styles, a), LengthPctAuto::Px(10.0));
    assert_eq!(width_of(&styles, b), LengthPctAuto::Px(30.0));
    assert_eq!(width_of(&styles, c), LengthPctAuto::Px(30.0));
    assert_eq!(
        styles.style_for(b.as_usize()),
        styles.style_for(c.as_usize())
    );
}

#[test]
fn attr_in_a_shorthand_sets_every_longhand() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let first = element(&mut dom, root, "div", &[("data-m", "5")]);
    let second = element(&mut dom, root, "div", &[("data-m", "7")]);
    let styles = resolve(&dom, "", &["div { margin: attr(data-m px) }"]);
    assert_eq!(computed(&styles, first).margin, [LengthPctAuto::Px(5.0); 4]);
    assert_eq!(
        computed(&styles, second).margin,
        [LengthPctAuto::Px(7.0); 4]
    );
}

#[test]
fn content_attr_works_on_pseudo_elements() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let attrs = [
        ("data-label", "go"),
        ("href", "/x"),
        ("alt", "pic"),
        ("data-b", "b"),
    ];
    let el = element(&mut dom, root, "a", &attrs);
    let empty = element(&mut dom, root, "a", &[]);
    let css =
        "a::before { content: attr(data-label) } a::after { content: \"(\" attr(href) \")\" }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(content_of(&styles, el, PseudoElement::Before), "\"go\"");
    assert_eq!(
        content_of(&styles, el, PseudoElement::After),
        "\"(\" \"/x\" \")\""
    );
    assert_eq!(content_of(&styles, empty, PseudoElement::Before), "\"\"");
    let css = "a::before { content: attr(missing) / attr(alt) }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(
        content_of(&styles, el, PseudoElement::Before),
        "\"\" / \"pic\""
    );
    let css = "a::before { content: counter(item) attr(data-b) }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(
        content_of(&styles, el, PseudoElement::Before),
        "counter(item) \"b\""
    );
    let css = "a::before { content: \"kept\"; content: attr() }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(content_of(&styles, el, PseudoElement::Before), "\"kept\"");
    let css = "a::before { content: attr(data-x) url(a.png) }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(
        content_of(&styles, el, PseudoElement::Before),
        "\"\" url(\"a.png\")"
    );
    let odd = element(&mut dom, root, "a", &[("data-label", "a\"b\\c\nd")]);
    let css = "a::before { content: attr(data-label) }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(
        content_of(&styles, odd, PseudoElement::Before),
        "\"a\\\"b\\\\c\\a d\""
    );
    let css = "a::before { content: attr(data-x) }";
    let quoted = element(&mut dom, root, "a", &[("data-x", "url(x)")]);
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(
        content_of(&styles, quoted, PseudoElement::Before),
        "\"url(x)\""
    );
}

#[test]
fn attr_taint_inherits_through_levels_and_fallbacks() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = element(
        &mut dom,
        root,
        "div",
        &[("class", "p"), ("data-x", "a.png")],
    );
    let child = element(&mut dom, parent, "span", &[]);
    let grandchild = element(&mut dom, child, "em", &[]);
    let css = ".p { --u: attr(data-x) } span { background-image: image-set(var(--u)) } \
                   em { background-image: image-set(var(--u)) }";
    let styles = resolve(&dom, "", &[css]);
    assert!(!has_background_image(&styles, child));
    assert!(!has_background_image(&styles, grandchild));

    let chained = element(
        &mut dom,
        root,
        "div",
        &[("class", "c"), ("data-x", "a.png")],
    );
    let css = ".c { --u: attr(data-x); --b: var(--u); \
                   background-image: image-set(var(--b)) }";
    let styles = resolve(&dom, "", &[css]);
    assert!(!has_background_image(&styles, chained));

    let fallback = element(
        &mut dom,
        root,
        "div",
        &[("class", "f"), ("data-x", "a.png")],
    );
    let css = ".f { --u: attr(data-x); \
                   background-image: image-set(var(--missing, var(--u))) }";
    let styles = resolve(&dom, "", &[css]);
    assert!(!has_background_image(&styles, fallback));
    let css = ".f { background-image: image-set(var(--missing, attr(data-x))) }";
    let styles = resolve(&dom, "", &[css]);
    assert!(!has_background_image(&styles, fallback));

    let registered = element(
        &mut dom,
        root,
        "div",
        &[("class", "r"), ("data-x", "a.png")],
    );
    let css = "@property --s { syntax: \"<string>\"; inherits: true; } \
                   .r { --s: attr(data-x); background-image: image-set(var(--s)) }";
    let styles = resolve(&dom, "", &[css]);
    assert!(!has_background_image(&styles, registered));
}

#[test]
fn attr_taint_rejects_url_text_and_allows_safe_uses() {
    let mut dom = TestDom::new();
    let root = dom.root();
    for bad in ["url(evil)", "URL(evil)"] {
        let el = element(&mut dom, root, "div", &[("class", "bad"), ("data-x", bad)]);
        let css = ".bad { background-image: attr(data-x type(*)) }";
        let styles = resolve(&dom, "", &[css]);
        assert!(!has_background_image(&styles, el), "{bad}");
        let css = ".bad { --u: attr(data-x type(*)); \
                       background-image: image-set(var(--u)) }";
        let styles = resolve(&dom, "", &[css]);
        assert!(!has_background_image(&styles, el), "{bad}");
    }
    let safe = element(
        &mut dom,
        root,
        "div",
        &[("class", "ok"), ("data-c", "red"), ("x", "hi")],
    );
    let css = ".ok { background: url(a.png) attr(data-c type(<color>)) }";
    let styles = resolve(&dom, "", &[css]);
    assert!(has_background_image(&styles, safe));
    let css = ".ok::before { content: attr(x) }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(content_of(&styles, safe, PseudoElement::Before), "\"hi\"");
}

#[test]
fn equal_custom_text_with_and_without_taint_does_not_share() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let plain = element(
        &mut dom,
        root,
        "div",
        &[("class", "a"), ("data-x", "a.png")],
    );
    let tainted = element(
        &mut dom,
        root,
        "div",
        &[("class", "b"), ("data-x", "a.png")],
    );
    let css = ".a { --u: \"a.png\"; background-image: image-set(var(--u)) } \
                   .b { --u: attr(data-x); background-image: image-set(var(--u)) }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(
        custom_of(&styles, plain, "--u"),
        custom_of(&styles, tainted, "--u")
    );
    assert!(has_background_image(&styles, plain));
    assert!(!has_background_image(&styles, tainted));
    let plain_custom = styles
        .pool
        .get(styles.style_for(plain.as_usize()))
        .custom_props;
    let tainted_custom = styles
        .pool
        .get(styles.style_for(tainted.as_usize()))
        .custom_props;
    assert_ne!(plain_custom, tainted_custom);
}

#[test]
fn pages_without_attr_skip_attribute_keys() {
    let index = index_of("div { width: 10px; color: red } div::before { content: \"x\" }");
    assert!(!index.has_attr_decls);
    assert!(index.decl_attr_names.is_empty());
    let has = crate::cascade::rule_index::contains_substitution;
    assert!(!has("10px solid red"));
    assert!(has("var(--x)"));
    assert!(has("attr(data-x)"));
    let with_attr = index_of("div::before { content: attr(data-label) }");
    assert!(with_attr.has_attr_decls);
    assert_eq!(with_attr.decl_attr_names, ["data-label"]);
    let after_bad = index_of("p { color: attr(!); width: ATTR(data-w px) } i { top: 1px }");
    assert_eq!(after_bad.decl_attr_names, ["data-w"]);
    let reads: Vec<bool> = after_bad.rule_meta.iter().map(|m| m.reads_attr()).collect();
    assert_eq!(reads, [true, false]);
    let repeated = index_of("a { width: attr(w px) } b { top: 1px } i { width: attr(w px) }");
    let reads: Vec<bool> = repeated.rule_meta.iter().map(|m| m.reads_attr()).collect();
    assert_eq!(reads, [true, false, true]);
}

#[test]
fn a_malformed_attr_call_is_dropped_in_every_copy_of_a_block() {
    let css = "b::before { content: \"x\"; content: attr(!) } \
             p::before { content: \"x\"; content: attr(!) } \
             i::before { content: \"x\"; content: attr(w) }";
    let reads: Vec<bool> = index_of(css)
        .rule_meta
        .iter()
        .map(|meta| meta.reads_attr())
        .collect();
    assert_eq!(reads, [true, true, true]);
    let mut dom = TestDom::new();
    let root = dom.root();
    let first = element(&mut dom, root, "b", &[]);
    let copy = element(&mut dom, root, "p", &[]);
    let valid = element(&mut dom, root, "i", &[("w", "7")]);
    let styles = resolve(&dom, "", &[css]);
    let before = |node| content_of(&styles, node, PseudoElement::Before);
    assert_eq!(before(first), "\"x\"");
    assert_eq!(before(copy), "\"x\"");
    assert_eq!(before(valid), "\"7\"");
}

#[test]
fn malformed_substitution_calls_are_dropped_at_parse_time() {
    let refused = [
        "var()",
        "var(a)",
        "var(--)",
        "var(--a b)",
        "env()",
        "env(1)",
        "env(a b)",
        "attr()",
        "attr(1)",
        "attr(a b c)",
        "attr(,)",
        "attr(a|b)",
    ];
    let mut dom = TestDom::new();
    let root = dom.root();
    let div = element(&mut dom, root, "div", &[]);
    for bad in refused {
        let css = format!("div {{ width: 5px; width: {bad} }}");
        let styles = resolve(&dom, "", &[&css]);
        assert_eq!(
            computed(&styles, div).width,
            LengthPctAuto::Px(5.0),
            "{bad}"
        );
        let css = format!("div {{ margin: 5px; margin: {bad} }}");
        let styles = resolve(&dom, "", &[&css]);
        assert_eq!(
            computed(&styles, div).margin,
            [LengthPctAuto::Px(5.0); 4],
            "{bad}"
        );
        let css = format!("div {{ --x: 5px; --x: {bad}; width: var(--x) }}");
        let styles = resolve(&dom, "", &[&css]);
        assert_eq!(
            computed(&styles, div).width,
            LengthPctAuto::Px(5.0),
            "{bad}"
        );
    }
    let css = "div { width: 5px; width: var(--x, var(a)) }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(computed(&styles, div).width, LengthPctAuto::Px(5.0));
}

#[test]
fn attr_before_content_is_not_shared_between_elements() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let one = element(&mut dom, root, "p", &[("class", "c"), ("data-a", "one")]);
    let two = element(&mut dom, root, "p", &[("class", "c"), ("data-a", "two")]);
    let again = element(&mut dom, root, "p", &[("class", "c"), ("data-a", "one")]);
    let css = "p::before { content: attr(data-a) }";
    let styles = resolve(&dom, "", &[css]);
    let before = |node| content_of(&styles, node, PseudoElement::Before);
    assert_eq!(before(one), "\"one\"");
    assert_eq!(before(two), "\"two\"");
    assert_eq!(before(again), before(one));
}

#[test]
fn attr_named_by_an_attribute_value_is_not_shared() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let nested = "attr(data-b)";
    let one = element(
        &mut dom,
        root,
        "p",
        &[("data-a", nested), ("data-b", "one")],
    );
    let two = element(
        &mut dom,
        root,
        "p",
        &[("data-a", nested), ("data-b", "two")],
    );
    let styles = resolve(&dom, "", &["p::before { content: attr(data-a type(*)) }"]);
    let before = |node| content_of(&styles, node, PseudoElement::Before);
    assert_eq!(before(one), "\"one\"");
    assert_eq!(before(two), "\"two\"");
}

#[test]
fn attr_width_resolves_per_element() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let ten = element(&mut dom, root, "p", &[("data-w", "10")]);
    let twenty = element(&mut dom, root, "p", &[("data-w", "20")]);
    let css = "p { width: attr(data-w px) }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(width_of(&styles, ten), LengthPctAuto::Px(10.0));
    assert_eq!(width_of(&styles, twenty), LengthPctAuto::Px(20.0));
}

#[test]
fn attr_width_rule_skips_siblings_without_the_attr() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let plain_a = element(&mut dom, root, "p", &[]);
    let plain_b = element(&mut dom, root, "p", &[]);
    let sized = element(&mut dom, root, "p", &[("class", "x"), ("data-w", "30")]);
    let css = ".x { width: attr(data-w px) } p { color: red }";
    let styles = resolve(&dom, "", &[css]);
    let red = Rgba8::rgba(255, 0, 0, 255);
    assert_eq!(width_of(&styles, plain_a), LengthPctAuto::Auto);
    assert_eq!(width_of(&styles, plain_b), LengthPctAuto::Auto);
    assert_eq!(width_of(&styles, sized), LengthPctAuto::Px(30.0));
    for node in [plain_a, plain_b, sized] {
        assert_eq!(color_of(&styles, node), red);
    }
}

#[test]
fn attr_restyle_updates_before_content() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let el = element(&mut dom, root, "p", &[("data-a", "one")]);
    let css = "p::before { content: attr(data-a) }";
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let limits = StyleLimits::default();
    let index = build_rule_index("", &[css], &media, &limits);
    let mut styles = resolve(&dom, "", &[css]);
    let env = resolve_env(&media, &fonts);
    dom.set_attr(el, "data-a", "two");
    styles.restyle_for_attr_change(&dom, &index, el, "data-a", env, &limits);
    assert_eq!(content_of(&styles, el, PseudoElement::Before), "\"two\"");
}

#[test]
fn attr_content_fallback_applies_only_when_the_attribute_is_missing() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let missing = element(&mut dom, root, "p", &[]);
    let empty = element(&mut dom, root, "p", &[("data-a", "")]);
    let css = "p::before { content: attr(data-a, \"none\") }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(
        content_of(&styles, missing, PseudoElement::Before),
        "\"none\""
    );
    assert_eq!(content_of(&styles, empty, PseudoElement::Before), "\"\"");
}

fn has_ext(styles: &DocumentStyles, node: NodeId, prop: PropertyId) -> bool {
    styles
        .pool
        .ext_value(computed(styles, node).ext, prop)
        .is_some()
}

#[test]
fn attr_taint_from_a_grandparent_blocks_url_functions() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let gp = element(
        &mut dom,
        root,
        "div",
        &[("class", "p"), ("data-x", "a.png")],
    );
    let mid = element(&mut dom, gp, "div", &[]);
    let child = element(&mut dom, mid, "span", &[]);
    let exprs = [
        "url(var(--a))",
        "image-set(var(--a) 1x)",
        "src(var(--a))",
        "-webkit-image-set(var(--a) 1x)",
        "cross-fade(var(--a), url(b.png))",
    ];
    for expr in exprs {
        let css = format!(".p {{ --a: attr(data-x type(*)) }} span {{ background-image: {expr} }}");
        let styles = resolve(&dom, "", &[css.as_str()]);
        assert!(!has_background_image(&styles, child), "{expr}");
    }
    let supported = [
        "url(var(--a))",
        "image-set(var(--a) 1x)",
        "-webkit-image-set(var(--a) 1x)",
    ];
    for expr in supported {
        let css = format!(".p {{ --a: \"a.png\" }} span {{ background-image: {expr} }}");
        let styles = resolve(&dom, "", &[css.as_str()]);
        assert!(has_background_image(&styles, child), "control {expr}");
    }
}

#[test]
fn attr_text_carrying_a_url_function_is_rejected() {
    let mut dom = TestDom::new();
    let root = dom.root();
    for bad in ["url(evil)", "URL(evil)", "\\75rl(evil)", "u\\72l(evil)"] {
        let el = element(&mut dom, root, "div", &[("class", "b"), ("data-x", bad)]);
        let css = "div.b { background-image: attr(data-x type(*)) }";
        let styles = resolve(&dom, "", &[css]);
        assert!(!has_background_image(&styles, el), "type(*) direct {bad}");
        let css = "div.b { --u: attr(data-x type(*)); background-image: var(--u) }";
        let styles = resolve(&dom, "", &[css]);
        assert!(!has_background_image(&styles, el), "type(*) custom {bad}");
        let css = "div.b { --u: attr(data-x type(*)) }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(custom_of(&styles, el, "--u"), None, "custom prop {bad}");
        let css = "div.b { background-image: attr(data-x raw-string) }";
        let styles = resolve(&dom, "", &[css]);
        assert!(
            !has_background_image(&styles, el),
            "raw-string direct {bad}"
        );
        let css = "div.b { --u: attr(data-x raw-string); background-image: image-set(var(--u)) }";
        let styles = resolve(&dom, "", &[css]);
        assert!(
            !has_background_image(&styles, el),
            "raw-string custom {bad}"
        );
    }
}

#[test]
fn attr_taint_blocks_split_url_functions() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let el = element(
        &mut dom,
        root,
        "div",
        &[("class", "s"), ("data-x", "a.png"), ("data-n", "url")],
    );
    let cases = [
        ".s { --p: url; background-image: var(--p)(attr(data-x)) }",
        ".s { --open: url(; background-image: var(--open) attr(data-x) ) }",
        ".s { --t: attr(data-n type(*)); background-image: var(--t)(evil) }",
        ".s { --t: attr(data-n type(*)); background-image: var(--t) evil }",
    ];
    for css in cases {
        let styles = resolve(&dom, "", &[css]);
        assert!(!has_background_image(&styles, el), "{css}");
    }
    let css = ".s { --open: \"url(\"; --v: var(--open) attr(data-x) \")\" }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(
        custom_of(&styles, el, "--v").as_deref(),
        Some("\"url(\" \"a.png\" \")\"")
    );
    let css = ".s::before { content: \"url(\" attr(data-x) }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(
        content_of(&styles, el, PseudoElement::Before),
        "\"url(\" \"a.png\""
    );
}

#[test]
fn attr_taint_survives_fallbacks_registration_inheritance_and_shorthands() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let el = element(
        &mut dom,
        root,
        "div",
        &[("class", "f"), ("data-x", "a.png")],
    );
    let css = ".f { --b: var(--missing, attr(data-x type(*))); background-image: url(var(--b)) }";
    let styles = resolve(&dom, "", &[css]);
    assert!(!has_background_image(&styles, el), "fallback");
    let css = "@property --u { syntax: \"*\"; inherits: true; } \
                   .f { --u: attr(data-x type(*)); background-image: url(var(--u)) }";
    let styles = resolve(&dom, "", &[css]);
    assert!(!has_background_image(&styles, el), "registered *");
    let css = "@property --s { syntax: \"<string>\"; inherits: true; } \
                   .f { --s: attr(data-x); background-image: image-set(var(--s)) }";
    let styles = resolve(&dom, "", &[css]);
    assert!(!has_background_image(&styles, el), "registered string");
    let css = "@property --i { syntax: \"*\"; inherits: false; initial-value: a.png; } \
                   .f { background-image: url(var(--i)) }";
    let styles = resolve(&dom, "", &[css]);
    assert!(has_background_image(&styles, el), "initial value");
    let css = "@property --i { syntax: \"*\"; inherits: false; initial-value: a.png; } \
                   .f { --i: attr(data-x type(*)); background-image: url(var(--i)) }";
    let styles = resolve(&dom, "", &[css]);
    assert!(!has_background_image(&styles, el), "tainted registered");
    let css = "@property --s { syntax: \"<string>\"; inherits: true; \
                   initial-value: \"a.png\"; } \
                   .f { --s: attr(data-x type(*)); background-image: image-set(var(--s)) }";
    let styles = resolve(&dom, "", &[css]);
    assert!(has_background_image(&styles, el), "restored initial");
    let css = ".f { --u: attr(data-x type(*)); background: url(var(--u)) }";
    let styles = resolve(&dom, "", &[css]);
    assert!(!has_background_image(&styles, el), "shorthand var");
    let parent = element(
        &mut dom,
        root,
        "div",
        &[("class", "p"), ("data-x", "a.png")],
    );
    let child = element(&mut dom, parent, "span", &[]);
    let css = ".p { --u: attr(data-x type(*)) } span { background-image: url(var(--u)) }";
    let styles = resolve(&dom, "", &[css]);
    assert!(!has_background_image(&styles, child), "inherit");
    let css = ".p { --u: attr(data-x type(*)) } \
                   span { --u: inherit; background-image: url(var(--u)) }";
    let styles = resolve(&dom, "", &[css]);
    assert!(!has_background_image(&styles, child), "explicit inherit");
    let layered = element(
        &mut dom,
        root,
        "div",
        &[("class", "l"), ("data-x", "a.png")],
    );
    let css = "@layer base, top; @layer base { .l { --u: attr(data-x type(*)) } } \
                   @layer top { .l { --u: revert-layer; background-image: url(var(--u)) } }";
    let styles = resolve(&dom, "", &[css]);
    assert!(!has_background_image(&styles, layered), "revert-layer");
}

#[test]
fn tainted_and_plain_equal_text_stay_separate_in_both_orders() {
    let css = ".a { --u: \"a.png\"; background-image: url(var(--u)) } \
                   .b { --u: attr(data-x); background-image: url(var(--u)) }";
    for reverse in [false, true] {
        let mut dom = TestDom::new();
        let root = dom.root();
        let (plain, tainted) = if reverse {
            let t = element(
                &mut dom,
                root,
                "div",
                &[("class", "b"), ("data-x", "a.png")],
            );
            let p = element(
                &mut dom,
                root,
                "div",
                &[("class", "a"), ("data-x", "a.png")],
            );
            (p, t)
        } else {
            let p = element(
                &mut dom,
                root,
                "div",
                &[("class", "a"), ("data-x", "a.png")],
            );
            let t = element(
                &mut dom,
                root,
                "div",
                &[("class", "b"), ("data-x", "a.png")],
            );
            (p, t)
        };
        let styles = resolve(&dom, "", &[css]);
        assert!(has_background_image(&styles, plain), "plain {reverse}");
        assert!(!has_background_image(&styles, tainted), "tainted {reverse}");
        assert_eq!(
            custom_of(&styles, plain, "--u"),
            custom_of(&styles, tainted, "--u")
        );
    }
    let mut dom = TestDom::new();
    let root = dom.root();
    let plain = element(
        &mut dom,
        root,
        "div",
        &[("class", "a"), ("data-x", "a.png")],
    );
    let tainted = element(
        &mut dom,
        root,
        "div",
        &[("class", "b"), ("data-x", "a.png")],
    );
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let limits = StyleLimits::default();
    let index = build_rule_index("", &[css], &media, &limits);
    let mut styles = resolve(&dom, "", &[css]);
    let env = resolve_env(&media, &fonts);
    for value in ["b.png", "a.png"] {
        dom.set_attr(tainted, "data-x", value);
        styles.restyle_for_attr_change(&dom, &index, tainted, "data-x", env, &limits);
        assert!(
            has_background_image(&styles, plain),
            "plain after restyle {value}"
        );
        assert!(
            !has_background_image(&styles, tainted),
            "tainted after restyle {value}"
        );
    }
}

#[test]
fn attr_taint_blocks_every_url_loading_property() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let bad = element(
        &mut dom,
        root,
        "div",
        &[("class", "bad"), ("data-x", "a.png")],
    );
    let good = element(
        &mut dom,
        root,
        "div",
        &[("class", "good"), ("data-x", "a.png")],
    );
    let decls = "list-style-image: url(var(--u)); \
            border-image-source: url(var(--u)); mask-image: url(var(--u)); \
            cursor: url(var(--u)), auto; filter: url(var(--u)); \
            clip-path: url(var(--u)); offset-path: url(var(--u))";
    let css = format!(
        ".bad {{ --u: attr(data-x type(*)); {decls} }} \
             .good {{ --u: \"a.png\"; {decls} }} \
             div.bad::before {{ content: url(var(--u)) }} \
             div.good::before {{ content: url(var(--u)) }}"
    );
    let styles = resolve(&dom, "", &[css.as_str()]);
    let props = [
        PropertyId::ListStyleImage,
        PropertyId::BorderImageSource,
        PropertyId::MaskImage,
        PropertyId::Cursor,
        PropertyId::OffsetPath,
    ];
    for prop in props {
        assert!(has_ext(&styles, good, prop), "control {prop:?}");
        assert!(!has_ext(&styles, bad, prop), "tainted {prop:?}");
    }
    for (node, valid) in [(good, true), (bad, false)] {
        let boxed = computed(&styles, node);
        let paint = styles.pool.paint(boxed.paint);
        let effects = styles.pool.effects(paint.effects);
        assert_eq!(!effects.filters.is_empty(), valid, "filter");
        assert_eq!(effects.clip_path.is_some(), valid, "clip-path");
    }
    assert!(styles
        .pseudo_style_for(bad.as_usize(), PseudoElement::Before)
        .is_none());
    assert!(content_of(&styles, good, PseudoElement::Before).contains("a.png"));
}

#[test]
fn attr_names_are_case_sensitive_outside_html() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let html = element(&mut dom, root, "div", &[("data-x", "hi")]);
    let math = element(&mut dom, root, "math", &[]);
    dom.set_namespace(math, NamespaceId::MathMl);
    dom.set_attr(math, "definitionURL", "hi");
    let content = |selector: &str, name: &str, node| {
        let css = format!("{selector}::before {{ content: attr({name}) }}");
        content_of(&resolve(&dom, "", &[&css]), node, PseudoElement::Before)
    };
    assert_eq!(content("div", "DATA-X", html), "\"hi\"");
    assert_eq!(content("math", "definitionURL", math), "\"hi\"");
    assert_eq!(content("math", "definitionurl", math), "\"\"");
}

#[test]
fn attr_negative_controls_stay_valid() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let el = element(
        &mut dom,
        root,
        "div",
        &[
            ("class", "ok"),
            ("data-x", "hi"),
            ("data-w", "20"),
            ("data-c", "red"),
        ],
    );
    let css = "div.ok { width: attr(data-w px); color: attr(data-c type(<color>)) } \
                   div.ok::before { content: attr(data-x) } \
                   div.ok::after { content: \"url(\" attr(data-x) \")\" }";
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(width_of(&styles, el), LengthPctAuto::Px(20.0));
    assert_eq!(color_of(&styles, el), Rgba8::rgba(255, 0, 0, 255));
    assert_eq!(content_of(&styles, el, PseudoElement::Before), "\"hi\"");
    assert_eq!(
        content_of(&styles, el, PseudoElement::After),
        "\"url(\" \"hi\" \")\""
    );
}

macro_rules! forward_dom {
        ($($m:ident($($a:ident: $t:ty),*) -> $r:ty;)*) => {
            $(fn $m(&self, $($a: $t),*) -> $r { self.inner.$m($($a),*) })*
        };
    }

struct CountDom {
    inner: TestDom,
    parents: Cell<usize>,
    class_scans: Cell<usize>,
    has_class_calls: Cell<usize>,
    panic_target: Option<NodeId>,
    armed: Cell<bool>,
}

impl CountDom {
    fn new(inner: TestDom) -> Self {
        Self {
            inner,
            parents: Cell::new(0),
            class_scans: Cell::new(0),
            has_class_calls: Cell::new(0),
            panic_target: None,
            armed: Cell::new(false),
        }
    }
}

impl DomView for CountDom {
    fn parent(&self, n: NodeId) -> Option<NodeId> {
        self.parents.set(self.parents.get() + 1);
        self.inner.parent(n)
    }
    fn is_element(&self, n: NodeId) -> bool {
        if self.armed.get() && self.panic_target == Some(n) {
            panic!("injected mid-restyle panic");
        }
        self.inner.is_element(n)
    }
    fn has_class(&self, n: NodeId, c: &str, ci: bool) -> bool {
        self.has_class_calls.set(self.has_class_calls.get() + 1);
        self.inner.has_class(n, c, ci)
    }
    fn for_each_class(&self, n: NodeId, f: &mut dyn FnMut(&str)) {
        self.class_scans.set(self.class_scans.get() + 1);
        self.inner.for_each_class(n, f);
    }
    forward_dom! { node_count() -> usize; root() -> NodeId; first_child(n: NodeId) -> Option<NodeId>; last_child(n: NodeId) -> Option<NodeId>; prev_sibling(n: NodeId) -> Option<NodeId>; next_sibling(n: NodeId) -> Option<NodeId>; is_text(n: NodeId) -> bool; is_empty_for_pseudo(n: NodeId) -> bool; tag_name(n: NodeId) -> Option<&str>; namespace(n: NodeId) -> NamespaceId; id_str(n: NodeId) -> Option<&str>; attr_value(n: NodeId, a: &str) -> Option<&str>; element_state(n: NodeId) -> ElementState; inline_style(n: NodeId) -> Option<&str>; }
}

#[test]
fn pool_text_stays_bounded_across_restyles() {
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let config = SandConfig::default();
    let env = resolve_env(&media, &fonts);
    let mut dom = TestDom::new();
    let root = dom.root();
    let node = element(&mut dom, root, "div", &[("data-n", "0")]);
    let css = "div { --a: attr(data-n); --b: var(--a) var(--a) var(--a) var(--a); \
                   --c: var(--b) var(--b) var(--b) var(--b); \
                   width: attr(data-n type(<length>), 1px); }";
    let index = build_rule_index(&config.ua_stylesheet, &[css], &media, &config.limits);
    let mut styles = resolve_document_with_index(&dom, &index, &media, &fonts, &config);
    styles.pool.set_retained_limit(4096);
    let generation = styles.generation();
    for i in 1..=200 {
        dom.set_attr(node, "data-n", &format!("{i}px"));
        styles.restyle_for_attr_change(&dom, &index, node, "data-n", env, &config.limits);
    }
    assert!(styles.generation() > generation);
    assert!(!styles.pool.over_retained_limit());
}

#[test]
fn long_inline_style_keeps_every_declaration() {
    let limits = StyleLimits::default();
    let parse = |text: &str| -> (usize, bool) {
        let (mut cache, mut overflow, mut names, mut arena) =
            (TextMap::default(), Vec::new(), Vec::new(), String::new());
        let (decls, overflowed) = inline_decls(
            text,
            None,
            &limits,
            &mut cache,
            &mut overflow,
            &mut names,
            &mut arena,
            0,
            Context::default(),
        );
        (decls.len(), overflowed)
    };
    let style = "color:red;".repeat(16_385);
    let (count, _) = parse(&style);
    assert_eq!(count, 16_385);
    assert_eq!(parse("color:red;width:1px"), (2, false));
}

#[test]
fn inline_cache_charges_expanded_decls() {
    let limits = StyleLimits::default();
    let mut cache = TextMap::default();
    let mut overflow_buf = Vec::new();
    let mut names = Vec::new();
    let mut arena = String::new();
    let style = "all:unset;".repeat(600);
    let (decls, overflow) = inline_decls(
        &style,
        None,
        &limits,
        &mut cache,
        &mut overflow_buf,
        &mut names,
        &mut arena,
        0,
        Context::default(),
    );
    let bytes = std::mem::size_of_val(decls);
    assert!(overflow || bytes <= INLINE_ARENA_CAP);
    if overflow {
        assert!(cache.is_empty());
    }
}

#[test]
fn inline_cache_counts_style_text_keys() {
    let (l, mut c) = (StyleLimits::default(), TextMap::default());
    let (mut o, mut n, mut a) = (Vec::new(), Vec::new(), String::new());
    let pad = "x".repeat(INLINE_ARENA_CAP / 3);
    let full = (0..4).any(|i| {
        let t = format!("/*{i}{pad}*/");
        inline_decls(
            &t,
            None,
            &l,
            &mut c,
            &mut o,
            &mut n,
            &mut a,
            0,
            Context::default(),
        )
        .1
    });
    assert!(full && c.keys().map(String::len).sum::<usize>() <= INLINE_ARENA_CAP);
}

#[test]
fn long_sort_stays_below_quadratic() {
    #[derive(Clone, Copy, Eq, PartialEq)]
    struct Counted(u32);
    impl Ord for Counted {
        fn cmp(&self, other: &Self) -> std::cmp::Ordering {
            COUNTED.with(|c| c.set(c.get() + 1));
            self.0.cmp(&other.0)
        }
    }
    impl PartialOrd for Counted {
        fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
            Some(self.cmp(other))
        }
    }
    thread_local! {
        static COUNTED: Cell<usize> = const { Cell::new(0) };
    }
    let run = |r: usize| -> usize {
        let half = (r / 2) as u32;
        let mut data: Vec<Counted> = (half..r as u32).chain(0..half).map(Counted).collect();
        COUNTED.with(|c| c.set(0));
        shell_sort(&mut data);
        COUNTED.with(|c| c.get())
    };
    let c1 = run(20_000);
    let c2 = run(40_000);
    assert!(c2 * 10 <= c1 * 23, "c1={c1}, c2={c2}");
    let mut pairs: Vec<(u32, u16)> = (0..5000u32).rev().map(|i| (i / 7, i as u16)).collect();
    let mut expected = pairs.clone();
    expected.sort_unstable();
    shell_sort(&mut pairs);
    assert_eq!(pairs, expected);
}

#[test]
fn scope_walk_is_linear_and_matches_nested_limits() {
    let measure = |h: usize| -> usize {
        let mut dom = TestDom::new();
        let root = dom.root();
        element(&mut dom, root, "div", &[("class", "b")]);
        let mut cur = root;
        for _ in 0..h {
            cur = element(&mut dom, cur, "div", &[("class", "a")]);
        }
        let view = CountDom::new(dom);
        let css = "@scope (.a) to (.b) { .x { color: red } }";
        let _ = resolve_document(
            &view,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &SandConfig::default(),
            &[css],
        );
        view.class_scans.get()
    };
    let s1 = measure(200);
    let s2 = measure(400);
    assert!(s2 * 10 <= s1 * 23, "s1={s1}, s2={s2}");
    let mut dom = TestDom::new();
    let root = dom.root();
    let outer = element(&mut dom, root, "div", &[("class", "a")]);
    let inner = element(&mut dom, outer, "div", &[("class", "a")]);
    let hit = element(&mut dom, inner, "span", &[("class", "x")]);
    let limit = element(&mut dom, inner, "div", &[("class", "b")]);
    let blocked = element(&mut dom, limit, "span", &[("class", "x")]);
    let styles = resolve(
        &dom,
        "",
        &["@scope (.a) to (.b) { .x { color: rgb(1, 2, 3) } }"],
    );
    assert_eq!(color_of(&styles, hit), Rgba8::rgba(1, 2, 3, 255));
    assert_ne!(color_of(&styles, blocked), Rgba8::rgba(1, 2, 3, 255));
}

#[test]
fn scope_lookup_finds_limits_and_enters_outer_scopes_first() {
    let css = "@scope (.a) to (.end) { span { color: rgb(1, 2, 3); } } \
                   @scope (.out) { @scope (.in) { i { color: rgb(4, 5, 6); } } }";
    let mut dom = TestDom::new();
    let root = dom.root();
    let outer = element(&mut dom, root, "div", &[("class", "a")]);
    let inside = element(&mut dom, outer, "span", &[]);
    let end = element(&mut dom, outer, "div", &[("class", "end")]);
    let limited = element(&mut dom, end, "span", &[]);
    let both = element(&mut dom, root, "div", &[("class", "in out")]);
    let nested = element(&mut dom, both, "i", &[]);
    let styles = resolve(&dom, "", &[css]);
    assert_eq!(color_of(&styles, inside), Rgba8::rgba(1, 2, 3, 255));
    assert_eq!(color_of(&styles, limited), Rgba8::BLACK);
    assert_eq!(color_of(&styles, nested), Rgba8::rgba(4, 5, 6, 255));
}

#[test]
fn scope_lookup_indexes_roots_and_prunes_descendant_trials() {
    let build = |scopes: usize, depth: usize| -> (usize, usize, bool) {
        let mut css = String::from("@scope (.s) { :scope .y .x { color: rgb(255, 0, 0); } }");
        for i in 0..scopes {
            css.push_str(&format!(
                "@scope (.t{i}) {{ .z {{ color: rgb(0, 0, 255); }} }}"
            ));
        }
        let mut dom = TestDom::new();
        let root = dom.root();
        let top = element(&mut dom, root, "div", &[("class", "y")]);
        let mut cur = top;
        for _ in 0..depth {
            cur = element(&mut dom, cur, "div", &[("class", "s x")]);
        }
        let view = CountDom::new(dom);
        let styles = resolve_whole(&view, &css);
        (
            view.class_scans.get(),
            view.parents.get(),
            color_of(&styles, cur) == Rgba8::BLACK,
        )
    };
    let (c0, p40, black) = build(0, 40);
    let (c20, _, _) = build(20, 40);
    let (_, p80, _) = build(0, 80);
    assert!(
        black && c20 <= c0 + 40,
        "scope scan not indexed: {c0} -> {c20}"
    );
    assert!(
        p80 <= p40 * 5,
        "descendant scope trials not pruned: {p40} -> {p80}"
    );
}

#[test]
fn sibling_restyle_shares_ancestor_walk() {
    let measure = |h: usize, k: usize| -> usize {
        let mut dom = TestDom::new();
        let root = dom.root();
        let mut cur = root;
        for _ in 0..h {
            cur = element(&mut dom, cur, "div", &[]);
        }
        let first = element(&mut dom, cur, "span", &[]);
        for _ in 1..k {
            element(&mut dom, cur, "span", &[("class", "b")]);
        }
        let media = DefaultMediaEnv::default();
        let config = SandConfig::default();
        let css = ".a + .b { color: red }";
        let mut styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[css]);
        let index = build_rule_index("", &[css], &media, &config.limits);
        dom.set_attr(first, "class", "a");
        let view = CountDom::new(dom);
        let env = resolve_env(&media, &DefaultFontMetrics);
        styles.restyle_for_class_change(&view, &index, first, "a", env, &config.limits);
        view.parents.get()
    };
    let p1 = measure(200, 200);
    let p2 = measure(400, 400);
    assert!(p2 * 10 <= p1 * 23, "p1={p1}, p2={p2}");
}

#[test]
fn pseudo_style_cleared_when_rule_removed() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let div = element(&mut dom, root, "div", &[("class", "a")]);
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let config = SandConfig::default();
    let css1 = ".a::before { content: \"secret\"; color: red; }";
    let mut styles = resolve_document(&dom, &media, &fonts, &config, &[css1]);
    assert!(styles
        .pseudo_style_for(div.as_usize(), PseudoElement::Before)
        .is_some());
    let index = build_rule_index(
        &config.ua_stylesheet,
        &[".a { color: blue; }"],
        &media,
        &config.limits,
    );
    restyle_subtree(&dom, root, &mut styles, &media, &fonts, &index, &config);
    assert_eq!(
        styles.pseudo_style_for(div.as_usize(), PseudoElement::Before),
        None
    );
}

#[test]
fn bucket_cache_bounded_with_unrelated_atoms() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let node = element(&mut dom, root, "div", &[("class", "a")]);
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let config = SandConfig::default();
    let css = ".a { color: red; } .b { color: blue; }";
    let index = build_rule_index(&config.ua_stylesheet, &[css], &media, &config.limits);
    let env = resolve_env(&media, &fonts);
    let mut styles = resolve_document_with_index(&dom, &index, &media, &fonts, &config);
    for i in 0..20_000 {
        dom.set_attr(node, "data-k", &format!("v{i}"));
    }
    dom.set_attr(node, "class", "b");
    styles.restyle_for_class_change(&dom, &index, node, "b", env, &config.limits);
    assert!(styles.restyle_cache.0.is_some());
    assert_eq!(color_of(&styles, node), Rgba8::rgba(0, 0, 255, 255));
    let big = format!("--k: {};", "x".repeat(256 * 1024));
    dom.set_attr(node, "style", &big);
    styles.restyle_for_class_change(&dom, &index, node, "b", env, &config.limits);
    let cache = styles.restyle_cache.0.as_ref().expect("restyle cache");
    assert!(cache.class_bucket_cache.len() <= 4096);
    assert!(cache.decl_arena.capacity() <= INLINE_ARENA_CAP);
}

#[test]
fn restyle_subtree_leaf_uses_cached_incremental_path() {
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let config = SandConfig::default();
    let index = build_rule_index(
        "",
        &[".a { color: rgb(255, 0, 0) }"],
        &media,
        &config.limits,
    );
    let measure = |n: usize| -> (usize, bool) {
        let mut dom = TestDom::new();
        let root = dom.root();
        let ul = element(&mut dom, root, "ul", &[]);
        let mut last = ul;
        for _ in 0..n {
            last = element(&mut dom, ul, "li", &[]);
        }
        let mut styles = resolve_document_with_index(&dom, &index, &media, &fonts, &config);
        dom.set_attr(last, "class", "a");
        let view = CountDom::new(dom);
        restyle_subtree(&view, last, &mut styles, &media, &fonts, &index, &config);
        let red = color_of(&styles, last) == Rgba8::rgba(255, 0, 0, 255);
        (view.class_scans.get(), red)
    };
    let (s1, red1) = measure(200);
    let (s2, red2) = measure(800);
    assert!(
        s2 <= s1 * 2 && s2 < 50 && red1 && red2,
        "200 -> {s1}, 800 -> {s2}"
    );
}

#[test]
fn panic_mid_restyle_poisons_until_full_pass() {
    use std::panic::{catch_unwind, AssertUnwindSafe};
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = element(&mut dom, root, "div", &[]);
    let child = element(&mut dom, parent, "span", &[]);
    let config = SandConfig::default();
    let media = DefaultMediaEnv::default();
    let css = ".a { color: red; }";
    let index = build_rule_index("", &[css], &media, &config.limits);
    let mut styles =
        resolve_document_with_index(&dom, &index, &media, &DefaultFontMetrics, &config);
    dom.set_attr(parent, "class", "a");
    let mut view = CountDom::new(dom);
    view.panic_target = Some(child);
    view.armed.set(true);
    let env = resolve_env(&media, &DefaultFontMetrics);
    let res = catch_unwind(AssertUnwindSafe(|| {
        styles.restyle_for_class_change(&view, &index, parent, "a", env, &config.limits);
    }));
    assert!(res.is_err());
    assert!(styles.is_interrupted());
    view.armed.set(false);
    styles.restyle_for_class_change(&view, &index, parent, "a", env, &config.limits);
    assert_eq!(color_of(&styles, parent), color_of(&styles, child));
}

#[test]
fn unwind_during_pool_reset_leaves_styles_poisoned() {
    use std::panic::{catch_unwind, AssertUnwindSafe};
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = element(&mut dom, root, "div", &[]);
    let child = element(&mut dom, parent, "span", &[]);
    let config = SandConfig::default();
    let media = DefaultMediaEnv::default();
    let index = build_rule_index("", &[".a { color: red }"], &media, &config.limits);
    let mut styles =
        resolve_document_with_index(&dom, &index, &media, &DefaultFontMetrics, &config);
    let mut view = CountDom::new(dom);
    view.panic_target = Some(child);
    view.armed.set(true);
    let env = resolve_env(&media, &DefaultFontMetrics);
    let res = catch_unwind(AssertUnwindSafe(|| {
        styles.full_restyle_fresh(&view, &index, &config.limits, env);
    }));
    assert!(res.is_err() && styles.is_interrupted());
    view.armed.set(false);
    styles.restyle_for_attr_change(&view, &index, parent, "class", env, &config.limits);
    assert!(!styles.is_interrupted());
}

#[test]
fn visited_state_does_not_change_rule_work() {
    let css: String = (0..100)
        .map(|i| format!(".c:visited {{ width: {i}px }}"))
        .collect();
    let work = |state: ElementState| -> usize {
        let mut dom = TestDom::new();
        let root = dom.root();
        let link = element(&mut dom, root, "a", &[("class", "c")]);
        dom.set_state(link, state);
        let view = CountDom::new(dom);
        let _ = resolve_document(
            &view,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &SandConfig::default(),
            &[css.as_str()],
        );
        view.has_class_calls.get()
    };
    assert_eq!(work(ElementState::LINK), work(ElementState::VISITED));
}

fn resolve_whole<D: DomView>(view: &D, css: &str) -> DocumentStyles {
    let config = SandConfig::default();
    let media = DefaultMediaEnv::default();
    let index = build_rule_index(&config.ua_stylesheet, &[css], &media, &config.limits);
    let mut resolver = Resolver::new_with_presence(
        view,
        &index,
        &config.limits,
        resolve_env(&media, &DefaultFontMetrics),
        view.is_quirks_mode(),
        scan_doc_presence(view),
    );
    resolver.resolve_whole_document(view.node_count(), view.root())
}

#[test]
fn scope_matching_keeps_its_result_on_a_deep_chain() {
    let mut dom = TestDom::new();
    let mut cur = dom.root();
    for _ in 0..120 {
        cur = element(&mut dom, cur, "div", &[("class", "a")]);
    }
    let hit = element(&mut dom, cur, "div", &[("class", "a")]);
    let view = CountDom::new(dom);
    let css = "@scope (.a) { :scope:not(.a) div { color: red } }";
    let styles = resolve_whole(&view, css);
    assert_eq!(color_of(&styles, hit), Rgba8::BLACK);
}

#[test]
fn retained_pool_bytes_stay_bounded_across_restyles() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let node = element(&mut dom, root, "div", &[]);
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let config = SandConfig::default();
    let css = "div { color: blue }";
    let mut styles = resolve_document(&dom, &media, &fonts, &config, &[css]);
    styles.pool.set_retained_limit(4096);
    let name = "a".repeat(1024);
    let mut bytes = [0usize; 2];
    let mut ids = [0u32; 2];
    let index = build_rule_index(&config.ua_stylesheet, &[css], &media, &config.limits);
    for (phase, (out_bytes, out_id)) in bytes.iter_mut().zip(ids.iter_mut()).enumerate() {
        for i in phase * 20..phase * 20 + 20 {
            dom.set_attr(
                node,
                "style",
                &format!("--{name}{i}: red; width: {}px", i + 1),
            );
            restyle_subtree(&dom, root, &mut styles, &media, &fonts, &index, &config);
        }
        *out_bytes = styles.pool.retained_bytes();
        *out_id = styles.style_for(node.as_usize()).0;
    }
    assert!(
        bytes[1] <= 16_384,
        "pool retained {} B after 40 restyles ({} B after 20)",
        bytes[1],
        bytes[0]
    );
    assert!(
        ids[1] <= 32,
        "StylePool.boxes reached id {} ({} after 20)",
        ids[1],
        ids[0]
    );
}

#[test]
fn pool_generation_tracks_full_resets() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let node = element(&mut dom, root, "div", &[("class", "a")]);
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let config = SandConfig::default();
    let css = ".a { color: red } .b { color: blue }";
    let index = build_rule_index("", &[css], &media, &config.limits);
    let env = resolve_env(&media, &fonts);
    let mut styles = resolve_document(&dom, &media, &fonts, &config, &[css]);
    let generation = styles.generation();
    dom.set_attr(node, "class", "b");
    styles.restyle_for_class_change(&dom, &index, node, "b", env, &config.limits);
    assert_eq!(styles.generation(), generation);
    assert_eq!(color_of(&styles, node), Rgba8::rgba(0, 0, 255, 255));
    styles.pool.set_retained_limit(4096);
    let restyle_index = build_rule_index(&config.ua_stylesheet, &[css], &media, &config.limits);
    for i in 0..20 {
        dom.set_attr(node, "style", &format!("--v: {}", "x".repeat(4000 + i)));
        restyle_subtree(
            &dom,
            root,
            &mut styles,
            &media,
            &fonts,
            &restyle_index,
            &config,
        );
    }
    assert!(styles.generation() > generation);
}

#[test]
fn sibling_restyle_scans_ancestors_once() {
    let measure = |h: usize, k: usize| -> usize {
        let mut dom = TestDom::new();
        let root = dom.root();
        let mut cur = root;
        for _ in 0..h {
            cur = element(&mut dom, cur, "div", &[]);
        }
        let first = element(&mut dom, cur, "span", &[]);
        for _ in 1..k {
            element(&mut dom, cur, "span", &[("class", "b")]);
        }
        let media = DefaultMediaEnv::default();
        let config = SandConfig::default();
        let css = ".a + .b { color: red }";
        let mut styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[css]);
        let index = build_rule_index("", &[css], &media, &config.limits);
        dom.set_attr(first, "class", "a");
        let view = CountDom::new(dom);
        let env = resolve_env(&media, &DefaultFontMetrics);
        styles.restyle_for_class_change(&view, &index, first, "a", env, &config.limits);
        view.class_scans.get()
    };
    let c1 = measure(200, 200);
    let c2 = measure(400, 400);
    assert!(c2 * 10 <= c1 * 23, "c1={c1}, c2={c2}");
}

#[test]
fn sibling_restyle_shares_style_only_when_matching() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = element(&mut dom, root, "div", &[]);
    let first = element(&mut dom, parent, "span", &[]);
    let second = element(&mut dom, parent, "span", &[("class", "b")]);
    let _middle = element(&mut dom, parent, "span", &[]);
    let third = element(&mut dom, parent, "span", &[("class", "b")]);
    let css = ".a + .b { color: rgb(255, 0, 0) }";
    let media = DefaultMediaEnv::default();
    let config = SandConfig::default();
    let mut styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[css]);
    let index = build_rule_index("", &[css], &media, &config.limits);
    dom.set_attr(first, "class", "a");
    let env = resolve_env(&media, &DefaultFontMetrics);
    styles.restyle_for_class_change(&dom, &index, first, "a", env, &config.limits);
    let fresh = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[css]);
    let red = Rgba8::rgba(255, 0, 0, 255);
    assert_eq!(color_of(&styles, second), red);
    assert_eq!(color_of(&styles, third), color_of(&fresh, third));
    assert_ne!(color_of(&styles, third), red);
}

#[test]
fn inherited_text_shadow_reaches_descendants_after_class_change() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let card = element(&mut dom, root, "div", &[("class", "card")]);
    let child = element(&mut dom, card, "div", &[("class", "child")]);
    let css = ".card.open { text-shadow: 1px 1px 1px rgb(1, 2, 3) }";
    let media = DefaultMediaEnv::default();
    let config = SandConfig::default();
    let mut styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[css]);
    let index = build_rule_index("", &[css], &media, &config.limits);
    dom.set_attr(card, "class", "card open");
    let env = resolve_env(&media, &DefaultFontMetrics);
    styles.restyle_for_class_change(&dom, &index, card, "open", env, &config.limits);
    let fresh = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[css]);
    let shadows = |styles: &DocumentStyles, node: NodeId| -> usize {
        let boxed = computed(styles, node);
        styles
            .pool
            .effects(styles.pool.paint(boxed.paint).effects)
            .text_shadows
            .len()
    };
    assert_eq!(shadows(&fresh, child), 1);
    assert_eq!(shadows(&styles, child), shadows(&fresh, child));
}

#[test]
fn class_and_id_changes_invalidate_attribute_selectors() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let class_el = element(&mut dom, root, "div", &[]);
    let id_el = element(&mut dom, root, "div", &[]);
    let css = "[class] { color: rgb(255, 0, 0) } [id] { color: rgb(0, 255, 0) } \
                   div { --c: attr(class) }";
    let media = DefaultMediaEnv::default();
    let config = SandConfig::default();
    let mut styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[css]);
    let index = build_rule_index("", &[css], &media, &config.limits);
    let env = resolve_env(&media, &DefaultFontMetrics);
    dom.set_attr(class_el, "class", "x");
    let count = styles.restyle_for_class_change(&dom, &index, class_el, "x", env, &config.limits);
    assert!(count > 0, "class change restyled nothing");
    dom.set_attr(id_el, "id", "y");
    let count = styles.restyle_for_id_change(&dom, &index, id_el, "y", env, &config.limits);
    assert!(count > 0, "id change restyled nothing");
    let fresh = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[css]);
    assert_eq!(color_of(&styles, class_el), color_of(&fresh, class_el));
    assert_eq!(color_of(&styles, class_el), Rgba8::rgba(255, 0, 0, 255));
    assert_eq!(color_of(&styles, id_el), color_of(&fresh, id_el));
    assert_eq!(color_of(&styles, id_el), Rgba8::rgba(0, 255, 0, 255));
}

#[test]
fn presence_filtered_index_restyles_as_document_change() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = element(&mut dom, root, "div", &[("data-x", "y")]);
    let child = element(&mut dom, parent, "span", &[("class", "b")]);
    let css = "[data-x=y] .b { color: rgb(255, 0, 0) }";
    let media = DefaultMediaEnv::default();
    let config = SandConfig::default();
    let presence = scan_doc_presence(&dom);
    let index = build_rule_index_with_presence(
        "",
        &[css],
        &media,
        &config.limits,
        Some(&presence),
        false,
        None,
    );
    let mut styles =
        resolve_document_with_index(&dom, &index, &media, &DefaultFontMetrics, &config);
    assert_eq!(color_of(&styles, child), Rgba8::rgba(255, 0, 0, 255));
    dom.set_attr(parent, "data-x", "n");
    let env = resolve_env(&media, &DefaultFontMetrics);
    styles.restyle_for_attr_change(&dom, &index, parent, "data-x", env, &config.limits);
    let fresh = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[css]);
    assert_eq!(color_of(&styles, child), color_of(&fresh, child));
}

#[test]
fn long_lazy_rule_keeps_every_declaration() {
    let limits = StyleLimits::default();
    let css = format!("a{{{}}}", "border:0;".repeat(16_385));
    let mut dom = TestDom::new();
    let root = dom.root();
    let _a = element(&mut dom, root, "a", &[]);
    let media = DefaultMediaEnv::default();
    let index = build_rule_index("", &[&css], &media, &limits);
    let env = resolve_env(&media, &DefaultFontMetrics);
    let presence = scan_doc_presence(&dom);
    let mut resolver = Resolver::new_with_presence(&dom, &index, &limits, env, false, presence);
    let _styles = resolver.resolve_whole_document(dom.node_count(), dom.root());
    assert_eq!(resolver.cache.lazy_decls.len(), 16_385 * 12);
    let first = resolver.cache.lazy_decls.first().map(|decl| decl.property);
    assert_eq!(first, Some(PropertyId::BorderTopWidth));
}

#[test]
fn retained_bytes_counts_font_family_heap() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let node = element(&mut dom, root, "div", &[]);
    let fonts = DefaultFontMetrics;
    let media = DefaultMediaEnv::default();
    let config = SandConfig::default();
    let css = "div { color: blue }";
    let mut styles = resolve_document(&dom, &media, &fonts, &config, &[css]);
    styles.pool.set_retained_limit(4096);
    let generation = styles.generation();
    let index = build_rule_index(&config.ua_stylesheet, &[css], &media, &config.limits);
    for i in 0..40 {
        let style = format!("font-family: \"f{i}{}\"", "x".repeat(1000));
        dom.set_attr(node, "style", &style);
        restyle_subtree(&dom, root, &mut styles, &media, &fonts, &index, &config);
    }
    let heap: usize = (1..=1024u32)
        .map(|id| styles.pool.font_families(FontFamilyId(id)))
        .take_while(|names| !names.is_empty())
        .flat_map(|names| names.iter().map(|name| name.len()))
        .sum();
    let estimate = styles.pool.retained_bytes();
    assert!(
        styles.generation() > generation,
        "estimate {estimate} hides {heap}"
    );
    assert!(heap <= 16_384, "font-family heap {heap} B");
}

#[test]
fn restyle_does_not_scan_preceding_siblings_without_a_matching_sibling_rule() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = element(&mut dom, root, "div", &[]);
    (0..99).for_each(|_| {
        element(&mut dom, parent, "span", &[]);
    });
    let last = element(&mut dom, parent, "span", &[("class", "z")]);
    let css = ".a ~ .b { color: rgb(255, 0, 0) } .z { width: 1px }";
    let media = DefaultMediaEnv::default();
    let config = SandConfig::default();
    let index = build_rule_index("", &[css], &media, &config.limits);
    let view = CountDom::new(dom);
    let env = resolve_env(&media, &DefaultFontMetrics);
    let mut styles =
        resolve_document_with_index(&view, &index, &media, &DefaultFontMetrics, &config);
    let before = view.class_scans.get();
    for _ in 0..100 {
        styles.restyle_for_class_change(&view, &index, last, "z", env, &config.limits);
    }
    assert!(view.class_scans.get() - before <= 400);
}

#[test]
fn attr_change_path_invalidates_class_id_and_style() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let class_el = element(&mut dom, root, "div", &[]);
    let id_el = element(&mut dom, root, "div", &[]);
    let styled = element(&mut dom, root, "div", &[]);
    let child = element(&mut dom, styled, "span", &[]);
    let css = ".x { color: rgb(255, 0, 0) } #y { color: rgb(0, 255, 0) }";
    let media = DefaultMediaEnv::default();
    let config = SandConfig::default();
    let mut styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[css]);
    let index = build_rule_index("", &[css], &media, &config.limits);
    let env = resolve_env(&media, &DefaultFontMetrics);
    dom.set_attr(class_el, "class", "x");
    dom.set_attr(id_el, "id", "y");
    dom.set_attr(styled, "style", "color: rgb(0, 0, 255)");
    for (node, attr) in [(class_el, "CLASS"), (id_el, "id"), (styled, "STYLE")] {
        let n = styles.restyle_for_attr_change(&dom, &index, node, attr, env, &config.limits);
        assert!(n > 0, "{attr} restyled nothing");
    }
    assert_eq!(color_of(&styles, class_el), Rgba8::rgba(255, 0, 0, 255));
    assert_eq!(color_of(&styles, id_el), Rgba8::rgba(0, 255, 0, 255));
    assert_eq!(color_of(&styles, child), Rgba8::rgba(0, 0, 255, 255));
}

struct ShadowDom {
    inner: TestDom,
    host: NodeId,
    shadow_root: NodeId,
    shadow_child: NodeId,
    light_child: NodeId,
}

impl ShadowDom {
    fn is_shadow_root(&self, n: NodeId) -> bool {
        n == self.shadow_root || self.inner.tag_name(n) == Some("shadow-root")
    }
}

impl DomView for ShadowDom {
    fn node_count(&self) -> usize {
        self.inner.node_count()
    }
    fn root(&self) -> NodeId {
        self.inner.root()
    }
    fn parent(&self, n: NodeId) -> Option<NodeId> {
        self.inner.parent(n)
    }
    fn first_child(&self, n: NodeId) -> Option<NodeId> {
        self.inner.first_child(n)
    }
    fn last_child(&self, n: NodeId) -> Option<NodeId> {
        self.inner.last_child(n)
    }
    fn prev_sibling(&self, n: NodeId) -> Option<NodeId> {
        self.inner.prev_sibling(n)
    }
    fn next_sibling(&self, n: NodeId) -> Option<NodeId> {
        self.inner.next_sibling(n)
    }
    fn has_shadow_roots(&self) -> bool {
        true
    }
    fn flat_parent(&self, n: NodeId) -> Option<NodeId> {
        let parent = self.inner.parent(n)?;
        if self.is_shadow_root(parent) {
            self.inner.parent(parent)
        } else {
            Some(parent)
        }
    }
    fn shadow_host(&self, n: NodeId) -> Option<NodeId> {
        (n == self.host || n == self.shadow_child).then_some(self.host)
    }
    fn is_element(&self, n: NodeId) -> bool {
        !self.is_shadow_root(n) && self.inner.is_element(n)
    }
    fn is_text(&self, n: NodeId) -> bool {
        !self.is_shadow_root(n) && self.inner.is_text(n)
    }
    fn is_empty_for_pseudo(&self, n: NodeId) -> bool {
        self.inner.is_empty_for_pseudo(n)
    }
    fn tag_name(&self, n: NodeId) -> Option<&str> {
        if self.is_shadow_root(n) {
            None
        } else {
            self.inner.tag_name(n)
        }
    }
    fn namespace(&self, n: NodeId) -> NamespaceId {
        self.inner.namespace(n)
    }
    fn id_str(&self, n: NodeId) -> Option<&str> {
        self.inner.id_str(n)
    }
    fn has_class(&self, n: NodeId, c: &str, ci: bool) -> bool {
        self.inner.has_class(n, c, ci)
    }
    fn for_each_class(&self, n: NodeId, f: &mut dyn FnMut(&str)) {
        self.inner.for_each_class(n, f)
    }
    fn attr_value(&self, n: NodeId, a: &str) -> Option<&str> {
        self.inner.attr_value(n, a)
    }
    fn element_state(&self, n: NodeId) -> ElementState {
        self.inner.element_state(n)
    }
    fn inline_style(&self, n: NodeId) -> Option<&str> {
        self.inner.inline_style(n)
    }
    fn has_part(&self, n: NodeId, part: &str) -> bool {
        self.inner.has_part(n, part)
    }
    fn assigned_slot(&self, n: NodeId) -> Option<NodeId> {
        if self.inner.parent(n) != Some(self.host) || !self.is_element(n) {
            return None;
        }
        let mut slot = self.inner.first_child(self.shadow_root);
        while let Some(node) = slot {
            if self.inner.tag_name(node) == Some("slot") {
                return Some(node);
            }
            slot = self.inner.next_sibling(node);
        }
        None
    }
}

fn shadow_view(shadow_first: bool) -> ShadowDom {
    let mut inner = TestDom::new();
    let root = inner.root();
    let body = element(&mut inner, root, "body", &[]);
    let host = element(&mut inner, body, "x-host", &[("class", "host")]);
    let shadow_root = inner.create_element("shadow-root");
    let shadow_child = inner.create_element("span");
    inner.set_attr(shadow_child, "class", "secret");
    inner.set_attr(shadow_child, "data-token", "abc");
    inner.append_child(shadow_root, shadow_child);
    let light_child = inner.create_element("span");
    inner.set_attr(light_child, "class", "secret");
    inner.set_attr(light_child, "data-token", "abc");
    if shadow_first {
        inner.append_child(host, shadow_root);
        inner.append_child(host, light_child);
    } else {
        inner.append_child(host, light_child);
        inner.append_child(host, shadow_root);
    }
    ShadowDom {
        inner,
        host,
        shadow_root,
        shadow_child,
        light_child,
    }
}

fn resolve_shadow(view: &ShadowDom, ua: &str, sheets: &[&str]) -> DocumentStyles {
    let config = SandConfig {
        ua_stylesheet: ua.to_owned(),
        ..SandConfig::default()
    };
    resolve_document(
        view,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &config,
        sheets,
    )
}

fn resolve_shadow_owned(view: &ShadowDom, sheets: &[AuthorSheet<'_>]) -> DocumentStyles {
    resolve_document_with_owners(
        view,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &SandConfig::default(),
        sheets,
    )
}

fn assert_same_styles(left: &DocumentStyles, right: &DocumentStyles, dom: &ShadowDom) {
    for index in 0..dom.node_count() {
        let node = NodeId(index as u32);
        let (a, b) = (computed(left, node), computed(right, node));
        assert_eq!(a.width, b.width, "node {index} width");
        assert_eq!(a.height, b.height, "node {index} height");
        assert_eq!(a.display, b.display, "node {index} display");
        let lc = left.pool.color_rgba8(left.pool.paint(a.paint).color);
        let rc = right.pool.color_rgba8(right.pool.paint(b.paint).color);
        assert_eq!(lc, rc, "node {index} color");
    }
}

#[test]
fn shadow_tree_skips_author_rules_but_keeps_ua_inline_and_inheritance() {
    let mut view = shadow_view(true);
    view.inner
        .set_attr(view.shadow_child, "style", "height: 33px");
    let css = ".secret { width: 200px } .host { color: rgb(1, 2, 3) } \
                   [data-token^=\"a\"] { margin-left: 12px } * { padding-left: 9px } \
                   .secret::before { content: \"x\" } :host { width: 77px }";
    let styles = resolve_shadow(&view, "span { width: 11px }", &[css]);
    let (light, shadow) = (view.light_child, view.shadow_child);
    assert_eq!(computed(&styles, light).width, LengthPctAuto::Px(200.0));
    assert_eq!(computed(&styles, light).margin[3], LengthPctAuto::Px(12.0));
    assert_eq!(computed(&styles, light).padding[3], LengthPct::Px(9.0));
    assert!(styles
        .pseudo_style_for(light.as_usize(), PseudoElement::Before)
        .is_some());
    assert_eq!(computed(&styles, shadow).width, LengthPctAuto::Px(11.0));
    assert_ne!(computed(&styles, shadow).margin[3], LengthPctAuto::Px(12.0));
    assert_ne!(computed(&styles, shadow).padding[3], LengthPct::Px(9.0));
    assert_eq!(computed(&styles, shadow).height, LengthPctAuto::Px(33.0));
    assert_eq!(color_of(&styles, shadow), Rgba8::rgba(1, 2, 3, 255));
    assert!(styles
        .pseudo_style_for(shadow.as_usize(), PseudoElement::Before)
        .is_none());
    assert_eq!(computed(&styles, view.host).width, LengthPctAuto::Auto);
}

#[test]
fn shadow_sheet_rules_style_only_their_tree() {
    let view = shadow_view(true);
    let doc = ".secret { color: rgb(0, 0, 255) }";
    let shadow = "span { color: rgb(255, 0, 0); width: 200px }";
    let sheets = [
        AuthorSheet {
            css: doc,
            owner: None,
            resolve_url: None,
        },
        AuthorSheet {
            css: shadow,
            owner: Some(view.shadow_root),
            resolve_url: None,
        },
    ];
    let styles = resolve_shadow_owned(&view, &sheets);
    assert_eq!(
        color_of(&styles, view.shadow_child),
        Rgba8::rgba(255, 0, 0, 255)
    );
    assert_eq!(
        computed(&styles, view.shadow_child).width,
        LengthPctAuto::Px(200.0)
    );
    assert_eq!(
        color_of(&styles, view.light_child),
        Rgba8::rgba(0, 0, 255, 255)
    );
    assert_eq!(
        computed(&styles, view.light_child).width,
        LengthPctAuto::Auto
    );
}

#[test]
fn host_rules_do_not_reach_an_equal_sibling() {
    let mut view = shadow_view(true);
    let body = view.inner.parent(view.host).unwrap();
    let plain = element(&mut view.inner, body, "x-host", &[("class", "host")]);
    let sheet = AuthorSheet {
        css: ":host { color: rgb(255, 0, 0) }",
        owner: Some(view.shadow_root),
        resolve_url: None,
    };
    let styles = resolve_shadow_owned(&view, &[sheet]);
    assert_eq!(color_of(&styles, view.host), Rgba8::rgba(255, 0, 0, 255));
    assert_ne!(color_of(&styles, plain), color_of(&styles, view.host));
}

#[test]
fn host_rules_follow_tree_context_order() {
    let view = shadow_view(true);
    let red = Rgba8::rgba(255, 0, 0, 255);
    let blue = Rgba8::rgba(0, 0, 255, 255);
    let host = AuthorSheet {
        css: ":host(.host) { color: rgb(255, 0, 0) }",
        owner: Some(view.shadow_root),
        resolve_url: None,
    };
    let styles = resolve_shadow_owned(&view, &[host]);
    assert_eq!(color_of(&styles, view.host), red);
    let sheets = [
        AuthorSheet {
            css: ".host { color: rgb(0, 0, 255) }",
            owner: None,
            resolve_url: None,
        },
        host,
    ];
    let styles = resolve_shadow_owned(&view, &sheets);
    assert_eq!(color_of(&styles, view.host), blue);
    let sheets = [
        AuthorSheet {
            css: "x-host.host { color: rgb(0, 0, 255) !important }",
            owner: None,
            resolve_url: None,
        },
        AuthorSheet {
            css: ":host { color: rgb(255, 0, 0) !important }",
            owner: Some(view.shadow_root),
            resolve_url: None,
        },
    ];
    let styles = resolve_shadow_owned(&view, &sheets);
    assert_eq!(color_of(&styles, view.host), red);
}

#[test]
fn host_class_argument_limits_the_host() {
    let mut view = shadow_view(true);
    let sheets = [AuthorSheet {
        css: ":host(.a) { width: 50px }",
        owner: Some(view.shadow_root),
        resolve_url: None,
    }];
    let styles = resolve_shadow_owned(&view, &sheets);
    assert_eq!(computed(&styles, view.host).width, LengthPctAuto::Auto);
    view.inner.set_attr(view.host, "class", "host a");
    let styles = resolve_shadow_owned(&view, &sheets);
    assert_eq!(computed(&styles, view.host).width, LengthPctAuto::Px(50.0));
}

#[test]
fn slotted_rules_style_only_slotted_elements() {
    let mut inner = TestDom::new();
    let root = inner.root();
    let host = element(&mut inner, root, "x-host", &[]);
    let shadow_root = inner.create_element("shadow-root");
    inner.append_child(host, shadow_root);
    let _slot = inner.create_element("slot");
    inner.append_child(shadow_root, _slot);
    let shadow_p = inner.create_element("p");
    inner.append_child(shadow_root, shadow_p);
    let slotted = inner.create_element("p");
    inner.set_attr(slotted, "class", "s");
    inner.append_child(host, slotted);
    let other = inner.create_element("p");
    inner.set_attr(other, "class", "s");
    inner.append_child(root, other);
    let view = ShadowDom {
        inner,
        host,
        shadow_root,
        shadow_child: shadow_p,
        light_child: other,
    };
    let sheets = [AuthorSheet {
        css: "::slotted(p) { color: rgb(255, 0, 0) }",
        owner: Some(shadow_root),
        resolve_url: None,
    }];
    let styles = resolve_shadow_owned(&view, &sheets);
    assert_eq!(color_of(&styles, slotted), Rgba8::rgba(255, 0, 0, 255));
    assert_eq!(color_of(&styles, shadow_p), Rgba8::BLACK);
    assert_eq!(color_of(&styles, other), Rgba8::BLACK);
}

#[test]
fn slotted_pseudo_element_generates_content_on_the_slotted_element() {
    let mut inner = TestDom::new();
    let root = inner.root();
    let host = element(&mut inner, root, "x-host", &[]);
    let shadow_root = inner.create_element("shadow-root");
    inner.append_child(host, shadow_root);
    let slot = inner.create_element("slot");
    inner.append_child(shadow_root, slot);
    let shadow_p = inner.create_element("p");
    inner.append_child(shadow_root, shadow_p);
    let slotted = inner.create_element("p");
    inner.append_child(host, slotted);
    let other = inner.create_element("p");
    inner.append_child(root, other);
    let view = ShadowDom {
        inner,
        host,
        shadow_root,
        shadow_child: shadow_p,
        light_child: other,
    };
    let sheets = [AuthorSheet {
        css: "::slotted(p)::before { content: \"x\"; color: rgb(255, 0, 0) }",
        owner: Some(shadow_root),
        resolve_url: None,
    }];
    let styles = resolve_shadow_owned(&view, &sheets);
    let slotted_before = styles
        .pseudo_style_for(slotted.as_usize(), PseudoElement::Before)
        .expect("the slotted element gets a ::before");
    let pool = &styles.pool;
    let color = pool.color_rgba8(pool.paint(pool.get(slotted_before).paint).color);
    assert_eq!(color, Rgba8::rgba(255, 0, 0, 255));
    assert_eq!(
        pool.serialize_property(slotted_before, "content")
            .as_deref(),
        Some("\"x\"")
    );
    assert!(styles
        .pseudo_style_for(shadow_p.as_usize(), PseudoElement::Before)
        .is_none());
    assert!(styles
        .pseudo_style_for(other.as_usize(), PseudoElement::Before)
        .is_none());
}

#[test]
fn slotted_argument_filters_and_wins_by_specificity() {
    let mut inner = TestDom::new();
    let root = inner.root();
    let host = element(&mut inner, root, "x-host", &[]);
    let shadow_root = inner.create_element("shadow-root");
    inner.append_child(host, shadow_root);
    let _slot = inner.create_element("slot");
    inner.append_child(shadow_root, _slot);
    let span = inner.create_element("span");
    inner.set_attr(span, "class", "a");
    inner.append_child(host, span);
    let p = inner.create_element("p");
    inner.set_attr(p, "class", "a");
    inner.append_child(host, p);
    let bare = inner.create_element("p");
    inner.append_child(host, bare);
    let view = ShadowDom {
        inner,
        host,
        shadow_root,
        shadow_child: span,
        light_child: p,
    };
    let sheets = [
        AuthorSheet {
            css: "::slotted(p) { color: rgb(255, 0, 0); height: 5px } \
                      ::slotted(*) { height: 9px }",
            owner: Some(shadow_root),
            resolve_url: None,
        },
        AuthorSheet {
            css: "::slotted(.a) { width: 40px }",
            owner: Some(shadow_root),
            resolve_url: None,
        },
    ];
    let styles = resolve_shadow_owned(&view, &sheets);
    let red = Rgba8::rgba(255, 0, 0, 255);
    assert_eq!(color_of(&styles, p), red);
    assert_eq!(color_of(&styles, span), Rgba8::BLACK);
    assert_eq!(color_of(&styles, bare), red);
    assert_eq!(computed(&styles, p).width, LengthPctAuto::Px(40.0));
    assert_eq!(computed(&styles, span).width, LengthPctAuto::Px(40.0));
    assert_eq!(computed(&styles, bare).width, LengthPctAuto::Auto);
    assert_eq!(computed(&styles, p).height, LengthPctAuto::Px(5.0));
    assert_eq!(computed(&styles, bare).height, LengthPctAuto::Px(5.0));
    assert_eq!(computed(&styles, span).height, LengthPctAuto::Px(9.0));
}

#[test]
fn equal_elements_in_different_shadow_trees_get_different_styles() {
    let mut inner = TestDom::new();
    let root = inner.root();
    let host_a = element(&mut inner, root, "x-a", &[]);
    let root_a = inner.create_element("shadow-root");
    inner.append_child(host_a, root_a);
    let a = inner.create_element("span");
    inner.set_attr(a, "class", "s");
    inner.append_child(root_a, a);
    let host_b = element(&mut inner, root, "x-b", &[]);
    let root_b = inner.create_element("shadow-root");
    inner.append_child(host_b, root_b);
    let b = inner.create_element("span");
    inner.set_attr(b, "class", "s");
    inner.append_child(root_b, b);
    let view = ShadowDom {
        inner,
        host: host_a,
        shadow_root: root_a,
        shadow_child: a,
        light_child: b,
    };
    let sheets = [
        AuthorSheet {
            css: ".s { color: rgb(255, 0, 0) }",
            owner: Some(root_a),
            resolve_url: None,
        },
        AuthorSheet {
            css: ".s { color: rgb(0, 0, 255) }",
            owner: Some(root_b),
            resolve_url: None,
        },
    ];
    let styles = resolve_shadow_owned(&view, &sheets);
    assert_eq!(color_of(&styles, a), Rgba8::rgba(255, 0, 0, 255));
    assert_eq!(color_of(&styles, b), Rgba8::rgba(0, 0, 255, 255));
    assert_ne!(
        styles.style_for(a.as_usize()),
        styles.style_for(b.as_usize())
    );
}

#[test]
fn adding_a_shadow_sheet_later_matches_a_full_resolve() {
    let mut view = shadow_view(true);
    let root = view.inner.root();
    let outside = element(&mut view.inner, root, "div", &[("class", "outside")]);
    let media = DefaultMediaEnv::default();
    let config = SandConfig::default();
    let doc = ".outside { width: 10px } .secret { color: rgb(0, 0, 255) }";
    let mut index = build_rule_index(&config.ua_stylesheet, &[doc], &media, &config.limits);
    let mut styles =
        resolve_document_with_index(&view, &index, &media, &DefaultFontMetrics, &config);
    let outside_before = styles.style_for(outside.as_usize());
    index.append_sheet(
        "span { width: 200px }",
        Origin::Author,
        Some(view.shadow_root),
        &media,
        &config.limits,
    );
    index.publish();
    restyle_subtree(
        &view,
        view.host,
        &mut styles,
        &media,
        &DefaultFontMetrics,
        &index,
        &config,
    );
    let fresh = resolve_document_with_index(&view, &index, &media, &DefaultFontMetrics, &config);
    assert_eq!(
        computed(&styles, view.shadow_child).width,
        LengthPctAuto::Px(200.0)
    );
    assert_same_styles(&styles, &fresh, &view);
    assert_eq!(styles.style_for(outside.as_usize()), outside_before);
}

#[test]
fn top_of_a_shadow_tree_is_not_the_document_root() {
    let mut view = shadow_view(true);
    let (shadow, light) = (view.shadow_child, view.light_child);
    view.inner.set_attr(shadow, "style", "font-size: 40px");
    view.inner.set_attr(light, "style", "width: 1rem");
    let styles = resolve_shadow(&view, ":root { height: 5px }", &[]);
    let body = view.inner.parent(view.host).unwrap();
    assert_eq!(computed(&styles, body).height, LengthPctAuto::Px(5.0));
    assert_eq!(computed(&styles, shadow).height, LengthPctAuto::Auto);

    // The host keeps the initial style here, as the document root's parent style is.
    let styles = resolve_shadow(&view, "", &[]);
    assert_eq!(computed(&styles, light).width, LengthPctAuto::Px(16.0));
}

#[test]
fn part_rules_reach_a_part_through_its_host_only() {
    let mut inner = TestDom::new();
    let root = inner.root();
    let host = element(&mut inner, root, "x-card", &[]);
    let shadow_root = inner.create_element("shadow-root");
    inner.append_child(host, shadow_root);
    let part = inner.create_element("span");
    inner.set_attr(part, "part", "title");
    inner.append_child(shadow_root, part);
    let inner_host = inner.create_element("x-card");
    inner.append_child(shadow_root, inner_host);
    let inner_root = inner.create_element("shadow-root");
    inner.append_child(inner_host, inner_root);
    let deep = inner.create_element("span");
    inner.set_attr(deep, "part", "title");
    inner.append_child(inner_root, deep);
    let view = ShadowDom {
        inner,
        host,
        shadow_root,
        shadow_child: part,
        light_child: NodeId(0),
    };
    let css = "x-card::part(title) { color: rgb(255, 0, 0) } \
                   span::part(title) { width: 40px } \
                   .nope x-card::part(title) { height: 7px }";
    let styles = resolve_shadow(&view, "", &[css]);
    assert_eq!(color_of(&styles, part), Rgba8::rgba(255, 0, 0, 255));
    assert_eq!(computed(&styles, part).width, LengthPctAuto::Auto);
    assert_eq!(computed(&styles, part).height, LengthPctAuto::Auto);
    assert_ne!(color_of(&styles, deep), Rgba8::rgba(255, 0, 0, 255));
}

#[test]
fn exportparts_exposes_nested_parts_and_pseudo_elements() {
    let mut inner = TestDom::new();
    let root = inner.root();
    let host = element(&mut inner, root, "x-card", &[]);
    let shadow_root = inner.create_element("shadow-root");
    inner.append_child(host, shadow_root);
    let mid_host = inner.create_element("x-mid");
    inner.set_attr(mid_host, "exportparts", "mid: inner");
    inner.append_child(shadow_root, mid_host);
    let mid_root = inner.create_element("shadow-root");
    inner.append_child(mid_host, mid_root);
    let inner_host = inner.create_element("x-inner");
    inner.set_attr(inner_host, "exportparts", "deep: mid");
    inner.append_child(mid_root, inner_host);
    let inner_root = inner.create_element("shadow-root");
    inner.append_child(inner_host, inner_root);
    let deep = inner.create_element("span");
    inner.set_attr(deep, "part", "deep");
    inner.append_child(inner_root, deep);
    inner.set_state(deep, ElementState::HOVER);
    let view = ShadowDom {
        inner,
        host,
        shadow_root,
        shadow_child: deep,
        light_child: NodeId(0),
    };
    let css = "x-card::part(inner) { color: rgb(255, 0, 0) } \
                   x-card::part(inner)::before { content: \"x\" } \
                   x-card::part(inner):hover { width: 40px } \
                   x-card::part(deep) { height: 7px } \
                   ::part(inner) { padding-left: 9px }";
    let styles = resolve_shadow(&view, "", &[css]);
    assert_eq!(color_of(&styles, deep), Rgba8::rgba(255, 0, 0, 255));
    assert_eq!(computed(&styles, deep).width, LengthPctAuto::Px(40.0));
    assert_eq!(computed(&styles, deep).padding[3], LengthPct::Px(9.0));
    assert_eq!(computed(&styles, deep).height, LengthPctAuto::Auto);
    assert_eq!(content_of(&styles, deep, PseudoElement::Before), "\"x\"");
}

#[test]
fn style_sharing_does_not_cross_the_shadow_boundary_in_either_order() {
    for shadow_first in [true, false] {
        let view = shadow_view(shadow_first);
        let styles = resolve_shadow(&view, "", &[".secret { width: 200px }"]);
        let (light, shadow) = (view.light_child, view.shadow_child);
        assert_eq!(computed(&styles, light).width, LengthPctAuto::Px(200.0));
        assert_eq!(computed(&styles, shadow).width, LengthPctAuto::Auto);
        assert_ne!(
            styles.style_for(light.as_usize()),
            styles.style_for(shadow.as_usize())
        );
    }
}

#[test]
fn table_cellpadding_does_not_leak_into_shadow_tree() {
    let mut inner = TestDom::new();
    let root = inner.root();
    let table = element(&mut inner, root, "table", &[("cellpadding", "27")]);
    let host = element(&mut inner, table, "x-host", &[]);
    let shadow_root = inner.create_element("shadow-root");
    inner.append_child(host, shadow_root);
    let shadow_td = inner.create_element("td");
    inner.append_child(shadow_root, shadow_td);
    let view = ShadowDom {
        inner,
        host,
        shadow_root,
        shadow_child: shadow_td,
        light_child: NodeId(0),
    };
    let styles = resolve_shadow(&view, "", &[]);
    assert_eq!(computed(&styles, shadow_td).padding[0], LengthPct::Px(0.0));
}

#[test]
fn descendant_and_cellpadding_work_inside_one_tree() {
    let ua = crate::ua_defaults::DEFAULT_HTML_UA_CSS;
    let mut dom = TestDom::new();
    let root = dom.root();
    let outer_ul = element(&mut dom, root, "ul", &[]);
    let li = element(&mut dom, outer_ul, "li", &[]);
    let inner_ul = element(&mut dom, li, "ul", &[]);
    let table = element(&mut dom, root, "table", &[("cellpadding", "27")]);
    let td = element(&mut dom, table, "td", &[]);
    let styles = resolve(&dom, ua, &[]);
    assert_eq!(
        computed(&styles, inner_ul).margin[0],
        LengthPctAuto::Px(0.0)
    );
    assert_eq!(computed(&styles, td).padding[0], LengthPct::Px(27.0));

    let mut inner = TestDom::new();
    let root = inner.root();
    let host = element(&mut inner, root, "x-host", &[]);
    let shadow_root = inner.create_element("shadow-root");
    inner.append_child(host, shadow_root);
    let shadow_ul = element(&mut inner, shadow_root, "ul", &[]);
    let shadow_li = element(&mut inner, shadow_ul, "li", &[]);
    let nested_ul = element(&mut inner, shadow_li, "ul", &[]);
    let shadow_table = element(&mut inner, shadow_root, "table", &[("cellpadding", "27")]);
    let shadow_td = element(&mut inner, shadow_table, "td", &[]);
    let view = ShadowDom {
        inner,
        host,
        shadow_root,
        shadow_child: shadow_ul,
        light_child: NodeId(0),
    };
    let styles = resolve_shadow(&view, ua, &[]);
    assert_eq!(
        computed(&styles, nested_ul).margin[0],
        LengthPctAuto::Px(0.0)
    );
    assert_eq!(computed(&styles, shadow_td).padding[0], LengthPct::Px(27.0));
}

#[test]
fn restyle_in_shadow_tree_and_of_host_matches_fresh() {
    let mut view = shadow_view(true);
    let css = ".host { width: 50px; color: rgb(1, 2, 3) } \
                   .host.open { display: flex; width: 60px; color: rgb(4, 5, 6) } \
                   .secret { color: rgb(7, 8, 9) } .secret.open { color: rgb(10, 11, 12) }";
    let config = SandConfig::default();
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let mut styles = resolve_document(&view, &media, &fonts, &config, &[css]);
    let index = build_rule_index(&config.ua_stylesheet, &[css], &media, &config.limits);
    let env = resolve_env(&media, &fonts);
    view.inner
        .set_attr(view.shadow_child, "class", "secret open");
    styles.restyle_for_class_change(
        &view,
        &index,
        view.shadow_child,
        "open",
        env,
        &config.limits,
    );
    let fresh = resolve_document(&view, &media, &fonts, &config, &[css]);
    assert_same_styles(&styles, &fresh, &view);
    view.inner.set_attr(view.host, "class", "host open");
    restyle_subtree(
        &view,
        view.host,
        &mut styles,
        &media,
        &fonts,
        &index,
        &config,
    );
    let fresh = resolve_document(&view, &media, &fonts, &config, &[css]);
    assert_same_styles(&styles, &fresh, &view);
    restyle_subtree(
        &view,
        view.shadow_child,
        &mut styles,
        &media,
        &fonts,
        &index,
        &config,
    );
    assert_same_styles(&styles, &fresh, &view);
}

#[test]
fn ua_scope_does_not_cross_shadow_root() {
    let mut inner = TestDom::new();
    let root = inner.root();
    let outer = element(&mut inner, root, "div", &[]);
    let host = element(&mut inner, outer, "x-host", &[]);
    let shadow_root = inner.create_element("shadow-root");
    inner.append_child(host, shadow_root);
    let shadow_child = inner.create_element("span");
    inner.append_child(shadow_root, shadow_child);
    let light_child = element(&mut inner, outer, "span", &[]);
    let mut view = ShadowDom {
        inner,
        host,
        shadow_root,
        shadow_child,
        light_child,
    };
    let ua = "@scope (div) { span { width: 50px } }";
    let styles = resolve_shadow(&view, ua, &[]);
    assert_eq!(computed(&styles, shadow_child).width, LengthPctAuto::Auto);
    assert_eq!(
        computed(&styles, light_child).width,
        LengthPctAuto::Px(50.0)
    );
    let config = SandConfig {
        ua_stylesheet: ua.to_owned(),
        ..SandConfig::default()
    };
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let index = build_rule_index(&config.ua_stylesheet, &[], &media, &config.limits);
    let env = resolve_env(&media, &fonts);
    view.inner.set_attr(shadow_child, "style", "height: 20px");
    let mut styles = resolve_shadow(&view, ua, &[]);
    styles.restyle_for_attr_change(&view, &index, shadow_child, "style", env, &config.limits);
    assert_eq!(computed(&styles, shadow_child).width, LengthPctAuto::Auto);
}

#[test]
fn has_does_not_descend_into_a_shadow_root() {
    let mut inner = TestDom::new();
    let root = inner.root();
    let outer = element(&mut inner, root, "div", &[]);
    let host = element(&mut inner, outer, "x-host", &[]);
    let shadow_root = inner.create_element("shadow-root");
    inner.append_child(host, shadow_root);
    let shadow_child = inner.create_element("span");
    inner.set_attr(shadow_child, "class", "secret");
    inner.append_child(shadow_root, shadow_child);
    let control = element(&mut inner, root, "div", &[]);
    element(&mut inner, control, "span", &[("class", "secret")]);
    let view = ShadowDom {
        inner,
        host,
        shadow_root,
        shadow_child,
        light_child: NodeId(0),
    };
    let styles = resolve_shadow(&view, "", &["div:has(.secret) { width: 200px }"]);
    assert_eq!(computed(&styles, outer).width, LengthPctAuto::Auto);
    assert_eq!(computed(&styles, control).width, LengthPctAuto::Px(200.0));
}

fn shadow_under_outer(outer: &str, middle: &str) -> ShadowDom {
    let mut inner = TestDom::new();
    let root = inner.root();
    let a = element(&mut inner, root, outer, &[]);
    let b = element(&mut inner, a, middle, &[]);
    let host = element(&mut inner, b, "x-host", &[]);
    let shadow_root = inner.create_element("shadow-root");
    inner.append_child(host, shadow_root);
    let shadow_child = inner.create_element("ul");
    inner.set_attr(shadow_child, "class", "s");
    inner.append_child(shadow_root, shadow_child);
    let li = element(&mut inner, shadow_child, "li", &[]);
    inner.set_attr(li, "class", "item");
    ShadowDom {
        inner,
        host,
        shadow_root,
        shadow_child,
        light_child: li,
    }
}

fn assert_shadow_same(a: &DocumentStyles, b: &DocumentStyles, na: NodeId, nb: NodeId) {
    let (ca, cb) = (computed(a, na), computed(b, nb));
    assert_eq!(ca.margin, cb.margin);
    assert_eq!(ca.padding, cb.padding);
    assert_eq!(ca.width, cb.width);
    assert_eq!(ca.display, cb.display);
    assert_eq!(color_of(a, na), color_of(b, nb));
}

#[test]
fn descendant_combinator_does_not_cross_shadow_root() {
    let mut inner = TestDom::new();
    let root = inner.root();
    let outer_ul = element(&mut inner, root, "ul", &[]);
    let host = element(&mut inner, outer_ul, "x-host", &[]);
    let shadow_root = inner.create_element("shadow-root");
    inner.append_child(host, shadow_root);
    let shadow_ul = inner.create_element("ul");
    inner.append_child(shadow_root, shadow_ul);
    let view = ShadowDom {
        inner,
        host,
        shadow_root,
        shadow_child: shadow_ul,
        light_child: NodeId(0),
    };
    let styles = resolve_shadow(&view, crate::ua_defaults::DEFAULT_HTML_UA_CSS, &[]);
    assert_eq!(
        computed(&styles, shadow_ul).margin[0],
        LengthPctAuto::Px(16.0)
    );
}

#[test]
fn shadow_subtree_ignores_outer_tree_in_full_pass_and_restyle() {
    let ua = crate::ua_defaults::DEFAULT_HTML_UA_CSS;
    let mut a = shadow_under_outer("ul", "li");
    let mut b = shadow_under_outer("div", "p");
    let media = DefaultMediaEnv::default();
    let config = SandConfig {
        ua_stylesheet: ua.to_owned(),
        ..SandConfig::default()
    };
    let index = build_rule_index(&config.ua_stylesheet, &[], &media, &config.limits);
    let mut sa = resolve_document(&a, &media, &DefaultFontMetrics, &config, &[]);
    let mut sb = resolve_document(&b, &media, &DefaultFontMetrics, &config, &[]);
    let (na, nb) = (a.shadow_child, b.shadow_child);
    let (la, lb) = (a.light_child, b.light_child);
    for (x, y) in [(na, nb), (la, lb)] {
        assert_shadow_same(&sa, &sb, x, y);
    }
    assert_eq!(computed(&sa, na).margin[0], LengthPctAuto::Px(16.0));
    for (view, styles) in [(&mut a, &mut sa), (&mut b, &mut sb)] {
        view.inner.set_attr(view.shadow_child, "class", "s open");
        restyle_subtree(
            view,
            view.shadow_child,
            styles,
            &media,
            &DefaultFontMetrics,
            &index,
            &config,
        );
    }
    for (x, y) in [(na, nb), (la, lb)] {
        assert_shadow_same(&sa, &sb, x, y);
    }
    assert_eq!(computed(&sa, na).margin[0], LengthPctAuto::Px(16.0));
}

fn restyle_fixture(dom: &TestDom, css: &str) -> (RuleIndex, DocumentStyles, ResolveEnv<'static>) {
    static FONTS: DefaultFontMetrics = DefaultFontMetrics;
    let media = DefaultMediaEnv::default();
    let config = SandConfig::default();
    let index = build_rule_index(&config.ua_stylesheet, &[css], &media, &config.limits);
    let styles = resolve_document_with_index(dom, &index, &media, &DefaultFontMetrics, &config);
    (index, styles, resolve_env(&media, &FONTS))
}

fn fresh_with(dom: &TestDom, index: &RuleIndex) -> DocumentStyles {
    resolve_document_with_index(
        dom,
        index,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &SandConfig::default(),
    )
}

#[test]
fn attr_change_updates_hints_and_inline_attr() {
    let limits = StyleLimits::default();
    let mut dom = TestDom::new();
    let root = dom.root();
    let img = element(&mut dom, root, "img", &[("width", "10")]);
    let (index, mut styles, env) = restyle_fixture(&dom, "");
    assert_eq!(computed(&styles, img).width, LengthPctAuto::Px(10.0));
    dom.set_attr(img, "width", "200");
    let count = styles.restyle_for_attr_change(&dom, &index, img, "width", env, &limits);
    assert!(count > 0, "width hint restyled nothing");
    assert_eq!(
        computed(&styles, img).width,
        computed(&fresh_with(&dom, &index), img).width
    );
    let mut dom = TestDom::new();
    let root = dom.root();
    let table = element(&mut dom, root, "table", &[("cellpadding", "1")]);
    let cell = element(&mut dom, table, "td", &[]);
    let (index, mut styles, env) = restyle_fixture(&dom, "");
    dom.set_attr(table, "cellpadding", "7");
    styles.restyle_for_attr_change(&dom, &index, table, "cellpadding", env, &limits);
    assert_eq!(
        computed(&styles, cell).padding,
        computed(&fresh_with(&dom, &index), cell).padding
    );
    let mut dom = TestDom::new();
    let root = dom.root();
    let el = element(
        &mut dom,
        root,
        "div",
        &[
            ("style", "width: attr(data-w type(<length>), 1px)"),
            ("data-w", "4px"),
        ],
    );
    let (index, mut styles, env) = restyle_fixture(&dom, "");
    assert_eq!(computed(&styles, el).width, LengthPctAuto::Px(4.0));
    dom.set_attr(el, "data-w", "9px");
    let count = styles.restyle_for_attr_change(&dom, &index, el, "data-w", env, &limits);
    assert!(count > 0, "inline attr() restyled nothing");
    assert_eq!(
        computed(&styles, el).width,
        computed(&fresh_with(&dom, &index), el).width
    );
}

#[test]
fn every_hint_attribute_invalidates_element_and_descendants() {
    let media = DefaultMediaEnv::default();
    let limits = StyleLimits::default();
    let index = build_rule_index("", &[], &media, &limits);
    let env = resolve_env(&media, &DefaultFontMetrics);
    for &attr in crate::hints::PRESENTATIONAL_HINT_ATTRS {
        let mut dom = TestDom::new();
        let root = dom.root();
        let el = element(&mut dom, root, "div", &[(attr, "1")]);
        element(&mut dom, el, "span", &[]);
        let mut styles = resolve(&dom, "", &[]);
        dom.set_attr(el, attr, "2");
        let count = styles.restyle_for_attr_change(&dom, &index, el, attr, env, &limits);
        assert!(count >= 2, "{attr} restyled {count} nodes");
    }
    let mut dom = TestDom::new();
    let root = dom.root();
    let el = element(&mut dom, root, "div", &[("data-x", "1")]);
    let mut styles = resolve(&dom, "", &[]);
    let count = styles.restyle_for_attr_change(&dom, &index, el, "data-x", env, &limits);
    assert_eq!(count, 0, "unread attribute restyled {count} nodes");
}

#[test]
fn document_scope_keeps_cache_and_nth_of_stays_local() {
    let config = SandConfig::default();
    let media = DefaultMediaEnv::default();
    let measure = |css: &str, n: usize, toggles: usize| -> (usize, bool) {
        let mut dom = TestDom::new();
        let root = dom.root();
        let parent = element(&mut dom, root, "div", &[("class", "p")]);
        let target = element(&mut dom, parent, "span", &[]);
        for _ in 0..n {
            element(&mut dom, root, "div", &[]);
        }
        let index = build_rule_index("", &[css], &media, &config.limits);
        let mut styles =
            resolve_document_with_index(&dom, &index, &media, &DefaultFontMetrics, &config);
        let env = resolve_env(&media, &DefaultFontMetrics);
        let mut total = 0usize;
        for step in 0..toggles {
            dom.set_attr(target, "class", if step % 2 == 0 { "a" } else { "" });
            total +=
                styles.restyle_for_class_change(&dom, &index, target, "a", env, &config.limits);
        }
        (total, styles.restyle_cache.0.is_some())
    };
    let (has, cached) = measure(".p:has(.a) { color: rgb(255, 0, 0) }", 200, 200);
    assert!(cached, "document-scope restyle dropped the restyle cache");
    assert_eq!(has, 200 * 203, "document scope must restyle every node");
    let css = ":nth-child(2 of .a) { color: rgb(255, 0, 0) }";
    let (nth1, cached) = measure(css, 200, 200);
    let (nth2, _) = measure(css, 400, 400);
    assert!(cached, "nth-of restyle dropped the restyle cache");
    assert_eq!(nth1, 400, "restyled outside the parent subtree");
    assert!(nth2 * 10 <= nth1 * 23, "nth1={nth1}, nth2={nth2}");
    let index = build_rule_index(
        "",
        &[".p:has(.a) { color: red } .b { width: 1px }"],
        &media,
        &config.limits,
    );
    let scope = index.feature_set().scope_for_class("b");
    assert!(scope.self_dirty && !scope.document && !scope.parent_children);
}

#[test]
fn sibling_combinators_restyle_only_their_reach_and_keep_sharing() {
    let media = DefaultMediaEnv::default();
    let config = SandConfig::default();
    let measure = |k: usize, r: usize| -> usize {
        let mut dom = TestDom::new();
        let root = dom.root();
        let parent = element(&mut dom, root, "div", &[]);
        let first = element(&mut dom, parent, "div", &[("class", "a")]);
        for _ in 1..k {
            element(&mut dom, parent, "div", &[("class", "b")]);
        }
        let mut css = String::from(".a + .b { color: rgb(255, 0, 0) }");
        for i in 0..r {
            css.push_str(&format!("div.b {{ width: {}px }}", i + 1));
        }
        let index = build_rule_index("", &[css.as_str()], &media, &config.limits);
        let view = CountDom::new(dom);
        let mut styles =
            resolve_document_with_index(&view, &index, &media, &DefaultFontMetrics, &config);
        let env = resolve_env(&media, &DefaultFontMetrics);
        let before = view.has_class_calls.get();
        styles.restyle_for_class_change(&view, &index, first, "a", env, &config.limits);
        view.has_class_calls.get() - before
    };
    let (c1, c2) = (measure(100, 100), measure(200, 200));
    assert!(c2 * 10 <= c1 * 23, "c1={c1}, c2={c2}");
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = element(&mut dom, root, "div", &[]);
    let first = element(&mut dom, parent, "div", &[("class", "a")]);
    let _second = element(&mut dom, parent, "div", &[("class", "b")]);
    let third = element(&mut dom, parent, "div", &[("class", "b")]);
    let fourth = element(&mut dom, parent, "div", &[("class", "b")]);
    let (index, mut styles, env) = restyle_fixture(&dom, ".a + .b + .b { color: rgb(255, 0, 0) }");
    let count = styles.restyle_for_class_change(&dom, &index, first, "a", env, &config.limits);
    assert_eq!(count, 3, "chained + restyled {count} nodes");
    assert_eq!(color_of(&styles, third), Rgba8::rgba(255, 0, 0, 255));
    assert_eq!(color_of(&styles, fourth), Rgba8::BLACK);
    let wide = build_rule_index("", &[".a + .b ~ .c { color: red }"], &media, &config.limits);
    assert!(wide.feature_set().scope_for_class("a").siblings);
}

#[test]
fn subtree_restyle_updates_ancestor_has_and_stays_local_without_it() {
    let config = SandConfig::default();
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let mut dom = TestDom::new();
    let root = dom.root();
    let outer = element(&mut dom, root, "div", &[("class", "g")]);
    let inner = element(&mut dom, outer, "div", &[]);
    let index = build_rule_index(
        "",
        &[".g:has(.x) { color: rgb(255, 0, 0) }"],
        &media,
        &config.limits,
    );
    let mut styles = resolve_document_with_index(&dom, &index, &media, &fonts, &config);
    element(&mut dom, inner, "span", &[("class", "x")]);
    restyle_subtree(&dom, inner, &mut styles, &media, &fonts, &index, &config);
    let fresh = resolve_document_with_index(&dom, &index, &media, &fonts, &config);
    assert_eq!(color_of(&styles, outer), color_of(&fresh, outer));
    let mut dom = TestDom::new();
    let root = dom.root();
    let outer = element(&mut dom, root, "div", &[("class", "g")]);
    let inner = element(&mut dom, outer, "div", &[]);
    let index = build_rule_index(
        "",
        &[".g { color: rgb(0, 0, 255) } .x { width: 2px }"],
        &media,
        &config.limits,
    );
    let mut styles = resolve_document_with_index(&dom, &index, &media, &fonts, &config);
    let added = element(&mut dom, inner, "span", &[("class", "x")]);
    styles.node_styles[outer.as_usize()] = StyleId::INITIAL;
    restyle_subtree(&dom, inner, &mut styles, &media, &fonts, &index, &config);
    assert_eq!(computed(&styles, added).width, LengthPctAuto::Px(2.0));
    assert_eq!(
        styles.style_for(outer.as_usize()),
        StyleId::INITIAL,
        "ancestor restyled"
    );
}

#[test]
fn root_rlh_matches_fresh_after_a_restyle() {
    let config = SandConfig::default();
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    for (line, expected) in [("40px", 40.0f32), ("2rlh", 38.4)] {
        let mut dom = TestDom::new();
        let root = dom.root();
        let html = element(&mut dom, root, "html", &[]);
        let base = format!("html {{ line-height: {line} }}");
        let sheets = [format!("{base} .w {{ width: 1rlh }}")];
        let mut styles = resolve_document(&dom, &media, &fonts, &config, &[&base]);
        dom.set_attr(html, "class", "w");
        let index = build_rule_index(&config.ua_stylesheet, &[&sheets[0]], &media, &config.limits);
        let env = resolve_env(&media, &fonts);
        styles.restyle_for_class_change(&dom, &index, html, "w", env, &config.limits);
        let fresh = resolve_document(&dom, &media, &fonts, &config, &[&sheets[0]]);
        let width = computed(&fresh, html).width;
        assert_eq!(computed(&styles, html).width, width);
        match width {
            LengthPctAuto::Px(v) => assert!((v - expected).abs() < 0.01, "{line}: {v}"),
            other => panic!("{line}: {other:?}"),
        }
    }
}

struct DetachedDom {
    inner: TestDom,
    hidden: Vec<NodeId>,
}

impl DetachedDom {
    fn skip(&self, mut node: Option<NodeId>) -> Option<NodeId> {
        while let Some(n) = node {
            if self.hidden.contains(&n) {
                node = self.inner.next_sibling(n);
            } else {
                return Some(n);
            }
        }
        None
    }
}

impl DomView for DetachedDom {
    fn first_child(&self, n: NodeId) -> Option<NodeId> {
        self.skip(self.inner.first_child(n))
    }
    fn next_sibling(&self, n: NodeId) -> Option<NodeId> {
        self.skip(self.inner.next_sibling(n))
    }
    forward_dom! { node_count() -> usize; root() -> NodeId; parent(n: NodeId) -> Option<NodeId>; last_child(n: NodeId) -> Option<NodeId>; prev_sibling(n: NodeId) -> Option<NodeId>; is_element(n: NodeId) -> bool; is_text(n: NodeId) -> bool; is_empty_for_pseudo(n: NodeId) -> bool; tag_name(n: NodeId) -> Option<&str>; namespace(n: NodeId) -> NamespaceId; id_str(n: NodeId) -> Option<&str>; has_class(n: NodeId, c: &str, ci: bool) -> bool; for_each_class(n: NodeId, f: &mut dyn FnMut(&str)) -> (); attr_value(n: NodeId, a: &str) -> Option<&str>; element_state(n: NodeId) -> ElementState; inline_style(n: NodeId) -> Option<&str>; }
}

#[test]
fn pseudo_styles_of_detached_nodes_are_pruned() {
    let media = DefaultMediaEnv::default();
    let config = SandConfig::default();
    let css = "span::before { content: \"x\" }";
    let mut inner = TestDom::new();
    let root = inner.root();
    let host = element(&mut inner, root, "div", &[]);
    let index = build_rule_index("", &[css], &media, &config.limits);
    let mut view = DetachedDom {
        inner,
        hidden: Vec::new(),
    };
    let mut styles = resolve_document(&view, &media, &DefaultFontMetrics, &config, &[css]);
    let mut n = 0usize;
    let mut live = Vec::new();
    for round in 0..4 {
        live = (0..10)
            .map(|_| element(&mut view.inner, host, "span", &[]))
            .collect();
        restyle_subtree(
            &view,
            host,
            &mut styles,
            &media,
            &DefaultFontMetrics,
            &index,
            &config,
        );
        view.hidden.extend(live.iter().copied());
        if round == 1 {
            n = styles.pseudo_styles.len();
        }
    }
    let two_n = styles.pseudo_styles.len();
    assert!(
        two_n <= 10 && two_n <= n,
        "pseudo_styles {n} -> {two_n} for 10 live spans"
    );
    assert!(styles
        .pseudo_style_for(live[0].as_usize(), PseudoElement::Before)
        .is_some());
}

#[test]
fn pseudo_styles_shrink_after_a_restyle_removes_them() {
    let media = DefaultMediaEnv::default();
    let config = SandConfig::default();
    let css = ".p::before { content: \"x\" }";
    let mut dom = TestDom::new();
    let root = dom.root();
    let host = element(&mut dom, root, "div", &[]);
    let spans: Vec<_> = (0..512)
        .map(|_| element(&mut dom, host, "span", &[("class", "p")]))
        .collect();
    let index = build_rule_index("", &[css], &media, &config.limits);
    let mut styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[css]);
    assert_eq!(styles.pseudo_styles.len(), 512);
    for &span in &spans {
        dom.set_attr(span, "class", "");
    }
    restyle_subtree(
        &dom,
        host,
        &mut styles,
        &media,
        &DefaultFontMetrics,
        &index,
        &config,
    );
    assert!(styles.pseudo_styles.is_empty());
    assert!(
        styles.pseudo_styles.capacity() <= 32,
        "kept {} slots",
        styles.pseudo_styles.capacity()
    );
    dom.set_attr(spans[0], "class", "p");
    restyle_subtree(
        &dom,
        host,
        &mut styles,
        &media,
        &DefaultFontMetrics,
        &index,
        &config,
    );
    assert!(styles
        .pseudo_style_for(spans[0].as_usize(), PseudoElement::Before)
        .is_some());
}

#[test]
fn pseudo_sweep_threshold_scales_with_document_size() {
    let media = DefaultMediaEnv::default();
    let config = SandConfig::default();
    let css = ".p::before { content: \"x\" }";
    let index = build_rule_index("", &[css], &media, &config.limits);
    let run = |n: usize| -> usize {
        let mut inner = TestDom::new();
        let root = inner.root();
        let host = element(&mut inner, root, "div", &[]);
        for _ in 0..n {
            element(&mut inner, root, "div", &[]);
        }
        let mut view = DetachedDom {
            inner,
            hidden: Vec::new(),
        };
        let mut styles =
            resolve_document_with_index(&view, &index, &media, &DefaultFontMetrics, &config);
        let (mut added, mut sweeps) = (0usize, 0usize);
        for _ in 0..40 {
            let before = styles.pseudo_styles.len();
            let batch: Vec<NodeId> = (0..10)
                .map(|_| element(&mut view.inner, host, "span", &[("class", "p")]))
                .collect();
            restyle_subtree(
                &view,
                host,
                &mut styles,
                &media,
                &DefaultFontMetrics,
                &index,
                &config,
            );
            let after = styles.pseudo_styles.len();
            if added == 0 {
                added = after;
            } else if after < before + added {
                sweeps += 1;
            }
            view.hidden.extend(batch);
        }
        sweeps
    };
    let (small, large) = (run(800), run(1600));
    assert!(large > 0 && small >= 2 * large, "sweeps {small} vs {large}");
}

#[test]
fn case_insensitive_substring_sharing_hashes_the_value() {
    let needle = format!("{}b", "a".repeat(2_047));
    let actual = format!("{}{needle}", "a".repeat(8_192));
    let index = index_of(&format!(
        "[data-x*=\"{needle}\" i] {{ color: rgb(255, 0, 0); }}"
    ));
    assert!(
        index
            .attr_tests_for_name("data-x")
            .expect("attr tests")
            .by_value,
        "ci substring must hash the attribute value"
    );
    let mut dom = TestDom::new();
    let root = dom.root();
    let a = element(&mut dom, root, "div", &[("data-x", &actual)]);
    let b = element(&mut dom, root, "div", &[("data-x", &actual)]);
    let other = element(&mut dom, root, "div", &[("data-x", "short")]);
    assert!(
        same_referenced_attrs(&dom, &index, a, b) && !same_referenced_attrs(&dom, &index, a, other)
    );
    assert!(
        crate::selectors::matches_selector(
            &dom,
            a,
            &index.rules[0].selector,
            &MatchContext::default()
        ),
        "a long case-insensitive substring still matches"
    );
    assert!(
        !index_of("[data-x*=\"ab\"] { color: red; }")
            .attr_tests_for_name("data-x")
            .expect("attr tests")
            .by_value
    );
}
#[test]
fn scoped_rule_matching_stays_linear_in_nesting_depth() {
    let config = SandConfig::default();
    let css = "@scope (.r) { .a.b { color: rgb(255, 0, 0); } } div:nth-child(n) { width: 1px; }";
    let index = build_rule_index("", &[css], &DefaultMediaEnv::default(), &config.limits);
    let work = |n: usize| -> (usize, bool) {
        let mut dom = TestDom::new();
        let mut cur = dom.root();
        for _ in 0..n {
            cur = element(&mut dom, cur, "div", &[("class", "r")]);
        }
        for _ in 0..n.saturating_sub(1) {
            element(&mut dom, cur, "div", &[("class", "a")]);
        }
        let hit = element(&mut dom, cur, "div", &[("class", "a b")]);
        let view = CountDom::new(dom);
        let styles = resolve_document_with_index(
            &view,
            &index,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &config,
        );
        (
            view.has_class_calls.get(),
            color_of(&styles, hit) == Rgba8::rgba(255, 0, 0, 255),
        )
    };
    let (c1, m1) = work(64);
    let (c2, m2) = work(128);
    assert!(
        m1 && m2 && c2 <= c1 * 3,
        "quadratic @scope matching: n=64 -> {c1}, n=128 -> {c2}"
    );
}
#[test]
fn single_element_restyles_skip_sibling_scans_without_sibling_values() {
    struct SibCountDom {
        inner: TestDom,
        sibs: Cell<usize>,
    }
    impl DomView for SibCountDom {
        fn prev_sibling(&self, n: NodeId) -> Option<NodeId> {
            self.sibs.set(self.sibs.get() + 1);
            self.inner.prev_sibling(n)
        }
        fn next_sibling(&self, n: NodeId) -> Option<NodeId> {
            self.sibs.set(self.sibs.get() + 1);
            self.inner.next_sibling(n)
        }
        fn for_each_class(&self, n: NodeId, f: &mut dyn FnMut(&str)) {
            self.inner.for_each_class(n, f);
        }
        forward_dom! { node_count() -> usize; root() -> NodeId; parent(n: NodeId) -> Option<NodeId>; first_child(n: NodeId) -> Option<NodeId>; last_child(n: NodeId) -> Option<NodeId>; is_element(n: NodeId) -> bool; is_text(n: NodeId) -> bool; is_empty_for_pseudo(n: NodeId) -> bool; tag_name(n: NodeId) -> Option<&str>; namespace(n: NodeId) -> NamespaceId; id_str(n: NodeId) -> Option<&str>; has_class(n: NodeId, c: &str, ci: bool) -> bool; attr_value(n: NodeId, a: &str) -> Option<&str>; element_state(n: NodeId) -> ElementState; inline_style(n: NodeId) -> Option<&str>; }
    }
    let media = DefaultMediaEnv::default();
    let config = SandConfig::default();
    let env = resolve_env(&media, &DefaultFontMetrics);
    let index = build_rule_index(
        "",
        &[".on { color: rgb(255, 0, 0); }"],
        &media,
        &config.limits,
    );
    let work = |n: usize| -> (usize, bool) {
        let mut dom = TestDom::new();
        let root = dom.root();
        let ul = element(&mut dom, root, "ul", &[]);
        let items: Vec<_> = (0..n).map(|_| element(&mut dom, ul, "li", &[])).collect();
        let mut view = SibCountDom {
            inner: dom,
            sibs: Cell::new(0),
        };
        let mut styles =
            resolve_document_with_index(&view, &index, &media, &DefaultFontMetrics, &config);
        view.sibs.set(0);
        for &li in &items {
            view.inner.set_attr(li, "class", "on");
            styles.restyle_for_class_change(&view, &index, li, "on", env, &config.limits);
        }
        (
            view.sibs.get(),
            color_of(&styles, items[0]) == Rgba8::rgba(255, 0, 0, 255),
        )
    };
    let (s1, m1) = work(200);
    let (s2, m2) = work(400);
    assert!(
        m1 && m2 && s2 <= s1 * 3,
        "quadratic sibling scans across restyles: n=200 -> {s1}, n=400 -> {s2}"
    );
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = element(&mut dom, root, "div", &[]);
    for _ in 0..2 {
        element(&mut dom, parent, "span", &[]);
    }
    let styled = element(
        &mut dom,
        parent,
        "span",
        &[
            ("class", "on"),
            ("style", "width: calc(10px * sibling-index())"),
        ],
    );
    let view = SibCountDom {
        inner: dom,
        sibs: Cell::new(0),
    };
    let mut styles =
        resolve_document_with_index(&view, &index, &media, &DefaultFontMetrics, &config);
    styles.restyle_for_class_change(&view, &index, styled, "on", env, &config.limits);
    assert_eq!(computed(&styles, styled).width, LengthPctAuto::Px(30.0));
}

#[test]
fn part_restyle_follows_host_class_exportparts_and_part_changes() {
    let mut inner = TestDom::new();
    let root = inner.root();
    let host = element(&mut inner, root, "x-card", &[("class", "card")]);
    let shadow_root = inner.create_element("shadow-root");
    inner.append_child(host, shadow_root);
    let inner_host = inner.create_element("x-inner");
    inner.set_attr(inner_host, "exportparts", "deep: inner");
    inner.append_child(shadow_root, inner_host);
    let inner_root = inner.create_element("shadow-root");
    inner.append_child(inner_host, inner_root);
    let deep = inner.create_element("span");
    inner.set_attr(deep, "part", "deep");
    inner.append_child(inner_root, deep);
    let mut view = ShadowDom {
        inner,
        host,
        shadow_root,
        shadow_child: deep,
        light_child: NodeId(0),
    };
    let css = "x-card::part(inner) { color: rgb(255, 0, 0) } \
                   x-card.on::part(inner) { color: rgb(0, 0, 255) } \
                   x-card::part(outer) { height: 7px }";
    let config = SandConfig::default();
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let index = build_rule_index(&config.ua_stylesheet, &[css], &media, &config.limits);
    let env = resolve_env(&media, &fonts);
    let mut styles = resolve_document(&view, &media, &fonts, &config, &[css]);
    assert_eq!(color_of(&styles, deep), Rgba8::rgba(255, 0, 0, 255));
    view.inner.set_attr(view.host, "class", "card on");
    styles.restyle_for_class_change(&view, &index, view.host, "on", env, &config.limits);
    let fresh = resolve_document(&view, &media, &fonts, &config, &[css]);
    assert_same_styles(&styles, &fresh, &view);
    assert_eq!(color_of(&styles, deep), Rgba8::rgba(0, 0, 255, 255));
    view.inner
        .set_attr(inner_host, "exportparts", "deep: outer");
    styles.restyle_for_attr_change(
        &view,
        &index,
        inner_host,
        "exportparts",
        env,
        &config.limits,
    );
    let fresh = resolve_document(&view, &media, &fonts, &config, &[css]);
    assert_same_styles(&styles, &fresh, &view);
    assert_eq!(computed(&styles, deep).height, LengthPctAuto::Px(7.0));
    view.inner.set_attr(deep, "part", "other");
    styles.restyle_for_attr_change(&view, &index, deep, "part", env, &config.limits);
    let fresh = resolve_document(&view, &media, &fonts, &config, &[css]);
    assert_same_styles(&styles, &fresh, &view);
    assert_eq!(computed(&styles, deep).height, LengthPctAuto::Auto);
}

fn style_signature(styles: &DocumentStyles, nodes: &[NodeId]) -> Vec<String> {
    nodes
        .iter()
        .map(|&node| {
            let mut parts = vec![format!("{:?}", color_of(styles, node))];
            for prop in ["color", "background-color", "margin-left", "padding-left"] {
                parts.push(format!("{prop}={:?}", ext_text(styles, node, prop)));
            }
            parts.join(",")
        })
        .collect()
}

fn permutations(items: &mut [usize], out: &mut Vec<Vec<usize>>) {
    if items.len() <= 1 {
        out.push(items.to_vec());
        return;
    }
    for i in 0..items.len() {
        items.swap(0, i);
        let (head, tail) = items.split_at_mut(1);
        let mut rest = tail.to_vec();
        let mut tail_perms = Vec::new();
        permutations(&mut rest, &mut tail_perms);
        for mut perm in tail_perms {
            let mut full = vec![head[0]];
            full.append(&mut perm);
            out.push(full);
        }
        items.swap(0, i);
    }
}

#[test]
fn incremental_sheet_edits_match_fresh_builds() {
    let sheets = [
        "p { color: rgb(1, 0, 0); margin-left: 1px; }",
        "@layer base { p { color: rgb(0, 1, 0); } }",
        "@layer theme, base; @layer base { p { color: rgb(0, 0, 1); } } \
             @layer theme { p { color: rgb(2, 2, 2); } }",
        "@property --accent { syntax: \"<color>\"; inherits: false; \
             initial-value: rgb(3, 0, 0); } p { background-color: var(--accent); }",
        "@container (min-width: 1px) { p { padding-left: 4px; } } \
             @scope (.box) { p { margin-left: 5px; } }",
    ];
    let mut dom = TestDom::new();
    let root = dom.root();
    let box_node = element(&mut dom, root, "div", &[("class", "box")]);
    let inner = element(&mut dom, box_node, "p", &[]);
    let outer = element(&mut dom, root, "p", &[]);
    let nodes = [box_node, inner, outer];
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let config = SandConfig::default();
    let mut perms = Vec::new();
    permutations(&mut [0, 1, 2, 3, 4], &mut perms);
    for perm in &perms {
        let mut index = RuleIndex::default();
        for (step, css) in sheets.iter().enumerate() {
            let target = perm.iter().position(|&x| x == step).unwrap_or(0);
            let pos = (0..step)
                .filter(|&prev| perm.iter().position(|&x| x == prev).unwrap_or(0) < target)
                .count();
            assert!(index
                .insert_sheet(
                    pos,
                    css,
                    Origin::Author,
                    None,
                    &media,
                    &config.limits,
                    false,
                    None
                )
                .is_some());
        }
        index.publish();
        let resolved = resolve_document_with_index(&dom, &index, &media, &fonts, &config);
        let ordered: Vec<&str> = perm.iter().map(|&i| sheets[i]).collect();
        let fresh_index = build_rule_index("", &ordered, &media, &config.limits);
        let fresh = resolve_document_with_index(&dom, &fresh_index, &media, &fonts, &config);
        assert_eq!(
            style_signature(&resolved, &nodes),
            style_signature(&fresh, &nodes),
            "perm {perm:?}"
        );
    }
    let mut index = RuleIndex::default();
    let mut slots = Vec::new();
    for css in sheets {
        slots.push(
            index
                .append_sheet(css, Origin::Author, None, &media, &config.limits)
                .unwrap(),
        );
    }
    index.publish();
    for (removed, &slot) in slots.iter().enumerate() {
        let mut edited = index.clone();
        assert!(edited.remove_sheet(slot));
        edited.publish();
        let resolved = resolve_document_with_index(&dom, &edited, &media, &fonts, &config);
        let remaining: Vec<&str> = sheets
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != removed)
            .map(|(_, css)| *css)
            .collect();
        let fresh_index = build_rule_index("", &remaining, &media, &config.limits);
        let fresh = resolve_document_with_index(&dom, &fresh_index, &media, &fonts, &config);
        assert_eq!(
            style_signature(&resolved, &nodes),
            style_signature(&fresh, &nodes),
            "removed {removed}"
        );
    }
}

#[test]
fn append_rules_keeps_namespaces_and_anonymous_layers() {
    let pieces = [
        "@namespace html url(http://www.w3.org/1999/xhtml); \
             @layer { html|p { color: rgb(0, 0, 255); } }",
        "html|p { color: rgb(255, 0, 0); }",
        "@layer { html|p { margin-left: 3px; } }",
    ];
    let mut dom = TestDom::new();
    let root = dom.root();
    let p = element(&mut dom, root, "p", &[]);
    let nodes = [p];
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let config = SandConfig::default();
    let mut index = RuleIndex::default();
    let slot = index
        .append_sheet(pieces[0], Origin::Author, None, &media, &config.limits)
        .unwrap();
    assert!(index.append_rules(slot, pieces[1], &media, &config.limits));
    assert!(index.append_rules(slot, pieces[2], &media, &config.limits));
    index.publish();
    let resolved = resolve_document_with_index(&dom, &index, &media, &fonts, &config);
    let joined = pieces.join("\n");
    let fresh_index = build_rule_index("", &[joined.as_str()], &media, &config.limits);
    let fresh = resolve_document_with_index(&dom, &fresh_index, &media, &fonts, &config);
    assert_eq!(
        style_signature(&resolved, &nodes),
        style_signature(&fresh, &nodes)
    );
    assert_eq!(color_of(&resolved, p), Rgba8::rgba(255, 0, 0, 255));
    assert_eq!(
        ext_text(&resolved, p, "margin-left").as_deref(),
        Some("3px")
    );
}

#[test]
fn appending_a_sheet_does_not_reparse_earlier_sheets() {
    let media = DefaultMediaEnv::default();
    let limits = StyleLimits::default();
    let first = ".a { color: red; }".repeat(200);
    let mut index = RuleIndex::default();
    index
        .append_sheet(&first, Origin::Author, None, &media, &limits)
        .unwrap();
    crate::test_support::reset_work();
    index
        .append_sheet(".b { color: blue; }", Origin::Author, None, &media, &limits)
        .unwrap();
    let appended = crate::test_support::work();
    crate::test_support::reset_work();
    let mut single = RuleIndex::default();
    single
        .append_sheet(".b { color: blue; }", Origin::Author, None, &media, &limits)
        .unwrap();
    let alone = crate::test_support::work();
    assert!(
        appended <= alone * 2 + 64,
        "append work {appended} vs alone {alone}"
    );
}

#[test]
fn incremental_rule_edits_match_fresh_builds() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let p = element(&mut dom, root, "p", &[]);
    let div = element(&mut dom, root, "div", &[("class", "box")]);
    let nodes = [p, div];
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let config = SandConfig::default();
    let check = |index: &RuleIndex, css: &str, label: &str| {
        let resolved = resolve_document_with_index(&dom, index, &media, &fonts, &config);
        let fresh_index = build_rule_index("", &[css], &media, &config.limits);
        let fresh = resolve_document_with_index(&dom, &fresh_index, &media, &fonts, &config);
        assert_eq!(
            style_signature(&resolved, &nodes),
            style_signature(&fresh, &nodes),
            "{label}"
        );
    };
    let mut rules = vec![
        "p { color: rgb(1, 0, 0); }".to_owned(),
        "p { color: rgb(2, 0, 0); }".to_owned(),
        ".box { color: rgb(0, 1, 0); }".to_owned(),
    ];
    let mut index = RuleIndex::default();
    let slot = index
        .append_sheet(
            &rules.join(" "),
            Origin::Author,
            None,
            &media,
            &config.limits,
        )
        .unwrap();
    index.publish();
    let middle = "p { color: rgb(3, 0, 0); }";
    assert!(index.insert_rule(slot, 1, middle, &media, &config.limits));
    rules.insert(1, middle.to_owned());
    index.publish();
    check(&index, &rules.join(" "), "middle insert");
    assert!(index.delete_rule(slot, 1));
    rules.remove(1);
    index.publish();
    check(&index, &rules.join(" "), "delete");
    let media_rule = "@media (min-width: 1px) { p { color: rgb(4, 0, 0); } }";
    assert!(index.replace_rule(slot, 0, media_rule, &media, &config.limits));
    rules[0] = media_rule.to_owned();
    index.publish();
    check(&index, &rules.join(" "), "media rule");
    let mut seed = 0x1234_5678u32;
    let mut rand = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    for step in 0..50 {
        if rules.len() > 2 && rand() % 3 == 0 {
            let pos = (rand() as usize) % rules.len();
            assert!(index.delete_rule(slot, pos), "delete {step}");
            rules.remove(pos);
        } else {
            let pos = (rand() as usize) % (rules.len() + 1);
            let color = (rand() % 200) + 1;
            let text = format!("p {{ color: rgb({color}, 0, 0); }}");
            assert!(
                index.insert_rule(slot, pos, &text, &media, &config.limits),
                "insert {step}"
            );
            rules.insert(pos, text);
        }
        index.publish();
        check(&index, &rules.join(" "), &format!("random {step}"));
    }
}

#[test]
fn sheet_replace_keeps_other_sheets_and_layer_order() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let p = element(&mut dom, root, "p", &[]);
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let config = SandConfig::default();
    let mut index = RuleIndex::default();
    let first = index
        .append_sheet(
            "@layer base { p { color: rgb(1, 0, 0); } }",
            Origin::Author,
            None,
            &media,
            &config.limits,
        )
        .unwrap();
    let second = "@layer theme { p { color: rgb(0, 1, 0); } }";
    index
        .append_sheet(second, Origin::Author, None, &media, &config.limits)
        .unwrap();
    index.publish();
    let replacement = "@layer theme, base; @layer base { p { color: rgb(2, 0, 0); } }";
    assert!(index.replace_sheet(first, replacement, &media, &config.limits));
    index.publish();
    let resolved = resolve_document_with_index(&dom, &index, &media, &fonts, &config);
    let fresh_index = build_rule_index("", &[replacement, second], &media, &config.limits);
    let fresh = resolve_document_with_index(&dom, &fresh_index, &media, &fonts, &config);
    assert_eq!(
        style_signature(&resolved, &[p]),
        style_signature(&fresh, &[p])
    );
    assert_eq!(index.rules_for_tag("p").len(), 2);
    assert!(!index.insert_rule(
        first,
        0,
        "@layer extra { p { color: red; } }",
        &media,
        &config.limits
    ));
}

#[test]
fn inserting_one_rule_in_a_large_sheet_indexes_one_rule() {
    let media = DefaultMediaEnv::default();
    let limits = StyleLimits::default();
    let css = (0..1000)
        .map(|i| format!(".c{i} {{ color: red; }}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut index = RuleIndex::default();
    let slot = index
        .append_sheet(&css, Origin::Author, None, &media, &limits)
        .unwrap();
    index.publish();
    let before = index.rules.len();
    crate::test_support::reset_work();
    assert!(index.insert_rule(slot, 500, ".x { color: blue; }", &media, &limits));
    index.publish();
    let inserted = crate::test_support::work();
    crate::test_support::reset_work();
    let mut single = RuleIndex::default();
    single
        .append_sheet(".x { color: blue; }", Origin::Author, None, &media, &limits)
        .unwrap();
    single.publish();
    let alone = crate::test_support::work();
    assert!(
        inserted <= alone * 2 + 64,
        "insert work {inserted} vs alone {alone}"
    );
    assert_eq!(index.rules.len(), before + 1);
    assert_eq!(index.rules_for_class("x").len(), 1);
}

fn style_color(styles: &DocumentStyles, id: StyleId) -> Rgba8 {
    let boxed = styles.pool.get(id);
    styles
        .pool
        .color_rgba8(styles.pool.paint(boxed.paint).color)
}

fn standalone_env() -> (ResolveEnv<'static>, StyleLimits) {
    static FONTS: DefaultFontMetrics = DefaultFontMetrics;
    let media = DefaultMediaEnv::default();
    (resolve_env(&media, &FONTS), StyleLimits::default())
}

fn style_with_parent(
    styles: &mut DocumentStyles,
    dom: &TestDom,
    index: &RuleIndex,
    node: NodeId,
    parent: StyleId,
) -> StyleId {
    let (env, limits) = standalone_env();
    styles.style_with_parent(dom, index, node, parent, env, &limits)
}

#[test]
fn style_with_parent_inherits_color_and_keeps_stored_style() {
    let css = ".red { color: rgb(255, 0, 0) }";
    let mut dom = TestDom::new();
    let root = dom.root();
    let red = element(&mut dom, root, "div", &[("class", "red")]);
    let p = element(&mut dom, root, "p", &[]);
    let span = element(&mut dom, p, "span", &[]);
    let mut styles = resolve(&dom, "", &[css]);
    let index = index_of(css);
    let parent = styles.style_for(red.as_usize());
    let stored = styles.style_for(span.as_usize());
    let id = style_with_parent(&mut styles, &dom, &index, span, parent);
    assert_eq!(style_color(&styles, id), Rgba8::rgba(255, 0, 0, 255));
    assert_eq!(styles.style_for(span.as_usize()), stored);
}

#[test]
fn style_with_parent_keeps_own_declaration() {
    let css = ".red { color: rgb(255, 0, 0) } span { color: rgb(0, 0, 255) }";
    let mut dom = TestDom::new();
    let root = dom.root();
    let red = element(&mut dom, root, "div", &[("class", "red")]);
    let p = element(&mut dom, root, "p", &[]);
    let span = element(&mut dom, p, "span", &[]);
    let mut styles = resolve(&dom, "", &[css]);
    let index = index_of(css);
    let parent = styles.style_for(red.as_usize());
    let id = style_with_parent(&mut styles, &dom, &index, span, parent);
    assert_eq!(style_color(&styles, id), Rgba8::rgba(0, 0, 255, 255));
}

#[test]
fn style_with_parent_resolves_em_against_substituted_parent() {
    let css = ".ten { font-size: 10px } span { font-size: 2em }";
    let mut dom = TestDom::new();
    let root = dom.root();
    let ten = element(&mut dom, root, "div", &[("class", "ten")]);
    let p = element(&mut dom, root, "p", &[]);
    let span = element(&mut dom, p, "span", &[]);
    let mut styles = resolve(&dom, "", &[css]);
    let index = index_of(css);
    let stored = styles.style_for(span.as_usize());
    assert_eq!(
        styles
            .pool
            .serialize_property(stored, "font-size")
            .as_deref(),
        Some("32px")
    );
    let parent = styles.style_for(ten.as_usize());
    let id = style_with_parent(&mut styles, &dom, &index, span, parent);
    assert_eq!(
        styles.pool.serialize_property(id, "font-size").as_deref(),
        Some("20px")
    );
}

#[test]
fn pseudo_style_with_parent_inherits_em_from_substituted_parent() {
    let css = ".thirty { font-size: 30px } p::first-letter { margin-left: 1em }";
    let mut dom = TestDom::new();
    let root = dom.root();
    let thirty = element(&mut dom, root, "div", &[("class", "thirty")]);
    let p = element(&mut dom, root, "p", &[]);
    let mut styles = resolve(&dom, "", &[css]);
    let index = index_of(css);
    let parent = styles.style_for(thirty.as_usize());
    let (env, limits) = standalone_env();
    let id = styles
        .pseudo_style_with_parent(
            &dom,
            &index,
            p,
            PseudoElement::FirstLetter,
            parent,
            env,
            &limits,
        )
        .expect("first-letter rule");
    assert_eq!(
        styles.pool.serialize_property(id, "margin-left").as_deref(),
        Some("30px")
    );
}

#[test]
fn pseudo_style_with_parent_without_rule_is_none() {
    let css = ".red { color: rgb(255, 0, 0) }";
    let mut dom = TestDom::new();
    let root = dom.root();
    let red = element(&mut dom, root, "div", &[("class", "red")]);
    let p = element(&mut dom, root, "p", &[]);
    let mut styles = resolve(&dom, "", &[css]);
    let index = index_of(css);
    let parent = styles.style_for(red.as_usize());
    let (env, limits) = standalone_env();
    assert!(styles
        .pseudo_style_with_parent(&dom, &index, p, PseudoElement::Before, parent, env, &limits,)
        .is_none());
}

#[test]
fn style_with_the_dom_parent_equals_the_cascade() {
    let css = "html { font-size: 20px } .box { container-type: inline-size } \
                   @container (min-width: 400px) { p { padding-left: 3px } \
                   p::before { content: 'x'; padding-left: 2rem } } \
                   @scope (.box) { p { margin-left: 5rem } } .box > p { width: 50cqw }";
    let mut dom = TestDom::new();
    let root = dom.root();
    let html = element(&mut dom, root, "html", &[]);
    let outer = element(&mut dom, html, "div", &[("class", "box")]);
    let p = element(&mut dom, outer, "p", &[]);
    dom.set_container_size(outer, (500.0, 0.0));
    let mut styles = resolve(&dom, "", &[css]);
    let index = index_of(css);
    let parent = styles.style_for(outer.as_usize());
    let expected = styles.style_for(p.as_usize());
    assert_eq!(computed(&styles, p).width, LengthPctAuto::Px(250.0));
    assert_eq!(
        style_with_parent(&mut styles, &dom, &index, p, parent),
        expected
    );
    let (env, limits) = standalone_env();
    let before = PseudoElement::Before;
    let expected_before = styles.pseudo_style_for(p.as_usize(), before);
    assert!(expected_before.is_some());
    let resolved = styles.pseudo_style_with_parent(&dom, &index, p, before, expected, env, &limits);
    assert_eq!(resolved, expected_before);
}

#[test]
fn style_with_parent_uses_each_parent_in_turn() {
    let css = ".red { color: rgb(255, 0, 0) } .blue { color: rgb(0, 0, 255) }";
    let mut dom = TestDom::new();
    let root = dom.root();
    let red = element(&mut dom, root, "div", &[("class", "red")]);
    let blue = element(&mut dom, root, "div", &[("class", "blue")]);
    let p = element(&mut dom, root, "p", &[]);
    let span = element(&mut dom, p, "span", &[]);
    let mut styles = resolve(&dom, "", &[css]);
    let index = index_of(css);
    let red_parent = styles.style_for(red.as_usize());
    let blue_parent = styles.style_for(blue.as_usize());
    let first = style_with_parent(&mut styles, &dom, &index, span, red_parent);
    let second = style_with_parent(&mut styles, &dom, &index, span, blue_parent);
    assert_eq!(style_color(&styles, first), Rgba8::rgba(255, 0, 0, 255));
    assert_eq!(style_color(&styles, second), Rgba8::rgba(0, 0, 255, 255));
    assert_ne!(first, second);
}

#[test]
fn ruby_children_get_inline_displays_and_no_float() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let host = element(&mut dom, root, "html", &[]);
    let ruby = element(&mut dom, host, "ruby", &[]);
    let cases = [
        ("block", DisplayMode::InlineBlock),
        ("flow-root", DisplayMode::InlineBlock),
        ("table", DisplayMode::InlineTable),
        ("flex", DisplayMode::InlineFlex),
        ("grid", DisplayMode::InlineGrid),
        ("list-item", DisplayMode::InlineListItem),
        ("block ruby", DisplayMode::Ruby),
        ("-webkit-box", DisplayMode::InlineFlex),
        ("inline", DisplayMode::Inline),
        ("table-cell", DisplayMode::TableCell),
        ("ruby-text", DisplayMode::RubyText),
        ("none", DisplayMode::None),
        ("contents", DisplayMode::Contents),
    ];
    let mut children = Vec::new();
    for (display, expected) in cases {
        let style = format!("display:{display}");
        let node = element(&mut dom, ruby, "span", &[("style", style.as_str())]);
        children.push((display, node, expected));
    }
    let rt = element(&mut dom, ruby, "rt", &[("style", "float:left")]);
    let floated = element(&mut dom, ruby, "span", &[("style", "float:right")]);
    let absolute = element(&mut dom, ruby, "span", &[("style", "position:absolute")]);
    let contents = element(&mut dom, ruby, "span", &[("style", "display:contents")]);
    let nested = element(&mut dom, contents, "b", &[("style", "display:block")]);
    let block = &[("style", "display:block")];
    let inline = element(&mut dom, ruby, "span", &[]);
    let inline_in_inline = element(&mut dom, inline, "b", &[]);
    let through_inline = element(&mut dom, inline_in_inline, "p", block);
    let inline_block = element(&mut dom, ruby, "span", &[("style", "display:inline-block")]);
    let below_block = element(&mut dom, inline_block, "p", block);
    let list_item = &[("style", "display:inline list-item")];
    let item = element(&mut dom, ruby, "li", list_item);
    let in_item = element(&mut dom, item, "p", block);
    let styles = resolve(&dom, crate::ua_defaults::DEFAULT_HTML_UA_CSS, &[]);
    for (display, node, expected) in children {
        assert_eq!(computed(&styles, node).display, expected, "{display}");
    }
    let rt_box = computed(&styles, rt);
    assert_eq!(rt_box.display, DisplayMode::InlineBlock);
    assert_eq!(rt_box.float, FloatSide::None);
    let floated_box = computed(&styles, floated);
    assert_eq!(floated_box.display, DisplayMode::InlineBlock);
    assert_eq!(floated_box.float, FloatSide::None);
    assert_eq!(computed(&styles, absolute).display, DisplayMode::Block);
    assert_eq!(computed(&styles, nested).display, DisplayMode::InlineBlock);
    let through = computed(&styles, through_inline).display;
    assert_eq!(through, DisplayMode::InlineBlock);
    let in_item = computed(&styles, in_item).display;
    assert_eq!(in_item, DisplayMode::InlineBlock);
    assert_eq!(computed(&styles, below_block).display, DisplayMode::Block);
}

#[test]
fn table_row_groups_take_parent_writing_mode() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let host = element(&mut dom, root, "html", &[]);
    let table = element(
        &mut dom,
        host,
        "table",
        &[("style", "writing-mode:vertical-rl;text-orientation:upright")],
    );
    let thead = element(
        &mut dom,
        table,
        "thead",
        &[(
            "style",
            "writing-mode:horizontal-tb;text-orientation:sideways;direction:rtl",
        )],
    );
    let row = element(&mut dom, thead, "tr", &[]);
    let cell = element(
        &mut dom,
        row,
        "td",
        &[("style", "writing-mode:horizontal-tb")],
    );
    let caption = element(
        &mut dom,
        table,
        "caption",
        &[("style", "writing-mode:horizontal-tb")],
    );
    let tbody = element(
        &mut dom,
        table,
        "tbody",
        &[("style", "display:contents;writing-mode:horizontal-tb")],
    );
    let contents_row = element(&mut dom, tbody, "tr", &[]);
    let colgroup = element(
        &mut dom,
        table,
        "colgroup",
        &[("style", "writing-mode:horizontal-tb")],
    );
    let col = element(
        &mut dom,
        colgroup,
        "col",
        &[("style", "writing-mode:horizontal-tb")],
    );
    let styles = resolve(&dom, crate::ua_defaults::DEFAULT_HTML_UA_CSS, &[]);
    let thead_box = computed(&styles, thead);
    assert_eq!(thead_box.writing_mode, WritingMode::VerticalRl);
    assert_eq!(thead_box.text_orientation, TextOrientation::Upright);
    assert_eq!(thead_box.direction, Direction::Rtl);
    let row_box = computed(&styles, row);
    assert_eq!(row_box.writing_mode, WritingMode::VerticalRl);
    assert_eq!(row_box.text_orientation, TextOrientation::Upright);
    assert_eq!(
        computed(&styles, contents_row).writing_mode,
        WritingMode::VerticalRl
    );
    assert_eq!(computed(&styles, col).writing_mode, WritingMode::VerticalRl);
    assert_eq!(
        computed(&styles, cell).writing_mode,
        WritingMode::HorizontalTb
    );
    assert_eq!(
        computed(&styles, caption).writing_mode,
        WritingMode::HorizontalTb
    );
}

#[test]
fn root_element_display_adjustments() {
    for (display, expected) in [
        ("contents", DisplayMode::Block),
        ("list-item", DisplayMode::ListItem),
        ("inline list-item", DisplayMode::ListItem),
        ("inline", DisplayMode::Block),
        ("block ruby", DisplayMode::BlockRuby),
    ] {
        let mut dom = TestDom::new();
        let root = dom.root();
        let html = element(&mut dom, root, "html", &[]);
        let css = format!("html {{ display: {display} }}");
        let styles = resolve(&dom, "", &[css.as_str()]);
        assert_eq!(computed(&styles, html).display, expected, "{display}");
    }
}

#[test]
fn inline_box_with_other_writing_mode_becomes_inline_block() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let html = element(
        &mut dom,
        root,
        "html",
        &[("style", "writing-mode:vertical-rl")],
    );
    let body = element(
        &mut dom,
        html,
        "body",
        &[("style", "display:inline;writing-mode:horizontal-tb")],
    );
    let same = element(
        &mut dom,
        body,
        "span",
        &[("style", "writing-mode:horizontal-tb")],
    );
    let other = element(
        &mut dom,
        body,
        "span",
        &[("style", "writing-mode:vertical-lr")],
    );
    let styles = resolve(&dom, "", &[]);
    assert_eq!(computed(&styles, body).display, DisplayMode::InlineBlock);
    assert_eq!(computed(&styles, same).display, DisplayMode::Inline);
    assert_eq!(computed(&styles, other).display, DisplayMode::InlineBlock);
}

#[test]
fn contents_becomes_none_on_replaced_and_form_elements() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let host = element(&mut dom, root, "html", &[]);
    let none_tags = [
        "meter", "progress", "img", "input", "textarea", "select", "canvas", "video", "audio",
        "object", "embed", "br", "wbr", "iframe",
    ];
    let mut none_nodes = Vec::new();
    for tag in none_tags {
        let node = element(&mut dom, host, tag, &[("style", "display:contents")]);
        none_nodes.push((tag, node));
    }
    let svg = element(&mut dom, host, "svg", &[("style", "display:contents")]);
    dom.set_namespace(svg, NamespaceId::Svg);
    let nested = element(&mut dom, svg, "svg", &[("style", "display:contents")]);
    dom.set_namespace(nested, NamespaceId::Svg);
    let keep_tags = [
        "button", "details", "summary", "fieldset", "legend", "option", "slot", "div",
    ];
    let mut keep_nodes = Vec::new();
    for tag in keep_tags {
        let node = element(&mut dom, host, tag, &[("style", "display:contents")]);
        keep_nodes.push((tag, node));
    }
    let styles = resolve(&dom, "", &[]);
    for (tag, node) in none_nodes {
        assert_eq!(computed(&styles, node).display, DisplayMode::None, "{tag}");
    }
    assert_eq!(computed(&styles, svg).display, DisplayMode::None);
    assert_eq!(computed(&styles, nested).display, DisplayMode::Contents);
    for (tag, node) in keep_nodes {
        assert_eq!(
            computed(&styles, node).display,
            DisplayMode::Contents,
            "{tag}"
        );
    }
}

thread_local! {
    static FONT_CALLS: Cell<usize> = const { Cell::new(0) };
}

struct FamilyFonts;

impl FontMetrics for FamilyFonts {
    fn relative_metrics(&self, font: crate::dom::FontRequest<'_>) -> FontRelativeMetrics {
        FONT_CALLS.with(|calls| calls.set(calls.get() + 1));
        match font.families.first().copied() {
            Some("wide") => FontRelativeMetrics {
                ch: 1.0,
                ex: 0.8,
                cap: 0.9,
                ic: 2.0,
                line_height: 2.0,
            },
            Some("narrow") => FontRelativeMetrics {
                ch: 0.25,
                ex: 0.2,
                cap: 0.3,
                ic: 0.5,
                line_height: 1.0,
            },
            _ => FontRelativeMetrics::default(),
        }
    }
}

fn px(value: LengthPctAuto) -> f32 {
    match value {
        LengthPctAuto::Px(px) => px,
        other => panic!("{other:?}"),
    }
}

#[test]
fn font_relative_units_use_element_parent_and_root_fonts() {
    FONT_CALLS.with(|calls| calls.set(0));
    let mut dom = TestDom::new();
    let root = dom.root();
    let html = element(
        &mut dom,
        root,
        "html",
        &[(
            "style",
            "font-family: wide; font-size: 10px; line-height: 2",
        )],
    );
    let div = element(
        &mut dom,
        html,
        "div",
        &[(
            "style",
            "font-family: narrow; font-size: 20px; width: 2ch; height: 2ex; \
                 min-width: 2cap; min-height: 2ic; max-width: 2lh",
        )],
    );
    let span = element(&mut dom, div, "span", &[("style", "font-size: 2ch")]);
    let root_units = element(
        &mut dom,
        html,
        "p",
        &[(
            "style",
            "width: 2rch; height: 2rex; min-width: 2rcap; min-height: 2ric; max-width: 2rlh",
        )],
    );
    let media = DefaultMediaEnv::default();
    let config = SandConfig::default();
    let styles = resolve_document(&dom, &media, &FamilyFonts, &config, &[]);
    let d = computed(&styles, div);
    assert_eq!(px(d.width), 10.0);
    assert_eq!(px(d.height), 8.0);
    let rare = styles.pool.rare_layout(d.rare_layout);
    assert_eq!(px(rare.min_width), 12.0);
    assert_eq!(px(rare.min_height), 20.0);
    assert_eq!(px(rare.max_width), 80.0);
    assert_eq!(computed(&styles, span).font_size, 10.0);
    let p = computed(&styles, root_units);
    assert_eq!(px(p.width), 20.0);
    assert_eq!(px(p.height), 16.0);
    let rare = styles.pool.rare_layout(p.rare_layout);
    assert_eq!(px(rare.min_width), 18.0);
    assert_eq!(px(rare.min_height), 40.0);
    assert_eq!(px(rare.max_width), 40.0);
    assert!(styles.font_metrics_used);
    assert!(FONT_CALLS.with(|calls| calls.get()) > 0);
}

#[test]
fn no_font_relative_unit_makes_no_metric_call() {
    FONT_CALLS.with(|calls| calls.set(0));
    let mut dom = TestDom::new();
    let root = dom.root();
    let html = element(&mut dom, root, "html", &[]);
    element(
        &mut dom,
        html,
        "div",
        &[("style", "font-family: wide; width: 10px")],
    );
    let media = DefaultMediaEnv::default();
    let config = SandConfig::default();
    let styles = resolve_document(&dom, &media, &FamilyFonts, &config, &[]);
    assert_eq!(FONT_CALLS.with(|calls| calls.get()), 0);
    assert!(!styles.font_metrics_used);
}

#[test]
fn equal_declarations_with_other_fonts_do_not_share() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let html = element(&mut dom, root, "html", &[]);
    let wide = element(&mut dom, html, "div", &[("class", "box")]);
    let narrow = element(&mut dom, html, "div", &[("class", "box")]);
    dom.set_attr(wide, "style", "font-family: wide");
    dom.set_attr(narrow, "style", "font-family: narrow");
    let media = DefaultMediaEnv::default();
    let config = SandConfig::default();
    let styles = resolve_document(
        &dom,
        &media,
        &FamilyFonts,
        &config,
        &[".box { width: 2ch }"],
    );
    assert_eq!(px(computed(&styles, wide).width), 32.0);
    assert_eq!(px(computed(&styles, narrow).width), 8.0);
    assert_ne!(
        styles.style_for(wide.as_usize()),
        styles.style_for(narrow.as_usize())
    );
}

#[test]
fn ruby_and_div_children_do_not_share_display() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let host = element(&mut dom, root, "html", &[]);
    let div = element(&mut dom, host, "div", &[]);
    let ruby = element(&mut dom, host, "ruby", &[]);
    let in_div = element(&mut dom, div, "span", &[]);
    let in_ruby = element(&mut dom, ruby, "span", &[]);
    let styles = resolve(
        &dom,
        "",
        &["div{display:block} ruby{display:ruby} span{display:block}"],
    );
    assert_eq!(computed(&styles, in_div).display, DisplayMode::Block);
    assert_eq!(computed(&styles, in_ruby).display, DisplayMode::InlineBlock);
    assert_ne!(
        styles.style_for(in_div.as_usize()),
        styles.style_for(in_ruby.as_usize())
    );
}

fn probe_styles(
    dom: &TestDom,
    ua: &str,
    sheets: &[&str],
    node: NodeId,
    pseudo: PseudoElement,
) -> (DocumentStyles, Option<ProbedPseudo>) {
    let config = SandConfig {
        ua_stylesheet: ua.to_owned(),
        ..SandConfig::default()
    };
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let index = build_rule_index(ua, sheets, &media, &config.limits);
    let mut styles = resolve_document_with_index(dom, &index, &media, &fonts, &config);
    let env = resolve_env(&media, &fonts);
    let probed = styles.probe_pseudo(dom, &index, node, pseudo, env, &config.limits);
    (styles, probed)
}

fn pseudo_text(styles: &DocumentStyles, probed: ProbedPseudo, property: &str) -> Option<String> {
    styles.pool.serialize_property(probed.style, property)
}

#[test]
fn placeholder_rule_styles_the_input() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let input = element(&mut dom, root, "input", &[]);
    let (styles, probed) = probe_styles(
        &dom,
        "",
        &["input::placeholder { color: red }"],
        input,
        PseudoElement::Placeholder,
    );
    let probed = probed.expect("placeholder");
    assert_eq!(
        pseudo_text(&styles, probed, "color").as_deref(),
        Some("rgb(255, 0, 0)")
    );
    assert!(probed.sets_color && !probed.sets_background);
}

#[test]
fn selection_rule_reports_the_colours_it_sets() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let div = element(&mut dom, root, "div", &[]);
    let css = "::selection { background: red; color: white }";
    let (styles, probed) = probe_styles(&dom, "", &[css], div, PseudoElement::Selection);
    let probed = probed.expect("selection");
    assert!(probed.sets_color && probed.sets_background);
    assert_eq!(
        pseudo_text(&styles, probed, "color").as_deref(),
        Some("rgb(255, 255, 255)")
    );
    assert_eq!(
        pseudo_text(&styles, probed, "background-color").as_deref(),
        Some("rgb(255, 0, 0)")
    );
}

#[test]
fn selection_inherits_from_the_parent_highlight() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let body = element(&mut dom, root, "body", &[]);
    let p = element(&mut dom, body, "p", &[]);
    let css = "body::selection { color: white } p::selection { background: red }";
    let (styles, probed) = probe_styles(&dom, "", &[css], p, PseudoElement::Selection);
    let probed = probed.expect("selection");
    assert!(probed.sets_background && !probed.sets_color);
    assert_eq!(
        pseudo_text(&styles, probed, "color").as_deref(),
        Some("rgb(255, 255, 255)")
    );
    assert_eq!(
        pseudo_text(&styles, probed, "background-color").as_deref(),
        Some("rgb(255, 0, 0)")
    );
}

#[test]
fn user_agent_placeholder_rule_matches() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let input = element(&mut dom, root, "input", &[]);
    let ua = "input::placeholder { color: rgb(9, 8, 7) }";
    let (styles, probed) = probe_styles(&dom, ua, &[], input, PseudoElement::Placeholder);
    let probed = probed.expect("user agent placeholder");
    assert_eq!(
        pseudo_text(&styles, probed, "color").as_deref(),
        Some("rgb(9, 8, 7)")
    );
}

#[test]
fn probe_without_a_matching_rule_is_none() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let input = element(&mut dom, root, "input", &[]);
    let (_, probed) = probe_styles(
        &dom,
        "",
        &["input { color: red }"],
        input,
        PseudoElement::Placeholder,
    );
    assert!(probed.is_none());
    let (_, probed) = probe_styles(&dom, "", &[], input, PseudoElement::Selection);
    assert!(probed.is_none());
}

#[test]
fn state_pseudo_class_after_a_pseudo_element() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let input = element(&mut dom, root, "input", &[("type", "file")]);
    let css = "input::file-selector-button:hover { color: red }";
    let (_, plain) = probe_styles(&dom, "", &[css], input, PseudoElement::FileSelectorButton);
    assert!(plain.is_none());
    dom.set_state(input, ElementState::HOVER);
    let (styles, hovered) =
        probe_styles(&dom, "", &[css], input, PseudoElement::FileSelectorButton);
    let hovered = hovered.expect("hovered file selector button");
    assert_eq!(
        pseudo_text(&styles, hovered, "color").as_deref(),
        Some("rgb(255, 0, 0)")
    );
}

#[test]
fn initial_pseudo_style_inherits_and_resets_layout() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = element(
        &mut dom,
        root,
        "div",
        &[("style", "color: rgb(1, 2, 3); display: block")],
    );
    let mut styles = resolve(&dom, "", &[]);
    let parent_style = styles.style_for(parent.as_usize());
    let style = styles.initial_pseudo_style(parent_style);
    let text = |prop: &str| styles.pool.serialize_property(style, prop);
    assert_eq!(text("color").as_deref(), Some("rgb(1, 2, 3)"));
    assert_eq!(text("display").as_deref(), Some("inline"));
    assert_eq!(text("content").as_deref(), Some("none"));
    assert_eq!(text("width").as_deref(), Some("auto"));
}
