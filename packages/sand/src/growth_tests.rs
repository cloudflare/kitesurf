// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Table-driven checks that cascade and stylesheet work grow about linearly.

use crate::cascade::{build_rule_index, resolve_document, resolve_document_with_index};
use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, NodeId, TestDom};
use crate::limits::SandConfig;
use crate::test_support::{reset_work, work, CountingDom};

type Build = fn(usize) -> (String, TestDom);

struct Row {
    name: &'static str,
    build: Build,
    known_quadratic: bool,
}

const N: usize = 64;
const WORK_N: usize = 30;
const RATIO_LIMIT: f64 = 2.6;

fn pair(css: &str, dom: TestDom) -> (String, TestDom) {
    (css.to_owned(), dom)
}

fn element(dom: &mut TestDom, parent: NodeId, tag: &str, class: &str) -> NodeId {
    let node = dom.create_element(tag);
    dom.set_attr(node, "class", class);
    dom.append_child(parent, node);
    node
}

fn chain(n: usize, tag: &str, class: &str, lead: &str) -> TestDom {
    let mut dom = TestDom::new();
    let root = dom.root();
    if !lead.is_empty() {
        element(&mut dom, root, "span", lead);
    }
    let mut cur = root;
    for _ in 0..n {
        cur = element(&mut dom, cur, tag, class);
    }
    dom
}

fn list(n: usize, css: &str, rare: bool, cards: bool) -> (String, TestDom) {
    let mut dom = TestDom::new();
    let root = dom.root();
    if rare {
        element(&mut dom, root, "span", "rare");
    }
    let ul = element(&mut dom, root, "ul", "");
    let class = if cards || !rare { "a" } else { "" };
    let children = if cards { 3 } else { 0 };
    for _ in 0..n {
        let li = element(&mut dom, ul, "li", class);
        for _ in 0..children {
            element(&mut dom, li, "div", "card");
        }
    }
    pair(css, dom)
}

fn scoped_chain(n: usize) -> (String, TestDom) {
    let mut dom = TestDom::new();
    let root = dom.root();
    let mut cur = element(&mut dom, root, "div", "y");
    for _ in 0..n {
        cur = element(&mut dom, cur, "div", "s x");
    }
    pair("@scope (.s) { :scope .y .x { color: red } }", dom)
}

fn containers(n: usize) -> (String, TestDom) {
    let dom = chain(n, "div", "c", "");
    let mut css = String::from(".c { container-type: inline-size; container-name: a b c d e; }");
    for i in 0..16 {
        css.push_str(&format!(
            "@container miss{i} (min-width: 1px) {{ .c {{ width: {i}px }} }}"
        ));
    }
    pair(&css, dom)
}

fn rows() -> [Row; 11] {
    [
        Row {
            name: "nested :is(:is(.z .a) .a) .a chain",
            known_quadratic: false,
            build: |n| {
                pair(
                    ":is(:is(.z .a) .a) .a { color: red }",
                    chain(n, "div", "a", "z"),
                )
            },
        },
        Row {
            name: "div:has(.rare) nested divs",
            known_quadratic: false,
            build: |n| {
                pair(
                    "div:has(.rare) { color: red }",
                    chain(n, "div", "d", "rare"),
                )
            },
        },
        Row {
            name: "li:has(~ .rare) flat list",
            known_quadratic: false,
            build: |n| list(n, "li:has(~ .rare) { color: red }", true, false),
        },
        Row {
            name: "li:has(+ li + .rare) flat list",
            known_quadratic: false,
            build: |n| list(n, "li:has(+ li + .rare) { color: red }", true, false),
        },
        Row {
            name: "li:nth-child(2n of .a) card list",
            known_quadratic: false,
            build: |n| list(n, "li:nth-child(2n of .a) { color: red }", false, true),
        },
        Row {
            name: "li:nth-last-child(odd) card list",
            known_quadratic: false,
            build: |n| list(n, "li:nth-last-child(odd) { color: red }", false, true),
        },
        Row {
            name: "@scope (.s) :scope .y .x nested .s",
            known_quadratic: true,
            build: scoped_chain,
        },
        Row {
            name: "named @container nested containers",
            known_quadratic: false,
            build: containers,
        },
        Row {
            name: "control: plain class",
            known_quadratic: false,
            build: |n| list(n, ".a { color: red }", false, false),
        },
        Row {
            name: "control: child rule",
            known_quadratic: false,
            build: |n| list(n, "ul > li.a { color: red }", false, false),
        },
        Row {
            name: "control: descendant rule",
            known_quadratic: false,
            build: |n| list(n, "ul .a { color: red }", false, false),
        },
    ]
}

