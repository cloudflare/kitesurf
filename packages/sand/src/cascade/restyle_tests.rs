// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Incremental restyle tests against a fresh resolve of the changed DOM.

use super::*;
use crate::computed::{CustomPropsId, Direction};
use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, TestDom};
use crate::selectors::PseudoElement::{After, Before, Marker};
use crate::test_support::CountingDom;

const KNOWN_WRONG: &[&str] = &[];

type Attrs = &'static [(&'static str, &'static str)];
struct NodeSpec(&'static str, usize, Attrs);

const fn n(tag: &'static str, parent: usize, attrs: Attrs) -> NodeSpec {
    NodeSpec(tag, parent, attrs)
}

#[derive(Clone, Copy)]
enum Change {
    Class(usize, &'static str),
    Attr(usize, &'static str, &'static str),
    AddChild(usize, &'static str, &'static str),
}

#[derive(Clone, Copy)]
enum Handler {
    Subtree,
    Class(&'static str),
    Attr(&'static str),
    Id(&'static str),
}

type Case = (
    &'static str,
    &'static str,
    &'static [NodeSpec],
    Change,
    Handler,
);

macro_rules! case {
    ($id:expr, $css:expr, $nodes:expr, $change:expr, $handler:expr) => {
        ($id, $css, $nodes, $change, $handler)
    };
}

const CASES: &[Case] = &[
    case! { "class-self", ".a { color: red }", &[n("div", 0, &[])], Change::Class(1, "a"), Handler::Class("a") },
    case! { "class-descendant", ".a .b { color: red }", &[n("div", 0, &[]), n("span", 1, &[("class", "b")])], Change::Class(1, "a"), Handler::Class("a") },
    case! { "class-child", ".a > .b { color: red }", &[n("div", 0, &[]), n("span", 1, &[("class", "b")])], Change::Class(1, "a"), Handler::Class("a") },
    case! { "class-next-sibling", ".a + .b { color: red }", &[n("div", 0, &[]), n("div", 1, &[("class", "b")])], Change::Class(1, "a"), Handler::Class("a") },
    case! { "class-subsequent-sibling", ".a ~ .b { color: red }", &[n("div", 0, &[]), n("div", 1, &[("class", "b")]), n("div", 1, &[("class", "b")])], Change::Class(1, "a"), Handler::Class("a") },
    case! { "class-is", ":is(.a) .b { color: red }", &[n("div", 0, &[]), n("span", 1, &[("class", "b")])], Change::Class(1, "a"), Handler::Class("a") },
    case! { "class-not", ":not(.a) .b { color: red }", &[n("div", 0, &[("class", "a")]), n("span", 1, &[("class", "b")])], Change::Class(1, ""), Handler::Class("a") },
    case! { "where-ancestor", ":where(.a) .b { color: red }", &[n("div", 0, &[]), n("span", 1, &[("class", "b")])], Change::Class(1, "a"), Handler::Class("a") },
    case! { "host-context-ancestor", ":host-context(.a) .b { color: red }", &[n("div", 0, &[]), n("span", 1, &[("class", "b")])], Change::Class(1, "a"), Handler::Class("a") },
    case! { "is-relative-sibling", ":is(.a + .b) .c { color: red }", &[n("div", 0, &[]), n("div", 1, &[("class", "b")]), n("span", 2, &[("class", "c")])], Change::Class(1, "a"), Handler::Class("a") },
    case! { "not-relative-sibling", ":not(.a + .b) .c { color: red }", &[n("div", 0, &[]), n("div", 1, &[("class", "b")]), n("span", 2, &[("class", "c")])], Change::Class(1, "a"), Handler::Class("a") },
    case! { "has-parent", ".p:has(.a) { color: red }", &[n("div", 0, &[("class", "p")]), n("span", 1, &[])], Change::Class(2, "a"), Handler::Class("a") },
    case! { "has-grandparent", ".g:has(.a) { color: red }", &[n("div", 0, &[("class", "g")]), n("div", 1, &[]), n("span", 2, &[])], Change::Class(3, "a"), Handler::Class("a") },
    case! { "has-next-sibling", ".b:has(+ .a) { color: red }", &[n("div", 0, &[("class", "b")]), n("div", 0, &[])], Change::Class(2, "a"), Handler::Class("a") },
    case! { "has-subsequent-sibling", ".b:has(~ .a) { color: red }", &[n("div", 0, &[("class", "b")]), n("div", 0, &[])], Change::Class(2, "a"), Handler::Class("a") },
    case! { "nth-child-of", "li:nth-child(2 of .a) { color: red }", &[n("ul", 0, &[]), n("li", 1, &[("class", "a")]), n("li", 1, &[]), n("li", 1, &[("class", "a")])], Change::Class(2, ""), Handler::Class("a") },
    case! { "scope-root", "@scope (.a) { .b { color: red } }", &[n("div", 0, &[]), n("span", 1, &[("class", "b")])], Change::Class(1, "a"), Handler::Class("a") },
    case! { "scope-limit", "@scope (.a) to (.c) { .b { color: red } }", &[n("div", 0, &[]), n("div", 1, &[("class", "b")]), n("div", 1, &[("class", "c")]), n("div", 3, &[("class", "b")])], Change::Class(1, "a"), Handler::Class("a") },
    case! { "attr-exists-descendant", "[data-x] .b { color: red }", &[n("div", 0, &[]), n("span", 1, &[("class", "b")])], Change::Attr(1, "data-x", "y"), Handler::Attr("data-x") },
    case! { "attr-value-descendant", "[data-x=y] .b { color: red }", &[n("div", 0, &[("data-x", "n")]), n("span", 1, &[("class", "b")])], Change::Attr(1, "data-x", "y"), Handler::Attr("data-x") },
    case! { "lang-ancestor", "div:lang(fr) .b { color: red }", &[n("div", 0, &[("lang", "en")]), n("span", 1, &[("class", "b")])], Change::Attr(1, "lang", "fr"), Handler::Attr("lang") },
    case! { "lang-next-sibling", "div:lang(fr) + .b { color: red }", &[n("div", 0, &[("lang", "en")]), n("span", 0, &[("class", "b")])], Change::Attr(1, "lang", "fr"), Handler::Attr("lang") },
    case! { "lang-has", ".p:has(:lang(fr)) { color: red }", &[n("div", 0, &[("class", "p")]), n("span", 1, &[("lang", "en")])], Change::Attr(2, "lang", "fr"), Handler::Attr("lang") },
    case! { "dir-ancestor", "div:dir(rtl) .b { color: red }", &[n("div", 0, &[("dir", "ltr")]), n("span", 1, &[("class", "b")])], Change::Attr(1, "dir", "rtl"), Handler::Attr("dir") },
    case! { "dir-scope-root", "@scope (:dir(rtl)) { .b { color: red } }", &[n("div", 0, &[("dir", "ltr")]), n("span", 1, &[("class", "b")])], Change::Attr(1, "dir", "rtl"), Handler::Attr("dir") },
    case! { "dir-input-value", "input:dir(rtl) { color: red }", &[n("input", 0, &[("dir", "auto"), ("value", "abc")])], Change::Attr(1, "value", "אבג"), Handler::Attr("value") },
    case! { "dir-input-type", "input:dir(ltr) { color: red }", &[n("div", 0, &[("dir", "rtl")]), n("input", 1, &[("type", "text")])], Change::Attr(2, "type", "tel"), Handler::Attr("type") },
    case! { "root-rem", "html { font-size: 20px } .big { font-size: 40px } p { width: 2rem }", &[n("html", 0, &[]), n("p", 1, &[])], Change::Class(1, "big"), Handler::Class("big") },
    case! { "custom-prop-descendant", ".theme { --accent: red } .child { color: var(--accent) }", &[n("div", 0, &[]), n("span", 1, &[("class", "child")])], Change::Class(1, "theme"), Handler::Class("theme") },
    case! { "container-type", ".cont { container-type: inline-size } @container (width < 500px) { .item { display: flex } }", &[n("div", 0, &[]), n("span", 1, &[("class", "item")])], Change::Class(1, "cont"), Handler::Class("cont") },
    case! { "before-ancestor-added", ".a .b::before { content: \"x\"; color: red }", &[n("div", 0, &[]), n("span", 1, &[("class", "b")])], Change::Class(1, "a"), Handler::Class("a") },
    case! { "before-ancestor-removed", ".a .b::before { content: \"x\"; color: red }", &[n("div", 0, &[("class", "a")]), n("span", 1, &[("class", "b")])], Change::Class(1, ""), Handler::Class("a") },
    case! { "subtree-class", ".a .b { color: red }", &[n("div", 0, &[]), n("span", 1, &[("class", "b")])], Change::Class(1, "a"), Handler::Subtree },
    case! { "math-depth-parent-style", ".a { math-depth: 4; math-style: compact } .c { math-depth: auto-add }", &[n("div", 0, &[]), n("span", 1, &[("class", "c")])], Change::Class(1, "a"), Handler::Class("a") },
    case! { "zoom-add-descendants", ".z { zoom: 2 } .c { width: 10px; font-size: 10px; margin-left: 5px }", &[n("div", 0, &[]), n("span", 1, &[("class", "c")])], Change::Class(1, "z"), Handler::Class("z") },
    case! { "zoom-remove-descendants", ".z { zoom: 2 } .c { width: 10px; font-size: 10px; margin-left: 5px }", &[n("div", 0, &[("class", "z")]), n("span", 1, &[("class", "c")])], Change::Class(1, ""), Handler::Class("z") },
    case! { "attr-decl-before", "div::before { content: attr(data-label) }", &[n("div", 0, &[("data-label", "a")])], Change::Attr(1, "data-label", "b"), Handler::Attr("data-label") },
    case! { "attr-decl-width", "div { width: attr(data-w type(<length>), 1px) }", &[n("div", 0, &[("data-w", "4px")])], Change::Attr(1, "data-w", "9px"), Handler::Attr("data-w") },
];

fn build_case(nodes: &[NodeSpec]) -> (TestDom, Vec<NodeId>) {
    let mut dom = TestDom::new();
    let mut ids = vec![dom.root()];
    for spec in nodes {
        let id = dom.create_element(spec.0);
        for &(name, value) in spec.2 {
            dom.set_attr(id, name, value);
        }
        dom.append_child(ids[spec.1], id);
        dom.set_container_size(id, (100.0, 0.0));
        ids.push(id);
    }
    (dom, ids)
}

fn apply_change(dom: &mut TestDom, ids: &[NodeId], change: Change) -> String {
    match change {
        Change::Class(target, value) => {
            dom.set_attr(ids[target], "class", value);
            format!("class of node {target} -> {value:?}")
        }
        Change::Attr(target, name, value) => {
            dom.set_attr(ids[target], name, value);
            format!("{name} of node {target} -> {value:?}")
        }
        Change::AddChild(target, tag, class) => {
            let child = dom.create_element(tag);
            dom.set_attr(child, "class", class);
            dom.append_child(ids[target], child);
            format!("append {tag}.{class} to node {target}")
        }
    }
}

fn run_case(
    id: &str,
    css: &str,
    nodes: &[NodeSpec],
    change_kind: Change,
    handler: Handler,
) -> Result<(), String> {
    let (mut dom, ids) = build_case(nodes);
    let cfg = SandConfig::default();
    let m = DefaultMediaEnv::default();
    let f = DefaultFontMetrics;
    let sheets = [css];
    let mut styles = resolve_document(&dom, &m, &f, &cfg, &sheets);
    let change = apply_change(&mut dom, &ids, change_kind);
    let index = build_rule_index(&cfg.ua_stylesheet, &sheets, &m, &cfg.limits);
    let env = resolve_env(&m, &f);
    let target = match change_kind {
        Change::Class(target, _) | Change::Attr(target, _, _) | Change::AddChild(target, _, _) => {
            target
        }
    };
    match handler {
        Handler::Subtree => {
            restyle_subtree(&dom, dom.root(), &mut styles, &m, &f, &index, &cfg);
        }
        Handler::Class(name) => {
            styles.restyle_for_class_change(&dom, &index, ids[target], name, env, &cfg.limits);
        }
        Handler::Attr(name) => {
            styles.restyle_for_attr_change(&dom, &index, ids[target], name, env, &cfg.limits);
        }
        Handler::Id(name) => {
            styles.restyle_for_id_change(&dom, &index, ids[target], name, env, &cfg.limits);
        }
    }
    let fresh = resolve_document(&dom, &m, &f, &cfg, &sheets);
    let names = custom_names(&sheets);
    compare_styles(&dom, &names, &styles, &fresh).map_err(|diff| {
        let dom_text = describe_dom(&dom);
        format!("case {id}: {change}\ncss: {css}\ndom: {dom_text}\n{diff}")
    })
}

#[test]
fn handwritten_restyle_cases_match_fresh() {
    let mut failures = Vec::new();
    for case in CASES {
        let (id, css, nodes, change_kind, handler) = *case;
        let listed = KNOWN_WRONG.contains(&id);
        match (run_case(id, css, nodes, change_kind, handler), listed) {
            (Ok(()), false) => {}
            (Ok(()), true) => failures.push(format!("{id}: listed in KNOWN_WRONG but passed")),
            (Err(diff), false) => failures.push(diff),
            (Err(_), true) => {}
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
fn dir_auto_siblings_do_not_share_styles() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let mut nodes = Vec::new();
    for text in ["abc", "אבג"] {
        let node = dom.create_element("div");
        dom.set_attr(node, "dir", "auto");
        dom.append_child(root, node);
        let text_node = dom.create_text(text);
        dom.append_child(node, text_node);
        nodes.push(node);
    }
    let (ltr, rtl) = (nodes[0], nodes[1]);
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let cfg = SandConfig::default();
    let css = ":dir(rtl) { color: rgb(255, 0, 0) }";
    let styles = resolve_document(&dom, &media, &fonts, &cfg, &[css]);
    let color = |node: NodeId| {
        styles
            .pool
            .serialize_property(styles.style_for(node.as_usize()), "color")
    };
    assert_eq!(color(rtl).as_deref(), Some("rgb(255, 0, 0)"));
    assert_ne!(color(ltr), color(rtl));
}

#[test]
fn inserted_text_restyles_an_auto_ancestor_and_its_siblings() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let auto = dom.create_element("div");
    dom.set_attr(auto, "dir", "auto");
    dom.append_child(root, auto);
    let child = dom.create_element("span");
    dom.append_child(auto, child);
    let next = dom.create_element("p");
    dom.append_child(root, next);
    let (media, fonts, cfg) = (
        DefaultMediaEnv::default(),
        DefaultFontMetrics,
        SandConfig::default(),
    );
    let css = "div:dir(rtl) + p { color: rgb(255, 0, 0) }";
    let mut styles = resolve_document(&dom, &media, &fonts, &cfg, &[css]);
    let before = styles.style_for(next.as_usize());
    let text_node = dom.create_text("אבג");
    dom.append_child(child, text_node);
    let index = build_rule_index(&cfg.ua_stylesheet, &[css], &media, &cfg.limits);
    restyle_subtree(&dom, child, &mut styles, &media, &fonts, &index, &cfg);
    let fresh = resolve_document(&dom, &media, &fonts, &cfg, &[css]);
    compare_styles(&dom, &[], &styles, &fresh).unwrap();
    assert_ne!(styles.style_for(next.as_usize()), before);
}

#[test]
fn child_dir_change_restyles_an_auto_ancestor() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let auto = dom.create_element("div");
    dom.set_attr(auto, "dir", "auto");
    dom.append_child(root, auto);
    let child = dom.create_element("span");
    dom.set_attr(child, "dir", "rtl");
    dom.append_child(auto, child);
    let text_node = dom.create_text("אבג");
    dom.append_child(child, text_node);
    let (media, fonts, cfg) = (
        DefaultMediaEnv::default(),
        DefaultFontMetrics,
        SandConfig::default(),
    );
    let css = "div:dir(rtl) { color: rgb(255, 0, 0) }";
    let mut styles = resolve_document(&dom, &media, &fonts, &cfg, &[css]);
    dom.set_attr(child, "dir", "none");
    let index = build_rule_index(&cfg.ua_stylesheet, &[css], &media, &cfg.limits);
    let env = resolve_env(&media, &fonts);
    styles.restyle_for_attr_change(&dom, &index, child, "dir", env, &cfg.limits);
    let fresh = resolve_document(&dom, &media, &fonts, &cfg, &[css]);
    compare_styles(&dom, &[], &styles, &fresh).unwrap();
    let color = styles
        .pool
        .serialize_property(styles.style_for(auto.as_usize()), "color");
    assert_eq!(color.as_deref(), Some("rgb(255, 0, 0)"));
}

#[test]
fn dir_auto_text_change_restyles_ancestors() {
    let mut dom = TestDom::new();
    let html = dom.create_element("html");
    dom.append_child(dom.root(), html);
    let auto = dom.create_element("div");
    dom.set_attr(auto, "dir", "auto");
    dom.append_child(html, auto);
    let text_node = dom.create_text("123");
    dom.append_child(auto, text_node);
    let css = ":dir(rtl) { color: rgb(255, 0, 0) }";
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let cfg = SandConfig::default();
    let mut styles = resolve_document(&dom, &media, &fonts, &cfg, &[css]);
    let inserted = dom.create_text("אבג");
    dom.append_child(auto, inserted);
    let index = build_rule_index(&cfg.ua_stylesheet, &[css], &media, &cfg.limits);
    restyle_subtree(&dom, inserted, &mut styles, &media, &fonts, &index, &cfg);
    let fresh = resolve_document(&dom, &media, &fonts, &cfg, &[css]);
    compare_styles(&dom, &[], &styles, &fresh).unwrap();
}

#[test]
fn auto_direction_sets_the_direction_property_and_follows_changes() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let mut nodes = Vec::new();
    for (tag, text) in [
        ("div", "123"),
        ("div", "אבג"),
        ("bdi", "abc"),
        ("bdi", "אבג"),
    ] {
        let node = dom.create_element(tag);
        if tag == "div" {
            dom.set_attr(node, "dir", "auto");
        }
        dom.append_child(root, node);
        let span = dom.create_element("span");
        dom.append_child(node, span);
        let text_node = dom.create_text(text);
        dom.append_child(span, text_node);
        nodes.push((node, span));
    }
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let cfg = SandConfig::default();
    let mut styles = resolve_document(&dom, &media, &fonts, &cfg, &[""]);
    let directions = |styles: &DocumentStyles| -> Vec<Direction> {
        let of = |node: NodeId| styles.pool.get(styles.style_for(node.as_usize())).direction;
        nodes.iter().map(|&(_, span)| of(span)).collect()
    };
    let (ltr, rtl) = (Direction::Ltr, Direction::Rtl);
    assert_eq!(directions(&styles), [ltr, rtl, ltr, rtl]);

    // The span stops counting for its parent, so the parent has no strong text left.
    let (auto, span) = nodes[1];
    dom.set_attr(span, "dir", "auto");
    let index = build_rule_index(&cfg.ua_stylesheet, &[""], &media, &cfg.limits);
    let env = resolve_env(&media, &fonts);
    styles.restyle_for_attr_change(&dom, &index, span, "dir", env, &cfg.limits);
    let auto_style = styles.pool.get(styles.style_for(auto.as_usize()));
    assert_eq!(auto_style.direction, ltr);

    let (_, first) = nodes[0];
    let inserted = dom.create_text("אבג");
    dom.append_child(first, inserted);
    restyle_subtree(&dom, first, &mut styles, &media, &fonts, &index, &cfg);
    assert_eq!(directions(&styles), [rtl, rtl, ltr, rtl]);
}

#[test]
fn owner_scoped_sheet_restyles_from_below_owner() {
    let (mut dom, ids) = build_case(&[
        n("section", 0, &[]),
        n("div", 1, &[("class", "b")]),
        n("div", 0, &[("class", "b")]),
    ]);
    let css = "@scope { .b { color: rgb(255, 0, 0) } }";
    let sheets = [AuthorSheet {
        css,
        owner: Some(ids[1]),
        resolve_url: None,
    }];
    let (media, fonts, cfg) = (
        DefaultMediaEnv::default(),
        DefaultFontMetrics,
        SandConfig::default(),
    );
    let mut styles = resolve_document_with_owners(&dom, &media, &fonts, &cfg, &sheets);
    let color = |styles: &DocumentStyles, node: NodeId| {
        styles
            .pool
            .serialize_property(styles.style_for(node.as_usize()), "color")
    };
    assert_eq!(color(&styles, ids[2]).as_deref(), Some("rgb(255, 0, 0)"));
    assert_ne!(color(&styles, ids[3]), color(&styles, ids[2]));
    dom.set_attr(ids[2], "class", "b c");
    let index = build_rule_index_with_owners(&cfg.ua_stylesheet, &sheets, &media, &cfg.limits);
    let env = resolve_env(&media, &fonts);
    styles.restyle_for_class_change(&dom, &index, ids[2], "b", env, &cfg.limits);
    let fresh = resolve_document_with_owners(&dom, &media, &fonts, &cfg, &sheets);
    compare_styles(&dom, &[], &styles, &fresh).unwrap();
    assert_eq!(color(&styles, ids[2]).as_deref(), Some("rgb(255, 0, 0)"));
    assert_ne!(color(&styles, ids[3]), color(&styles, ids[2]));
}

macro_rules! first_diff {
    ($left:expr, $right:expr, $($field:ident),+ $(,)?) => {
        $(if $left.$field != $right.$field {
            return Err(format!("{}: {:?} != {:?}", stringify!($field), $left.$field, $right.$field));
        })+
    };
}

fn compare_one(
    lp: &StylePool,
    ls: StyleId,
    rp: &StylePool,
    rs: StyleId,
    custom_names: &[String],
) -> Result<(), String> {
    let (lb, rb) = (*lp.get(ls), *rp.get(rs));
    first_diff! { lb, rb, display, position, float, clear, box_sizing, writing_mode, text_orientation, direction, width, height, margin, padding, border_width, overflow_x, overflow_y, flags, font_size, line_height, generic_family, font_weight, font_style, text_align, white_space, text_wrap, word_break, overflow_wrap, line_break }
    let lr = lp.rare_layout(lb.rare_layout);
    let rr = rp.rare_layout(rb.rare_layout);
    first_diff! { lr, rr, inset, min_width, min_height, max_width, max_height, aspect_ratio, z_index, order, flex_direction, flex_wrap, flex_grow, flex_shrink, flex_basis, align_items, align_self, align_content, justify_content, justify_items, justify_self, row_gap, column_gap, table_layout, border_collapse, border_spacing, caption_side, letter_spacing, word_spacing, text_indent, tab_size, list_style_type, list_style_name, column_count, column_width, orphans, widows, container_type, box_orient_vertical, line_clamp }
    let (lg, rg) = (lp.grid(lr.grid), rp.grid(rr.grid));
    if lg != rg {
        return Err(format!("grid: {lg:?} != {rg:?}"));
    }
    let left = lp.font_families(lr.container_name);
    let right = rp.font_families(rr.container_name);
    if left != right {
        return Err(format!("container_name: {left:?} != {right:?}"));
    }
    let (lpt, rpt) = (lp.paint(lb.paint), rp.paint(rb.paint));
    first_diff! { lpt, rpt, color, background_color, border_color, border_style, border_radius, opacity, visibility, mix_blend_mode, outline_width, outline_style, outline_color, outline_offset, text_decoration_line, text_decoration_color }
    if lp.effects(lpt.effects) != rp.effects(rpt.effects) {
        let (left, right) = (lp.effects(lpt.effects), rp.effects(rpt.effects));
        return Err(format!("effects: {left:?} != {right:?}"));
    }
    let (left, right) = (lp.ext_style(lb.ext), rp.ext_style(rb.ext));
    if left != right {
        return Err(format!("ext: {left:?} != {right:?}"));
    }
    let left = lp.serialize_property(ls, "content");
    let right = rp.serialize_property(rs, "content");
    if left != right {
        return Err(format!("content: {left:?} != {right:?}"));
    }
    let left = lp.font_families(lb.font_family);
    let right = rp.font_families(rb.font_family);
    if left != right {
        return Err(format!("font_family: {left:?} != {right:?}"));
    }
    for name in custom_names {
        let left = custom_value(lp, lb.custom_props, name);
        let right = custom_value(rp, rb.custom_props, name);
        if left != right {
            return Err(format!("custom property {name}: {left:?} != {right:?}"));
        }
    }
    Ok(())
}

fn custom_value<'a>(pool: &'a StylePool, id: CustomPropsId, name: &str) -> Option<&'a str> {
    let atom = pool.lookup_atom(name)?;
    pool.get_custom_prop(id, atom)
}

fn compare_styles<D: DomView>(
    dom: &D,
    custom_names: &[String],
    left: &DocumentStyles,
    right: &DocumentStyles,
) -> Result<(), String> {
    for index in 0..dom.node_count() {
        let ls = left.style_for(index);
        let rs = right.style_for(index);
        compare_one(&left.pool, ls, &right.pool, rs, custom_names)
            .map_err(|diff| format!("node {index}: {diff}"))?;
        for pseudo in [Before, After, Marker] {
            let lp = left.pseudo_style_for(index, pseudo);
            let rp = right.pseudo_style_for(index, pseudo);
            match (lp, rp) {
                (None, None) => {}
                (Some(lp), Some(rp)) => {
                    compare_one(&left.pool, lp, &right.pool, rp, custom_names)
                        .map_err(|diff| format!("node {index} {pseudo:?}: {diff}"))?;
                }
                _ => return Err(format!("node {index} {pseudo:?}: pseudo presence differs")),
            }
        }
    }
    Ok(())
}

fn custom_names(sheets: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    for token in sheets.iter().flat_map(|sheet| sheet.split(is_name)) {
        if token.starts_with("--") && !out.iter().any(|existing: &String| existing == token) {
            out.push(token.to_owned());
        }
    }
    out
}

fn describe_dom(dom: &TestDom) -> String {
    let mut out = String::new();
    for index in 0..dom.node_count() {
        let node = NodeId(index as u32);
        let parent = dom.parent(node).map_or(0, |p| p.as_usize());
        let tag = dom.tag_name(node).unwrap_or("#document");
        out.push_str(&format!("{index} parent={parent} {tag}"));
        dom.for_each_attr_name(node, |name: &str| {
            let value = dom.attr_value(node, name).unwrap_or("");
            out.push_str(&format!(" {name}={value:?}"));
        });
        out.push('\n');
    }
    out
}

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next_u64(&mut self) -> u64 {
        let mut value = self.0;
        value ^= value << 13;
        value ^= value >> 7;
        value ^= value << 17;
        self.0 = value;
        value
    }

    fn below(&mut self, limit: usize) -> usize {
        (self.next_u64() % limit as u64) as usize
    }

    fn chance(&mut self, numerator: usize, denominator: usize) -> bool {
        self.below(denominator) < numerator
    }
}

const CLASSES: [&str; 4] = ["a", "b", "c", "d"];
const TAGS: [&str; 3] = ["div", "p", "span"];
const IDS: [&str; 2] = ["n0", "n1"];
const DECLS: [&str; 8] = [
    "color: rgb(1, 2, 3); display: flex",
    "color: rgb(4, 5, 6); font-size: 24px",
    "display: grid; width: 2rem",
    "padding: 3px; color: rgb(7, 8, 9)",
    "--x: rgb(10, 11, 12); color: var(--x, rgb(13, 14, 15))",
    "font-size: 24px; width: 2rem",
    "background-color: rgb(16, 17, 18); opacity: 0.5",
    "display: inline-block; padding: 1px 2px",
];

fn cls(rng: &mut Rng) -> &'static str {
    CLASSES[rng.below(CLASSES.len())]
}

