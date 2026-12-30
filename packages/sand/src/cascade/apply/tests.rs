use super::*;
use crate::cascade::rule_index::{Origin, push_text};
use crate::cascade::{resolve_document, DocumentStyles};
use crate::computed::{AlignValue, ClearSide, Direction, Rgba8, TextWrapStyle};
use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, NodeId, TestDom};
use crate::selectors::Specificity;

struct NoAttrs;
impl ElementAttrs for NoAttrs {
    fn get(&self, _name: &str) -> Option<&str> {
        None
    }
}
static NO_ATTRS: NoAttrs = NoAttrs;

fn style(css: &str) -> (DocumentStyles, StyleId, ComputedBox) {
    let mut dom = TestDom::new();
    let node = dom.create_element("div");
    dom.append_child(dom.root(), node);
    style_in(&dom, node, css)
}

/// The style of a `div` below the root element, whose own display is always block-level.
fn nested_style(css: &str) -> (DocumentStyles, StyleId, ComputedBox) {
    let mut dom = TestDom::new();
    let html = dom.create_element("html");
    dom.append_child(dom.root(), html);
    let node = dom.create_element("div");
    dom.append_child(html, node);
    style_in(&dom, node, css)
}

fn style_in(dom: &TestDom, node: NodeId, css: &str) -> (DocumentStyles, StyleId, ComputedBox) {
    let config = crate::limits::SandConfig::default();
    let media = DefaultMediaEnv::default();
    let styles = resolve_document(dom, &media, &DefaultFontMetrics, &config, &[css]);
    let id = styles.style_for(node.as_usize());
    let boxed = *styles.pool.get(id);
    (styles, id, boxed)
}

#[test]
fn ruby_position_starts_over_and_webkit_ruby_position_keeps_before() {
    let (styles, id, _) = style("div { -webkit-ruby-position: before }");
    assert_eq!(
        styles
            .pool
            .serialize_property(id, "ruby-position")
            .as_deref(),
        Some("over")
    );
    assert_eq!(
        styles
            .pool
            .serialize_property(id, "-webkit-ruby-position")
            .as_deref(),
        Some("before")
    );
    let (styles, id, _) = style("div { -webkit-ruby-position: after }");
    assert_eq!(
        styles
            .pool
            .serialize_property(id, "-webkit-ruby-position")
            .as_deref(),
        Some("after")
    );
}

#[test]
fn webkit_line_break_accepts_after_white_space() {
    let (styles, id, _) = style("div { -webkit-line-break: after-white-space }");
    assert_eq!(
        styles.pool.serialize_property(id, "line-break").as_deref(),
        Some("after-white-space")
    );
    let (styles, id, _) = style("div { line-break: after-white-space }");
    assert_eq!(
        styles.pool.serialize_property(id, "line-break").as_deref(),
        Some("auto")
    );
}

#[test]
fn webkit_mask_box_keywords_alias_the_box_edges() {
    for (decl, prop, expected) in [
        ("-webkit-mask-clip: padding", "mask-clip", "padding-box"),
        ("-webkit-mask-clip: border", "mask-clip", "border-box"),
        ("-webkit-mask-clip: content", "mask-clip", "content-box"),
        ("-webkit-mask-origin: padding", "mask-origin", "padding-box"),
        ("-webkit-mask-origin: border", "mask-origin", "border-box"),
        ("-webkit-mask-origin: content", "mask-origin", "content-box"),
    ] {
        let (styles, id, _) = style(&format!("div {{ {decl} }}"));
        assert_eq!(
            styles.pool.serialize_property(id, prop).as_deref(),
            Some(expected),
            "{decl}"
        );
    }
    let (styles, id, _) = style("div { -webkit-mask-clip: no-clip }");
    assert_eq!(
        styles.pool.serialize_property(id, "mask-clip").as_deref(),
        Some("border-box")
    );
    let (styles, id, _) = style("div { mask-clip: padding }");
    assert_eq!(
        styles.pool.serialize_property(id, "mask-clip").as_deref(),
        Some("border-box")
    );
}

#[test]
fn webkit_text_orientation_keeps_its_own_initial_value() {
    let (styles, id, _) = style("div { }");
    assert_eq!(
        styles
            .pool
            .serialize_property(id, "-webkit-text-orientation")
            .as_deref(),
        Some("vertical-right")
    );
    let (styles, id, _) = style("div { -webkit-text-orientation: vertical-right }");
    assert_eq!(
        styles
            .pool
            .serialize_property(id, "-webkit-text-orientation")
            .as_deref(),
        Some("vertical-right")
    );
    assert_eq!(
        styles
            .pool
            .serialize_property(id, "text-orientation")
            .as_deref(),
        Some("mixed")
    );
}

#[test]
fn revert_rule_rolls_back_same_rule_declarations() {
    let (styles, id, _) =
        style("div { color: rgb(0, 128, 0) } div { color: rgb(255, 0, 0); color: revert-rule }");
    let paint = styles.pool.paint(styles.pool.get(id).paint);
    assert_eq!(
        styles.pool.color_rgba8(paint.color),
        Rgba8::rgba(0, 128, 0, 255)
    );
    let (styles, id) = resolve_chain(&["color: rgb(0, 128, 0); color: revert-rule"]);
    let paint = styles.pool.paint(styles.pool.get(id).paint);
    assert_eq!(styles.pool.color_rgba8(paint.color), Rgba8::BLACK);
}

#[test]
fn zoom_rescales_inherited_font_size_without_applied_font_size() {
    let plain = style("div { zoom: 2; }").2.font_size;
    let reverted = style("div { zoom: 2; font-size: revert; }").2.font_size;
    let invalid = style("div { zoom: 2; font-size: not-a-size; }").2.font_size;
    assert_eq!(reverted, plain);
    assert_eq!(invalid, plain);
    let explicit = style("div { zoom: 2; font-size: 10px; }").2.font_size;
    assert_eq!(explicit, 20.0);
    assert_ne!(explicit, plain);
}

#[test]
fn sibling_index_in_compiled_numbers_resolves_per_element() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let ul = dom.create_element("ul");
    dom.append_child(root, ul);
    let li1 = dom.create_element("li");
    dom.append_child(ul, li1);
    let li2 = dom.create_element("li");
    dom.append_child(ul, li2);
    let li3 = dom.create_element("li");
    dom.append_child(ul, li3);
    let css = "li { flex-grow: sibling-index(); column-count: calc(sibling-count()); }";
    let config = crate::limits::SandConfig::default();
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &config,
        &[css],
    );
    let grow = |node: crate::dom::NodeId| {
        let id = styles.style_for(node.as_usize());
        styles
            .pool
            .rare_layout(styles.pool.get(id).rare_layout)
            .flex_grow
    };
    let cols = |node: crate::dom::NodeId| {
        let id = styles.style_for(node.as_usize());
        styles
            .pool
            .rare_layout(styles.pool.get(id).rare_layout)
            .column_count
    };
    assert_eq!(grow(li1), 1.0);
    assert_eq!(grow(li2), 2.0);
    assert_eq!(grow(li3), 3.0);
    assert_eq!(cols(li1), 3);
    assert_eq!(cols(li3), 3);
    let (styles, id, _) = style("div { flex-grow: calc(2 * 3); }");
    let grow = styles
        .pool
        .rare_layout(styles.pool.get(id).rare_layout)
        .flex_grow;
    assert_eq!(grow, 6.0);
}

#[test]
fn media_query_container_units_follow_the_viewport() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let node = dom.create_element("div");
    dom.append_child(root, node);
    let media = DefaultMediaEnv {
        width: 800.0,
        height: 600.0,
        ..Default::default()
    };
    let config = crate::limits::SandConfig::default();
    let resolve = |css: &str| {
        let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[css]);
        let id = styles.style_for(node.as_usize());
        styles
            .pool
            .color_rgba8(styles.pool.paint(styles.pool.get(id).paint).color)
    };
    assert_eq!(
        resolve("@media (width >= 100cqw) { div { color: rgb(255, 0, 0) } }"),
        Rgba8::rgba(255, 0, 0, 255)
    );
    assert_eq!(
        resolve("@media (width > 100cqw) { div { color: rgb(255, 0, 0) } }"),
        Rgba8::BLACK
    );
}

#[test]
fn registered_initial_value_computes_zero_relative_units() {
    let (styles, id, _) = style(
        "@property --zero { syntax: \"<length>\"; inherits: false; initial-value: 0em } \
             @property --em { syntax: \"<length>\"; inherits: false; initial-value: 1em } \
             div { color: red }",
    );
    assert_eq!(custom_prop(&styles, id, "--zero"), Some("0px"));
    assert_eq!(custom_prop(&styles, id, "--em"), None);
}

#[test]
fn registered_initial_value_requires_context_independence() {
    let (styles, id, _) = style(
        "@property --px { syntax: \"<length>\"; inherits: false; initial-value: 1px } \
             @property --cqw { syntax: \"<length>\"; inherits: false; initial-value: 1cqw } \
             @property --ch { syntax: \"<length>\"; inherits: false; initial-value: 1ch } \
             @property --sib { syntax: \"<length>\"; inherits: false; \
             initial-value: calc(sibling-index() * 1px) } \
             @property --red { syntax: \"<color>\"; inherits: false; initial-value: red } \
             @property --cur { syntax: \"<color>\"; inherits: false; initial-value: currentcolor } \
             @property --ld { syntax: \"<color>\"; inherits: false; \
             initial-value: light-dark(red, blue) } \
             div { color: red }",
    );
    assert_eq!(custom_prop(&styles, id, "--px"), Some("1px"));
    assert_eq!(custom_prop(&styles, id, "--red"), Some("rgb(255, 0, 0)"));
    assert_eq!(custom_prop(&styles, id, "--cqw"), None);
    assert_eq!(custom_prop(&styles, id, "--ch"), None);
    assert_eq!(custom_prop(&styles, id, "--sib"), None);
    assert_eq!(custom_prop(&styles, id, "--cur"), Some("currentcolor"));
    assert_eq!(custom_prop(&styles, id, "--ld"), Some("rgb(255, 0, 0)"));
}

#[test]
fn registered_props_on_root_apply_in_bulk() {
    let css: String = (0..64)
        .map(|i| {
            format!("@property --p{i} {{ syntax: \"*\"; inherits: true; initial-value: {i} }}")
        })
        .collect();
    let mut dom = TestDom::new();
    let html = dom.create_element("html");
    dom.append_child(dom.root(), html);
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &crate::limits::SandConfig::default(),
        &[&css],
    );
    let id = styles.style_for(html.as_usize());
    assert_eq!(custom_prop(&styles, id, "--p63"), Some("63"));
    assert_eq!(custom_prop(&styles, id, "--p0"), Some("0"));
    assert_eq!(custom_prop(&styles, id, "--missing"), None);
}

#[test]
fn universal_registered_invalid_var_is_guaranteed_invalid() {
    let css = "@property --t { syntax: \"*\"; inherits: false; initial-value: none }";
    let (styles, id, _) = style(&format!("{css} div {{ --t: var(--zz) }}"));
    assert_eq!(custom_prop(&styles, id, "--t"), None);
    let (styles, id, _) = style(&format!("{css} div {{ --t: 5 }}"));
    assert_eq!(custom_prop(&styles, id, "--t"), Some("5"));
    let typed = "@property --t { syntax: \"<length>\"; inherits: false; initial-value: 5px }";
    let (styles, id, _) = style(&format!("{typed} div {{ --t: var(--zz) }}"));
    assert_eq!(custom_prop(&styles, id, "--t"), Some("5px"));
}

#[test]
fn pending_shorthands_substitute_once() {
    VAR_SUBSTITUTIONS.with(|c| c.set(0));
    let (styles, id) = resolve_chain(&["--b: 2px solid rgb(255, 0, 0); border: var(--b)"]);
    assert_eq!(styles.pool.get(id).border_width, [2.0; 4]);
    assert_eq!(
        serialized(&styles, id, "border-top-color"),
        "rgb(255, 0, 0)"
    );
    assert_eq!(VAR_SUBSTITUTIONS.with(|c| c.get()), 1);
    let (styles, id) = resolve_chain(&["--w: initial; all: var(--w)"]);
    assert_eq!(serialized(&styles, id, "color"), "rgb(0, 0, 0)");
    let (styles, id) = resolve_chain(&["--b: not-a-border; border: var(--b)"]);
    assert_eq!(styles.pool.get(id).border_width, [0.0; 4]);
}

#[test]
fn shorthand_expansion_cache_is_bounded_and_reused() {
    let limits = StyleLimits::default();
    let mut pool = StylePool::new();
    let base = String::from("none");
    let values: Vec<String> = (0..40).map(|i| format!("url(a{i})")).collect();
    let mut scratch = ApplyScratch {
        cache: None,
        expansions: Vec::new(),
        buf: String::new(),
    };
    let decl = WinnerDecl {
        key: CascadeKey::new(Origin::Author, false, 0, 0, Specificity::ZERO, 0),
        property: PropertyId::BackgroundImage,
        custom_id: 0,
        value: &base,
        pending_shorthand: Some(ShorthandId::Background),
        compiled: CompiledValue::Raw,
        has_substitution: false,
    };
    fn expand<'a>(
        decl: &WinnerDecl<'a>,
        limits: &StyleLimits,
        pool: &mut StylePool,
        scratch: &mut ApplyScratch<'a>,
    ) -> Option<String> {
        pending_expansion(decl, CustomPropsId(0), limits, pool, scratch, &NO_ATTRS)
            .map(|entry| entry.value.clone())
    }
    let first = expand(&decl, &limits, &mut pool, &mut scratch);
    let second = expand(&decl, &limits, &mut pool, &mut scratch);
    assert_eq!(first, second);
    assert_eq!(scratch.expansions.len(), 1);
    for value in &values {
        let decl = WinnerDecl { value, ..decl };
        let _ = expand(&decl, &limits, &mut pool, &mut scratch);
    }
    assert_eq!(scratch.expansions.len(), SHORTHAND_CACHE_MAX);
}

#[test]
fn shorthand_cache_hit_still_marks_viewport_units() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let mut nodes = Vec::new();
    for _ in 0..2 {
        let node = dom.create_element("div");
        dom.set_attr(node, "style", "margin: 10vw; grid-template: 10vw / 10vw");
        dom.append_child(root, node);
        nodes.push(node);
    }
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &crate::limits::SandConfig::default(),
        &[],
    );
    for node in nodes {
        let id = styles.style_for(node.as_usize());
        assert!(styles.pool.uses_viewport_units(id));
    }
}

#[test]
fn shorthand_cache_keys_the_substituted_text() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let first = dom.create_element("div");
    dom.set_attr(first, "style", "--x: red; background: var(--x)");
    dom.append_child(root, first);
    let second = dom.create_element("div");
    dom.set_attr(second, "style", "--x: blue; background: var(--x)");
    dom.append_child(root, second);
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &crate::limits::SandConfig::default(),
        &[],
    );
    let first = styles.style_for(first.as_usize());
    let second = styles.style_for(second.as_usize());
    assert_eq!(
        styles
            .pool
            .serialize_property(first, "background-color")
            .as_deref(),
        Some("rgb(255, 0, 0)")
    );
    assert_eq!(
        styles
            .pool
            .serialize_property(second, "background-color")
            .as_deref(),
        Some("rgb(0, 0, 255)")
    );
}

#[test]
fn component_winners_apply_only_the_last_valid_one() {
    let value = |css: &str| {
        let (styles, id, _) = style(&format!("div {{ {css} }}"));
        styles
            .pool
            .serialize_property(id, "transform-origin")
            .unwrap_or_default()
    };
    assert_eq!(
        value(
            "transform-origin: 1px 2px; -webkit-transform-origin-x: 10px; \
             -webkit-transform-origin-x: 20px"
        ),
        "20px 2px"
    );
    assert_eq!(
        value(
            "transform-origin: 1px 2px; -webkit-transform-origin-x: 10px; \
             -webkit-transform-origin-x: bogus"
        ),
        "10px 2px"
    );
    assert_eq!(
        value(
            "-webkit-transform-origin-x: 10px; transform-origin: 1px 2px; \
             -webkit-transform-origin-x: bogus"
        ),
        "1px 2px"
    );
}

#[test]
fn intrinsic_keywords_only_on_sizing_properties() {
    let cases = [
        ("width: min-content", "width", Some("min-content")),
        ("top: 5px; top: min-content", "top", Some("5px")),
        (
            "margin-top: 5px; margin-top: min-content",
            "margin-top",
            Some("5px"),
        ),
        (
            "inset-inline-start: 5px; inset-inline-start: min-content",
            "inset-inline-start",
            Some("5px"),
        ),
        ("column-width: min-content", "column-width", Some("auto")),
    ];
    for (css, prop, expected) in cases {
        let (styles, id, _) = style(&format!("div {{ {css} }}"));
        assert_eq!(
            styles.pool.serialize_property(id, prop).as_deref(),
            expected,
            "{css}"
        );
    }
}

#[test]
fn orphans_widows_and_column_count_accept_large_positive_integers() {
    let (styles, id, _) = style("div { orphans: 300; widows: 300; column-count: 70000; }");
    for (prop, expected) in [
        ("orphans", "300"),
        ("widows", "300"),
        ("column-count", "70000"),
    ] {
        assert_eq!(
            styles.pool.serialize_property(id, prop).as_deref(),
            Some(expected),
            "{prop}"
        );
    }
    let (styles, id, _) = style("div { orphans: calc(300); column-count: calc(70000); }");
    assert_eq!(
        styles.pool.serialize_property(id, "orphans").as_deref(),
        Some("300")
    );
    assert_eq!(
        styles
            .pool
            .serialize_property(id, "column-count")
            .as_deref(),
        Some("70000")
    );
    let (styles, id, _) = style("div { orphans: 5000000000; }");
    assert_eq!(
        styles.pool.serialize_property(id, "orphans").as_deref(),
        Some("2147483647")
    );
}

#[test]
fn webkit_legacy_perspective_and_transform() {
    let cases = [
        (
            "-webkit-perspective: 1000",
            "-webkit-perspective",
            Some("1000px"),
        ),
        (
            "-webkit-perspective: 3.5em",
            "-webkit-perspective",
            Some("56px"),
        ),
        (
            "-webkit-perspective: calc(1 + 1)",
            "-webkit-perspective",
            Some("none"),
        ),
        ("perspective: 1000", "perspective", Some("none")),
        (
            "-webkit-transform: perspective(1000)",
            "-webkit-transform",
            Some("matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, -0.001, 0, 0, 0, 1)"),
        ),
        (
            "-webkit-transform: perspective(3.5em)",
            "-webkit-transform",
            Some("matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, -0.0178571, 0, 0, 0, 1)"),
        ),
        ("transform: perspective(1000)", "transform", Some("none")),
    ];
    for (css, prop, expected) in cases {
        let (styles, id, _) = style(&format!("div {{ {css} }}"));
        assert_eq!(
            styles.pool.serialize_property(id, prop).as_deref(),
            expected,
            "{css}"
        );
    }
}

