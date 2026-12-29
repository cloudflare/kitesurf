// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Nested selector resolution against a fresh style pass.

use super::*;
use crate::computed::Rgba8;
use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, NodeId, TestDom};
use rustc_hash::FxHashSet;

const RED: Rgba8 = Rgba8::rgba(255, 0, 0, 255);
const BLUE: Rgba8 = Rgba8::rgba(0, 0, 255, 255);
const BLACK: Rgba8 = Rgba8::BLACK;
const GREEN: Rgba8 = Rgba8::rgba(0, 128, 0, 255);

type Attrs = &'static [(&'static str, &'static str)];
type Spec = (&'static str, usize, Attrs);
type Check = (usize, Rgba8);
type Case = (
    &'static str,
    &'static str,
    &'static [Spec],
    &'static [Check],
);

fn element(dom: &mut TestDom, parent: NodeId, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
    let node = dom.create_element(tag);
    for &(name, value) in attrs {
        dom.set_attr(node, name, value);
    }
    dom.append_child(parent, node);
    dom.set_container_size(node, (100.0, 0.0));
    node
}

fn build_dom(nodes: &[Spec]) -> (TestDom, Vec<NodeId>) {
    let mut dom = TestDom::new();
    let mut ids = vec![dom.root()];
    for &(tag, parent, attrs) in nodes {
        let node = element(&mut dom, ids[parent], tag, attrs);
        ids.push(node);
    }
    (dom, ids)
}

fn color_of(styles: &DocumentStyles, node: NodeId) -> Rgba8 {
    let boxed = styles.pool.get(styles.style_for(node.as_usize()));
    styles
        .pool
        .color_rgba8(styles.pool.paint(boxed.paint).color)
}

const CASES: &[Case] = &[
    ("amp-descendant", ".p { & .a { color: rgb(255, 0, 0) } }", &[("div", 0, &[("class", "p")]), ("span", 1, &[("class", "a")])], &[(2, RED)]),
    ("amp-ancestor", ".p { .a & { color: rgb(255, 0, 0) } }", &[("div", 0, &[("class", "a")]), ("div", 1, &[("class", "p")]), ("div", 0, &[("class", "p")])], &[(2, RED), (3, BLACK)]),
    ("amp-compound", ".p { &.a { color: rgb(255, 0, 0) } }", &[("div", 0, &[("class", "p a")]), ("div", 0, &[("class", "p")])], &[(1, RED), (2, BLACK)]),
    ("amp-child", ".p { & > .a { color: rgb(255, 0, 0) } }", &[("div", 0, &[("class", "p")]), ("span", 1, &[("class", "a")]), ("div", 1, &[]), ("span", 3, &[("class", "a")])], &[(2, RED), (4, BLACK)]),
    ("not-amp", ".p { :not(&) { color: rgb(255, 0, 0) } }", &[("div", 0, &[("class", "p")]), ("span", 1, &[("class", "x")])], &[(2, RED), (1, BLACK)]),
    ("has-amp", ".p { :has(&) { color: rgb(255, 0, 0) } }", &[("div", 0, &[("class", "outer")]), ("div", 1, &[("class", "p")]), ("div", 0, &[("class", "p")])], &[(1, RED), (3, BLACK)]),
    ("amp-amp", ".a, .b { & & { color: rgb(255, 0, 0) } }", &[("div", 0, &[("class", "a")]), ("span", 1, &[("class", "b")]), ("span", 0, &[("class", "b")])], &[(2, RED), (3, BLACK)]),
    ("amp-is", ".p { &:is(.x, &) { color: rgb(255, 0, 0) } }", &[("div", 0, &[("class", "p")]), ("div", 0, &[("class", "x")])], &[(1, RED), (2, BLACK)]),
    ("leading-combinator", ".p { > .a { color: rgb(255, 0, 0) } }", &[("div", 0, &[("class", "p")]), ("span", 1, &[("class", "a")]), ("div", 1, &[]), ("span", 3, &[("class", "a")])], &[(2, RED), (4, BLACK)]),
    ("parent-list-specificity", ".a, #b { & .c { color: rgb(255, 0, 0) } } .x.y .c { color: rgb(0, 0, 255) }", &[("div", 0, &[("class", "a x y")]), ("span", 1, &[("class", "c")])], &[(2, RED)]),
    ("parent-pseudo-nothing", ".a::before { .b { color: rgb(255, 0, 0) } }", &[("div", 0, &[("class", "a")]), ("span", 1, &[("class", "b")])], &[(2, BLACK)]),
    ("parent-pseudo-amp-nothing", ".a::before { & { color: rgb(255, 0, 0) } }", &[("div", 0, &[("class", "a")])], &[(1, BLACK)]),
    ("media-between", ".p { @media screen { & .a { color: rgb(255, 0, 0) } } }", &[("div", 0, &[("class", "p")]), ("span", 1, &[("class", "a")])], &[(2, RED)]),
    ("media-false", ".p { @media print { & .a { color: rgb(255, 0, 0) } } }", &[("div", 0, &[("class", "p")]), ("span", 1, &[("class", "a")])], &[(2, BLACK)]),
    ("layer-between", ".p { @layer base { & .a { color: rgb(255, 0, 0) } } }", &[("div", 0, &[("class", "p")]), ("span", 1, &[("class", "a")])], &[(2, RED)]),
    ("container-between", ".p { container-type: inline-size; @container (min-width: 0px) { & .a { color: rgb(255, 0, 0) } } }", &[("div", 0, &[("class", "p")]), ("span", 1, &[("class", "a")])], &[(2, RED)]),
    ("container-false", ".p { container-type: inline-size; @container (min-width: 1000px) { & .a { color: rgb(255, 0, 0) } } }", &[("div", 0, &[("class", "p")]), ("span", 1, &[("class", "a")])], &[(2, BLACK)]),
    ("supports-between", ".p { @supports (color: red) { & .a { color: rgb(255, 0, 0) } } }", &[("div", 0, &[("class", "p")]), ("span", 1, &[("class", "a")])], &[(2, RED)]),
    ("scope-between", ".p { @scope (.card) { & .a { color: rgb(255, 0, 0) } } }", &[("div", 0, &[("class", "card")]), ("div", 1, &[("class", "p")]), ("span", 2, &[("class", "a")]), ("div", 0, &[("class", "p")]), ("span", 4, &[("class", "a")])], &[(3, RED), (5, BLACK)]),
    ("bare-decl-before", ".p { color: rgb(255, 0, 0); &.a { color: rgb(0, 0, 255) } }", &[("div", 0, &[("class", "p a")])], &[(1, BLUE)]),
    ("bare-decl-after", ".p { & { color: rgb(0, 0, 255) } color: rgb(255, 0, 0) }", &[("div", 0, &[("class", "p a")])], &[(1, RED)]),
    ("compiled-trailing-decl", "* { #t& { color: rgb(255, 0, 0); .t { color: rgb(0, 0, 255) } color: rgb(0, 128, 0) } }", &[("div", 0, &[("id", "t")]), ("span", 1, &[("class", "t")]), ("div", 0, &[])], &[(1, GREEN), (2, BLUE), (3, BLACK)]),
    ("parent-list-not-media", ".t { color: rgb(0, 0, 0) } :is(.a, #p) { .zz, .t { @media all { :not(&) { color: rgb(255, 0, 0) } } } }", &[("div", 0, &[("class", "a")]), ("span", 1, &[("class", "t")]), ("span", 1, &[("class", "other")])], &[(2, BLACK), (3, RED)]),
    ("decl-order", ".p { color: rgb(255, 0, 0); color: rgb(0, 0, 255) }", &[("div", 0, &[("class", "p")])], &[(1, BLUE)]),
    ("decl-important", ".p { color: rgb(0, 0, 255) !important; color: rgb(255, 0, 0) }", &[("div", 0, &[("class", "p")])], &[(1, BLUE)]),
    ("parent-pseudo-specificity", ".a::before, .b { & .c { color: rgb(255, 0, 0) } } .x .c { color: rgb(0, 0, 255) }", &[("div", 0, &[("class", "b")]), ("div", 1, &[("class", "x")]), ("span", 2, &[("class", "c")])], &[(3, BLUE)]),
    ("scope-escaped-non-ascii", "@scope (.card) { .caf\\é { color: rgb(255, 0, 0) } }", &[("div", 0, &[("class", "card")]), ("span", 1, &[("class", "café")]), ("span", 1, &[("class", "caf")])], &[(2, RED), (3, BLACK)]),
    ("scope-compiled-parent-text", "@scope (.card) { .p { div& { color: rgb(255, 0, 0) } } }", &[("div", 0, &[("class", "card")]), ("div", 1, &[("class", "p")]), ("div", 0, &[("class", "p")])], &[(2, RED), (3, BLACK)]),
    ("comment-between", "/* , & ::before */ .p { & /* & */ .a { color: rgb(255, 0, 0) } }", &[("div", 0, &[("class", "p")]), ("span", 1, &[("class", "a")])], &[(2, RED)]),
    ("string-amp", ".p { [data-v=\"a&b\"] { color: rgb(255, 0, 0) } }", &[("div", 0, &[("class", "p")]), ("span", 1, &[("data-v", "a&b")]), ("span", 0, &[("data-v", "a&b")])], &[(2, RED), (3, BLACK)]),
    ("escape-amp", ".p { .a\\&b { color: rgb(255, 0, 0) } }", &[("div", 0, &[("class", "p")]), ("span", 1, &[("class", "a&b")]), ("span", 1, &[("class", "ab")])], &[(2, RED), (3, BLACK)]),
    ("parent-list-not", ".a, .b { :not(&) { color: rgb(255, 0, 0) } }", &[("div", 0, &[("class", "c")]), ("div", 0, &[("class", "a")]), ("div", 0, &[("class", "b")])], &[(1, RED), (2, BLACK), (3, BLACK)]),
    ("escaped-colon-parent", ".hover\\:before { .c { color: rgb(255, 0, 0) } }", &[("div", 0, &[("class", "hover:before")]), ("span", 1, &[("class", "c")])], &[(2, RED)]),
    ("attr-string-colons-parent", "[data-x=\"a::b\"] { .c { color: rgb(255, 0, 0) } }", &[("div", 0, &[("data-x", "a::b")]), ("span", 1, &[("class", "c")])], &[(2, RED)]),
    ("escaped-comma-parent", ".a\\,b { .c { color: rgb(255, 0, 0) } }", &[("div", 0, &[("class", "a,b")]), ("span", 1, &[("class", "c")]), ("b", 0, &[]), ("span", 3, &[("class", "c")])], &[(2, RED), (4, BLACK)]),
    ("comment-comma-parent", "/* a, b */ .x { .c { color: rgb(255, 0, 0) } }", &[("div", 0, &[("class", "x")]), ("span", 1, &[("class", "c")])], &[(2, RED)]),
    ("scope-escaped-amp", "@scope (.card) { .a\\&b { color: rgb(255, 0, 0) } }", &[("div", 0, &[("class", "card")]), ("span", 1, &[("class", "a&b")])], &[(2, RED)]),
    ("scope-escaped-paren", "@scope (.a\\)b) { p { color: rgb(255, 0, 0) } }", &[("div", 0, &[("class", "a)b")]), ("p", 1, &[])], &[(2, RED)]),
    ("scope-comment-paren", "@scope (.a /* ) */) { p { color: rgb(255, 0, 0) } }", &[("div", 0, &[("class", "a")]), ("p", 1, &[])], &[(2, RED)]),
    ("scope-relative-dead", "@scope (.card) { > .missing, .present { color: rgb(255, 0, 0) } }", &[("div", 0, &[("class", "card")]), ("span", 1, &[("class", "present")]), ("span", 0, &[("class", "present")])], &[(2, RED), (3, BLACK)]),
    ("scope-amp-dead", "@scope (.card) { & .missing, .present { color: rgb(255, 0, 0) } }", &[("div", 0, &[("class", "card")]), ("span", 1, &[("class", "present")]), ("span", 0, &[("class", "present")])], &[(2, RED), (3, BLACK)]),
];

#[test]
fn nested_selectors_pick_the_expected_winner() {
    let config = SandConfig::default();
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    for &(name, css, nodes, checks) in CASES {
        let (dom, ids) = build_dom(nodes);
        let styles = resolve_document(&dom, &media, &fonts, &config, &[css]);
        for &(index, expected) in checks {
            assert_eq!(
                color_of(&styles, ids[index]),
                expected,
                "{name}: node {index} in {css}"
            );
        }
    }
}

fn deep_css(depth: usize) -> String {
    let mut css = String::from(".a, .b {");
    for _ in 0..depth {
        css.push_str(" & & {");
    }
    css.push_str(" color: rgb(255, 0, 0); ");
    for _ in 0..depth {
        css.push('}');
    }
    css.push('}');
    css
}

fn unique_ops(selector: &CompiledSelector) -> usize {
    fn walk(ops: &[SelectorOp], seen: &mut FxHashSet<usize>) -> usize {
        let mut count = ops.len();
        for op in ops {
            let Some(list) = crate::selectors::nested_selector_list(op) else {
                continue;
            };
            if matches!(op, SelectorOp::Is(_)) && !seen.insert(list.as_ptr() as usize) {
                continue;
            }
            for branch in list {
                count += walk(&branch.ops, seen);
            }
        }
        count
    }
    walk(&selector.ops, &mut FxHashSet::default())
}

#[test]
fn deep_nesting_stays_linear_and_restyles_like_fresh() {
    let media = DefaultMediaEnv::default();
    let limits = StyleLimits::default();
    let small_css = deep_css(10);
    let small = build_rule_index("", &[small_css.as_str()], &media, &limits);
    let css = deep_css(40);
    let index = build_rule_index("", &[css.as_str()], &media, &limits);
    assert_eq!(index.rules.len(), 1);
    let small_ops = unique_ops(&small.rules[0].selector);
    let large_ops = unique_ops(&index.rules[0].selector);
    assert!(
        large_ops <= small_ops * 4 + 8,
        "ops grew from {small_ops} to {large_ops}"
    );

    let config = SandConfig::default();
    let fonts = DefaultFontMetrics;
    let sheets = [css.as_str()];
    let mut dom = TestDom::new();
    let root = dom.root();
    let mut parent = root;
    let mut chain = Vec::new();
    for index in 0..41 {
        let class = if index == 0 { "" } else { "a" };
        let node = element(&mut dom, parent, "div", &[("class", class)]);
        chain.push(node);
        parent = node;
    }
    let ancestor = chain[0];
    let target = *chain.last().unwrap();
    let outsider = element(&mut dom, root, "span", &[("class", "a")]);
    let mut styles = resolve_document(&dom, &media, &fonts, &config, &sheets);
    let index = build_rule_index(&config.ua_stylesheet, &sheets, &media, &config.limits);
    let env = resolve_env(&media, &fonts);
    dom.set_attr(ancestor, "class", "a");
    styles.restyle_for_class_change(&dom, &index, ancestor, "a", env, &config.limits);
    let fresh = resolve_document(&dom, &media, &fonts, &config, &sheets);
    assert_eq!(color_of(&styles, target), RED);
    assert_eq!(color_of(&styles, outsider), BLACK);
    for index in 0..dom.node_count() {
        let node = NodeId(index as u32);
        assert_eq!(
            color_of(&styles, node),
            color_of(&fresh, node),
            "node {index}"
        );
    }
}

fn two_branch_css(depth: usize) -> String {
    let mut css = String::from(".outer .x, .outer .y {");
    for level in 0..depth {
        css.push_str(&format!(" & .p{level}, & .q{level} {{"));
    }
    css.push_str(" color: rgb(255, 0, 0); ");
    for _ in 0..depth {
        css.push('}');
    }
    css.push('}');
    css
}

#[test]
fn deep_two_branch_nesting_builds_and_keeps_the_outer_ancestor_mask() {
    let media = DefaultMediaEnv::default();
    let limits = StyleLimits::default();
    let measure = |depth: usize| {
        let css = two_branch_css(depth);
        crate::test_support::reset_work();
        let index = build_rule_index("", &[css.as_str()], &media, &limits);
        let mut expected = [0u64; 2];
        crate::selectors::set_mask_bit(&mut expected, crate::selectors::hash_str("outer"));
        let filter = index.rule_filters.last().expect("filter");
        assert!(
            filter
                .ancestor_mask(&index.ancestor_masks)
                .iter()
                .zip(expected)
                .all(|(mask, need)| *mask & need == need),
            "depth {depth} lost the outer ancestor"
        );
        (index.rules.len(), crate::test_support::work())
    };
    let (small_rules, small_work) = measure(20);
    let (large_rules, large_work) = measure(40);
    assert_eq!(small_rules, large_rules);
    assert!(
        large_work <= small_work * 3 + 64,
        "work grew from {small_work} to {large_work}"
    );
}

#[test]
fn scope_walk_visits_shared_nesting_lists_once() {
    let media = DefaultMediaEnv::default();
    let limits = StyleLimits::default();
    let css = deep_css(40);
    let index = build_rule_index("", &[css.as_str()], &media, &limits);
    let selector = std::slice::from_ref(&index.rules[0].selector);
    assert!(!selectors_use_scope(selector));
    let scoped = crate::selectors::parse_selector_list(":scope", &limits).unwrap();
    assert!(selectors_use_scope(&scoped.selectors));
}
