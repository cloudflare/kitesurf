// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Incremental restyle tests against a fresh resolve of the changed DOM.

use super::*;
use crate::computed::CustomPropsId;
use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, TestDom};
use crate::selectors::PseudoElement::{After, Before, Marker};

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
}

#[derive(Clone, Copy)]
enum Handler {
    Subtree,
    Class(&'static str),
    Attr(&'static str),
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
    case! { "root-rem", "html { font-size: 20px } .big { font-size: 40px } p { width: 2rem }", &[n("html", 0, &[]), n("p", 1, &[])], Change::Class(1, "big"), Handler::Class("big") },
    case! { "custom-prop-descendant", ".theme { --accent: red } .child { color: var(--accent) }", &[n("div", 0, &[]), n("span", 1, &[("class", "child")])], Change::Class(1, "theme"), Handler::Class("theme") },
    case! { "container-type", ".cont { container-type: inline-size } @container (width < 500px) { .item { display: flex } }", &[n("div", 0, &[]), n("span", 1, &[("class", "item")])], Change::Class(1, "cont"), Handler::Class("cont") },
    case! { "before-ancestor-added", ".a .b::before { content: \"x\"; color: red }", &[n("div", 0, &[]), n("span", 1, &[("class", "b")])], Change::Class(1, "a"), Handler::Class("a") },
    case! { "before-ancestor-removed", ".a .b::before { content: \"x\"; color: red }", &[n("div", 0, &[("class", "a")]), n("span", 1, &[("class", "b")])], Change::Class(1, ""), Handler::Class("a") },
    case! { "subtree-class", ".a .b { color: red }", &[n("div", 0, &[]), n("span", 1, &[("class", "b")])], Change::Class(1, "a"), Handler::Subtree },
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
    }
}

fn run_case(case: &Case) -> Result<(), String> {
    let (id, css, nodes, change_kind, handler) = *case;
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
        Change::Class(target, _) | Change::Attr(target, _, _) => target,
    };
    match handler {
        Handler::Subtree => {
            restyle_subtree(&dom, dom.root(), &mut styles, &m, &f, &cfg, &sheets);
        }
        Handler::Class(name) => {
            styles.restyle_for_class_change(&dom, &index, ids[target], name, env, &cfg.limits);
        }
        Handler::Attr(name) => {
            styles.restyle_for_attr_change(&dom, &index, ids[target], name, env, &cfg.limits);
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
        let id = case.0;
        let listed = KNOWN_WRONG.contains(&id);
        match (run_case(case), listed) {
            (Ok(()), false) => {}
            (Ok(()), true) => failures.push(format!("{id}: listed in KNOWN_WRONG but passed")),
            (Err(diff), false) => failures.push(diff),
            (Err(_), true) => {}
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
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
    first_diff! { lr, rr, inset, min_width, min_height, max_width, max_height, aspect_ratio, z_index, order, flex_direction, flex_wrap, flex_grow, flex_shrink, flex_basis, align_items, align_self, align_content, justify_content, justify_items, justify_self, row_gap, column_gap, table_layout, border_collapse, border_spacing, caption_side, letter_spacing, word_spacing, text_indent, tab_size, list_style_type, column_count, column_width, orphans, widows, container_type, box_orient_vertical, line_clamp }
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

fn compare_styles(
    dom: &TestDom,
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