#[test]
fn webkit_legacy_shorthand_keeps_cascade_features() {
    let value = |css: &str, prop: &str| {
        let (styles, id, _) = style(&format!("div {{ {css} }}"));
        styles.pool.serialize_property(id, prop)
    };
    assert_eq!(
        value("-webkit-perspective: initial", "perspective").as_deref(),
        Some("none")
    );
    assert_eq!(
        value("-webkit-transform: initial", "transform").as_deref(),
        Some("none")
    );
    assert_eq!(
        value(
            "--t: translateX(10px); -webkit-transform: var(--t)",
            "transform"
        )
        .as_deref(),
        Some("translateX(10px)")
    );
    assert_eq!(
        value("--p: 10px; -webkit-perspective: var(--p)", "perspective").as_deref(),
        Some("10px")
    );
    assert_eq!(
        value(
            "-webkit-perspective: 1000 !important; -webkit-perspective: 2000",
            "perspective"
        )
        .as_deref(),
        Some("1000px")
    );
    assert_eq!(
        value("transform: translateX(10px)", "-webkit-transform").as_deref(),
        Some("translateX(10px)")
    );
    assert_eq!(
        value("transition: -webkit-transform 1s", "transition-property").as_deref(),
        Some("transform")
    );
    let (styles, id, _) = style("@supports (-webkit-transform: none) { div { width: 10px } }");
    assert_eq!(
        styles.pool.serialize_property(id, "width").as_deref(),
        Some("10px")
    );
}

#[test]
fn origin_component_longhands_have_no_computed_value() {
    let (styles, id, _) = style(
        "div { -webkit-transform-origin-x: 10px; -webkit-transform-origin-y: 20px; \
             -webkit-transform-origin-z: 30px; -webkit-perspective-origin-x: 10px; \
             -webkit-perspective-origin-y: 20px; }",
    );
    for prop in [
        "-webkit-transform-origin-x",
        "-webkit-transform-origin-y",
        "-webkit-transform-origin-z",
        "-webkit-perspective-origin-x",
        "-webkit-perspective-origin-y",
    ] {
        assert_eq!(styles.pool.serialize_property(id, prop), None, "{prop}");
    }
    assert_eq!(
        styles
            .pool
            .serialize_property(id, "transform-origin")
            .as_deref(),
        Some("10px 20px 30px")
    );
    assert_eq!(
        styles
            .pool
            .serialize_property(id, "perspective-origin")
            .as_deref(),
        Some("10px 20px")
    );
}

#[test]
fn webkit_border_image_reads_the_border_image_longhands() {
    let value = |css: &str| {
        let (styles, id, _) = style(&format!("div {{ {css} }}"));
        styles.pool.serialize_property(id, "-webkit-border-image")
    };
    assert_eq!(value("-webkit-border-image: 30").as_deref(), Some("none"));
    assert_eq!(
        value("-webkit-border-image: url(a.png) 30").as_deref(),
        Some("url(\"a.png\") 30 fill / 1 / 0 stretch")
    );
    assert_eq!(
        value("-webkit-border-image: url(a.png) 1.5 fill / 10px / 5px round").as_deref(),
        Some("url(\"a.png\") 2 fill / 10px / 5px round")
    );
    assert_eq!(
        value("border-image: url(a.png)").as_deref(),
        Some("url(\"a.png\") 100% / 1 / 0 stretch")
    );
}

fn custom_prop<'a>(styles: &'a DocumentStyles, id: StyleId, name: &str) -> Option<&'a str> {
    let atom = styles.pool.lookup_atom(name)?;
    let custom = styles.pool.get(id).custom_props;
    styles.pool.get_custom_prop(custom, atom)
}

#[test]
fn wide_keyword_copies_keep_the_used_outline_width() {
    let child_outline = |child_css: &str| {
        let mut dom = TestDom::new();
        let parent = dom.create_element("section");
        dom.append_child(dom.root(), parent);
        let child = dom.create_element("div");
        dom.append_child(parent, child);
        let css = format!("section {{ color: red; outline: 2px solid; }} div {{ {child_css} }}");
        let config = crate::limits::SandConfig::default();
        let media = DefaultMediaEnv::default();
        let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[&css]);
        let boxed = *styles.pool.get(styles.style_for(child.as_usize()));
        styles.pool.paint(boxed.paint).outline_width
    };
    // An element without its own outline-width uses the medium initial width.
    assert_eq!(child_outline("color: inherit"), 3.0);
    assert_eq!(child_outline("outline-style: initial"), 3.0);
    assert_eq!(child_outline("outline-width: inherit"), 2.0);
    assert_eq!(child_outline("outline-style: inherit"), 3.0);
    let both = "outline-style: inherit; outline-width: inherit";
    assert_eq!(child_outline(both), 2.0);
}

#[test]
fn outline_width_ignores_the_outline_style() {
    let width = |css: &str| {
        let (styles, _, b) = style(css);
        styles.pool.paint(b.paint).outline_width
    };
    assert_eq!(width("div { outline: red; }"), 3.0);
    assert_eq!(width("div { outline-width: 5px; }"), 5.0);
    assert_eq!(
        width("div { outline-width: 1.6px; outline-style: none; }"),
        1.0
    );
}

#[test]
fn border_widths_snap_to_whole_pixels() {
    let css = "div { border-style: solid; border-width: 1.6px 0.4px 4px 0px; \
                   outline-style: solid; outline-width: 1.6px; }";
    let (styles, _, b) = style(css);
    assert_eq!(b.border_width, [1.0, 1.0, 4.0, 0.0]);
    assert_eq!(styles.pool.paint(b.paint).outline_width, 1.0);
    let css = "div { border-style: solid; border-width: thin thick medium; }";
    assert_eq!(style(css).2.border_width, [1.0, 5.0, 3.0, 5.0]);
    let css = "div { font-size: 10px; --w: 2.7px; border-top: var(--w) solid; \
                   border-left: calc(2.5px) solid; border-right: 0.16em solid; }";
    let w = style(css).2.border_width;
    assert_eq!((w[0], w[1], w[3]), (2.0, 1.0, 2.0));
}

#[test]
fn line_height_calc_number_inherits_as_number() {
    let css = "div { font-size: 14px; line-height: calc(1.25/.875); }";
    let (styles, id, b) = style(css);
    assert_eq!(b.line_height, LineHeightValue::Number(1.25 / 0.875));
    assert!((b.line_height_px(1.0).unwrap_or_default() - 20.0).abs() < 1e-3);
    assert_eq!(styles.pool.inherit_from(id).line_height, b.line_height);
    let css = "div { --lh: calc(1.25/.875); line-height: var(--lh); }";
    assert_eq!(style(css).2.line_height, b.line_height);
    let css = "div { font-size: 14px; line-height: calc(10px + 5%); }";
    let px = LineHeightValue::Px(10.6875);
    assert_eq!(style(css).2.line_height, px);
}

#[test]
fn font_size_keywords_use_the_monospace_base() {
    let media = DefaultMediaEnv::default();
    let config = crate::limits::SandConfig::default();
    let chain = |styles: &[&str]| {
        let mut dom = TestDom::new();
        let mut parent = dom.root();
        for css in styles {
            let node = dom.create_element("div");
            dom.set_attr(node, "style", css);
            dom.append_child(parent, node);
            parent = node;
        }
        let r = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[]);
        r.pool.get(r.style_for(parent.as_usize())).font_size
    };
    let serif = "font-size:medium;font-family:serif";
    let mono = "font-size:medium;font-family:monospace";
    let mono2 = "font-size:medium;font-family:monospace,monospace";
    let xl = "font-size:xx-large;font-family:serif";
    let xlm = "font-size:xx-large;font-family:monospace";
    let xl_list = "font-size:xx-large;font-family:monospace,serif";
    let two = "font-size:2em;font-family:monospace";
    let px20 = "font-size:20px;font-family:monospace";
    let small = "font-size:smaller;font-family:monospace";
    assert_eq!(chain(&["font:100 xx-large/1.2 monospace"]), 26.0);
    assert_eq!(chain(&["font-size:xx-large;font-family:serif"]), 32.0);
    assert_eq!(chain(&[xl_list]), 32.0);
    assert_eq!(chain(&["font-size:medium;font-family:monospace"]), 13.0);
    assert_eq!(chain(&["font-size:medium;font-family:serif"]), 16.0);
    assert_eq!(chain(&[mono2]), 16.0);
    assert_eq!(chain(&["font-size:32px;font-family:monospace"]), 32.0);
    assert_eq!(chain(&[xl, "font-family:monospace"]), 26.0);
    assert_eq!(chain(&[xlm, "font-family:serif"]), 32.0);
    assert!((chain(&[serif, "font:85% monospace"]) - 11.05).abs() < 1e-3);
    assert_eq!(chain(&[serif, two]), 26.0);
    assert_eq!(chain(&[serif, two, "font-family:serif"]), 32.0);
    assert_eq!(chain(&[mono, "font-size:1em"]), 13.0);
    assert_eq!(chain(&[px20]), 20.0);
    assert_eq!(chain(&[px20, "font-family:serif"]), 20.0);
    assert!((chain(&[serif, small]) - 13.0 / 1.2).abs() < 1e-3);
}

#[test]
fn font_size_keyword_relative_floor_raises_only_used_size() {
    let media = DefaultMediaEnv::default();
    let config = crate::limits::SandConfig::default();
    let resolve = |css: &str| {
        let mut dom = TestDom::new();
        let mut parent = dom.root();
        for part in css.split('|') {
            let node = dom.create_element("div");
            dom.set_attr(node, "style", part);
            dom.append_child(parent, node);
            parent = node;
        }
        let r = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[]);
        let id = r.style_for(parent.as_usize());
        let boxed = *r.pool.get(id);
        (r, id, boxed)
    };
    type Case = (&'static str, f32, f32, &'static str, Option<f32>);
    let cases: &[Case] = &[
        ("font:20%/1.2 serif", 3.2, 9.0, "9px", Some(10.8)),
        ("font-size:0%", 0.0, 0.0, "0px", None),
        ("font-size:3px", 3.0, 3.0, "3px", None),
        (
            "font:20%/1.2 serif|font-size:200%",
            6.4,
            9.0,
            "9px",
            Some(10.8),
        ),
        (
            "font:20%/1.2 serif|font-size:20px",
            20.0,
            20.0,
            "20px",
            Some(24.0),
        ),
        (
            "font-size:x-small|font-size:smaller|font-size:smaller",
            10.0 / 1.44,
            9.0,
            "9px",
            None,
        ),
        (
            "font:20%/1.2 serif|font-size:2ex",
            3.2,
            9.0,
            "9px",
            Some(10.8),
        ),
    ];
    for &(css, computed, used, serialized, line) in cases {
        let (r, id, b) = resolve(css);
        assert!((b.font_size - computed).abs() < 1e-3, "{css}");
        assert!((b.used_font_size(1.0) - used).abs() < 1e-3, "{css}");
        let font_size = r.pool.serialize_property(id, "font-size");
        assert_eq!(font_size.as_deref(), Some(serialized));
        match line {
            Some(px) => assert!(
                (b.line_height_px(1.0).unwrap_or_default() - px).abs() < 1e-3,
                "{css}"
            ),
            None => assert_eq!(b.line_height_px(1.0), None, "{css}"),
        }
    }
    let (_, _, b) = resolve("font:20%/1.2 serif;width:1em");
    assert!(matches!(b.width, LengthPctAuto::Px(px) if (px - 3.2).abs() < 1e-3));
    assert_eq!(b.used_font_size(2.0), 18.0);
    let (_, _, b) = resolve("font:20%/1.2 serif|font-size:2ex|font-size:200%");
    assert_eq!(b.used_font_size(1.0), 6.4);
    for unit in ["2rex", "2rch", "2rcap", "2ric"] {
        assert!(!parse::font_size_uses_keyword_floor(unit), "{unit}");
    }
    assert!(parse::font_size_uses_keyword_floor("1e2ex"));
}

#[test]
fn float_computes_to_none_when_out_of_flow() {
    let css = "div { float: left; position: absolute; }";
    let b = style(css).2;
    assert_eq!((b.float, b.display), (FloatSide::None, DisplayMode::Block));
    let css = "div { position: fixed; float: left; }";
    assert_eq!(style(css).2.float, FloatSide::None);
    let css = "div { float: left; position: relative; }";
    assert_eq!(style(css).2.float, FloatSide::Left);
}

#[test]
fn math_min_max_mix_applies_and_invalid_falls_back() {
    let css = "div { width: 50px; width: min(10px, 50%); \
                   max-height: min(10px, 50%); margin-left: calc(10px + min(5%, 20px)); \
                   padding-top: clamp(100px, 50%, 300px); }";
    let (styles, _, b) = style(css);
    let LengthPctAuto::Expr(id) = b.width else {
        panic!("width should be an expression");
    };
    assert_eq!(styles.pool.resolve_calc_expr(id, 100.0), 10.0);
    assert!(matches!(b.margin[3], LengthPctAuto::Expr(_)));
    let rare = styles.pool.rare_layout(b.rare_layout);
    assert!(matches!(rare.max_height, LengthPctAuto::Expr(_)));
    assert!(matches!(b.padding[0], LengthPct::Expr(_)));
    let css = "div { width: 50px; width: min(10px, 5); }";
    assert_eq!(style(css).2.width, LengthPctAuto::Px(50.0));
}

#[test]
fn calc_size_keyword_basis_is_sizing_only() {
    use crate::values::calc::CalcNode;
    let (styles, id, b) = style("div { width: calc-size(auto, size) }");
    let LengthPctAuto::CalcSize(expr) = b.width else {
        panic!("width should be a calc-size expression");
    };
    assert!(matches!(
        styles.pool.calc_expr(expr),
        CalcNode::CalcSize {
            basis: crate::values::calc::CalcSizeBasis::Keyword("auto"),
            ..
        }
    ));
    assert_eq!(
        styles.pool.serialize_property(id, "width").as_deref(),
        Some("calc-size(auto, size)")
    );
    let (styles, id, _) = style("div { width: calc-size(fit-content, 50% + size / 2) }");
    assert_eq!(
        styles.pool.serialize_property(id, "width").as_deref(),
        Some("calc-size(fit-content, 50% + (0.5 * size))")
    );
    let (styles, _, b) = style("div { max-width: 50px; max-width: calc-size(auto, size) }");
    assert_eq!(
        styles.pool.rare_layout(b.rare_layout).max_width,
        LengthPctAuto::Px(50.0)
    );
    let (styles, _, b) = style("div { max-width: calc-size(max-content, size) }");
    assert!(matches!(
        styles.pool.rare_layout(b.rare_layout).max_width,
        LengthPctAuto::CalcSize(_)
    ));
    let (_, _, b) = style("div { margin-left: 7px; margin-left: calc-size(min-content, size) }");
    assert_eq!(b.margin[3], LengthPctAuto::Px(7.0));
    let (_, _, b) = style("div { padding-top: 7px; padding-top: calc-size(auto, size) }");
    assert_eq!(b.padding[0], LengthPct::Px(7.0));
    let (styles, _, b) = style("div { flex-basis: content }");
    assert_eq!(
        styles.pool.rare_layout(b.rare_layout).flex_basis,
        LengthPctAuto::Content
    );
    let (styles, _, b) = style("div { flex-basis: calc-size(content, size) }");
    assert!(matches!(
        styles.pool.rare_layout(b.rare_layout).flex_basis,
        LengthPctAuto::CalcSize(_)
    ));
    let (_, _, b) = style("div { width: 10px; width: content }");
    assert_eq!(b.width, LengthPctAuto::Px(10.0));
    let (_, _, b) = style("div { width: 10px; width: calc-size(content, size) }");
    assert_eq!(b.width, LengthPctAuto::Px(10.0));
    let (_, _, b) = style("div { width: calc-size(stretch, size) }");
    assert!(matches!(b.width, LengthPctAuto::CalcSize(_)));
    let (_, _, b) = style("div { width: calc-size(100px, size + 10px) }");
    assert_eq!(b.width, LengthPctAuto::Px(110.0));
}