fn id_name(rng: &mut Rng) -> &'static str {
    IDS[rng.below(IDS.len())]
}

fn decl(rng: &mut Rng) -> &'static str {
    DECLS[rng.below(DECLS.len())]
}

fn random_selector(rng: &mut Rng) -> String {
    match rng.below(19) {
        0 => format!(".{}", cls(rng)),
        1 => format!(".{} .{}", cls(rng), cls(rng)),
        2 => format!(".{} > .{}", cls(rng), cls(rng)),
        3 => format!(".{} + .{}", cls(rng), cls(rng)),
        4 => format!(".{} ~ .{}", cls(rng), cls(rng)),
        5 => format!(":is(.{}) .{}", cls(rng), cls(rng)),
        6 => format!(":not(.{}) .{}", cls(rng), cls(rng)),
        7 => format!(".{}:has(.{})", cls(rng), cls(rng)),
        8 => format!(".{}:has(.{} .{})", cls(rng), cls(rng), cls(rng)),
        9 => format!(":nth-child(2 of .{})", cls(rng)),
        10 => format!("[data-x] .{}", cls(rng)),
        11 => format!("[data-x=y] .{}", cls(rng)),
        12 => format!(":lang(fr) .{}", cls(rng)),
        13 => format!("{} .{}", TAGS[rng.below(TAGS.len())], cls(rng)),
        15 => format!("#{}", id_name(rng)),
        16 => format!("#{} .{}", id_name(rng), cls(rng)),
        17 => format!(".{} #{}", cls(rng), id_name(rng)),
        18 => format!(".{}:has(+ .{})", cls(rng), cls(rng)),
        _ => format!(".{} .{} .{}", cls(rng), cls(rng), cls(rng)),
    }
}