#[test]
fn cascade_work_grows_about_linearly() {
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let config = SandConfig::default();
    let measure = |build: Build, n: usize| -> usize {
        let (css, dom) = build(n);
        let view = CountingDom::new(&dom);
        let _ = resolve_document(&view, &media, &fonts, &config, &[css.as_str()]);
        view.calls.get()
    };
    for row in rows() {
        let small = measure(row.build, N);
        let large = measure(row.build, N * 2);
        let ratio = large as f64 / small.max(1) as f64;
        println!(
            "growth {}: n={N} -> {small}, 2n={} -> {large}, ratio={ratio:.2}",
            row.name,
            N * 2
        );
        assert!(small > 0, "{}: no DomView calls counted", row.name);
        if !row.known_quadratic {
            assert!(
                ratio <= RATIO_LIMIT,
                "{}: 2n={} -> {large} exceeds {RATIO_LIMIT} * n={N} -> {small}",
                row.name,
                N * 2
            );
        }
    }
}

fn one(css: String) -> (String, TestDom) {
    let mut dom = TestDom::new();
    let root = dom.root();
    element(&mut dom, root, "div", "a");
    pair(&css, dom)
}

fn many_rules(n: usize) -> (String, TestDom) {
    one(".a { color: red }".repeat(n))
}

fn selector_list(n: usize) -> (String, TestDom) {
    let selectors = vec![".a"; n].join(", ");
    one(format!("{selectors} {{ color: red }}"))
}

fn nested_amp(n: usize) -> (String, TestDom) {
    let mut inner = String::from("color: red");
    for _ in 0..60 {
        inner = format!("& & {{ {inner} }}");
    }
    one(format!(".a {{ {inner} }}").repeat(n))
}

fn nested_is(n: usize) -> (String, TestDom) {
    let selector = format!("{}.a{}", ":is(".repeat(n), ")".repeat(n));
    one(format!("{selector} {{ color: red }}"))
}

fn long_var_shorthands(n: usize) -> (String, TestDom) {
    let value = "1px ".repeat(n);
    one(format!(
        ".a {{ --v: {value}; margin: var(--v); padding: var(--v); \
         border-radius: var(--v); inset: var(--v); gap: var(--v); }}"
    ))
}

fn all_var(n: usize) -> (String, TestDom) {
    let decls = "all: var(--x);".repeat(n);
    one(format!(".a {{ --x: red; {decls} }}"))
}

fn nested_fallback(n: usize, braces: bool) -> (String, TestDom) {
    let mut value = String::from("red");
    for _ in 0..n {
        if braces {
            value = format!("var(--missing, {{{value}}})");
        } else {
            value = format!("var(--missing, {value})");
        }
    }
    one(format!(".a {{ --x: {value}; color: var(--x); }}"))
}

fn nested_fallback_plain(n: usize) -> (String, TestDom) {
    nested_fallback(n, false)
}

fn nested_fallback_braces(n: usize) -> (String, TestDom) {
    nested_fallback(n, true)
}

fn custom_chain(n: usize) -> (String, TestDom) {
    let mut decls = String::from("--p0: red;");
    for i in 1..n {
        decls.push_str(&format!("--p{i}: var(--p{});", i - 1));
    }
    one(format!(".a {{ {decls} color: var(--p{}); }}", n - 1))
}

fn property_rules(n: usize) -> (String, TestDom) {
    let css: String = (0..n)
        .map(|i| {
            format!("@property --p{i} {{ syntax: \"*\"; inherits: false; initial-value: 1; }}")
        })
        .collect();
    one(css)
}

fn layer_names(n: usize) -> (String, TestDom) {
    let css: String = (0..n)
        .map(|i| format!("@layer l{i} {{ .a {{ color: red }} }}"))
        .collect();
    one(css)
}

fn container_preludes(n: usize) -> (String, TestDom) {
    let css: String = (0..n)
        .map(|i| {
            format!(
                "@container (min-width: {}px) {{ .a {{ color: red }} }}",
                i + 1
            )
        })
        .collect();
    one(css)
}

fn scope_preludes(n: usize) -> (String, TestDom) {
    let css: String = (0..n)
        .map(|_| "@scope (.a) to (.b) { .a { color: red } }".to_owned())
        .collect();
    one(css)
}

fn calc_sums(n: usize) -> (String, TestDom) {
    let sum = vec!["1px"; n].join(" + ");
    one(format!(".a {{ width: calc({sum}); }}"))
}

fn grid_templates(n: usize) -> (String, TestDom) {
    let columns = vec!["1fr"; n].join(" ");
    one(format!(".a {{ grid-template-columns: {columns}; }}"))
}