#[test]
fn calc_size_wpt_parsing_table() {
    let limits = crate::limits::StyleLimits::default();
    let valid = "width|calc-size(auto, size);min-width|calc-size(auto, size);height|calc-size(auto, size);min-height|calc-size(auto, size);width|calc-size(max-content, size);height|calc-size(max-content, size);max-width|calc-size(max-content, size);max-height|calc-size(max-content, size);min-width|calc-size(max-content, size);min-height|calc-size(max-content, size);block-size|calc-size(max-content, size);inline-size|calc-size(max-content, size);max-block-size|calc-size(max-content, size);max-inline-size|calc-size(max-content, size);min-block-size|calc-size(max-content, size);min-inline-size|calc-size(max-content, size);width|calc-size(fit-content, size);height|calc-size(min-content, size * 2);max-width|calc-size(max-content, size / 2);max-height|calc-size(fit-content, 30px + size / 2);width|calc-size(fit-content, 50% + size / 2);width|calc-size(any, 25em);width|calc-size(any, 40%);width|calc-size(any, 50px + 30%);width|calc-size(calc-size(any, 30px), size);width|calc-size(10px, sign(size) * size);width|calc-size(30px, 25em);width|calc-size(calc-size(any, 30px), 25em);width|calc-size(calc-size(2in, 30px), 25em);width|calc-size(calc-size(min-content, 30px), 25em);width|calc-size(calc-size(min-content, size), size);flex-basis|calc-size(any, 50px);flex-basis|calc-size(auto, size);flex-basis|calc-size(min-content, size);flex-basis|calc-size(max-content, size);flex-basis|calc-size(fit-content, size);flex-basis|calc-size(content, size);width|calc-size(0px, 0px)";
    let invalid = "max-height|calc-size(auto, size);max-width|calc-size(auto, size);height|calc-size(none, size);width|calc-size(none, size);min-height|calc-size(none, size);min-width|calc-size(none, size);max-height|calc-size(none, size);max-width|calc-size(none, size);max-inline-size|calc-size(auto, size);width|calc-size(any, size);width|calc-size(any, fit-content);width|calc-size(any, max-content);width|calc-size(any, min-content);width|size;width|sign(size);width|calc(50px * sign(size));width|calc-size(any, calc-size(10px, sign(size) * size));width|calc-size(any, calc-size(any, 10px));width|calc(calc-size(auto, size));width|calc(50px * sign(calc-size(auto, size)));width|calc(calc-size(auto, size) + calc-size(auto, size));width|calc(abs(calc-size(auto, size)));width|calc(100px * progress(calc-size(auto, size) from calc-size(auto, 0px) to calc-size(auto, size)));width|calc(100px * progress(calc-size(auto, size) from 0px to 100px));width|calc(100px * progress(50px from calc-size(auto, 0px) to calc-size(auto, size)));width|min(calc-size(auto, 0px), calc-size(auto, size));width|calc(min(calc-size(auto, 0px), calc-size(auto, size)));width|max(calc-size(auto, 0px), calc-size(auto, size));width|calc(max(calc-size(auto, 0px), calc-size(auto, size)));width|clamp(calc-size(auto, 0px), calc-size(auto, 30px), calc-size(auto, size));width|calc(clamp(calc-size(auto, 0px), calc-size(auto, 30px), calc-size(auto, size)));width|calc(cos(calc-size(auto, 0px)));width|calc(atan2(calc-size(auto, size), calc-size(auto, 50px)));width|calc(sqrt(calc-size(auto, 0px)));width|calc(hypot(calc-size(auto, size * 0.5), calc-size(auto, size)));width|calc(round(calc-size(auto, size * 0.5), calc-size(auto, size)));width|calc(round(calc-size(auto, size * 0.5)));width|calc(mod(calc-size(auto, size * 0.5), calc-size(auto, size)));width|calc(rem(calc-size(auto, size * 0.5), calc-size(auto, size)));height|calc(12% + calc-size(any, 31%));width|calc-size(30px);width|calc-size(min(30px, 2em));width|calc-size(any);width|calc-size(calc-size(any, 30px));width|calc-size(size);width|calc-size(fit-content);width|calc-size(calc-size(fit-content, size * 2));width|calc-size(calc-size(30px));width|calc-size(content, size);height|calc-size(content, size);max-width|calc-size(content, size);max-height|calc-size(content, size);min-width|calc-size(content, size);min-height|calc-size(content, size);width|calc-size(0, 0px);width|calc-size(0px, 0);width|calc-size(0, 0)";
    for (table, ok) in [(valid, true), (invalid, false)] {
        for entry in table.split(';') {
            let (prop, value) = entry.split_once('|').expect(entry);
            let id = crate::properties::lookup_property(prop).expect(prop);
            assert_eq!(longhand_accepts(id, value, &limits), ok, "{prop}: {value}");
        }
    }
}

#[test]
fn calc_size_serialization_round_trips() {
    for value in [
        "calc-size(auto, 10px - 20px)",
        "calc-size(auto, size - size * 3)",
        "calc-size(auto, 10px + min(size, 30px))",
    ] {
        let (styles, id, _) = style(&format!("div {{ width: {value} }}"));
        let text = styles
            .pool
            .serialize_property(id, "width")
            .expect("serialize");
        assert!(text.starts_with("calc-size(auto, "), "{value} -> {text}");
        let (styles, id, _) = style(&format!("div {{ width: {text} }}"));
        assert_eq!(
            styles.pool.serialize_property(id, "width").as_deref(),
            Some(text.as_str())
        );
    }
    let forms = "calc-size(min-content, size * 2)=calc-size(min-content, 2 * size);calc-size(max-content, size / 2)=calc-size(max-content, 0.5 * size);calc-size(fit-content, 30px + size / 2)=calc-size(fit-content, 30px + (0.5 * size));calc-size(fit-content, 50% + size / 2)=calc-size(fit-content, 50% + (0.5 * size))";
    for entry in forms.split(';') {
        let (value, expected) = entry.split_once('=').expect(entry);
        let (styles, id, _) = style(&format!("div {{ width: {value} }}"));
        assert_eq!(
            styles.pool.serialize_property(id, "width").as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn webkit_box_line_clamp_and_orient() {
    let flow =
        style("div { display:-webkit-box; -webkit-box-orient:vertical; -webkit-line-clamp:2 }").2;
    assert_eq!(flow.display, DisplayMode::FlowRoot);
    let inline = nested_style(
        "div { display:-webkit-inline-box; -webkit-box-orient:vertical; -webkit-line-clamp:2 }",
    )
    .2;
    assert_eq!(inline.display, DisplayMode::InlineBlock);
    for css in [
        "div { display:-webkit-box; -webkit-box-orient:vertical }",
        "div { display:-webkit-box; -webkit-line-clamp:2 }",
        "div { display:-webkit-box; -webkit-box-orient:vertical; -webkit-line-clamp:none }",
        "div { display:flex; -webkit-box-orient:vertical; -webkit-line-clamp:2 }",
    ] {
        assert_eq!(style(css).2.display, DisplayMode::Flex, "{css}");
    }
    let vertical =
        style("div { display:-webkit-box; -webkit-box-orient:vertical; flex-direction:row }");
    assert_eq!(
        vertical
            .0
            .pool
            .rare_layout(vertical.2.rare_layout)
            .flex_direction,
        FlexDirection::Column
    );
    let horizontal = style("div { display:-webkit-box; flex-direction:column }");
    assert_eq!(
        horizontal
            .0
            .pool
            .rare_layout(horizontal.2.rare_layout)
            .flex_direction,
        FlexDirection::Row
    );
    let clamped = style("div { display:-webkit-box; -webkit-box-orient:vertical; -webkit-line-clamp:2; flex-direction:column }");
    assert_eq!(
        clamped
            .0
            .pool
            .rare_layout(clamped.2.rare_layout)
            .flex_direction,
        FlexDirection::Column
    );
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = dom.create_element("div");
    dom.set_attr(parent, "style", "display:flex");
    dom.append_child(root, parent);
    let child = dom.create_element("div");
    dom.set_attr(
        child,
        "style",
        "display:-webkit-inline-box; -webkit-box-orient:vertical; -webkit-line-clamp:2",
    );
    dom.append_child(parent, child);
    let config = crate::limits::SandConfig::default();
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &config,
        &[],
    );
    let b = *styles.pool.get(styles.style_for(child.as_usize()));
    assert_eq!(b.display, DisplayMode::FlowRoot);
}

#[test]
fn white_space_and_text_wrap_longhands() {
    let cases = [
        (
            "div { white-space: pre-wrap; text-wrap: nowrap }",
            WhiteSpaceMode::Pre,
        ),
        (
            "div { text-wrap: nowrap; white-space: pre-wrap }",
            WhiteSpaceMode::PreWrap,
        ),
        (
            "div { white-space: pre; text-wrap: balance }",
            WhiteSpaceMode::PreWrap,
        ),
        ("div { text-wrap: nowrap }", WhiteSpaceMode::Nowrap),
        (
            "div { --x: pre-wrap; white-space: var(--x); text-wrap: nowrap }",
            WhiteSpaceMode::Pre,
        ),
        (
            "div { white-space: initial; text-wrap: nowrap }",
            WhiteSpaceMode::Nowrap,
        ),
    ];
    for (css, expected) in cases {
        assert_eq!(style(css).2.white_space, expected, "{css}");
    }
    let balanced = style("div { white-space: pre; text-wrap: balance }");
    assert_eq!(balanced.2.text_wrap, TextWrapStyle::Balance);
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = dom.create_element("div");
    dom.set_attr(parent, "style", "white-space: nowrap");
    dom.append_child(root, parent);
    let child = dom.create_element("div");
    dom.set_attr(child, "style", "text-wrap: wrap");
    dom.append_child(parent, child);
    let config = crate::limits::SandConfig::default();
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &config,
        &[],
    );
    let b = *styles.pool.get(styles.style_for(child.as_usize()));
    assert_eq!(b.white_space, WhiteSpaceMode::Normal);
    let (styles, id, _) = style("div { white-space: pre-wrap; text-wrap: balance }");
    assert_eq!(
        styles.pool.serialize_property(id, "white-space").as_deref(),
        Some("pre-wrap")
    );
    assert_eq!(
        styles.pool.serialize_property(id, "text-wrap").as_deref(),
        Some("balance")
    );
}

#[test]
fn color_properties_serialize_current_color() {
    let props = ["outline-color", "text-decoration-color", "border-top-color"];
    let (styles, id, _) = style("div { color: blue }");
    for prop in props {
        let value = styles.pool.serialize_property(id, prop);
        assert_eq!(value.as_deref(), Some("rgb(0, 0, 255)"), "{prop}");
    }
    let css = "div { color: blue; outline-color: red; \
                   border-top-color: red; text-decoration-color: red }";
    let (styles, id, _) = style(css);
    for prop in props {
        let value = styles.pool.serialize_property(id, prop);
        assert_eq!(value.as_deref(), Some("rgb(255, 0, 0)"), "{prop}");
    }
}

#[test]
fn color_scheme_drives_system_colors() {
    let ua = "button { color: ButtonText; background-color: ButtonFace; }";
    let config = crate::limits::SandConfig {
        ua_stylesheet: ua.to_owned(),
        ..Default::default()
    };
    let mut dom = TestDom::new();
    let root = dom.root();
    let dk = dom.create_element("div");
    dom.set_attr(dk, "id", "dk");
    dom.append_child(root, dk);
    let button = dom.create_element("button");
    dom.append_child(dk, button);
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &config,
        &["#dk { color-scheme: dark }"],
    );
    let b = *styles.pool.get(styles.style_for(button.as_usize()));
    let paint = styles.pool.paint(b.paint);
    assert_eq!(
        styles.pool.color_rgba8(paint.color),
        Rgba8::rgba(255, 255, 255, 255)
    );
    assert_eq!(
        styles.pool.color_rgba8(paint.background_color),
        Rgba8::rgba(107, 107, 107, 255)
    );
    let direct = dom.create_element("button");
    dom.set_attr(
        direct,
        "style",
        "color: ButtonText; background-color: ButtonFace; color-scheme: dark",
    );
    dom.append_child(root, direct);
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &config,
        &[],
    );
    let b = *styles.pool.get(styles.style_for(direct.as_usize()));
    assert_eq!(
        styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
        Rgba8::rgba(255, 255, 255, 255)
    );
    let media = DefaultMediaEnv {
        dark: true,
        ..Default::default()
    };
    let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[]);
    let b = *styles.pool.get(styles.style_for(button.as_usize()));
    assert_eq!(
        styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
        Rgba8::BLACK
    );
}

#[test]
fn place_content_keeps_overflow_safety() {
    let (styles, id, b) = style("div { place-content: space-evenly unsafe end; }");
    let rare = styles.pool.rare_layout(b.rare_layout);
    assert_eq!(rare.align_content, AlignValue::SpaceEvenly);
    assert_eq!(rare.justify_content, AlignValue::UnsafeEnd);
    assert_eq!(
        styles
            .pool
            .serialize_property(id, "justify-content")
            .as_deref(),
        Some("unsafe end")
    );
}

#[test]
fn logical_float_and_clear_follow_direction() {
    let css = "div { float: inline-start; clear: inline-end; }";
    let b = style(css).2;
    assert_eq!(
        (b.float, b.clear),
        (FloatSide::InlineStart, ClearSide::InlineEnd)
    );
    assert_eq!(b.float.resolved(b.direction), FloatSide::Left);
    assert_eq!(b.clear.resolved(b.direction), ClearSide::Right);
    let css = "div { direction: rtl; float: inline-end; clear: inline-start; }";
    let (styles, id, b) = style(css);
    assert_eq!(b.direction, Direction::Rtl);
    assert_eq!(
        (b.float, b.clear),
        (FloatSide::InlineEnd, ClearSide::InlineStart)
    );
    assert_eq!(b.float.resolved(b.direction), FloatSide::Left);
    assert_eq!(b.clear.resolved(b.direction), ClearSide::Right);
    assert_eq!(
        styles.pool.serialize_property(id, "clear").as_deref(),
        Some("inline-start")
    );
    assert_eq!(
        styles.pool.serialize_property(id, "float").as_deref(),
        Some("inline-end")
    );
    let css = "div { direction: rtl; float: left; }";
    assert_eq!(style(css).2.float, FloatSide::Left);
}

#[test]
fn var_shorthand_resolves_and_font_family_cache_matches() {
    let css = "div { --pad: 4px 8px; padding: var(--pad); }";
    let (_, _, b) = style(css);
    assert_eq!(
        b.padding,
        [
            LengthPct::Px(4.0),
            LengthPct::Px(8.0),
            LengthPct::Px(4.0),
            LengthPct::Px(8.0),
        ]
    );
    let mut dom = TestDom::new();
    let root = dom.root();
    let first = dom.create_element("div");
    dom.set_attr(first, "style", "font-family: Arial, sans-serif");
    dom.append_child(root, first);
    let second = dom.create_element("div");
    dom.set_attr(second, "style", "font-family: Arial, sans-serif");
    dom.append_child(root, second);
    let generic = dom.create_element("div");
    dom.set_attr(generic, "style", "font-family: monospace");
    dom.append_child(root, generic);
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &crate::limits::SandConfig::default(),
        &[],
    );
    let a = *styles.pool.get(styles.style_for(first.as_usize()));
    let b = *styles.pool.get(styles.style_for(second.as_usize()));
    let g = *styles.pool.get(styles.style_for(generic.as_usize()));
    assert_eq!(a.font_family, b.font_family);
    assert_ne!(a.font_family, FontFamilyId(0));
    assert_eq!(a.generic_family, GenericFamily::SansSerif);
    assert_eq!(
        styles.pool.font_families(a.font_family),
        ["Arial".to_owned(), "sans-serif".to_owned()].as_slice()
    );
    assert_eq!(g.font_family, FontFamilyId(0));
    assert_eq!(g.generic_family, GenericFamily::Monospace);
}

#[test]
fn font_family_cache_is_bounded() {
    let mut pool = StylePool::new();
    let mut cold = ColdApplyState::default();
    let mut state = ApplyState::new(StyleId::INITIAL, ParentFacts::PLAIN, &pool, &mut cold);
    for index in 0..40 {
        apply_font_family(&mut state, &format!("Font{index}"), &mut pool);
    }
    assert_eq!(state.cold.font_families.len(), FONT_FAMILY_CACHE_MAX);
    let last = pool.font_families(state.box_style.font_family);
    assert_eq!(last, ["Font39".to_owned()].as_slice());
}

#[test]
fn font_family_cache_keeps_system_font_lists() {
    let list = "AlibabaSans, -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, \
                    'Helvetica Neue', Arial, 'Noto Sans', sans-serif, 'Apple Color Emoji', \
                    'Segoe UI Emoji', 'Segoe UI Symbol', 'Noto Color Emoji'";
    let mut pool = StylePool::new();
    let mut cold = ColdApplyState::default();
    let mut state = ApplyState::new(StyleId::INITIAL, ParentFacts::PLAIN, &pool, &mut cold);
    assert!(apply_font_family(&mut state, list, &mut pool));
    assert!(state.cold.font_families.contains_key(list));
    let long = format!("{list}, {}", "x".repeat(FONT_FAMILY_KEY_MAX));
    assert!(apply_font_family(&mut state, &long, &mut pool));
    assert!(!state.cold.font_families.contains_key(long.as_str()));
}

#[test]
fn font_family_serializes_by_canonical_name_form() {
    let cases = [
        ("\"Times New Roman\"", "Times New Roman"),
        ("'Veronica'", "Veronica"),
        ("Twisty Tie", "Twisty Tie"),
        ("'34J'", "\"34J\""),
        ("'1'", "\"1\""),
        ("'21st Century'", "\"21st Century\""),
        ("'A  B'", "\"A  B\""),
        ("\" A\"", "\" A\""),
        ("\"A \"", "\"A \""),
        ("'Red/Black'", "\"Red/Black\""),
        ("\"inherit\"", "\"inherit\""),
        ("\"default\"", "\"default\""),
        ("\"initial\"", "\"initial\""),
        ("\"revert-rule\"", "\"revert-rule\""),
        ("\"serif\"", "\"serif\""),
        ("\"Serif\"", "\"Serif\""),
        ("\"system-ui\"", "\"system-ui\""),
        ("-apple-system", "-apple-system"),
        ("\"-apple-system\"", "-apple-system"),
        ("BlinkMacSystemFont", "BlinkMacSystemFont"),
        ("\"-1a\"", "\"-1a\""),
        ("'\\31 23'", "\"123\""),
        ("納豆嫌い", "納豆嫌い"),
        ("\"a\u{0}b\"", "a\u{FFFD}b"),
        ("serif", "serif"),
        (
            "\"New Century Schoolbook\", serif",
            "New Century Schoolbook, serif",
        ),
        ("'21st Century', fantasy", "\"21st Century\", fantasy"),
        ("\"inherit\", \"serif\"", "\"inherit\", \"serif\""),
        (
            "Twisty Tie, '34J', \"serif\", Veronica, sans-serif",
            "Twisty Tie, \"34J\", \"serif\", Veronica, sans-serif",
        ),
        (
            "Arial, sans-serif, \"Apple Color Emoji\"",
            "Arial, sans-serif, Apple Color Emoji",
        ),
        ("--foo", "\"--foo\""),
        ("emoji monospace", "emoji monospace"),
        ("monospace, monospace", "monospace, monospace"),
        ("\"serif\", serif", "\"serif\", serif"),
        ("'A\"B'", "\"A\\\"B\""),
    ];
    for (value, expected) in cases {
        let css = format!("div {{ font-family: {value} }}");
        let (styles, id, _) = style(&css);
        assert_eq!(
            styles.pool.serialize_property(id, "font-family").as_deref(),
            Some(expected),
            "{value}"
        );
    }
    let (styles, id, _) = style("div { font: 12px/1 Arial, sans-serif, Foo }");
    assert_eq!(
        styles.pool.serialize_property(id, "font-family").as_deref(),
        Some("Arial, sans-serif, Foo")
    );
}

#[test]
fn content_serializes_css_strings_with_double_quotes() {
    let cases = [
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
        ("counters(x, '.')", "counters(x, \".\")"),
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
        ("'a\\'b'", "\"a'b\""),
        ("\"plain\"", "\"plain\""),
        ("none", "normal"),
    ];
    for (value, expected) in cases {
        let css = format!("div {{ content: {value} }}");
        let (styles, _, boxed) = style(&css);
        let rare = styles.pool.rare_layout(boxed.rare_layout);
        assert_eq!(
            styles.pool.content(rare.content).to_css(),
            expected,
            "{value}"
        );
    }
}