fn random_sheet(rng: &mut Rng) -> String {
    let mut css = String::new();
    let count = 1 + rng.below(12);
    for _ in 0..count {
        let rule = match rng.below(16) {
            0..=9 => format!("{} {{ {} }}", random_selector(rng), decl(rng)),
            10 => {
                let (a, b, d) = (cls(rng), cls(rng), decl(rng));
                format!("@scope (.{a}) {{ .{b} {{ {d} }} }}")
            }
            11 => {
                let (a, b, c, d) = (cls(rng), cls(rng), cls(rng), decl(rng));
                format!("@scope (.{a}) to (.{b}) {{ .{c} {{ {d} }} }}")
            }
            12 => {
                let (a, d) = (cls(rng), decl(rng));
                format!("@container (width < 500px) {{ .{a} {{ {d} }} }}")
            }
            13 => format!(".{} {{ container-type: inline-size }}", cls(rng)),
            14 => {
                let (a, b, d) = (cls(rng), cls(rng), decl(rng));
                format!(".{a} .{b}::before {{ content: \"x\"; {d} }}")
            }
            _ => format!("html, .{} {{ font-size: 24px }}", cls(rng)),
        };
        css.push_str(&rule);
        css.push('\n');
    }
    css
}

fn random_tree(rng: &mut Rng) -> (TestDom, Vec<NodeId>) {
    let mut dom = TestDom::new();
    let mut elements = Vec::new();
    let count = 1 + rng.below(40);
    for _ in 0..count {
        let element = dom.create_element(TAGS[rng.below(TAGS.len())]);
        let pick = rng.below(elements.len() + 1);
        let parent = elements.get(pick).copied().unwrap_or(dom.root());
        dom.append_child(parent, element);
        let classes: Vec<&str> = CLASSES
            .iter()
            .copied()
            .filter(|_| rng.chance(1, 3))
            .collect();
        if !classes.is_empty() {
            dom.set_attr(element, "class", &classes.join(" "));
        }
        if rng.chance(1, 2) {
            let value = if rng.chance(1, 2) { "y" } else { "n" };
            dom.set_attr(element, "data-x", value);
        }
        if rng.chance(1, 4) {
            let value = if rng.chance(1, 2) { "fr" } else { "en" };
            dom.set_attr(element, "lang", value);
        }
        if rng.chance(1, 3) {
            let value = id_name(rng);
            dom.set_attr(element, "id", value);
        }
        let width = 40.0 + rng.below(500) as f32;
        dom.set_container_size(element, (width, 0.0));
        elements.push(element);
    }
    (dom, elements)
}