fn gradient_lists(n: usize) -> (String, TestDom) {
    let stops = vec!["red"; n].join(", ");
    one(format!(
        ".a {{ background-image: linear-gradient({stops}); }}"
    ))
}

fn transition_lists(n: usize) -> (String, TestDom) {
    let transitions = vec!["opacity 1s"; n].join(", ");
    let animations = vec!["a 1s"; n].join(", ");
    one(format!(
        ".a {{ transition: {transitions}; animation: {animations}; }}"
    ))
}

fn font_keyframes(n: usize) -> (String, TestDom) {
    let mut css = String::new();
    for i in 0..n {
        css.push_str(&format!(
            "@font-face {{ font-family: f{i}; src: local(f{i}); }} \
             @keyframes k{i} {{ from {{ opacity: 0 }} to {{ opacity: 1 }} }}"
        ));
    }
    one(css)
}

fn media_supports(n: usize) -> (String, TestDom) {
    let media = vec!["(min-width: 1px)"; n].join(" and ");
    let supports = vec!["(color: red)"; n].join(" and ");
    one(format!(
        "@media {media} {{ .a {{ color: red }} }} \
         @supports {supports} {{ .a {{ color: blue }} }}"
    ))
}

fn work_rows() -> [Row; 19] {
    [
        Row {
            name: "many rules",
            known_quadratic: false,
            build: many_rules,
        },
        Row {
            name: "one long selector list",
            known_quadratic: false,
            build: selector_list,
        },
        Row {
            name: "nested rules 60 levels deep with & twice",
            known_quadratic: false,
            build: nested_amp,
        },
        // selectors/parser.rs:407 counts commas over the whole nested source at each :is() level.
        Row {
            name: "deep nested :is",
            known_quadratic: true,
            build: nested_is,
        },
        Row {
            name: "long var() value used by many shorthands",
            known_quadratic: false,
            build: long_var_shorthands,
        },
        Row {
            name: "all: var(--x)",
            known_quadratic: false,
            build: all_var,
        },
        Row {
            name: "nested var() fallbacks plain",
            known_quadratic: false,
            build: nested_fallback_plain,
        },
        // values/var.rs:415 skip_to_close rescans each enclosing braced fallback at every level.
        Row {
            name: "nested var() fallbacks in braces",
            known_quadratic: true,
            build: nested_fallback_braces,
        },
        Row {
            name: "chain of custom properties",
            known_quadratic: false,
            build: custom_chain,
        },
        Row {
            name: "many @property rules",
            known_quadratic: false,
            build: property_rules,
        },
        Row {
            name: "many @layer names",
            known_quadratic: false,
            build: layer_names,
        },
        Row {
            name: "many @container preludes",
            known_quadratic: false,
            build: container_preludes,
        },
        Row {
            name: "many @scope preludes",
            known_quadratic: false,
            build: scope_preludes,
        },
        Row {
            name: "long calc() sums",
            known_quadratic: false,
            build: calc_sums,
        },
        Row {
            name: "long grid templates",
            known_quadratic: false,
            build: grid_templates,
        },
        Row {
            name: "long gradient lists",
            known_quadratic: false,
            build: gradient_lists,
        },
        Row {
            name: "long transition and animation lists",
            known_quadratic: false,
            build: transition_lists,
        },
        Row {
            name: "many @font-face and @keyframes",
            known_quadratic: false,
            build: font_keyframes,
        },
        Row {
            name: "@supports and @media with many conditions",
            known_quadratic: false,
            build: media_supports,
        },
    ]
}

#[test]
fn stylesheet_work_grows_about_linearly() {
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let config = SandConfig::default();
    let measure = |build: Build, n: usize| -> usize {
        let (css, dom) = build(n);
        reset_work();
        let index = build_rule_index("", &[css.as_str()], &media, &config.limits);
        let _ = resolve_document_with_index(&dom, &index, &media, &fonts, &config);
        work()
    };
    for row in work_rows() {
        let small = measure(row.build, WORK_N);
        let large = measure(row.build, WORK_N * 2);
        let ratio = large as f64 / small.max(1) as f64;
        println!(
            "work {}: n={WORK_N} -> {small}, 2n={} -> {large}, ratio={ratio:.2}",
            row.name,
            WORK_N * 2
        );
        assert!(small > 0, "{}: no work counted", row.name);
        if !row.known_quadratic {
            assert!(
                ratio <= RATIO_LIMIT,
                "{}: 2n={} -> {large} exceeds {RATIO_LIMIT} * n={WORK_N} -> {small}",
                row.name,
                WORK_N * 2
            );
        }
    }
}