#[test]
fn display_preserves_webkit_box_keyword() {
    let cases = [
        ("display: -webkit-box", "-webkit-box"),
        ("display: -webkit-inline-box", "-webkit-inline-box"),
        ("display: flex", "flex"),
        ("display: -webkit-flex", "flex"),
        ("display: -webkit-box; display: flex", "flex"),
        (
            "display: -webkit-box; -webkit-box-orient: vertical; -webkit-line-clamp: 2",
            "flow-root",
        ),
    ];
    for (decl, expected) in cases {
        let (styles, id, _) = nested_style(&format!("div {{ {decl} }}"));
        assert_eq!(
            styles.pool.serialize_property(id, "display").as_deref(),
            Some(expected),
            "{decl}"
        );
    }
}

fn indexed(arena: &mut String, property: PropertyId, value: &str) -> IndexedDecl {
    IndexedDecl {
        property,
        custom_id: 7,
        value: push_text(arena, value).expect("arena has room"),
        important: false,
        pending_shorthand: None,
        compiled: CompiledValue::Raw,
        border_image_reset: false,
    }
}

fn winner(src: u32, property: PropertyId) -> WinnerEntry {
    WinnerEntry {
        key: CascadeKey::new(Origin::Author, false, 0, 0, Specificity::ZERO, 0),
        compiled: CompiledValue::Raw,
        src,
        property,
        border_image_reset: false,
    }
}

#[test]
fn winner_entry_stays_compact_and_resolves_every_arena() {
    assert!(std::mem::size_of::<WinnerEntry>() <= 32);
    let (mut eager_arena, mut lazy_arena, mut inline_arena) =
        (String::new(), String::new(), String::new());
    let eager = [indexed(&mut eager_arena, PropertyId::Color, "red")];
    let lazy = [indexed(&mut lazy_arena, PropertyId::Width, "10px")];
    let inline = [indexed(&mut inline_arena, PropertyId::MarginTop, "1px")];
    let hints = [(PropertyId::Width, "50%".to_owned())];
    let sources = WinnerSources {
        eager: &eager,
        lazy: &lazy,
        hints: &hints,
        inline: &inline,
        eager_arena: &eager_arena,
        lazy_arena: &lazy_arena,
        inline_arena: &inline_arena,
        attrs: &NO_ATTRS,
        has_attr: false,
    };
    let cases = [
        (src_handle(SRC_EAGER, 0), PropertyId::Color, "red", 7),
        (src_handle(SRC_LAZY, 0), PropertyId::Width, "10px", 7),
        (src_handle(SRC_HINT, 0), PropertyId::Width, "50%", 0),
        (src_handle(SRC_INLINE, 0), PropertyId::MarginTop, "1px", 7),
    ];
    for (src, property, value, custom_id) in cases {
        let decl = sources
            .decl(winner(src, property))
            .expect("source resolves");
        assert_eq!(decl.property, property);
        assert_eq!(decl.value, value);
        assert_eq!(decl.custom_id, custom_id);
    }
    let out_of_range = [
        src_handle(SRC_EAGER, 1),
        src_handle(SRC_LAZY, 1),
        src_handle(SRC_HINT, 1),
        src_handle(SRC_INLINE, 1),
    ];
    for src in out_of_range {
        assert!(sources.decl(winner(src, PropertyId::Color)).is_none());
    }
    // A span the arena cannot cover resolves to no declaration, not wrong text.
    let short = WinnerSources {
        eager: &eager,
        lazy: &lazy,
        hints: &hints,
        inline: &inline,
        eager_arena: "",
        lazy_arena: "",
        inline_arena: "",
        attrs: &NO_ATTRS,
        has_attr: false,
    };
    for kind in [SRC_EAGER, SRC_LAZY, SRC_INLINE] {
        let entry = winner(src_handle(kind, 0), PropertyId::Color);
        assert!(short.decl(entry).is_none());
    }
}

#[test]
fn custom_values_stay_exact_across_elements_and_registries() {
    let css = "@property --tone { syntax: \"<color>\"; inherits: false; \
                   initial-value: #000000; } \
                   div { --accent: rebeccapurple; --ref: var(--accent); } \
                   .a { --source: #ff0000; --tone: var(--source); } \
                   .b { --source: #0000ff; --tone: var(--source); }";
    let mut dom = TestDom::new();
    let root = dom.root();
    let mut nodes = Vec::new();
    for index in 0..24 {
        let node = dom.create_element("div");
        if index % 3 == 0 {
            dom.set_attr(node, "style", "--accent: teal");
        }
        let class = if index % 2 == 0 { "a" } else { "b" };
        dom.set_attr(node, "class", class);
        dom.append_child(root, node);
        nodes.push(node);
    }
    let config = crate::limits::SandConfig::default();
    let media = DefaultMediaEnv::default();
    let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[css]);
    let accent = styles.pool.lookup_atom("--accent").expect("accent atom");
    let ref_atom = styles.pool.lookup_atom("--ref").expect("ref atom");
    let tone = styles.pool.lookup_atom("--tone").expect("tone atom");
    let plain = *styles.pool.get(styles.style_for(nodes[1].as_usize()));
    let shared = styles.pool.custom_prop_atom(plain.custom_props, accent);
    for (index, node) in nodes.iter().enumerate() {
        let boxed = *styles.pool.get(styles.style_for(node.as_usize()));
        let inline = index % 3 == 0;
        let text = if inline { "teal" } else { "rebeccapurple" };
        let atom = styles.pool.custom_prop_atom(boxed.custom_props, accent);
        let value = styles.pool.get_custom_prop(boxed.custom_props, accent);
        let reference = styles.pool.get_custom_prop(boxed.custom_props, ref_atom);
        let tone_value = styles.pool.get_custom_prop(boxed.custom_props, tone);
        let got = (atom == shared, value, reference);
        assert_eq!(got, (!inline, Some(text), Some(text)));
        let expected_tone = if index % 2 == 0 { "#ff0000" } else { "#0000ff" };
        assert_eq!(tone_value, Some(expected_tone));
    }
}

#[test]
fn var_missing_iacvt_and_custom_inheritance() {
    let (_, _, b) = style("div { width: 10px; width: 10px var(--missing) }");
    assert_eq!(b.width, LengthPctAuto::Auto);
    let (_, _, b) = style("div { width: 10px; width: var(--missing, 20px) }");
    assert_eq!(b.width, LengthPctAuto::Px(20.0));
    let (styles, _, b) = style("div { color: red; --x: 123px; color: var(--x) }");
    assert_eq!(
        styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
        Rgba8::BLACK
    );
    let (_, _, b) = style("div { --a: var(--missing); width: var(--a, 20px) }");
    assert_eq!(b.width, LengthPctAuto::Px(20.0));
    let (_, _, b) = style("div { --x: 30px; width: var(--x, 20px) }");
    assert_eq!(b.width, LengthPctAuto::Px(30.0));
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = dom.create_element("div");
    dom.set_attr(parent, "class", "p");
    dom.append_child(root, parent);
    let child = dom.create_element("div");
    dom.set_attr(child, "class", "c");
    dom.append_child(parent, child);
    let css = ".p { --a: 10px; --b: var(--a) } .c { --a: 20px; width: var(--b) }";
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &crate::limits::SandConfig::default(),
        &[css],
    );
    let b = *styles.pool.get(styles.style_for(child.as_usize()));
    assert_eq!(b.width, LengthPctAuto::Px(10.0));
}

#[test]
fn background_var_expansion_keeps_a_large_data_uri() {
    use crate::computed::bg_filters::BgImage;
    let data = format!("data:image/png;base64,{}", "A".repeat(100_000));
    let image = format!("url({data})");
    let shorthand = format!("div {{ --img: {image}; background: var(--img) no-repeat }}");
    let longhand = format!("div {{ --img: {image}; background-image: var(--img) }}");
    let url_of = |css: &str| {
        let (styles, _, b) = style(css);
        let effects = styles.pool.effects(styles.pool.paint(b.paint).effects);
        match effects.background_images.as_slice() {
            [BgImage::Url(url)] => url.clone(),
            _ => String::new(),
        }
    };
    assert_eq!(url_of(&longhand), data);
    assert_eq!(url_of(&shorthand), data);
    let images_with = |limits: StyleLimits, css: &str| {
        let mut dom = TestDom::new();
        let root = dom.root();
        let node = dom.create_element("div");
        dom.append_child(root, node);
        let config = crate::limits::SandConfig {
            limits,
            ..crate::limits::SandConfig::default()
        };
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &config,
            &[css],
        );
        let b = *styles.pool.get(styles.style_for(node.as_usize()));
        let effects = styles.pool.effects(styles.pool.paint(b.paint).effects);
        effects.background_images.len()
    };
    let small = StyleLimits {
        max_var_bytes: 64,
        ..StyleLimits::default()
    };
    // The expander path over budget makes the declaration invalid at computed time.
    assert_eq!(images_with(small, &shorthand), 0);
    assert_eq!(images_with(small, &longhand), 1);
    let doubling = "div { --b0: url(a); --b1: var(--b0), var(--b0); \
                        --b2: var(--b1), var(--b1); --b3: var(--b2), var(--b2); \
                        --b4: var(--b3), var(--b3); background-image: var(--b3), url(z) }";
    assert_eq!(images_with(small, doubling), 9);
    let over = doubling.replace("var(--b3), url(z)", "var(--b4), url(z)");
    assert_eq!(images_with(small, &over), 0);
}

#[test]
fn revert_important_and_layer_rollbacks_are_iterative() {
    let (styles, _, b) = style("div { color: red; color: revert !important }");
    assert_eq!(
        styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
        Rgba8::BLACK
    );
    let red = Rgba8::rgba(255, 0, 0, 255);
    let css = "@layer a { div { color: red } } @layer b { div { color: revert-layer } }";
    let (styles, _, b) = style(css);
    assert_eq!(
        styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
        red
    );
    let css = "@layer a { div { color: red } } @layer b { div { color: blue } }";
    let (styles, _, b) = style(css);
    assert_eq!(
        styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
        Rgba8::rgba(0, 0, 255, 255)
    );
    let css = "@layer a { div { color: red } } @layer b { div { color: 123bad } } \
                   @layer c { div { color: blue; color: revert-layer } }";
    let (styles, _, b) = style(css);
    assert_eq!(
        styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
        red
    );
    let css = "@layer a { div { --x: red } } @layer b { div { --x: revert-layer } } \
                   div { color: var(--x) }";
    let (styles, _, b) = style(css);
    assert_eq!(
        styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
        red
    );
    let mut deep = String::from("@layer l0 { div { color: red } }");
    for i in 1..300 {
        deep.push_str(&format!("@layer l{i} {{ div {{ color: revert-layer }} }}"));
    }
    let (styles, _, b) = style(&deep);
    assert_eq!(
        styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
        red
    );
}

#[test]
fn invalid_literals_are_rejected_and_calc_clamps() {
    let (_, _, b) = style("div { font-size: 20px; font-size: -50% }");
    assert_eq!(b.font_size, 20.0);
    let (_, _, b) = style("div { width: 10px; width: none }");
    assert_eq!(b.width, LengthPctAuto::Px(10.0));
    let (_, _, b) = style("div { width: 10px; width: max-content }");
    assert_eq!(b.width, LengthPctAuto::MaxContent);
    let (_, _, b) = style("div { padding-top: 7px; padding-top: -5px }");
    assert_eq!(b.padding[0], LengthPct::Px(7.0));
    let (_, _, b) = style("div { padding-top: calc(4px - 10px) }");
    assert_eq!(b.padding[0], LengthPct::Px(0.0));
    let (styles, _, b) = style("div { outline-offset: -2px }");
    assert_eq!(styles.pool.paint(b.paint).outline_offset, -2.0);
    let (styles, id, _) = style("div { outline-offset: inset }");
    assert_eq!(
        styles.pool.paint(styles.pool.get(id).paint).outline_offset,
        crate::computed::OUTLINE_OFFSET_INSET
    );
    assert_eq!(
        styles
            .pool
            .serialize_property(id, "outline-offset")
            .as_deref(),
        Some("inset")
    );
    let (styles, _, b) = style("div { outline-offset: 3px; outline-offset: 5% }");
    assert_eq!(styles.pool.paint(b.paint).outline_offset, 3.0);
    let (_, _, b) = style("div { margin-left: calc(0 - 10px) }");
    assert_eq!(b.margin[3], LengthPctAuto::Px(0.0));
    let (_, _, b) = style("div { margin-left: calc(0px - 10px) }");
    assert_eq!(b.margin[3], LengthPctAuto::Px(-10.0));
    let (styles, _, b) = style("div { column-width: 100px; column-width: none }");
    assert_eq!(
        styles.pool.rare_layout(b.rare_layout).column_width,
        Some(100.0)
    );
}

#[test]
fn color_calc_channels_use_the_element_sizes() {
    let calc = "rgb(calc(sign(1em - 20px) * 255) 0 0)";
    for (size, expected) in [(10u8, 0u8), (30, 255)] {
        let want = Rgba8::rgba(expected, 0, 0, 255);
        let css = format!("div {{ font-size: {size}px; background-color: {calc} }}");
        let (styles, _, b) = style(&css);
        let paint = styles.pool.paint(b.paint);
        assert_eq!(styles.pool.color_rgba8(paint.background_color), want);
        let css = format!("div {{ font-size: {size}px; box-shadow: 0 0 {calc} }}");
        let (styles, _, b) = style(&css);
        let paint = styles.pool.paint(b.paint);
        let shadows = &styles.pool.effects(paint.effects).box_shadows;
        assert_eq!(styles.pool.color_rgba8(shadows[0].color), want);
        let css = format!("div {{ font-size: {size}px; color: {calc} }}");
        let (styles, _, b) = style(&css);
        assert_eq!(
            styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
            want
        );
    }
    let (styles, _, b) = style("div { color: rgb(1 2 3) }");
    assert_eq!(
        styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
        Rgba8::rgba(1, 2, 3, 255)
    );
    for context in [
        "rgb(calc(sibling-index() * 10) 0 0)",
        "rgb(calc(1em * 0) 0 0)",
    ] {
        assert_eq!(
            compile_value(
                PropertyId::Color,
                context,
                &crate::limits::StyleLimits::default()
            ),
            CompiledValue::RawNoVar
        );
    }
}

#[test]
fn border_inherit_line_height_and_overflow_clip() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = dom.create_element("div");
    dom.set_attr(parent, "style", "border-top: 0px solid black");
    dom.append_child(root, parent);
    let child = dom.create_element("p");
    dom.set_attr(
        child,
        "style",
        "border-top-style: solid; border-top-width: inherit",
    );
    dom.append_child(parent, child);
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &crate::limits::SandConfig::default(),
        &[],
    );
    let b = *styles.pool.get(styles.style_for(child.as_usize()));
    assert_eq!(b.border_width[0], 0.0);
    let (styles, id, b) = style("div { width: 2lh; line-height: 40px }");
    assert_eq!(b.width, LengthPctAuto::Px(80.0));
    assert_eq!(b.line_height, LineHeightValue::Px(40.0));
    assert_eq!(
        styles.pool.inherit_from(id).line_height,
        LineHeightValue::Px(40.0)
    );
    let (styles, id, b) = style("div { line-height: 40px; width: 2lh }");
    assert_eq!(b.width, LengthPctAuto::Px(80.0));
    assert_eq!(b.line_height, LineHeightValue::Px(40.0));
    assert_eq!(
        styles.pool.inherit_from(id).line_height,
        LineHeightValue::Px(40.0)
    );
    let (_, _, b) = style("div { overflow-x: clip; overflow-y: visible }");
    assert_eq!(
        (b.overflow_x, b.overflow_y),
        (OverflowMode::Clip, OverflowMode::Visible)
    );
    let (_, _, b) = style("div { overflow-x: clip; overflow-y: auto }");
    assert_eq!(b.overflow_x, OverflowMode::Clip);
    let (_, _, b) = style("div { overflow-x: visible; overflow-y: auto }");
    assert_eq!(b.overflow_x, OverflowMode::Auto);
}

#[test]
fn custom_property_aliases_share_one_element_budget() {
    let base = "x".repeat(1_000);
    let mut css = format!("div {{ --base: {base};");
    for index in 0..66 {
        css.push_str(&format!("--p{index}: var(--base);"));
    }
    css.push('}');
    let (styles, id, _) = style(&css);
    for index in 0..66 {
        let name = format!("--p{index}");
        assert_eq!(
            custom_prop(&styles, id, &name).map(str::len),
            Some(1_000),
            "{name}"
        );
    }
}

#[test]
fn literal_custom_properties_are_not_limited_or_counted() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let mut nodes = Vec::new();
    for index in 0..1_000 {
        let value = format!("{}{index:04}", "x".repeat(4_996));
        let node = dom.create_element("div");
        dom.set_attr(node, "style", &format!("--lit: {value}"));
        dom.append_child(root, node);
        nodes.push(node);
    }
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &crate::limits::SandConfig::default(),
        &[],
    );
    let Some(atom) = styles.pool.lookup_atom("--lit") else {
        panic!("atom");
    };
    for node in nodes {
        let id = styles.style_for(node.as_usize());
        let custom = styles.pool.get(id).custom_props;
        assert_eq!(
            styles.pool.get_custom_prop(custom, atom).map(str::len),
            Some(5_000)
        );
    }
}

#[test]
fn custom_property_doubling_stops_at_the_value_limit() {
    let base = "x".repeat(100);
    let mut css = format!("div {{ --p0: {base};");
    for index in 1..=18 {
        css.push_str(&format!(
            "--p{index}: var(--p{}) var(--p{});",
            index - 1,
            index - 1
        ));
    }
    css.push('}');
    let (styles, id, _) = style(&css);
    let length = |name: &str| custom_prop(&styles, id, name).map(str::len);
    assert_eq!(length("--p14"), Some(1_654_783));
    assert_eq!(length("--p15"), None);
    assert_eq!(length("--p18"), None);
}

#[test]
fn three_member_cycle_marks_late_member_and_self_reference() {
    let css = "div { --a: var(--b) var(--c); --b: var(--a); --c: var(--b); \
                   width: var(--a, 11px); height: var(--b, 22px); \
                   margin-left: var(--c, 33px) }";
    let (styles, id, boxed) = style(css);
    assert_eq!(boxed.width, LengthPctAuto::Px(11.0));
    assert_eq!(boxed.height, LengthPctAuto::Px(22.0));
    assert_eq!(boxed.margin[3], LengthPctAuto::Px(33.0));
    for name in ["--a", "--b", "--c"] {
        assert!(custom_prop(&styles, id, name).is_none(), "{name}");
    }
    let (styles, id, boxed) = style("div { --self: var(--self, 10px); width: var(--self, 20px) }");
    assert_eq!(boxed.width, LengthPctAuto::Px(20.0));
    assert!(custom_prop(&styles, id, "--self").is_none());
}