fn toggle_class(dom: &mut TestDom, node: NodeId, class: &str) -> String {
    let current = dom.attr_value(node, "class").unwrap_or("").to_owned();
    let mut classes: Vec<&str> = current.split_ascii_whitespace().collect();
    if let Some(position) = classes.iter().position(|item| *item == class) {
        classes.remove(position);
    } else {
        classes.push(class);
    }
    let value = classes.join(" ");
    dom.set_attr(node, "class", &value);
    format!("node {} class -> {value:?}", node.as_usize())
}

fn remove_class(
    dom: &mut TestDom,
    rng: &mut Rng,
    elements: &[NodeId],
) -> (NodeId, Option<&'static str>) {
    let start = rng.below(elements.len());
    for offset in 0..elements.len() {
        let node = elements[(start + offset) % elements.len()];
        for class in CLASSES {
            if dom.has_class(node, class, false) {
                return (node, Some(class));
            }
        }
    }
    (elements[start], None)
}

const RANDOM_SEED: u64 = 0x5eed_1234_abcd_ef01;

fn run_random_page(seed: u64) -> Result<(), String> {
    let mut rng = Rng::new(seed);
    let (mut dom, elements) = random_tree(&mut rng);
    let css = random_sheet(&mut rng);
    let config = SandConfig::default();
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let sheets = [css.as_str()];
    let mut styles = resolve_document(&dom, &media, &fonts, &config, &sheets);
    let index = build_rule_index(&config.ua_stylesheet, &sheets, &media, &config.limits);
    let env = resolve_env(&media, &fonts);
    let names = custom_names(&sheets);
    for step in 0..5 {
        let target = elements[rng.below(elements.len())];
        let change = match rng.below(5) {
            0 => {
                let class = cls(&mut rng);
                let change = toggle_class(&mut dom, target, class);
                styles.restyle_for_class_change(&dom, &index, target, class, env, &config.limits);
                change
            }
            1 => {
                let (node, class) = remove_class(&mut dom, &mut rng, &elements);
                if let Some(class) = class {
                    let change = toggle_class(&mut dom, node, class);
                    styles.restyle_for_class_change(&dom, &index, node, class, env, &config.limits);
                    change
                } else {
                    let class = cls(&mut rng);
                    let change = toggle_class(&mut dom, node, class);
                    styles.restyle_for_class_change(&dom, &index, node, class, env, &config.limits);
                    change
                }
            }
            2 => {
                let old = dom.id_str(target).map(str::to_owned);
                let new_id = id_name(&mut rng);
                dom.set_attr(target, "id", new_id);
                if let Some(old) = old.as_deref() {
                    if old != new_id {
                        styles.restyle_for_id_change(
                            &dom,
                            &index,
                            target,
                            old,
                            env,
                            &config.limits,
                        );
                    }
                }
                styles.restyle_for_id_change(&dom, &index, target, new_id, env, &config.limits);
                format!("node {} id {old:?} -> {new_id:?}", target.as_usize())
            }
            3 => {
                let value = if dom.attr_value(target, "data-x") == Some("y") {
                    "n"
                } else {
                    "y"
                };
                dom.set_attr(target, "data-x", value);
                styles.restyle_for_attr_change(&dom, &index, target, "data-x", env, &config.limits);
                format!("node {} data-x -> {value:?}", target.as_usize())
            }
            _ => {
                let value = if dom.attr_value(target, "lang") == Some("fr") {
                    "en"
                } else {
                    "fr"
                };
                dom.set_attr(target, "lang", value);
                styles.restyle_for_attr_change(&dom, &index, target, "lang", env, &config.limits);
                format!("node {} lang -> {value:?}", target.as_usize())
            }
        };
        let fresh = resolve_document(&dom, &media, &fonts, &config, &sheets);
        compare_styles(&dom, &names, &styles, &fresh).map_err(|diff| {
            let tree = describe_dom(&dom);
            format!("step {step}: {change}\ncss:\n{css}\ntree:\n{tree}\n{diff}")
        })?;
    }
    Ok(())
}

#[test]
fn ordinary_class_change_stays_local() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let wrap = dom.create_element("div");
    dom.append_child(root, wrap);
    let target = dom.create_element("div");
    dom.append_child(wrap, target);
    let child = dom.create_element("span");
    dom.set_attr(child, "class", "b");
    dom.append_child(target, child);
    let sibling = dom.create_element("div");
    dom.set_attr(sibling, "class", "c");
    dom.append_child(wrap, sibling);
    let other = dom.create_element("div");
    dom.append_child(root, other);
    for _ in 0..50 {
        let node = dom.create_element("div");
        dom.append_child(other, node);
    }
    let css = ".a { color: red } .a .b { color: blue } .a + .c { color: green }";
    let cfg = SandConfig::default();
    let m = DefaultMediaEnv::default();
    let f = DefaultFontMetrics;
    let sheets = [css];
    let mut styles = resolve_document(&dom, &m, &f, &cfg, &sheets);
    dom.set_attr(target, "class", "a");
    let index = build_rule_index(&cfg.ua_stylesheet, &sheets, &m, &cfg.limits);
    let env = resolve_env(&m, &f);
    let count = styles.restyle_for_class_change(&dom, &index, target, "a", env, &cfg.limits);
    assert!(count < 10, "restyled {count} elements");
}