#[test]
fn unused_var_fallback_cycle_is_ignored() {
    let css = "div { --a: var(--b, var(--a)); --b: 1px; width: var(--a, 5px); \
                   --c: var(--missing, var(--c)); height: var(--c, 7px) }";
    let (styles, id, boxed) = style(css);
    assert_eq!(custom_prop(&styles, id, "--a"), Some("1px"));
    assert_eq!(boxed.width, LengthPctAuto::Px(1.0));
    assert_eq!(custom_prop(&styles, id, "--c"), None);
    assert_eq!(boxed.height, LengthPctAuto::Px(7.0));
}

#[test]
fn long_unused_fallback_chain_resolves_in_one_pass() {
    let mut css = String::from("div {");
    for index in 0..2000 {
        css.push_str(&format!(
            "--g{index}: var(--g{}, var(--g{index})); ",
            index + 1
        ));
    }
    css.push_str("--g2000: 1px; }");
    let (styles, id, _) = style(&css);
    assert_eq!(custom_prop(&styles, id, "--g0"), Some("1px"));
}

#[test]
fn fallback_cycle_with_cyclic_guard_stays_cyclic() {
    let css = "div { --a: var(--b, var(--a)); --b: var(--b); width: var(--a, 5px) }";
    let (styles, id, boxed) = style(css);
    assert!(custom_prop(&styles, id, "--a").is_none());
    assert_eq!(boxed.width, LengthPctAuto::Px(5.0));
}

#[test]
fn one_value_with_many_var_references_resolves() {
    let mut css = String::from("div {");
    for index in 0..10_000 {
        css.push_str(&format!("--p{index}: x;"));
    }
    css.push_str("--all:");
    for index in 0..10_000 {
        if index > 0 {
            css.push(' ');
        }
        css.push_str(&format!("var(--p{index})"));
    }
    css.push_str(";}");
    let (styles, id, _) = style(&css);
    assert_eq!(
        custom_prop(&styles, id, "--all").map(str::len),
        Some(19_999)
    );
}

#[test]
fn many_custom_names_resolve_without_quadratic_scan() {
    let mut css = String::from("div { --p0: 7px; ");
    for i in 1..20 {
        css.push_str(&format!("--p{i}: var(--p{}); ", i - 1));
    }
    css.push_str("--p0: 9px; width: var(--p19); }");
    let (_, _, b) = style(&css);
    assert_eq!(b.width, LengthPctAuto::Px(9.0));
    let (_, _, b) = style("div { --p0: 7px; width: var(--p0) }");
    assert_eq!(b.width, LengthPctAuto::Px(7.0));
}

#[test]
fn many_revert_ceilings_use_map_without_quadratic_scan() {
    let props = [
        ("color", "red"),
        ("width", "10px"),
        ("height", "20px"),
        ("padding-top", "1px"),
        ("padding-right", "2px"),
        ("padding-bottom", "3px"),
        ("padding-left", "4px"),
        ("margin-top", "5px"),
        ("margin-right", "6px"),
        ("margin-bottom", "7px"),
        ("margin-left", "8px"),
        ("min-width", "9px"),
        ("min-height", "10px"),
        ("max-width", "11px"),
        ("max-height", "12px"),
        ("z-index", "13"),
        ("order", "14"),
        ("opacity", "0.5"),
        ("column-width", "15px"),
        ("flex-grow", "2"),
    ];
    let mut a = String::from("@layer a { div { ");
    let mut b = String::from("@layer b { div { ");
    for (prop, value) in props {
        a.push_str(&format!("{prop}: {value}; "));
        b.push_str(&format!("{prop}: revert-layer; "));
    }
    a.push_str("} }");
    b.push_str("} }");
    let (styles, _, boxed) = style(&format!("{a} {b}"));
    assert_eq!(
        styles
            .pool
            .color_rgba8(styles.pool.paint(boxed.paint).color),
        Rgba8::rgba(255, 0, 0, 255)
    );
    assert_eq!(boxed.width, LengthPctAuto::Px(10.0));
    assert_eq!(boxed.height, LengthPctAuto::Px(20.0));
    let rare = styles.pool.rare_layout(boxed.rare_layout);
    assert_eq!(
        boxed.padding,
        [
            LengthPct::Px(1.0),
            LengthPct::Px(2.0),
            LengthPct::Px(3.0),
            LengthPct::Px(4.0),
        ]
    );
    assert_eq!((rare.z_index, rare.order), (Some(13), 14));
    let mut a = String::from("@layer a { div { ");
    let mut b = String::from("@layer b { div { ");
    for i in 0..20 {
        a.push_str(&format!("--q{i}: 1px; "));
        b.push_str(&format!("--q{i}: revert-layer; "));
    }
    a.push_str("} }");
    b.push_str("} }");
    let css = format!("{a} {b} div {{ width: var(--q19) }}");
    let (_, _, boxed) = style(&css);
    assert_eq!(boxed.width, LengthPctAuto::Px(1.0));
}

#[test]
fn compiled_and_raw_none_values_match() {
    let css = "div { --c: none; clip-path: circle(50%); clip-path: var(--c) }";
    let (styles, _, b) = style(css);
    let paint = styles.pool.paint(b.paint);
    assert!(styles.pool.effects(paint.effects).clip_path.is_none());
    let css = "div { --b: none; background-image: linear-gradient(red, blue); \
                   background-image: var(--b) }";
    let (styles, _, b) = style(css);
    let paint = styles.pool.paint(b.paint);
    assert!(styles
        .pool
        .effects(paint.effects)
        .background_images
        .is_empty());
    let mut dom = TestDom::new();
    let root = dom.root();
    let node = dom.create_element("div");
    dom.set_attr(
        node,
        "style",
        "color-scheme: dark; color: color-mix(in srgb, light-dark(white, black) 50%, red)",
    );
    dom.append_child(root, node);
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &crate::limits::SandConfig::default(),
        &[],
    );
    let b = *styles.pool.get(styles.style_for(node.as_usize()));
    assert_eq!(
        styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
        Rgba8::rgba(128, 0, 0, 255)
    );
}

#[test]
fn longhand_accepts_uses_the_real_parsers() {
    let limits = StyleLimits::default();
    assert!(longhand_accepts(PropertyId::Width, "inherit", &limits));
    assert!(longhand_accepts(PropertyId::Width, "var(--w)", &limits));
    assert!(longhand_accepts(
        PropertyId::Width,
        "calc(10px + 5%)",
        &limits
    ));
    assert!(!longhand_accepts(PropertyId::Width, "10nope", &limits));
    assert!(longhand_accepts(
        PropertyId::FontStyle,
        "oblique 10deg",
        &limits
    ));
    assert!(!longhand_accepts(
        PropertyId::FontStyle,
        "oblique 100deg",
        &limits
    ));
    assert!(longhand_accepts(
        PropertyId::JustifyItems,
        "legacy left",
        &limits
    ));
    assert!(!longhand_accepts(PropertyId::JustifyItems, "auto", &limits));
    assert!(longhand_accepts(
        PropertyId::FlexWrap,
        "wrap balance",
        &limits
    ));
    assert!(longhand_accepts(PropertyId::RowGap, "normal", &limits));
    assert!(longhand_accepts(PropertyId::OutlineStyle, "auto", &limits));
    assert!(!longhand_accepts(PropertyId::MaxWidth, "auto", &limits));
    assert!(longhand_accepts(PropertyId::MaxWidth, "none", &limits));
    assert!(!longhand_accepts(
        PropertyId::MaxInlineSize,
        "auto",
        &limits
    ));
    assert!(longhand_accepts(PropertyId::MinWidth, "auto", &limits));
    assert!(!longhand_accepts(
        PropertyId::TextAlign,
        "match-parent",
        &limits
    ));
    assert!(!longhand_accepts(
        PropertyId::TextAlign,
        "justify-all",
        &limits
    ));
    assert!(longhand_accepts(
        PropertyId::TextAlign,
        "-webkit-match-parent",
        &limits
    ));
    assert!(!longhand_accepts(
        PropertyId::TextAlignLast,
        "match-parent",
        &limits
    ));
    assert!(longhand_accepts(
        PropertyId::TabSize,
        "calc(10px + 0.5em)",
        &limits
    ));
}

#[test]
fn longhand_accepts_early_properties_and_survives_scratch_resets() {
    let limits = StyleLimits::default();
    let cases = [
        (PropertyId::FontSize, "calc(1px + 5%)", true),
        (PropertyId::FontSize, "-1px", false),
        (PropertyId::ColorScheme, "only light", true),
        (PropertyId::ColorScheme, "only only", false),
        (PropertyId::FontFamily, "\"Foo\", serif", true),
        (PropertyId::FontFamily, "serif,", false),
    ];
    for _ in 0..=ACCEPT_SCRATCH_USES {
        for (prop, value, expected) in cases {
            assert_eq!(longhand_accepts(prop, value, &limits), expected, "{value}");
        }
    }
}

#[test]
fn longhand_accepts_repeated_raw_calls_stay_isolated() {
    let limits = StyleLimits::default();
    let cases = [
        (PropertyId::Width, "calc(10px + 5%)", true),
        (PropertyId::Width, "10nope", false),
        (PropertyId::ColumnWidth, "min-content", false),
        (PropertyId::ColumnWidth, "12px", true),
    ];
    for _ in 0..3 {
        for (prop, value, expected) in cases {
            assert_eq!(longhand_accepts(prop, value, &limits), expected);
        }
    }
}

#[test]
fn all_attr_shorthand_reads_the_attribute_once_per_element() {
    use std::cell::Cell;
    struct CountingAttrs(Cell<usize>);
    impl ElementAttrs for CountingAttrs {
        fn get(&self, name: &str) -> Option<&str> {
            if name != "data-x" {
                return None;
            }
            self.0.set(self.0.get() + 1);
            Some("unset")
        }
    }
    let attrs = CountingAttrs(Cell::new(0));
    let sources = WinnerSources {
        eager: &[],
        lazy: &[],
        hints: &[],
        inline: &[],
        eager_arena: "",
        lazy_arena: "",
        inline_arena: "",
        attrs: &attrs,
        has_attr: true,
    };
    let limits = StyleLimits::default();
    let mut pool = StylePool::new();
    let mut cold = ColdApplyState::default();
    let state = ApplyState::new(StyleId::INITIAL, ParentFacts::PLAIN, &pool, &mut cold);
    let decl = WinnerDecl {
        key: CascadeKey::new(Origin::Author, false, 0, 0, Specificity::ZERO, 0),
        property: PropertyId::Color,
        custom_id: 0,
        value: "attr(data-x type(*))",
        pending_shorthand: Some(ShorthandId::All),
        compiled: CompiledValue::Raw,
        has_substitution: true,
    };
    let mut scratch = ApplyScratch {
        cache: None,
        expansions: Vec::new(),
        buf: String::new(),
    };
    for _ in 0..2 {
        let value = resolve_winner_value(&decl, &state, &limits, &mut pool, &mut scratch, &sources);
        assert_eq!(value.as_deref(), Some("unset"));
    }
    assert_eq!(attrs.0.get(), 1);
}

#[test]
fn accept_scratch_is_dropped_after_a_long_value() {
    ACCEPT_SCRATCH.with(|cell| *cell.borrow_mut() = None);
    let list = vec!["a".repeat(40); 1_000].join(",");
    let limits = StyleLimits::default();
    assert!(longhand_accepts(PropertyId::FontFamily, &list, &limits));
    let kept = ACCEPT_SCRATCH.with(|cell| cell.borrow().is_some());
    assert!(!kept, "scratch retained after a long value");
}

#[test]
fn sort_winners_is_stable_for_small_and_large_slices() {
    for len in [2usize, 24, 25, 40] {
        let mut winners: Vec<WinnerEntry> = (0..len as u32)
            .map(|i| WinnerEntry {
                key: CascadeKey::new(Origin::Author, false, 0, 0, Specificity::ZERO, i % 3),
                compiled: CompiledValue::Raw,
                src: i,
                property: PropertyId::Color,
                border_image_reset: false,
            })
            .collect();
        sort_winners(&mut winners);
        assert_eq!(winners.len(), len);
        for pair in winners.windows(2) {
            assert!(pair[0].key <= pair[1].key);
            if pair[0].key == pair[1].key {
                assert!(pair[0].src < pair[1].src);
            }
        }
    }
}

fn resolve_chain(parts: &[&str]) -> (DocumentStyles, StyleId) {
    let mut dom = TestDom::new();
    let mut parent = dom.root();
    for css in parts {
        let node = dom.create_element("div");
        if !css.is_empty() {
            dom.set_attr(node, "style", css);
        }
        dom.append_child(parent, node);
        parent = node;
    }
    let config = crate::limits::SandConfig::default();
    let media = DefaultMediaEnv::default();
    let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[]);
    let id = styles.style_for(parent.as_usize());
    (styles, id)
}

fn serialized(styles: &DocumentStyles, id: StyleId, prop: &str) -> String {
    styles.pool.serialize_property(id, prop).unwrap_or_default()
}

#[test]
fn zoom_scales_absolute_lengths() {
    let (styles, id) =
        resolve_chain(&["zoom:2;width:100px;padding:10px 20px;border:2px solid;font-size:10px"]);
    let b = *styles.pool.get(id);
    assert_eq!(styles.pool.effective_zoom(id), 2.0);
    assert_eq!(b.width, LengthPctAuto::Px(200.0));
    assert_eq!(
        b.padding,
        [
            LengthPct::Px(20.0),
            LengthPct::Px(40.0),
            LengthPct::Px(20.0),
            LengthPct::Px(40.0)
        ]
    );
    assert_eq!(b.border_width, [4.0; 4]);
    assert_eq!(b.font_size, 20.0);
    let cases = [
        ("width", "100px"),
        ("padding-top", "10px"),
        ("padding-left", "20px"),
        ("border-top-width", "2px"),
        ("font-size", "10px"),
        ("zoom", "2"),
    ];
    for (prop, expected) in cases {
        assert_eq!(serialized(&styles, id, prop), expected, "{prop}");
    }
}

#[test]
fn nested_zoom_multiplies() {
    let (styles, id) = resolve_chain(&["zoom:2;width:10px", "zoom:1.5;width:10px;font-size:10px"]);
    let b = *styles.pool.get(id);
    assert_eq!(styles.pool.effective_zoom(id), 3.0);
    assert_eq!(b.width, LengthPctAuto::Px(30.0));
    assert_eq!(b.font_size, 30.0);
    assert_eq!(serialized(&styles, id, "width"), "10px");
    assert_eq!(serialized(&styles, id, "font-size"), "10px");
}

#[test]
fn zoom_identity_values() {
    for css in ["zoom:0", "zoom:normal", "zoom:100%", "zoom:1"] {
        let (styles, id) = resolve_chain(&[&format!("{css};width:10px")]);
        let b = *styles.pool.get(id);
        assert_eq!(styles.pool.effective_zoom(id), 1.0, "{css}");
        assert_eq!(b.flags & FLAG_ZOOMED, 0, "{css}");
        assert_eq!(b.width, LengthPctAuto::Px(10.0), "{css}");
        assert_eq!(serialized(&styles, id, "width"), "10px", "{css}");
        assert_eq!(serialized(&styles, id, "zoom"), "1", "{css}");
    }
}

#[test]
fn zoom_applies_to_length_units() {
    let cases: &[(&str, f32, &str)] = &[
        ("font-size:10px;width:1em", 20.0, "10px"),
        ("width:1rem", 32.0, "16px"),
        ("width:10vw", 256.0, "128px"),
        ("font-size:10px;width:calc(10px + 1em)", 40.0, "20px"),
    ];
    for &(css, expected, out) in cases {
        let (styles, id) = resolve_chain(&[&format!("zoom:2;{css}")]);
        let b = *styles.pool.get(id);
        assert_eq!(b.width, LengthPctAuto::Px(expected), "{css}");
        assert_eq!(serialized(&styles, id, "width"), out, "{css}");
    }
}

#[test]
fn zoom_keeps_container_units_unscaled() {
    let mut dom = TestDom::new();
    let parent = dom.create_element("div");
    dom.set_attr(parent, "style", "container-type: inline-size");
    dom.append_child(dom.root(), parent);
    dom.set_container_size(parent, (400.0, 0.0));
    let child = dom.create_element("div");
    dom.set_attr(child, "style", "zoom:2;width:10cqw");
    dom.append_child(parent, child);
    let config = crate::limits::SandConfig::default();
    let media = DefaultMediaEnv::default();
    let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[]);
    let id = styles.style_for(child.as_usize());
    assert_eq!(styles.pool.get(id).width, LengthPctAuto::Px(80.0));
    assert_eq!(serialized(&styles, id, "width"), "40px");
}

#[test]
fn zoom_rescales_inherited_lengths() {
    let rows: &[(&str, &str, &str, &str, &str)] = &[
        (
            "font-size",
            "font-size:10px",
            "font-size:20px",
            "10px",
            "20px",
        ),
        (
            "line-height",
            "line-height:10px",
            "line-height:20px",
            "10px",
            "20px",
        ),
        (
            "letter-spacing",
            "letter-spacing:10px",
            "letter-spacing:20px",
            "10px",
            "20px",
        ),
        (
            "word-spacing",
            "word-spacing:10px",
            "word-spacing:20px",
            "10px",
            "20px",
        ),
        (
            "text-indent",
            "text-indent:10px",
            "text-indent:20px",
            "10px",
            "20px",
        ),
        ("tab-size", "tab-size:10px", "tab-size:20px", "10px", "20px"),
        (
            "border-spacing",
            "border-spacing:10px",
            "border-spacing:20px",
            "10px",
            "20px",
        ),
        (
            "text-shadow",
            "text-shadow:10px 0 0 red",
            "text-shadow:20px 0 0 red",
            "rgb(255, 0, 0) 10px 0px 0px",
            "rgb(255, 0, 0) 20px 0px 0px",
        ),
        (
            "stroke-width",
            "stroke-width:10px",
            "stroke-width:20px",
            "10px",
            "20px",
        ),
        (
            "stroke-dashoffset",
            "stroke-dashoffset:10px",
            "stroke-dashoffset:20px",
            "10px",
            "20px",
        ),
        (
            "stroke-dasharray",
            "stroke-dasharray:10px 20px",
            "stroke-dasharray:20px 40px",
            "10px, 20px",
            "20px, 40px",
        ),
        (
            "text-underline-offset",
            "text-underline-offset:10px",
            "text-underline-offset:20px",
            "10px",
            "20px",
        ),
    ];
    for &(prop, parent, declared, inherited_out, declared_out) in rows {
        let parent_css = format!("zoom:2;{parent}");
        let (styles, id) = resolve_chain(&[&parent_css, "zoom:1.5"]);
        assert_eq!(serialized(&styles, id, prop), inherited_out, "{prop}");
        let child_css = format!("zoom:1.5;{declared}");
        let (styles, id) = resolve_chain(&[&parent_css, &child_css]);
        assert_eq!(serialized(&styles, id, prop), declared_out, "{prop}");
    }
}