#[test]
fn has_class_change_restyles_document() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let grandparent = dom.create_element("div");
    dom.set_attr(grandparent, "class", "g");
    dom.append_child(root, grandparent);
    let parent = dom.create_element("div");
    dom.append_child(grandparent, parent);
    let target = dom.create_element("span");
    dom.append_child(parent, target);
    let other = dom.create_element("div");
    dom.append_child(root, other);
    let css = ".g:has(.a) { color: red }";
    let cfg = SandConfig::default();
    let m = DefaultMediaEnv::default();
    let f = DefaultFontMetrics;
    let sheets = [css];
    let mut styles = resolve_document(&dom, &m, &f, &cfg, &sheets);
    dom.set_attr(target, "class", "a");
    let index = build_rule_index(&cfg.ua_stylesheet, &sheets, &m, &cfg.limits);
    let env = resolve_env(&m, &f);
    let count = styles.restyle_for_class_change(&dom, &index, target, "a", env, &cfg.limits);
    assert_eq!(count, dom.node_count());
}

#[test]
fn style_attribute_change_restyles_style_selectors() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let section = dom.create_element("section");
    dom.append_child(root, section);
    let first = dom.create_element("div");
    dom.append_child(section, first);
    let next = dom.create_element("p");
    dom.append_child(section, next);
    let (media, fonts, cfg) = (
        DefaultMediaEnv::default(),
        DefaultFontMetrics,
        SandConfig::default(),
    );
    let css = "div[style] + p { color: rgb(255, 0, 0) } \
               section:has(> div[style]) { color: rgb(0, 0, 255) }";
    let mut styles = resolve_document(&dom, &media, &fonts, &cfg, &[css]);
    dom.set_attr(first, "style", "color: green");
    let index = build_rule_index(&cfg.ua_stylesheet, &[css], &media, &cfg.limits);
    let env = resolve_env(&media, &fonts);
    styles.restyle_for_attr_change(&dom, &index, first, "style", env, &cfg.limits);
    let fresh = resolve_document(&dom, &media, &fonts, &cfg, &[css]);
    compare_styles(&dom, &[], &styles, &fresh).unwrap();
    let color = |node: NodeId| {
        styles
            .pool
            .serialize_property(styles.style_for(node.as_usize()), "color")
    };
    assert_eq!(color(next).as_deref(), Some("rgb(255, 0, 0)"));
    assert_eq!(color(section).as_deref(), Some("rgb(0, 0, 255)"));
}

#[test]
fn style_attribute_change_without_style_rules_restyles_the_subtree() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let div = dom.create_element("div");
    dom.append_child(root, div);
    let child = dom.create_element("span");
    dom.append_child(div, child);
    let (media, fonts, cfg) = (
        DefaultMediaEnv::default(),
        DefaultFontMetrics,
        SandConfig::default(),
    );
    let css = "div { color: rgb(255, 0, 0) }";
    let mut styles = resolve_document(&dom, &media, &fonts, &cfg, &[css]);
    dom.set_attr(div, "style", "color: green");
    let index = build_rule_index(&cfg.ua_stylesheet, &[css], &media, &cfg.limits);
    let env = resolve_env(&media, &fonts);
    let count = styles.restyle_for_attr_change(&dom, &index, div, "style", env, &cfg.limits);
    assert_eq!(count, 2);
}

#[test]
fn dir_change_away_from_rtl_restyles_siblings() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let wrap = dom.create_element("div");
    dom.append_child(root, wrap);
    let a = dom.create_element("div");
    dom.set_attr(a, "dir", "rtl");
    dom.append_child(wrap, a);
    let b = dom.create_element("div");
    dom.append_child(wrap, b);
    let (media, fonts, cfg) = (
        DefaultMediaEnv::default(),
        DefaultFontMetrics,
        SandConfig::default(),
    );
    let css = "div:dir(rtl) + div { color: rgb(255, 0, 0) }";
    let mut styles = resolve_document(&dom, &media, &fonts, &cfg, &[css]);
    dom.set_attr(a, "dir", "ltr");
    let index = build_rule_index(&cfg.ua_stylesheet, &[css], &media, &cfg.limits);
    restyle_subtree(&dom, a, &mut styles, &media, &fonts, &index, &cfg);
    let fresh = resolve_document(&dom, &media, &fonts, &cfg, &[css]);
    compare_styles(&dom, &[], &styles, &fresh).unwrap();
    assert_eq!(
        styles
            .pool
            .serialize_property(styles.style_for(b.as_usize()), "color")
            .as_deref(),
        Some("rgb(0, 0, 0)")
    );
}

#[test]
fn part_attribute_change_restyles_part() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let host = dom.create_element("x-host");
    dom.append_child(root, host);
    let shadow = dom.create_element("span");
    dom.set_attr(shadow, "part", "bar");
    dom.append_child(host, shadow);
    let css = "::part(foo) { color: red } ::part(bar) { color: blue }";
    let cfg = SandConfig::default();
    let m = DefaultMediaEnv::default();
    let f = DefaultFontMetrics;
    let sheets = [css];
    let mut styles = resolve_document(&dom, &m, &f, &cfg, &sheets);
    dom.set_attr(shadow, "part", "foo");
    let view = CountingDom {
        dom: &dom,
        shadow_child: Some((shadow, host)),
        has_shadow_roots: true,
        ..CountingDom::new(&dom)
    };
    let index = build_rule_index(&cfg.ua_stylesheet, &sheets, &m, &cfg.limits);
    let env = resolve_env(&m, &f);
    styles.restyle_for_attr_change(&view, &index, shadow, "part", env, &cfg.limits);
    let fresh = resolve_document(&view, &m, &f, &cfg, &sheets);
    compare_styles(&view, &[], &styles, &fresh).unwrap();
}