#[test]
fn zoom_rescales_explicit_inherited_lengths() {
    let inherited = [
        ("font-size", "font-size:10px", "10px"),
        ("line-height", "line-height:10px", "10px"),
        ("letter-spacing", "letter-spacing:10px", "10px"),
        ("word-spacing", "word-spacing:10px", "10px"),
        ("text-indent", "text-indent:10px", "10px"),
        ("border-spacing", "border-spacing:10px", "10px"),
        ("tab-size", "tab-size:10px", "10px"),
        (
            "text-shadow",
            "text-shadow:10px 0 0 red",
            "rgb(255, 0, 0) 10px 0px 0px",
        ),
        ("stroke-width", "stroke-width:10px", "10px"),
        ("stroke-dashoffset", "stroke-dashoffset:10px", "10px"),
        (
            "stroke-dasharray",
            "stroke-dasharray:10px 20px",
            "10px, 20px",
        ),
        (
            "text-underline-offset",
            "text-underline-offset:10px",
            "10px",
        ),
    ];
    for (prop, decl, expected) in inherited {
        let parent = format!("zoom:2;{decl}");
        for keyword in ["inherit", "unset"] {
            let child = format!("zoom:1.5;{prop}:{keyword}");
            let (styles, id) = resolve_chain(&[&parent, &child]);
            assert_eq!(serialized(&styles, id, prop), expected, "{prop}: {keyword}");
        }
    }
    let reset = [
        ("width", "width:100px", "100px"),
        ("height", "height:100px", "100px"),
        ("margin-top", "margin-top:10px", "10px"),
        ("padding-left", "padding-left:10px", "10px"),
        (
            "border-top-left-radius",
            "border-top-left-radius:10px",
            "10px",
        ),
        ("left", "left:10px", "10px"),
        ("min-width", "min-width:10px", "10px"),
        ("max-width", "max-width:10px", "10px"),
        ("flex-basis", "flex-basis:10px", "10px"),
        ("row-gap", "row-gap:10px", "10px"),
        ("column-width", "column-width:10px", "10px"),
        ("transform", "transform:translate(10px)", "translate(10px)"),
        ("filter", "filter:blur(10px)", "blur(10px)"),
        (
            "grid-template-columns",
            "grid-template-columns:10px 1fr",
            "10px 1fr",
        ),
    ];
    for (prop, decl, expected) in reset {
        let parent = format!("zoom:2;{decl}");
        let child = format!("zoom:1.5;{prop}:inherit");
        let (styles, id) = resolve_chain(&[&parent, &child]);
        assert_eq!(serialized(&styles, id, prop), expected, "{prop}: inherit");
    }
    let (styles, id) = resolve_chain(&[
        "zoom:2;border-top:1px solid",
        "zoom:1.5;border-top-style:solid;border-top-width:inherit",
    ]);
    assert_eq!(serialized(&styles, id, "border-top-width"), "1px");
    let (styles, id) = resolve_chain(&["zoom:2;width:100px", "zoom:1.5;width:inherit"]);
    assert_eq!(styles.pool.get(id).width, LengthPctAuto::Px(300.0));
    let (styles, id) = resolve_chain(&["zoom:2;margin-top:10px", "zoom:1.5;margin-top:inherit"]);
    assert_eq!(styles.pool.get(id).margin[0], LengthPctAuto::Px(30.0));
}

#[test]
fn zoom_rescales_inherited_ext_lengths_shapes_and_images() {
    let cases: &[(&str, &str, &str)] = &[
        ("column-rule-width", "column-rule-width:5px", "5px"),
        ("column-height", "column-height:150px", "150px"),
        ("border-image-outset", "border-image-outset:5px", "5px"),
        (
            "shape-outside",
            "shape-outside:circle(10px at 20px 30px)",
            "circle(10px at 20px 30px)",
        ),
        (
            "offset-path",
            "offset-path:circle(10px at 20px 30px)",
            "circle(10px at 20px 30px)",
        ),
        (
            "mask-image",
            "mask-image:linear-gradient(black 10px, white 20px)",
            "linear-gradient(rgb(0, 0, 0) 10px, rgb(255, 255, 255) 20px)",
        ),
    ];
    for &(prop, decl, expected) in cases {
        let parent = format!("zoom:2;{decl}");
        let child = format!("zoom:1.5;{prop}:inherit");
        let (styles, id) = resolve_chain(&[&parent, &child]);
        assert_eq!(serialized(&styles, id, prop), expected, "{prop}: inherit");
    }
    let (styles, id) = resolve_chain(&[
        "zoom:2;column-rule-width:5px",
        "zoom:1.5;column-rule-width:inherit",
    ]);
    let b = *styles.pool.get(id);
    assert_eq!(
        styles.pool.ext_value(b.ext, PropertyId::ColumnRuleWidth),
        Some(&ext::ExtValue::Px(15.0))
    );
    let (styles, id) = resolve_chain(&["zoom:2;border-top-width:thin;border-top-style:solid"]);
    assert_eq!(styles.pool.get(id).border_width[0], 2.0);
    assert_eq!(serialized(&styles, id, "border-top-width"), "1px");
    let (styles, id) = resolve_chain(&["flex-basis:50px", "zoom:2;flex-basis:inherit"]);
    let b = *styles.pool.get(id);
    assert_eq!(
        styles.pool.rare_layout(b.rare_layout).flex_basis,
        LengthPctAuto::Px(100.0)
    );
    assert_eq!(serialized(&styles, id, "flex-basis"), "50px");
    let (styles, id) = resolve_chain(&["flex-basis:50px", "flex-basis:inherit"]);
    assert_eq!(serialized(&styles, id, "flex-basis"), "50px");
}

#[test]
fn zoomed_siblings_do_not_share_cached_styles() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let parents = [("zoom:2", 20.0), ("zoom:3", 30.0)];
    let mut children = Vec::new();
    for (css, _) in parents {
        let parent = dom.create_element("div");
        dom.set_attr(parent, "style", css);
        dom.append_child(root, parent);
        let child = dom.create_element("div");
        dom.set_attr(child, "class", "c");
        dom.append_child(parent, child);
        children.push(child);
    }
    let config = crate::limits::SandConfig::default();
    let media = DefaultMediaEnv::default();
    let sheet = ".c { width: 10px; font-size: 10px; }";
    let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[sheet]);
    let ids: Vec<StyleId> = children
        .iter()
        .map(|child| styles.style_for(child.as_usize()))
        .collect();
    assert_ne!(ids[0], ids[1]);
    for (index, &(_, expected)) in parents.iter().enumerate() {
        let id = ids[index];
        let b = *styles.pool.get(id);
        assert_eq!(b.width, LengthPctAuto::Px(expected));
        assert_eq!(b.font_size, expected);
        assert_eq!(serialized(&styles, id, "width"), "10px");
    }
}

#[test]
fn zoom_scales_keyword_font_size_and_floor() {
    let (styles, id) = resolve_chain(&["zoom:2;font-size:medium"]);
    let b = *styles.pool.get(id);
    assert_eq!(b.font_size, 32.0);
    assert_eq!(b.used_font_size(2.0), 32.0);
    assert_eq!(serialized(&styles, id, "font-size"), "16px");
    let (styles, id) = resolve_chain(&["font-size:x-small", "zoom:2;font-size:10%"]);
    let b = *styles.pool.get(id);
    assert!((b.font_size - 2.0).abs() < 1e-4, "{}", b.font_size);
    assert_eq!(b.used_font_size(2.0), 18.0);
    assert_eq!(serialized(&styles, id, "font-size"), "9px");
}

#[test]
fn zoom_keeps_initial_lengths_unscaled() {
    let cases: &[(&[&str], &str, &str)] = &[
        (&["zoom:2"], "stroke-width", "1px"),
        (&["zoom:2;stroke-width:initial"], "stroke-width", "1px"),
        (&["stroke-width:5px", "zoom:2"], "stroke-width", "5px"),
        (&["zoom:2;stroke-width:5px"], "stroke-width", "5px"),
        (&["zoom:2;border-style:solid"], "border-top-width", "3px"),
        (&["zoom:2;border:medium solid"], "border-top-width", "3px"),
        (&["zoom:2;outline-style:solid"], "outline-width", "3px"),
        (&["zoom:2", "zoom:2"], "stroke-width", "1px"),
        (&["stroke-width:5px"], "stroke-width", "5px"),
        (&["border-style:solid"], "border-top-width", "3px"),
        (&["outline-style:solid"], "outline-width", "3px"),
    ];
    for &(chain, prop, expected) in cases {
        let (styles, id) = resolve_chain(chain);
        assert_eq!(serialized(&styles, id, prop), expected, "{chain:?} {prop}");
    }
}

#[test]
fn zoom_scales_used_keyword_widths_and_inherited_gaps() {
    for (value, computed, used) in [
        ("initial", "3px", 6.0),
        ("thin", "1px", 2.0),
        ("medium", "3px", 6.0),
        ("thick", "5px", 10.0),
    ] {
        let css = format!(
            "zoom:2;border-style:solid;border-top-width:{value};\
                 outline-style:solid;outline-width:{value}"
        );
        let (styles, id) = resolve_chain(&[&css]);
        assert_eq!(serialized(&styles, id, "border-top-width"), computed);
        assert_eq!(serialized(&styles, id, "outline-width"), computed);
        let style = styles.pool.get(id);
        assert_eq!(style.border_width[0], used, "border {value}");
        let paint = styles.pool.paint(style.paint);
        assert_eq!(paint.outline_width, used, "outline {value}");
    }
    let (styles, id) = resolve_chain(&[
        "flex-basis:50px;column-gap:10px",
        "zoom:2;flex-basis:inherit;column-gap:inherit",
    ]);
    assert_eq!(serialized(&styles, id, "flex-basis"), "50px");
    assert_eq!(serialized(&styles, id, "column-gap"), "10px");
    let rare = styles.pool.rare_layout(styles.pool.get(id).rare_layout);
    assert_eq!(rare.flex_basis, LengthPctAuto::Px(100.0));
    let used_gap = crate::computed::GapValue::Length(crate::computed::LengthPct::Px(20.0));
    assert_eq!(rare.column_gap, used_gap);
}

#[test]
fn unzoomed_page_sets_no_zoom_flag() {
    let (styles, id) = resolve_chain(&["width:10px"]);
    let b = *styles.pool.get(id);
    assert_eq!(b.flags & FLAG_ZOOMED, 0);
    assert_eq!(styles.pool.effective_zoom(id), 1.0);
    assert_eq!(b.width, LengthPctAuto::Px(10.0));
}

#[test]
fn zoomed_serialization_unzooms_effects_and_tracks() {
    let (styles, id) = resolve_chain(&["zoom:2;box-shadow:10px 0 0 red;text-shadow:10px 0 0 red;\
             transform:translate(10px);filter:blur(10px);\
             grid-template-columns:10px 1fr;\
             background-image:-webkit-gradient(radial,10 20,5,30 40,50,from(red),to(blue))"]);
    let cases = [
            ("box-shadow", "rgb(255, 0, 0) 10px 0px 0px 0px"),
            ("text-shadow", "rgb(255, 0, 0) 10px 0px 0px"),
            ("transform", "translate(10px)"),
            ("filter", "blur(10px)"),
            ("grid-template-columns", "10px 1fr"),
            (
                "background-image",
                "-webkit-gradient(radial, 10 20, 5, 30 40, 50, from(rgb(255, 0, 0)), to(rgb(0, 0, 255)))",
            ),
        ];
    for (prop, expected) in cases {
        assert_eq!(serialized(&styles, id, prop), expected, "{prop}");
    }
}
#[test]
fn border_shorthand_resets_border_image() {
    let image = |css: &str| {
        let (styles, id, _) = style(css);
        styles
            .pool
            .serialize_property(id, "border-image-source")
            .unwrap_or_default()
    };
    let x = "url(\"x.png\")";
    let cases: &[(&str, &str)] = &[
            (
                "div { border-image-source: url(\"x.png\"); border: 1px solid red }",
                "none",
            ),
            (
                "div { border: 1px solid red; border-image-source: url(\"x.png\") }",
                x,
            ),
            (
                "div { border-image-source: url(\"x.png\") !important; border: 1px solid red }",
                x,
            ),
            (
                "@layer a { div { border: 1px solid red } } @layer b { div { border-image-source: url(\"x.png\") } }",
                x,
            ),
            (
                "div { border: 1px solid red } div { border-top-width: 2px }",
                "none",
            ),
            ("div { --b: 1px solid red; border: var(--b) }", "none"),
            (
                "@layer a { div { border-image-source: url(\"x.png\"); border: 1px solid red } } @layer b { div { border: revert-layer } }",
                "none",
            ),
        ];
    for &(css, expected) in cases {
        assert_eq!(image(css), expected, "{css}");
    }
    let over = |decl: &str| {
        image(&format!(
            "div {{ border-image-source: url(\"x.png\"); {decl} }}"
        ))
    };
    for (decl, expected) in [
        ("--b: 1px solid red; border: var(--b)", "none"),
        ("--b: 1px bogus; border: var(--b)", "none"),
        ("border: var(--b)", "none"),
        ("--b: var(--missing, initial); border: var(--b)", "none"),
    ] {
        assert_eq!(over(decl), expected, "{decl}");
    }
    assert_eq!(
        over("--b:1px solid;border:var(--b);border-image-source:url(\"x.png\")"),
        x
    );
    assert_eq!(
        image(
            "@layer a { div { border-image-source: url(\"x.png\") } } \
                 @layer b { div { --b: var(--missing, revert-layer); border: var(--b) } }"
        ),
        "none"
    );
    assert_eq!(
        image("div { border-image-source: url(\"x.png\"); border-top: 1px solid red }"),
        x
    );
    let inline_image = |style: &str| {
        let mut dom = TestDom::new();
        let root = dom.root();
        let node = dom.create_element("div");
        dom.set_attr(node, "style", style);
        dom.append_child(root, node);
        let config = crate::limits::SandConfig::default();
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &config,
            &["div { border-image-source: url(\"x.png\") }"],
        );
        let id = styles.style_for(node.as_usize());
        styles
            .pool
            .serialize_property(id, "border-image-source")
            .unwrap_or_default()
    };
    for (style, expected) in [
        ("--b: 1px solid red; border: var(--b)", "none"),
        ("--b: 1px bogus; border: var(--b)", "none"),
        ("border: var(--b)", "none"),
        ("--b: var(--missing, initial); border: var(--b)", "none"),
        ("border:var(--b);border-image-source:url(\"x.png\")", x),
    ] {
        assert_eq!(inline_image(style), expected, "{style}");
    }
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = dom.create_element("div");
    let css_child = dom.create_element("div");
    let inline_child = dom.create_element("div");
    dom.set_attr(parent, "style", "border-image-source: url(\"x.png\")");
    dom.set_attr(css_child, "class", "c");
    dom.set_attr(
        inline_child,
        "style",
        "--b: var(--missing, inherit); border: var(--b)",
    );
    dom.append_child(parent, css_child);
    dom.append_child(parent, inline_child);
    dom.append_child(root, parent);
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &crate::limits::SandConfig::default(),
        &[".c { --b: var(--missing, inherit); border: var(--b) }"],
    );
    for node in [css_child, inline_child] {
        let id = styles.style_for(node.as_usize());
        let got = styles.pool.serialize_property(id, "border-image-source");
        assert_eq!(got.as_deref(), Some("none"));
    }
}

#[test]
fn substituted_css_wide_keyword_applies_to_custom_property() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = dom.create_element("div");
    dom.set_attr(parent, "class", "p");
    let child = dom.create_element("div");
    dom.set_attr(child, "class", "c");
    dom.append_child(parent, child);
    dom.append_child(root, parent);
    let css = ".p { --bg: rgb(0, 128, 0); color: rgb(255, 0, 0) } \
                   .c { --a: var(--missing, initial); --bg: var(--missing, inherit); \
                        background-color: var(--a, rgb(0, 0, 255)); color: var(--bg) }";
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &crate::limits::SandConfig::default(),
        &[css],
    );
    let id = styles.style_for(child.as_usize());
    assert_eq!(custom_prop(&styles, id, "--a"), None);
    let boxed = *styles.pool.get(id);
    let paint = styles.pool.paint(boxed.paint);
    assert_eq!(
        styles.pool.color_rgba8(paint.background_color),
        Rgba8::rgba(0, 0, 255, 255)
    );
    assert_eq!(
        styles.pool.color_rgba8(paint.color),
        Rgba8::rgba(0, 128, 0, 255)
    );
}

#[test]
fn border_wide_substitution_skipped_by_seen_keeps_border_image() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = dom.create_element("div");
    let inherit_child = dom.create_element("div");
    let revert_child = dom.create_element("div");
    let allowed_child = dom.create_element("div");
    dom.set_attr(parent, "style", "border-image-source: url(\"x.png\")");
    dom.set_attr(inherit_child, "class", "inherit");
    dom.set_attr(revert_child, "class", "revert");
    dom.set_attr(allowed_child, "class", "allowed");
    dom.append_child(parent, inherit_child);
    dom.append_child(parent, revert_child);
    dom.append_child(parent, allowed_child);
    dom.append_child(root, parent);
    let css = ".inherit { --b: var(--missing, inherit); border: var(--b); border-top-width: 1px } \
                   @layer a { .revert { border-image-source: url(\"x.png\") } } \
                   @layer b { .revert { --b: var(--missing, revert-layer); border: var(--b); border-top-width: 1px } } \
                   @layer b { .allowed { --b: var(--missing, inherit); border: var(--b); border-top-width: revert-layer } }";
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &crate::limits::SandConfig::default(),
        &[css],
    );
    for node in [inherit_child, revert_child, allowed_child] {
        let id = styles.style_for(node.as_usize());
        let got = styles.pool.serialize_property(id, "border-image-source");
        assert_eq!(got.as_deref(), Some("none"));
    }
}

#[test]
fn page_break_shorthands_map_legacy_values() {
    let css = "div { --pb: always; page-break-before: var(--pb); \
                   page-break-after: right; page-break-inside: avoid }";
    let (styles, id, _) = style(css);
    assert_eq!(
        styles
            .pool
            .serialize_property(id, "break-before")
            .as_deref(),
        Some("page")
    );
    assert_eq!(
        styles.pool.serialize_property(id, "break-after").as_deref(),
        Some("right")
    );
    assert_eq!(
        styles
            .pool
            .serialize_property(id, "break-inside")
            .as_deref(),
        Some("avoid")
    );
    let (styles, id, _) = style("div { page-break-before: column }");
    assert_eq!(
        styles
            .pool
            .serialize_property(id, "break-before")
            .as_deref(),
        Some("auto")
    );
}

#[test]
fn revert_and_revert_layer_use_lazy_ceilings() {
    let (styles, _, b) = style("div { color: red; color: revert }");
    assert_eq!(
        styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
        Rgba8::BLACK
    );
    let red = Rgba8::rgba(255, 0, 0, 255);
    let css = "@layer a { div { color: red; width: 10px } } \
                   @layer b { div { color: revert-layer; width: revert-layer } }";
    let (styles, _, b) = style(css);
    assert_eq!(
        styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
        red
    );
    assert_eq!(b.width, LengthPctAuto::Px(10.0));
    for (css, expected) in [
            ("@layer a { div { width: 10px } } div { width: 5px } div { width: revert-layer !important }", 10.0),
            ("@layer a { div { width: 10px } } @layer b { div { width: 7px; height: 1px; width: revert-layer !important } }", 10.0),
        ] {
            assert_eq!(style(css).2.width, LengthPctAuto::Px(expected), "{css}");
        }
    // Rolling back layer `a` never reaches the unlayered rule above it.
    let css = "@layer a { div { width: revert-layer !important } } div { width: 5px }";
    assert_eq!(style(css).2.width, LengthPctAuto::Auto);
    let (styles, _, b) = style("div { color: blue; color: revert }");
    assert_eq!(
        styles.pool.color_rgba8(styles.pool.paint(b.paint).color),
        Rgba8::BLACK
    );
}

#[test]
fn site_vars_inside_functions_resolve() {
    let cases: [(&str, &str, &str, bool); 8] = [
            (
                "div { --fs: 1rem; background-size: calc(var(--fs, 1rem) + 4px) }",
                "background-size",
                "20px auto",
                true,
            ),
            (
                "div { --fs: 1rem; background-size: var(--fs, 1rem) }",
                "background-size",
                "16px auto",
                true,
            ),
            (
                "@property --a { syntax: \"<length>\"; inherits: false; initial-value: 0 } \
                 @property --b { syntax: \"<length>\"; inherits: false; initial-value: 0 } \
                 div { mask-image: linear-gradient(to right, transparent, #000 var(--a), #000 calc(100% - var(--b)), transparent) }",
                "mask-image",
                "linear-gradient(",
                false,
            ),
            (
                "div { --a: 0px; mask-image: linear-gradient(to right, red, blue) }",
                "mask-image",
                "linear-gradient(",
                false,
            ),
            (
                "@property --s { syntax: \"<number>\"; inherits: false; initial-value: 1 } \
                 div { scale: min(var(--s), 1) }",
                "scale",
                "1",
                true,
            ),
            (
                "div { --s: 1.5; scale: min(var(--s), 1) }",
                "scale",
                "1",
                true,
            ),
            (
                "div { --t: 100%; translate: 0% var(--t) }",
                "translate",
                "0% 100%",
                true,
            ),
            (
                "@property --o { syntax: \"<number>\"; inherits: false; initial-value: 0 } \
                 div { opacity: var(--o) }",
                "opacity",
                "0",
                true,
            ),
        ];
    for (css, property, expected, exact) in cases {
        let (styles, _, b) = style(css);
        let text = match property {
            "opacity" => styles.pool.paint(b.paint).opacity.to_string(),
            name => {
                let id = crate::properties::lookup_property(name).expect("property");
                let value = styles
                    .pool
                    .ext_value(b.ext, id)
                    .unwrap_or_else(|| panic!("{css}: ext value"));
                let mut out = String::new();
                value.write(&styles.pool, &mut out);
                out
            }
        };
        if exact {
            assert_eq!(text, expected, "{css}");
        } else {
            assert!(text.starts_with(expected), "{css}: {text}");
        }
    }
}

#[test]
fn registered_length_zero_spellings_work_in_calc() {
    let spellings = ["0", "0.0", "-0", "+0", "0e3", " 0 "];
    for zero in spellings {
        let css = format!(
                "@property --init {{ syntax: \"<length>\"; inherits: false; initial-value: {zero} }} \
                 @property --initp {{ syntax: \"<length-percentage>\"; inherits: false; initial-value: {zero} }} \
                 @property --lit {{ syntax: \"<length>\"; inherits: false; initial-value: 4px }} \
                 @property --litp {{ syntax: \"<length-percentage>\"; inherits: false; initial-value: 4px }} \
                 @property --sub {{ syntax: \"<length>\"; inherits: false; initial-value: 4px }} \
                 div {{ --raw: {zero}; --lit: {zero}; --litp: {zero}; --sub: var(--raw); \
                        mask-image: linear-gradient(to right, transparent, #000 calc(100% - var(--init)), #000 calc(100% - var(--initp)), #000 calc(100% - var(--lit)), #000 calc(100% - var(--litp)), #000 calc(100% - var(--sub)), transparent) }}"
            );
        let (styles, id, b) = style(&css);
        for name in ["--init", "--initp", "--lit", "--litp", "--sub"] {
            assert_eq!(custom_prop(&styles, id, name), Some("0px"), "{css} {name}");
        }
        let mask = crate::properties::lookup_property("mask-image").expect("property");
        assert!(
            styles.pool.ext_value(b.ext, mask).is_some(),
            "{css}: mask-image"
        );
    }
    let limits = StyleLimits::default();
    let length = PropertySyntax::Simple(SyntaxType::Length);
    let length_pct = PropertySyntax::Simple(SyntaxType::LengthPercentage);
    assert_eq!(
        registered_value(&length, " 0 ", &limits, None).as_str(),
        "0px"
    );
    assert_eq!(
        registered_value(&length_pct, " 0 ", &limits, None).as_str(),
        "0px"
    );
}

#[test]
fn registered_syntax_lists_choices_and_serialization() {
    let cases: [(&str, &str, &str, &str); 11] = [
        ("<length>+", "0", "4em 9px", "64px 9px"),
        ("<length>#", "0", "4em ,9px", "64px, 9px"),
        ("<length>#", "0", "0, 2px", "0px, 2px"),
        ("<length> | auto", "0", "0", "0px"),
        ("<length> | auto", "0", "auto", "auto"),
        ("auto | <length>", "auto", "0", "0px"),
        ("<length>+ | <percentage>", "0", "2px 8px", "2px 8px"),
        ("<percentage> | <length>+", "0", "10%", "10%"),
        ("small | medium", "small", "medium", "medium"),
        ("<length>+", "0", "auto", "0px"),
        ("*", "0", "0 2em", "0 2em"),
    ];
    for (syntax, initial, value, expected) in cases {
        let css = format!(
                "@property --x {{ syntax: \"{syntax}\"; inherits: false; initial-value: {initial} }} div {{ --x: {value} }}"
            );
        let (styles, id, _) = style(&css);
        assert_eq!(custom_prop(&styles, id, "--x"), Some(expected), "{css}");
    }
}

#[test]
fn registered_syntax_works_in_shorthand_and_calc() {
    let css = "@property --pad { syntax: \"<length>+\"; inherits: false; initial-value: 0 } \
                   div { --pad: 0 8px; padding: var(--pad); }";
    let (_, _, b) = style(css);
    assert_eq!(
        b.padding,
        [
            LengthPct::Px(0.0),
            LengthPct::Px(8.0),
            LengthPct::Px(0.0),
            LengthPct::Px(8.0),
        ]
    );
    let css = "@property --len { syntax: \"<length> | auto\"; inherits: false; initial-value: 0 } \
                   div { --len: 0; mask-image: linear-gradient(to right, transparent, #000 calc(100% - var(--len)), transparent) }";
    let (styles, _, b) = style(css);
    let mask = crate::properties::lookup_property("mask-image").expect("property");
    assert!(styles.pool.ext_value(b.ext, mask).is_some(), "{css}");
}

#[test]
fn invalid_registered_custom_property_uses_unset_value() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = dom.create_element("div");
    dom.set_attr(parent, "class", "parent");
    dom.append_child(root, parent);
    let cycle = dom.create_element("div");
    dom.set_attr(cycle, "class", "cycle");
    dom.append_child(parent, cycle);
    let bad = dom.create_element("div");
    dom.set_attr(bad, "class", "bad");
    dom.append_child(parent, bad);
    let css = "@property --c { syntax: \"<color>\"; inherits: true; initial-value: rgb(0, 0, 255) } \
                   @property --d { syntax: \"<color>\"; inherits: false; initial-value: rgb(0, 255, 0) } \
                   .parent { --c: rgb(255, 0, 0); --d: rgb(255, 0, 0) } \
                   .cycle { --c: var(--c); --d: var(--d); color: var(--c); background-color: var(--d) } \
                   .bad { --c: 123px; --d: 123px; color: var(--c); background-color: var(--d) }";
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &crate::limits::SandConfig::default(),
        &[css],
    );
    for node in [cycle, bad] {
        let boxed = *styles.pool.get(styles.style_for(node.as_usize()));
        let paint = styles.pool.paint(boxed.paint);
        assert_eq!(
            styles.pool.color_rgba8(paint.color),
            Rgba8::rgba(255, 0, 0, 255)
        );
        assert_eq!(
            styles.pool.color_rgba8(paint.background_color),
            Rgba8::rgba(0, 255, 0, 255)
        );
    }
}

#[test]
fn registered_syntax_inheritance_and_unregistered_control() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = dom.create_element("div");
    dom.set_attr(parent, "class", "parent");
    dom.append_child(root, parent);
    let child = dom.create_element("div");
    dom.set_attr(child, "class", "child");
    dom.append_child(parent, child);
    let css = "@property --inh { syntax: \"<length>+\"; inherits: true; initial-value: 4px } \
                   @property --noinh { syntax: \"<length>+\"; inherits: false; initial-value: 4px } \
                   .parent { --inh: 1em 2em; --noinh: 1em 2em } \
                   .child { --noinh: auto }";
    let config = crate::limits::SandConfig::default();
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &config,
        &[css],
    );
    let parent_id = styles.style_for(parent.as_usize());
    let child_id = styles.style_for(child.as_usize());
    assert_eq!(custom_prop(&styles, parent_id, "--inh"), Some("16px 32px"));
    assert_eq!(
        custom_prop(&styles, parent_id, "--noinh"),
        Some("16px 32px")
    );
    assert_eq!(custom_prop(&styles, child_id, "--inh"), Some("16px 32px"));
    assert_eq!(custom_prop(&styles, child_id, "--noinh"), Some("4px"));
    let (styles, id, _) = style("div { --raw: 0 2em; --plain: 0 }");
    assert_eq!(custom_prop(&styles, id, "--raw"), Some("0 2em"));
    assert_eq!(custom_prop(&styles, id, "--plain"), Some("0"));
}

#[test]
fn registered_length_uses_element_font_metrics() {
    let cases: [(&str, &str, &str); 3] = [
        (
            "@property --w { syntax: \"<length>\"; inherits: true; initial-value: 0 } \
                 div { font-size: 10px; --w: 2em }",
            "--w",
            "20px",
        ),
        (
            "@property --w { syntax: \"<length>+\"; inherits: false; initial-value: 0 } \
                 div { font-size: 10px; --w: 1em 0 }",
            "--w",
            "10px 0px",
        ),
        ("div { font-size: 10px; --raw: 2em }", "--raw", "2em"),
    ];
    for (css, name, expected) in cases {
        let (styles, id, _) = style(css);
        assert_eq!(custom_prop(&styles, id, name), Some(expected), "{css}");
    }
    let css = "@property --any { syntax: \"*\"; inherits: false } \
                   div { font-size: 10px; --any: 2em }";
    let (styles, id, _) = style(css);
    assert_eq!(custom_prop(&styles, id, "--any"), Some("2em"));
}

#[test]
fn registered_length_context_follows_root_and_inherits_computed_text() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let html = dom.create_element("html");
    dom.append_child(root, html);
    let parent = dom.create_element("div");
    dom.set_attr(parent, "class", "parent");
    dom.append_child(html, parent);
    let child = dom.create_element("div");
    dom.set_attr(child, "class", "child");
    dom.append_child(parent, child);
    let css = "@property --em { syntax: \"<length>\"; inherits: true; initial-value: 0 } \
                   @property --rem { syntax: \"<length>\"; inherits: true; initial-value: 0 } \
                   html { font-size: 20px } \
                   .parent { font-size: 10px; --em: 2em; --rem: 2rem } \
                   .child { font-size: 30px }";
    let config = crate::limits::SandConfig::default();
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &config,
        &[css],
    );
    let parent_id = styles.style_for(parent.as_usize());
    let child_id = styles.style_for(child.as_usize());
    assert_eq!(custom_prop(&styles, parent_id, "--em"), Some("20px"));
    assert_eq!(custom_prop(&styles, parent_id, "--rem"), Some("40px"));
    assert_eq!(custom_prop(&styles, child_id, "--em"), Some("20px"));
    assert_eq!(custom_prop(&styles, child_id, "--rem"), Some("40px"));
}

#[test]
fn zero_text_is_preserved_outside_registered_lengths() {
    let unregistered = ["0", "0.0", "-0", "+0", "0e3"];
    for value in unregistered {
        let css = format!("div {{ --x: {value} }}");
        let (styles, id, _) = style(&css);
        assert_eq!(custom_prop(&styles, id, "--x"), Some(value), "{css}");
    }
    let number_values = ["0", "0.0", "-0", "+0", "0e3"];
    let integer_values = ["0", "-0", "+0"];
    let percentage_values = ["0%", "0.0%", "-0%", "+0%", "0e3%"];
    let registered: [(&str, &[&str]); 4] = [
        ("*", &number_values),
        ("<number>", &number_values),
        ("<integer>", &integer_values),
        ("<percentage>", &percentage_values),
    ];
    for (syntax, values) in registered {
        for value in values {
            let css = format!(
                "@property --x {{ syntax: \"{syntax}\"; inherits: false }} div {{ --x: {value} }}"
            );
            let (styles, id, _) = style(&css);
            assert_eq!(custom_prop(&styles, id, "--x"), Some(*value), "{css}");
        }
    }
    let initials = [
        ("*", "0", "0"),
        ("<number>", "0.0", "0.0"),
        ("<integer>", "-0", "-0"),
        ("<percentage>", "0.0%", "0.0%"),
    ];
    for (syntax, init, expected) in initials {
        let css = format!(
                "@property --x {{ syntax: \"{syntax}\"; inherits: false; initial-value: {init} }} div {{ color: red }}"
            );
        let (styles, id, _) = style(&css);
        assert_eq!(custom_prop(&styles, id, "--x"), Some(expected), "{css}");
    }
    let css = "div { --y: 0e3; --x: var(--y) }";
    let (styles, id, _) = style(css);
    assert_eq!(custom_prop(&styles, id, "--x"), Some("0e3"));
}

#[test]
fn wpt_registered_property_computation_cases() {
    let cases: [(&str, &str, &str, &str); 10] = [
        ("<length>#", "0px", "10px, 3em", "10px, 30px"),
        ("<length>+", "0px", "10px 3em", "10px 30px"),
        ("<length>#", "0px", "8em", "80px"),
        ("tomato | plum | <color>", "plum", "plum", "plum"),
        ("<length>", "0px", "12px", "12px"),
        ("<length-percentage>", "0px", "18%", "18%"),
        ("*", "0", "-50grad", "-50grad"),
        ("<angle>", "0deg", "180deg", "180deg"),
        ("<time>", "1s", "1s", "1s"),
        ("<resolution>", "1dppx", "1dppx", "1dppx"),
    ];
    for (syntax, initial, value, expected) in cases {
        let css = format!(
            "@property --x {{ syntax: \"{syntax}\"; inherits: false; initial-value: {initial} }} \
                 div {{ font-size: 10px; --x: {value} }}"
        );
        let (styles, id, _) = style(&css);
        assert_eq!(custom_prop(&styles, id, "--x"), Some(expected), "{css}");
    }
}

#[test]
fn registered_resolution_computed_values() {
    let cases = [
        ("1e2dppx", Some("100dppx")),
        ("calc(200dppx / 2)", Some("100dppx")),
        ("min(1dppx, 2dppx)", Some("1dppx")),
        ("100dpi", Some("1.04167dppx")),
        ("1dpcm", Some("0.0264583dppx")),
        ("1x", Some("1dppx")),
        ("calc(-1dppx)", Some("0dppx")),
        ("calc(1dppx + 1)", None),
        ("calc(1dppx * 1dppx)", None),
        ("-1dppx", None),
    ];
    for (initial, expected) in cases {
        let css = format!(
                "@property --x {{ syntax: \"<resolution>\"; inherits: false; initial-value: {initial} }} \
                 div {{ color: red }}"
            );
        let (styles, id, _) = style(&css);
        assert_eq!(custom_prop(&styles, id, "--x"), expected, "{initial}");
    }
}

#[test]
fn wpt_universal_without_initial_and_inherited_computed_value() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let outer = dom.create_element("div");
    dom.set_attr(outer, "class", "outer");
    dom.append_child(root, outer);
    let inner = dom.create_element("div");
    dom.set_attr(inner, "class", "inner");
    dom.append_child(outer, inner);
    let css = "@property --u { syntax: \"*\"; inherits: true } \
                   @property --noinh { syntax: \"*\"; inherits: false } \
                   @property --len { syntax: \"<length>\"; inherits: true; initial-value: 0px } \
                   .outer { font-size: 10px; --u: foo; --noinh: foo; --len: 14em } \
                   .inner { font-size: 30px }";
    let config = crate::limits::SandConfig::default();
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &config,
        &[css],
    );
    let outer_id = styles.style_for(outer.as_usize());
    let inner_id = styles.style_for(inner.as_usize());
    assert_eq!(custom_prop(&styles, outer_id, "--u"), Some("foo"));
    assert_eq!(custom_prop(&styles, inner_id, "--u"), Some("foo"));
    assert_eq!(custom_prop(&styles, inner_id, "--noinh"), None);
    assert_eq!(custom_prop(&styles, outer_id, "--len"), Some("140px"));
    assert_eq!(custom_prop(&styles, inner_id, "--len"), Some("140px"));
}

#[test]
fn early_pass_order_without_registered_properties() {
    let cases = [
        "div { --w: 10px; font-size: var(--w); --x: 2em }",
        "div { font-size: 10px; --x: 2em; writing-mode: vertical-rl }",
    ];
    for css in cases {
        let (styles, id, boxed) = style(css);
        assert_eq!(boxed.font_size, 10.0, "{css}");
        assert_eq!(custom_prop(&styles, id, "--x"), Some("2em"), "{css}");
    }
}