#[test]
fn random_restyles_match_fresh() {
    let mut failures = Vec::new();
    for page in 0..300u64 {
        let seed = RANDOM_SEED.wrapping_add(page.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        if let Err(detail) = run_random_page(seed) {
            failures.push((seed, detail));
        }
    }
    if failures.is_empty() {
        return;
    }
    let mut message = format!("{} of 300 random restyles differ", failures.len());
    for (seed, detail) in failures.iter().take(5) {
        message.push_str(&format!("\nseed {seed:#x}:\n{detail}"));
    }
    panic!("{message}");
}

const RESTYLE_SUBJECTS: [(&str, &str, Attrs); 9] = [
    ("class", ".a", &[("class", "peer")]),
    ("id", "#a", &[("class", "peer")]),
    ("attr", "[a]", &[("class", "peer")]),
    ("attr-i", "[a*=\"x\" i]", &[("class", "peer"), ("a", "q")]),
    ("lang", ":lang(fr)", &[("class", "peer"), ("lang", "en")]),
    ("empty", ":empty", &[("class", "peer")]),
    ("nth", ":nth-child(2 of .a)", &[("class", "peer")]),
    ("not", ":not(.a)", &[("class", "peer")]),
    ("is", ":is(.a)", &[("class", "peer")]),
];
const RESTYLE_RELATIONS: [&str; 12] = [
    "self",
    "descendant",
    "child",
    "next",
    "subsequent",
    "has-descendant",
    "has-child",
    "has-next",
    "has-subsequent",
    "scope-root",
    "scope-limit",
    "host-context",
];
const RESTYLE_DECLS: [(&str, &str); 6] = [
    ("color", "color: rgb(1, 2, 3)"),
    ("custom-child", "--accent: rgb(4, 5, 6)"),
    ("font-units", "font-size: 1.5em; width: 2rem; height: 2rlh"),
    ("container-units", "width: 20cqw"),
    ("sibling-index", "width: calc(4px * sibling-index())"),
    ("style-query", "color: rgb(7, 8, 9)"),
];
fn push_spec(nodes: &mut Vec<NodeSpec>, tag: &'static str, parent: usize, attrs: Attrs) -> usize {
    nodes.push(NodeSpec(tag, parent, attrs));
    nodes.len()
}

fn subject_change(form: usize, subject: usize) -> (Change, Handler) {
    match form {
        0 => (Change::Class(subject, "peer a"), Handler::Class("a")),
        1 => (Change::Attr(subject, "id", "a"), Handler::Id("a")),
        2 => (Change::Attr(subject, "a", "v"), Handler::Attr("a")),
        3 => (Change::Attr(subject, "a", "X"), Handler::Attr("a")),
        4 => (Change::Attr(subject, "lang", "fr"), Handler::Attr("lang")),
        5 => (
            Change::AddChild(subject, "span", "reader"),
            Handler::Subtree,
        ),
        _ => (Change::Class(subject, "peer a"), Handler::Class("a")),
    }
}
fn build_restyle_case(
    form: usize,
    rel: usize,
    decl_kind: usize,
) -> (Vec<NodeSpec>, Change, Handler, String) {
    let (_, subject_sel, peer_attrs) = RESTYLE_SUBJECTS[form];
    let mut nodes = Vec::new();
    let cont = push_spec(&mut nodes, "div", 0, &[("class", "cont")]);
    let nth = form == 6;
    let subject;
    let selector;
    if (5..=8).contains(&rel) {
        let host = if rel == 7 && nth {
            let _ = push_spec(&mut nodes, "div", cont, &[("class", "a")]);
            push_spec(&mut nodes, "div", cont, &[("class", "host")])
        } else {
            push_spec(&mut nodes, "div", cont, &[("class", "host")])
        };
        let (parent, comb) = match rel {
            5 => (host, ""),
            6 => (host, "> "),
            7 => (cont, "+ "),
            _ => (cont, "~ "),
        };
        if nth && rel != 7 {
            let extra_parent = if rel == 8 { cont } else { host };
            let _ = push_spec(&mut nodes, "div", extra_parent, &[("class", "a")]);
        }
        subject = push_spec(&mut nodes, "div", parent, peer_attrs);
        let _ = push_spec(&mut nodes, "div", parent, peer_attrs);
        let _ = push_spec(&mut nodes, "div", parent, peer_attrs);
        if decl_kind == 1 {
            let _ = push_spec(&mut nodes, "span", host, &[("class", "reader")]);
        }
        selector = format!(".host:has({comb}{subject_sel})");
    } else {
        let mut parent = cont;
        if matches!(rel, 1 | 2 | 11) {
            parent = push_spec(&mut nodes, "div", cont, &[("class", "anc")]);
        } else if matches!(rel, 3 | 4) {
            let prev_attrs: Attrs = if rel == 3 && nth {
                &[("class", "prev a")]
            } else {
                &[("class", "prev")]
            };
            let _ = push_spec(&mut nodes, "div", cont, prev_attrs);
        } else if matches!(rel, 9 | 10) {
            parent = push_spec(&mut nodes, "div", cont, &[("class", "scope")]);
            if rel == 10 {
                let _ = push_spec(&mut nodes, "div", parent, &[("class", "limit")]);
            }
        }
        if nth && rel != 3 {
            let _ = push_spec(&mut nodes, "div", parent, &[("class", "a")]);
        }
        subject = push_spec(&mut nodes, "div", parent, peer_attrs);
        let second = push_spec(&mut nodes, "div", parent, peer_attrs);
        let third = push_spec(&mut nodes, "div", parent, peer_attrs);
        if decl_kind == 1 && form != 5 {
            for peer in [subject, second, third] {
                let _ = push_spec(&mut nodes, "span", peer, &[("class", "reader")]);
            }
        }
        selector = match rel {
            0 => subject_sel.to_owned(),
            1 => format!(".anc {subject_sel}"),
            2 => format!(".anc > {subject_sel}"),
            3 => format!(".prev + {subject_sel}"),
            4 => format!(".prev ~ {subject_sel}"),
            9 | 10 => subject_sel.to_owned(),
            _ => format!(":host-context(.anc) {subject_sel}"),
        };
    }
    let (_, body) = RESTYLE_DECLS[decl_kind];
    let rule = match rel {
        9 => format!("@scope (.scope) {{ {selector} {{ {body} }} }}"),
        10 => format!("@scope (.scope) to (.limit) {{ {selector} {{ {body} }} }}"),
        _ => format!("{selector} {{ {body} }}"),
    };
    let rule = if decl_kind == 5 {
        format!("@container style(--theme: red) {{ {rule} }}")
    } else {
        rule
    };
    let css = format!(
        ".cont {{ container-type: inline-size; --theme: red }}\n\
         .reader {{ color: var(--accent) }}\n{rule}"
    );
    let (change, handler) = subject_change(form, subject);
    (nodes, change, handler, css)
}

fn run_seeded_restyle(seed: u64) -> Result<(), String> {
    let forms = RESTYLE_SUBJECTS.len() as u64;
    let rels = RESTYLE_RELATIONS.len() as u64;
    let form = (seed % forms) as usize;
    let rel = ((seed / forms) % rels) as usize;
    let decl_kind = ((seed / (forms * rels)) % RESTYLE_DECLS.len() as u64) as usize;
    let (nodes, change, handler, css) = build_restyle_case(form, rel, decl_kind);
    let id = format!(
        "{} x {} x {}",
        RESTYLE_SUBJECTS[form].0, RESTYLE_RELATIONS[rel], RESTYLE_DECLS[decl_kind].0
    );
    run_case(&id, &css, &nodes, change, handler)
}

#[test]
fn seeded_restyle_product_matches_fresh() {
    let total = (RESTYLE_SUBJECTS.len() * RESTYLE_RELATIONS.len() * RESTYLE_DECLS.len()) as u64;
    let mut failures = Vec::new();
    for seed in 0..total {
        if let Err(detail) = run_seeded_restyle(seed) {
            failures.push((seed, detail));
        }
    }
    if failures.is_empty() {
        return;
    }
    let mut message = format!("{} of {total} seeded restyles differ", failures.len());
    for (seed, detail) in failures.iter().take(5) {
        message.push_str(&format!("\nseed {seed}:\n{detail}"));
    }
    panic!("{message}");
}