#[test]
fn nested_zoom_product_stays_finite() {
    let parts = ["zoom:1000000;width:1px"; 8];
    let (styles, id) = resolve_chain(&parts);
    let zoom = styles.pool.effective_zoom(id);
    let b = *styles.pool.get(id);
    assert!(zoom.is_finite() && zoom <= 1e6, "zoom={zoom}");
    assert!(b.font_size.is_finite(), "font_size={}", b.font_size);
    assert!(
        matches!(b.width, LengthPctAuto::Px(v) if v.is_finite()),
        "width={:?}",
        b.width
    );
    assert_ne!(serialized(&styles, id, "font-size"), "infinitypx");
}

#[test]
fn substituted_custom_value_must_be_one_declaration_value() {
    let limits = StyleLimits::default();
    let sources = Sources {
        custom: &|_| None,
        attr: &|_| None,
        custom_tainted: &|_| false,
    };
    let run = |raw: &str| {
        let (outcome, _) = resolve_custom_value(raw, None, &sources, &limits, None, true);
        matches!(outcome, ResolvedCustom::Value(_))
    };
    for raw in [
        "var(--m, a})",
        "var(--m, a; b)",
        "var(--m, a !important)",
        "var(--m, a))",
    ] {
        assert!(!run(raw), "{raw}");
    }
    for raw in ["var(--m, a {b} c)", "var(--m, \"a{b}\")", "var(--m,)"] {
        assert!(run(raw), "{raw}");
    }
}

#[test]
fn deferred_currentcolor_does_not_reapply_without_settled_color() {
    let mut dom = TestDom::new();
    let node = dom.create_element("div");
    dom.set_attr(
        node,
        "style",
        "--c: color-mix(in srgb, currentcolor, rgb(255, 0, 0)); background-color: var(--c)",
    );
    dom.append_child(dom.root(), node);
    let media = DefaultMediaEnv::default();
    let config = crate::limits::SandConfig::default();
    let index = crate::cascade::build_rule_index("", &[], &media, &config.limits);
    let mut styles = crate::cascade::resolve_document_with_index(
        &dom,
        &index,
        &media,
        &DefaultFontMetrics,
        &config,
    );
    let fonts = DefaultFontMetrics;
    let env = crate::cascade::resolve_env(&media, &fonts);
    styles.restyle_for_attr_change(&dom, &index, node, "style", env, &config.limits);
    let id = styles.style_for(node.as_usize());
    assert_eq!(
        styles
            .pool
            .serialize_property(id, "background-color")
            .as_deref(),
        Some("color(srgb 0.5 0 0)")
    );
}

#[test]
fn larger_font_size_chain_stays_finite() {
    let mut parts = vec!["font-size:larger"; 7];
    parts.insert(0, "font-size:1e38px");
    let (styles, id) = resolve_chain(&parts);
    let b = *styles.pool.get(id);
    assert!(b.font_size.is_finite(), "font_size={}", b.font_size);
    assert_ne!(serialized(&styles, id, "font-size"), "infinitypx");
}

#[test]
fn inherited_lengths_stay_finite_under_zoom() {
    let (styles, id) = resolve_chain(&["letter-spacing:1e38px", "zoom:1000000"]);
    let b = *styles.pool.get(id);
    let rare = styles.pool.rare_layout(b.rare_layout);
    match rare.letter_spacing {
        LengthPct::Px(px) => assert!(px.is_finite(), "letter-spacing={px}"),
        other => panic!("expected Px, got {other:?}"),
    }
    let (styles, id) = resolve_chain(&["letter-spacing:10px", "zoom:2"]);
    let b = *styles.pool.get(id);
    let rare = styles.pool.rare_layout(b.rare_layout);
    assert_eq!(rare.letter_spacing, LengthPct::Px(20.0));
}

#[test]
fn registered_property_resets_stay_linear_across_elements() {
    use crate::cascade::resolve_document_with_index;
    use crate::cascade::rule_index::build_rule_index;
    fn run(n: usize) -> (usize, usize, usize) {
        let mut css = String::new();
        for k in 0..n {
            css.push_str(&format!(
                "@property --p{k}{{syntax:\"*\";inherits:false;initial-value:0}}\n"
            ));
        }
        css.push_str(".p{");
        for k in 0..n {
            css.push_str(&format!("--p{k}:1;"));
        }
        css.push('}');
        let mut dom = TestDom::new();
        let root = dom.root();
        let body = dom.create_element("body");
        dom.append_child(root, body);
        let mut input = css.len();
        for i in 0..n {
            let style = format!("--x:{i}");
            let parent = dom.create_element("div");
            dom.set_attr(parent, "class", "p");
            dom.set_attr(parent, "style", style.as_str());
            dom.append_child(body, parent);
            let child = dom.create_element("i");
            dom.append_child(parent, child);
            input += style.len() + 39;
        }
        let media = DefaultMediaEnv::default();
        let config = crate::limits::SandConfig::default();
        let index = build_rule_index(
            &config.ua_stylesheet,
            &[css.as_str()],
            &media,
            &config.limits,
        );
        reset_registry_walk_steps();
        let styles =
            resolve_document_with_index(&dom, &index, &media, &DefaultFontMetrics, &config);
        (input, styles.pool.retained_bytes(), registry_walk_steps())
    }
    let (in1, bytes1, walks1) = run(128);
    let (_, bytes2, walks2) = run(256);
    assert!(bytes1 <= 8 * in1, "retained {bytes1} B from {in1} B");
    assert!(bytes2 <= 3 * bytes1, "retained grew {bytes1} -> {bytes2}");
    assert!(walks2 * 2 <= walks1 * 5, "walk grew {walks1} -> {walks2}");
    let css = "@property --q { syntax: \"*\"; inherits: false; initial-value: blue } \
                   @property --r { syntax: \"*\"; inherits: true; initial-value: red } \
                   .p { --q: green; --r: green }";
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = dom.create_element("div");
    dom.set_attr(parent, "class", "p");
    dom.append_child(root, parent);
    let child = dom.create_element("span");
    dom.append_child(parent, child);
    let config = crate::limits::SandConfig::default();
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &config,
        &[css],
    );
    let child_id = styles.style_for(child.as_usize());
    assert_eq!(custom_prop(&styles, child_id, "--q"), Some("blue"));
    assert_eq!(custom_prop(&styles, child_id, "--r"), Some("green"));
}

#[test]
fn inherited_custom_cache_is_dropped_when_the_registry_changes() {
    use crate::cascade::restyle_subtree;
    use crate::cascade::rule_index::build_rule_index;
    let mut dom = TestDom::new();
    let root = dom.root();
    let html = dom.create_element("html");
    dom.append_child(root, html);
    let parent = dom.create_element("div");
    dom.set_attr(parent, "class", "p");
    dom.append_child(html, parent);
    let child = dom.create_element("span");
    dom.append_child(parent, child);
    let media = DefaultMediaEnv::default();
    let config = crate::limits::SandConfig::default();
    let sheets_a = [
        "@property --y { syntax: \"*\"; inherits: false; initial-value: blue; } \
                         .p { --y: green }",
    ];
    let mut styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &sheets_a);
    let child_id = styles.style_for(child.as_usize());
    assert_eq!(custom_prop(&styles, child_id, "--y"), Some("blue"));
    let sheets_b = [
        "@property --y { syntax: \"*\"; inherits: true; initial-value: blue; } \
                         .p { --y: green }",
    ];
    let index_b = build_rule_index(&config.ua_stylesheet, &sheets_b, &media, &config.limits);
    restyle_subtree(
        &dom,
        child,
        &mut styles,
        &media,
        &DefaultFontMetrics,
        &index_b,
        &config,
    );
    let child_id = styles.style_for(child.as_usize());
    assert_eq!(custom_prop(&styles, child_id, "--y"), Some("green"));
    restyle_subtree(
        &dom,
        root,
        &mut styles,
        &media,
        &DefaultFontMetrics,
        &index_b,
        &config,
    );
    let child_id = styles.style_for(child.as_usize());
    assert_eq!(custom_prop(&styles, child_id, "--y"), Some("green"));
}

#[test]
fn accept_scratch_drops_a_pool_over_its_heap_cap() {
    ACCEPT_SCRATCH.with(|cell| *cell.borrow_mut() = None);
    let limits = StyleLimits::default();
    for i in 0..200 {
        let list = format!("{}b{i}", "a,".repeat(499));
        assert!(list.len() <= ACCEPT_SCRATCH_VALUE_BYTES);
        assert!(longhand_accepts(PropertyId::FontFamily, &list, &limits));
    }
    let retained = ACCEPT_SCRATCH.with(|cell| {
        cell.borrow()
            .as_ref()
            .map_or(0, |(pool, _, _)| pool.retained_bytes())
    });
    assert!(
        retained <= ACCEPT_SCRATCH_RETAINED_BYTES,
        "retained {retained} B"
    );
    ACCEPT_SCRATCH.with(|cell| *cell.borrow_mut() = None);
    assert!(longhand_accepts(
        PropertyId::FontFamily,
        "Foo, serif",
        &limits
    ));
    assert!(ACCEPT_SCRATCH.with(|cell| cell.borrow().is_some()));
}

#[test]
fn restyle_reads_the_stored_substitution_bit() {
    use crate::cascade::resolve_document_with_index;
    use crate::cascade::restyle_subtree;
    use crate::cascade::rule_index::{
        build_rule_index, reset_substitution_scan_bytes, substitution_scan_bytes,
    };
    let media = DefaultMediaEnv::default();
    let config = crate::limits::SandConfig::default();
    let css = format!("div {{ color: {} var(--x) }}", "x".repeat(1 << 16));
    let mut dom = TestDom::new();
    let root = dom.root();
    for i in 0..100 {
        let node = dom.create_element("div");
        let style = format!("--k{i}: 1");
        dom.set_attr(node, "style", style.as_str());
        dom.append_child(root, node);
    }
    let index = build_rule_index(
        &config.ua_stylesheet,
        &[css.as_str()],
        &media,
        &config.limits,
    );
    let mut styles =
        resolve_document_with_index(&dom, &index, &media, &DefaultFontMetrics, &config);
    reset_substitution_scan_bytes();
    restyle_subtree(
        &dom,
        root,
        &mut styles,
        &media,
        &DefaultFontMetrics,
        &index,
        &config,
    );
    // The lazy rule is expanded once per pass, not once per element.
    assert!(
        substitution_scan_bytes() <= css.len(),
        "declaration text rescanned per element"
    );
    let css = "div { color: var(--c) } .r { --c: red }";
    let mut dom = TestDom::new();
    let root = dom.root();
    let node = dom.create_element("div");
    dom.set_attr(node, "class", "r");
    dom.append_child(root, node);
    let index = build_rule_index(&config.ua_stylesheet, &[css], &media, &config.limits);
    let mut styles =
        resolve_document_with_index(&dom, &index, &media, &DefaultFontMetrics, &config);
    reset_substitution_scan_bytes();
    restyle_subtree(
        &dom,
        root,
        &mut styles,
        &media,
        &DefaultFontMetrics,
        &index,
        &config,
    );
    assert!(substitution_scan_bytes() <= css.len());
    let id = styles.style_for(node.as_usize());
    assert_eq!(
        styles.pool.serialize_property(id, "color").as_deref(),
        Some("rgb(255, 0, 0)")
    );
}

#[test]
fn large_content_and_ext_values_keep_their_result() {
    let limits = StyleLimits::default();
    let eval = EvalContext::default();
    let fonts = DefaultFontMetrics;
    let env = crate::cascade::resolve_env(&DefaultMediaEnv::default(), &fonts);
    let ctx = ValueCtx {
        eval,
        env,
        limits: &limits,
    };
    let mut pool = StylePool::new();
    let mut cold = ColdApplyState::default();
    let mut state = ApplyState::new(StyleId::INITIAL, ParentFacts::PLAIN, &pool, &mut cold);
    let big = format!("\"{}\"", "a".repeat(5_000));
    let shape = "shape(from 0px 0px, line to 10px 10px)";
    for (prop, value) in [
        (PropertyId::Content, big.as_str()),
        (PropertyId::ClipPath, shape),
    ] {
        assert!(apply_one(
            &mut state,
            prop,
            value,
            parse::ALIAS_NONE,
            &ctx,
            &mut pool
        ));
    }
}

#[test]
fn escaped_keywords_and_comments_in_values_match_unescaped() {
    let props = [
        "line-height",
        "margin-left",
        "counter-increment",
        "font-size",
        "background-image",
        "letter-spacing",
        "aspect-ratio",
        "clip-path",
    ];
    let cases = [
        ("line-height: normal", "line-height: \\6e ormal"),
        ("margin-left: auto", "margin-left: \\61 uto"),
        (
            "counter-increment: initial",
            "counter-increment: \\69 nitial",
        ),
        ("font-size: larger", "font-size: \\6c arger"),
        (
            "background-image: conic-gradient(red, blue)",
            "background-image: \\63 onic-gradient(red, blue)",
        ),
        (
            "letter-spacing: hypot(3px, 4px)",
            "letter-spacing: \\68 ypot(3px, 4px)",
        ),
        ("aspect-ratio: 1 / 2", "aspect-ratio: 1/**// 2"),
        (
            "aspect-ratio: 1 / calc(1 + 1)",
            "aspect-ratio: 1 /**// calc(1 + 1)",
        ),
        (
            "clip-path: polygon(0 0, 1px 1px)",
            "clip-path: polygon(0 /**/0, 1px 1px)",
        ),
        (
            "clip-path: ellipse(1px 2px)",
            "clip-path: ellipse(/**/1px 2px)",
        ),
    ];
    for (plain, rewritten) in cases {
        let (plain_styles, plain_id, _) = style(&format!("div {{ {plain} }}"));
        let (rewritten_styles, rewritten_id, _) = style(&format!("div {{ {rewritten} }}"));
        for prop in props {
            assert_eq!(
                serialized(&plain_styles, plain_id, prop),
                serialized(&rewritten_styles, rewritten_id, prop),
                "{rewritten}"
            );
        }
    }
    let (styles, id, _) = style("div { --x: \\6e ormal; line-height: var(--x) }");
    assert_eq!(custom_prop(&styles, id, "--x"), Some("\\6e ormal"));
    assert_eq!(serialized(&styles, id, "line-height"), "normal");
    let names = "div { --\\30: 1px; --a\\2e b: var(--\\30 ); --\\61 c: var(--a\\.b); margin-l\\65 ft: var(--ac) }";
    let (styles, id, _) = style(names);
    assert_eq!(custom_prop(&styles, id, "--a.b"), Some("1px"));
    assert_eq!(serialized(&styles, id, "margin-left"), "1px");
    let (styles, id, _) = style("div { margin-left: \\31 0px }");
    assert_eq!(serialized(&styles, id, "margin-left"), "0px");
}

#[test]
fn custom_property_accepts_cdo_and_cdc_tokens() {
    for value in ["<!--", "x <!--", "-->"] {
        let (styles, id, _) = style(&format!("div {{ --t: {value} }}"));
        assert_eq!(custom_prop(&styles, id, "--t"), Some(value), "{value}");
    }
    let (styles, id, _) = style("div { --t: x ! y }");
    assert_eq!(custom_prop(&styles, id, "--t"), None);
}

#[test]
fn computed_lengths_clamp_to_chrome_range() {
    let cases = [
        ("width: 1e30px", "width", "33554400px"),
        ("margin-left: -1e30px", "margin-left", "-33554400px"),
        ("width: 1e30em", "width", "33554400px"),
        ("width: calc(1e30px * 2)", "width", "33554400px"),
        ("width: calc(infinity * 1px)", "width", "33554400px"),
        ("width: calc(1e30px / 1e30)", "width", "1px"),
        ("width: 33554400px", "width", "33554400px"),
        ("width: 1e30%", "width", "1e30%"),
        ("border-top: 1e30px solid", "border-top-width", "33554400px"),
        ("letter-spacing: 1e30px", "letter-spacing", "33554400px"),
        ("font-size: 1e30px", "font-size", "10000px"),
        ("font-size: calc(infinity * 1px)", "font-size", "10000px"),
        ("font-size: 1e30em", "font-size", "10000px"),
        ("font-size: 1e30%", "font-size", "10000px"),
        ("font-size: 10000px", "font-size", "10000px"),
        ("font-size: 9999px", "font-size", "9999px"),
        ("zoom: 2; font-size: 1e30px", "font-size", "5000px"),
        ("zoom: 2; font-size: 4999px", "font-size", "4999px"),
        ("zoom: 0.5; font-size: 1e30px", "font-size", "10000px"),
        ("zoom: 2; font-size: 9000px", "font-size", "5000px"),
    ];
    for (decl, prop, expected) in cases {
        let (styles, id, _) = style(&format!("div {{ {decl} }}"));
        assert_eq!(serialized(&styles, id, prop), expected, "{decl}");
    }
    let (styles, id, _) = style("div { width: 33554400px }");
    assert_eq!(styles.pool.get(id).width, LengthPctAuto::Px(33_554_400.0));
    let (styles, id, _) = style("div { --x: 1e30px }");
    assert_eq!(custom_prop(&styles, id, "--x"), Some("1e30px"));
}

#[test]
fn app_region_none_computes_no_drag() {
    let (styles, id, _) = style("div { app-region: none }");
    assert_eq!(serialized(&styles, id, "app-region"), "no-drag");
    let (styles, id, _) = style("div { -webkit-app-region: none }");
    assert_eq!(serialized(&styles, id, "app-region"), "no-drag");
    let (styles, id, _) = style("div { app-region: drag }");
    assert_eq!(serialized(&styles, id, "app-region"), "drag");
    let (styles, id, _) = style("div {}");
    assert_eq!(serialized(&styles, id, "app-region"), "none");
}

#[test]
fn webkit_background_size_duplicates_single_value() {
    let cases = [
        ("-webkit-background-size: 10px", "10px 10px"),
        ("-webkit-background-size: 5%", "5% 5%"),
        (
            "-webkit-background-size: calc(1px + 5%)",
            "calc(5% + 1px) calc(5% + 1px)",
        ),
        ("-webkit-background-size: auto", "auto"),
        ("-webkit-background-size: 10px auto", "10px auto"),
        ("-webkit-background-size: 10px, 5%", "10px auto, 5% 5%"),
        ("background-size: 10px", "10px auto"),
    ];
    for (decl, expected) in cases {
        let (styles, id, _) = style(&format!("div {{ {decl} }}"));
        assert_eq!(
            serialized(&styles, id, "background-size"),
            expected,
            "{decl}"
        );
    }
}
