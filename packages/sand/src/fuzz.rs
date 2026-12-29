// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Randomized tests of each parser and of the whole cascade, run from fixed seeds.

use crate::atom::AtomId;
use crate::cascade::apply::ResolveEnv;
use crate::cascade::rule_index::build_rule_index;
use crate::cascade::{resolve_document, restyle_subtree, DocumentStyles};
use crate::computed::{
    ComputedBox, CustomPropsId, EffectsStyleId, ExtId, FontFamilyId, GridStyleId, PaintStyle,
    PaintStyleId, RareLayout, RareLayoutId, StyleId, StylePool,
};
use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, ElementState, NodeId, TestDom};
use crate::limits::{SandConfig, StyleLimits};
use crate::selectors::{
    matches_selector, parse_selector_list, AncestorFilter, MatchContext, PseudoElement,
};
use crate::syntax::{parse_declaration_list, parse_stylesheet};
use crate::values::{eval_calc, substitute_vars, EvalContext, ResolvedLengthPct, VarError};
mod growth;
pub use growth::fuzz_growth;

const FUZZ_LIMITS: StyleLimits = StyleLimits {
    max_nesting_depth: 24,
    max_selector_depth: 16,
    max_var_depth: 16,
    max_var_bytes: 1024,
};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn from_bytes(data: &[u8]) -> Self {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for &byte in data {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        Self::new(hash)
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

pub fn fuzz_css_parser(data: &[u8]) {
    let text = String::from_utf8_lossy(data);
    let sheet = parse_stylesheet(&text, &FUZZ_LIMITS);
    check_decl_spans(&text, &sheet.decls);
    let decls = parse_declaration_list(&text, &FUZZ_LIMITS);
    check_decl_spans(&text, &decls);
}

fn check_decl_spans(src: &str, decls: &[crate::syntax::RawDecl]) {
    for decl in decls {
        let _ = decl.name_span.slice(src);
        let _ = decl.value_span.slice(src);
    }
}

const TAGS: [&str; 8] = ["div", "p", "span", "ul", "li", "a", "section", "input"];
const CLASSES: [&str; 3] = ["a", "b", "c"];
const IDS: [&str; 2] = ["n0", "n1"];
const ATTR_VALUES: [&str; 3] = ["v", "vv", "v v"];

struct BuiltDom {
    dom: TestDom,
    elements: Vec<NodeId>,
}

fn random_classes(rng: &mut Rng) -> String {
    let count = rng.below(3);
    let names: Vec<&str> = (0..count)
        .map(|_| CLASSES[rng.below(CLASSES.len())])
        .collect();
    names.join(" ")
}

fn random_parent(rng: &mut Rng, root: NodeId, elements: &[NodeId]) -> NodeId {
    let pick = rng.below(elements.len() + 1);
    elements.get(pick).copied().unwrap_or(root)
}

fn random_dom(rng: &mut Rng, max_elements: usize) -> BuiltDom {
    let mut dom = TestDom::new();
    let mut elements = Vec::new();
    let count = 1 + rng.below(max_elements);
    for _ in 0..count {
        let element = dom.create_element(TAGS[rng.below(TAGS.len())]);
        let parent = random_parent(rng, dom.root(), &elements);
        dom.append_child(parent, element);
        if rng.chance(1, 4) {
            let text = dom.create_text("x");
            dom.append_child(element, text);
        }
        let classes = random_classes(rng);
        if !classes.is_empty() {
            dom.set_attr(element, "class", &classes);
        }
        if rng.chance(1, 3) {
            dom.set_attr(element, "id", IDS[rng.below(IDS.len())]);
        }
        if rng.chance(1, 2) {
            dom.set_attr(element, "data-k", ATTR_VALUES[rng.below(ATTR_VALUES.len())]);
        }
        if rng.chance(1, 4) {
            dom.set_state(element, ElementState::HOVER);
        }
        elements.push(element);
    }
    BuiltDom { dom, elements }
}

const COMBINATORS: [&str; 4] = [" ", " > ", " + ", " ~ "];

fn random_selector(rng: &mut Rng) -> String {
    let count = 1 + rng.below(2);
    let mut out = String::new();
    for index in 0..count {
        if index > 0 {
            out.push_str(", ");
        }
        out.push_str(&random_complex_selector(rng));
    }
    out
}

fn random_complex_selector(rng: &mut Rng) -> String {
    let parts = 1 + rng.below(3);
    let mut out = String::new();
    for index in 0..parts {
        if index > 0 {
            out.push_str(COMBINATORS[rng.below(COMBINATORS.len())]);
        }
        out.push_str(&random_compound_selector(rng));
    }
    out
}

fn random_compound_selector(rng: &mut Rng) -> String {
    let mut out = String::new();
    let tag_choice = rng.below(TAGS.len() + 1);
    if tag_choice < TAGS.len() {
        out.push_str(TAGS[tag_choice]);
    }
    let extras = rng.below(3);
    for _ in 0..extras {
        out.push_str(&random_simple_selector(rng));
    }
    if out.is_empty() {
        out.push('*');
    }
    out
}

fn random_simple_selector(rng: &mut Rng) -> String {
    match rng.below(11) {
        0 => format!(".{}", CLASSES[rng.below(CLASSES.len())]),
        1 => format!("#{}", IDS[rng.below(IDS.len())]),
        2 => "[data-k]".to_owned(),
        3 => format!("[data-k={}]", ATTR_VALUES[rng.below(2)]),
        4 => "[data-k^=v]".to_owned(),
        5 => ":hover".to_owned(),
        6 => ":first-child".to_owned(),
        7 => ":nth-child(2n+1)".to_owned(),
        8 => ":is(.a, .b)".to_owned(),
        9 => ":not(.c)".to_owned(),
        _ => ":root".to_owned(),
    }
}

fn ancestor_filter(dom: &TestDom, node: NodeId) -> AncestorFilter {
    let mut filter = AncestorFilter::new();
    let mut current = dom.parent(node);
    while let Some(ancestor) = current {
        if let Some(tag) = dom.tag_name(ancestor) {
            filter.push_str(tag);
        }
        if let Some(id) = dom.id_str(ancestor) {
            filter.push_str(id);
        }
        dom.for_each_class(ancestor, &mut |class| filter.push_str(class));
        if dom.has_attr(ancestor, "data-k") {
            filter.push_str("data-k");
        }
        current = dom.parent(ancestor);
    }
    filter
}

pub fn fuzz_selector_match(data: &[u8]) {
    let mut rng = Rng::from_bytes(data);
    let built = random_dom(&mut rng, 12);
    let text = random_selector(&mut rng);
    let Ok(list) = parse_selector_list(&text, &FUZZ_LIMITS) else {
        return;
    };
    let plain = MatchContext::default();
    for index in 0..built.dom.node_count() {
        let node = NodeId(index as u32);
        let filtered = MatchContext {
            ancestor_filter: Some(ancestor_filter(&built.dom, node)),
            ..MatchContext::default()
        };
        for selector in &list.selectors {
            let expected = matches_selector(&built.dom, node, selector, &plain);
            let actual = matches_selector(&built.dom, node, selector, &filtered);
            assert_eq!(actual, expected, "filter {text} node {index}");
        }
    }
}

const CALC_ATOMS: [&str; 10] = [
    "0px", "10px", "2em", "5vw", "50%", "1rem", "3.5px", "-4px", "1e30px", "1e-30px",
];

fn random_calc(rng: &mut Rng, depth: u32) -> String {
    if depth == 0 || rng.chance(1, 2) {
        return CALC_ATOMS[rng.below(CALC_ATOMS.len())].to_owned();
    }
    let left = random_calc(rng, depth - 1);
    let right = random_calc(rng, depth - 1);
    match rng.below(4) {
        0 => format!("calc({left} + {right})"),
        1 => format!("min({left}, {right})"),
        2 => format!("max({left}, {right})"),
        _ => format!("clamp({left}, {}, {right})", random_calc(rng, depth - 1)),
    }
}

fn check_calc(expr: &str, ctx: &EvalContext) {
    if let Some(value) = eval_calc(expr, ctx, &FUZZ_LIMITS) {
        match value {
            ResolvedLengthPct::Px(px) => assert!(px.is_finite()),
            ResolvedLengthPct::Pct(pct) => assert!(pct.is_finite()),
            ResolvedLengthPct::Calc { px, pct } => assert!(px.is_finite() && pct.is_finite()),
        }
    }
}

fn var_props(levels: usize) -> Vec<(String, String)> {
    let mut props = vec![
        ("--base".to_owned(), "4px".to_owned()),
        ("--cycle-a".to_owned(), "var(--cycle-b)".to_owned()),
        ("--cycle-b".to_owned(), "var(--cycle-a)".to_owned()),
        ("--self".to_owned(), "var(--self)".to_owned()),
        ("--pad".to_owned(), "var(--base) var(--base)".to_owned()),
    ];
    let mut previous = "--base".to_owned();
    for level in 0..levels {
        let name = format!("--laugh{level}");
        props.push((name.clone(), format!("var({previous}) var({previous})")));
        previous = name;
    }
    props
}

fn lookup_in<'a>(props: &'a [(String, String)], name: &str) -> Option<&'a str> {
    props
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

fn check_var_result(text: &str, result: &Result<String, VarError>) {
    let limit = text.len() + FUZZ_LIMITS.max_var_bytes;
    let over = result.as_ref().is_ok_and(|out| out.len() > limit);
    assert!(!over, "var() expansion exceeded the byte budget");
}

fn fuzz_vars(input: &str) {
    let props = var_props(10);
    let lookup = |name: &str| lookup_in(&props, name);
    let inputs = [
        input,
        "var(--self)",
        "var(--cycle-a)",
        "var(--laugh9)",
        "var(--pad)",
        "var(--missing, var(--base))",
    ];
    for text in inputs {
        let result = substitute_vars(text, &lookup, &FUZZ_LIMITS);
        check_var_result(text, &result);
    }
}

pub fn fuzz_calc_and_var(data: &[u8]) {
    let mut rng = Rng::from_bytes(data);
    let ctx = EvalContext::default();
    let expr = random_calc(&mut rng, 4);
    check_calc(&expr, &ctx);
    let capped = &data[..data.len().min(512)];
    let text = String::from_utf8_lossy(capped);
    check_calc(&text, &ctx);
    fuzz_vars(&text);
}

const INLINE_STYLES: [&str; 4] = [
    "color: green;",
    "width: 20px; margin: 1px;",
    "padding: 2px; background-color: #abcdef;",
    "display: flex; order: 2;",
];

const RULE_TEMPLATES: [&str; 8] = [
    "div { color: rgb(10, 20, 30); margin: 2px; }",
    "p { font-size: 14px; padding: 3px 4px; }",
    ".a { color: #112233; width: 50%; }",
    ".b { background-color: rgba(1, 2, 3, 0.5); border: 2px solid; }",
    ".c { display: flex; flex-direction: column; opacity: 0.5; }",
    "span { margin-inline-start: 6px; border-width: 1px; border-style: solid; }",
    "li { font-weight: 700; line-height: 24px; }",
    ".a.b { color: red !important; }",
];

fn random_stylesheet(rng: &mut Rng) -> String {
    let count = 3 + rng.below(5);
    let mut css = String::new();
    for _ in 0..count {
        css.push_str(RULE_TEMPLATES[rng.below(RULE_TEMPLATES.len())]);
        css.push('\n');
    }
    css
}

fn mutate_dom(rng: &mut Rng, dom: &mut TestDom, elements: &[NodeId]) {
    if elements.is_empty() {
        return;
    }
    let steps = 1 + rng.below(4);
    for _ in 0..steps {
        let node = elements[rng.below(elements.len())];
        match rng.below(3) {
            0 => dom.set_attr(node, "class", &random_classes(rng)),
            1 => {
                let states = [ElementState::EMPTY, ElementState::HOVER];
                dom.set_state(node, states[rng.below(2)]);
            }
            _ => {
                let style = INLINE_STYLES[rng.below(INLINE_STYLES.len())];
                dom.set_attr(node, "style", style);
            }
        }
    }
}

struct RestyleFixture<'a> {
    media: DefaultMediaEnv,
    fonts: DefaultFontMetrics,
    config: SandConfig,
    sheets: [&'a str; 1],
}

impl<'a> RestyleFixture<'a> {
    fn new(css: &'a str) -> Self {
        Self {
            media: DefaultMediaEnv::default(),
            fonts: DefaultFontMetrics,
            config: SandConfig {
                limits: FUZZ_LIMITS,
                ..SandConfig::default()
            },
            sheets: [css],
        }
    }

    fn resolve(&self, dom: &TestDom) -> DocumentStyles {
        resolve_document(dom, &self.media, &self.fonts, &self.config, &self.sheets)
    }
}

/// Resolve, mutate, and run an incremental restyle hook on a fixture.
fn run_restyle(
    dom: &mut TestDom,
    css: &str,
    mutate: impl FnOnce(&mut TestDom),
    restyle: impl FnOnce(&TestDom, &mut DocumentStyles, &RestyleFixture<'_>),
) -> (DocumentStyles, DocumentStyles) {
    let fixture = RestyleFixture::new(css);
    let mut styles = fixture.resolve(dom);
    mutate(dom);
    restyle(dom, &mut styles, &fixture);
    let fresh = fixture.resolve(dom);
    (styles, fresh)
}

pub fn fuzz_dynamic_restyle(data: &[u8]) {
    let mut rng = Rng::from_bytes(data);
    let BuiltDom { mut dom, elements } = random_dom(&mut rng, 10);
    let css = random_stylesheet(&mut rng);
    let (styles, fresh) = run_restyle(
        &mut dom,
        &css,
        |dom| mutate_dom(&mut rng, dom, &elements),
        |dom, styles, fixture| {
            let index = build_rule_index(
                &fixture.config.ua_stylesheet,
                &fixture.sheets,
                &fixture.media,
                &fixture.config.limits,
            );
            restyle_subtree(
                dom,
                dom.root(),
                styles,
                &fixture.media,
                &fixture.fonts,
                &index,
                &fixture.config,
            );
        },
    );
    let names = custom_names(&css);
    assert_styles_equal(&dom, &styles, &fresh, &names);
}

fn custom_names(css: &str) -> Vec<String> {
    let mut out = Vec::new();
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    for token in css.split(|c: char| !is_name(c)) {
        if token.starts_with("--") && !out.iter().any(|existing: &String| existing == token) {
            out.push(token.to_owned());
        }
    }
    out
}

fn strip_pool_ids(mut boxed: ComputedBox) -> ComputedBox {
    boxed.rare_layout = RareLayoutId(0);
    boxed.paint = PaintStyleId(0);
    boxed.custom_props = CustomPropsId(0);
    boxed.ext = ExtId(0);
    boxed.font_family = FontFamilyId(0);
    boxed
}

fn strip_rare_ids(mut rare: RareLayout) -> RareLayout {
    rare.grid = GridStyleId(0);
    rare.container_name = FontFamilyId(0);
    rare.content = AtomId(0);
    rare
}

fn strip_paint_ids(mut paint: PaintStyle) -> PaintStyle {
    paint.effects = EffectsStyleId(0);
    paint
}

fn custom_value<'a>(pool: &'a StylePool, id: CustomPropsId, name: &str) -> Option<&'a str> {
    let atom = pool.lookup_atom(name)?;
    pool.get_custom_prop(id, atom)
}

fn assert_style_equal(
    left: &StylePool,
    left_id: StyleId,
    right: &StylePool,
    right_id: StyleId,
    custom_names: &[String],
    context: &str,
) {
    let (left_box, right_box) = (left.get(left_id), right.get(right_id));
    let (left_rare, right_rare) = (
        left.rare_layout(left_box.rare_layout),
        right.rare_layout(right_box.rare_layout),
    );
    let (left_paint, right_paint) = (left.paint(left_box.paint), right.paint(right_box.paint));
    let expected = (
        strip_pool_ids(*left_box),
        strip_rare_ids(*left_rare),
        strip_paint_ids(*left_paint),
        left.effects(left_paint.effects),
        left.grid(left_rare.grid),
    );
    let actual = (
        strip_pool_ids(*right_box),
        strip_rare_ids(*right_rare),
        strip_paint_ids(*right_paint),
        right.effects(right_paint.effects),
        right.grid(right_rare.grid),
    );
    assert_eq!(expected, actual, "{context} differs");
    assert_eq!(
        left.font_families(left_box.font_family),
        right.font_families(right_box.font_family),
        "{context} font family differs"
    );
    assert_eq!(
        left.font_families(left_rare.container_name),
        right.font_families(right_rare.container_name),
        "{context} container name differs"
    );
    assert_eq!(
        left.ext_style(left_box.ext),
        right.ext_style(right_box.ext),
        "{context} ext values differ"
    );
    assert_eq!(
        left.atom_text(left_rare.content),
        right.atom_text(right_rare.content),
        "{context} content differs"
    );
    for name in custom_names {
        assert_eq!(
            custom_value(left, left_box.custom_props, name),
            custom_value(right, right_box.custom_props, name),
            "{context} custom property {name} differs"
        );
    }
}

fn assert_styles_equal(
    dom: &TestDom,
    styles: &DocumentStyles,
    fresh: &DocumentStyles,
    custom_names: &[String],
) {
    for index in 0..dom.node_count() {
        let context = format!("node {index}");
        assert_style_equal(
            &styles.pool,
            styles.style_for(index),
            &fresh.pool,
            fresh.style_for(index),
            custom_names,
            &context,
        );
    }
    let mut keys: Vec<(u32, PseudoElement)> = styles.pseudo_styles.keys().copied().collect();
    for key in fresh.pseudo_styles.keys() {
        if !styles.pseudo_styles.contains_key(key) {
            keys.push(*key);
        }
    }
    for key in keys {
        let context = format!("node {} {:?}", key.0, key.1);
        match (
            styles.pseudo_styles.get(&key).copied(),
            fresh.pseudo_styles.get(&key).copied(),
        ) {
            (Some(left), Some(right)) => assert_style_equal(
                &styles.pool,
                left,
                &fresh.pool,
                right,
                custom_names,
                &context,
            ),
            (None, None) => {}
            _ => panic!("{context} pseudo presence differs"),
        }
    }
}

const STRUCTURED_RULES: [&str; 9] = [
    ".card { --gap: 4px; --pad: var(--gap) var(--gap); --tog: ; --a: var(--b); --b: var(--a); padding: var(--pad); width: var(--a, 10px); }",
    ".card { width: calc(50% - min(10px, max(2px, 1em)) + clamp(1px, 2vw, 3rem)); height: round(nearest, 10px, 4px); }",
    ".card { transform: translateX(sin(45deg) * 10px) rotate(calc(1turn / 8)); color: color(display-p3 0.2 0.4 0.6 / 0.8); background: color-mix(in oklch, oklch(60% 0.2 40), white 30%); }",
    ".card { box-shadow: 0 1px 2px rgba(0, 0, 0, 0.2), inset 0 0 3px red; text-shadow: 1px 1px 2px blue; }",
    ".card { filter: blur(2px) brightness(1.1) drop-shadow(1px 1px 1px #000); clip-path: polygon(0 0, 100% 0, 50% 100%); }",
    ".card { display: grid; grid-template-columns: repeat(auto-fill, minmax(10px, 1fr)) 20%; grid-template-areas: \"a b\" \"a b\"; grid-area: a; gap: 2px 4px; }",
    ".card { display: flex; flex-flow: row wrap; place-items: center start; }",
    ".card { & > .title { color: oklch(70% 0.1 200); } &:hover { opacity: 0.5; } }",
    ".card::before { content: \"x\"; color: rgb(1 2 3 / 50%); } .card::after { content: \"y\"; inset: 0; } .btn:hover { background: hsl(120deg 50% 50%); }",
];

const STRUCTURED_WRAPPERS: [(&str, &str); 5] = [
    ("@layer base {", "}"),
    ("@scope (.card) to (.btn) {", "}"),
    ("@media (min-width: 10px) {", "}"),
    ("@supports (display: grid) {", "}"),
    ("@container (min-width: 10px) {", "}"),
];

fn structured_dom() -> (TestDom, Vec<NodeId>) {
    let mut dom = TestDom::new();
    let root = dom.root();
    let card = dom.create_element("div");
    dom.set_attr(card, "class", "card");
    dom.append_child(root, card);
    let mut elements = vec![card];
    for (tag, class) in [("h1", "title"), ("button", "btn"), ("p", "item")] {
        let node = dom.create_element(tag);
        dom.set_attr(node, "class", class);
        dom.append_child(card, node);
        elements.push(node);
    }
    (dom, elements)
}

/// Runs one grammar-guided structured CSS scenario for a deterministic seed.
pub fn structured_css_fuzz(seed: u64) {
    let mut rng = Rng::new(seed);
    let mut css = String::from(
        "@property --accent { syntax: \"<color>\"; inherits: false; initial-value: red; }\n",
    );
    for _ in 0..2 + rng.below(4) {
        let rule = STRUCTURED_RULES[rng.below(STRUCTURED_RULES.len())];
        let mut open = String::new();
        let mut close = String::new();
        for _ in 0..rng.below(3) {
            let (prefix, suffix) = STRUCTURED_WRAPPERS[rng.below(STRUCTURED_WRAPPERS.len())];
            open.push_str(prefix);
            open.push(' ');
            close.insert_str(0, suffix);
            close.push(' ');
        }
        css.push_str(&format!("{open}{rule} {close}\n"));
    }
    let (mut dom, elements) = structured_dom();
    let changed = elements[rng.below(elements.len())];
    let _ = run_restyle(
        &mut dom,
        &css,
        |dom| dom.set_attr(changed, "class", "card open"),
        |dom, styles, fixture| {
            let index = build_rule_index(
                &fixture.config.ua_stylesheet,
                &fixture.sheets,
                &fixture.media,
                &fixture.config.limits,
            );
            let env = ResolveEnv {
                is_root: false,
                viewport_width: 1280.0,
                viewport_height: 720.0,
                container_width: 1280.0,
                container_height: 720.0,
                sibling_index: 1,
                sibling_count: 1,
                element_id: 0,
                dark_mode: false,
                root_font_size: 16.0,
                ch_ratio: 0.5,
                ex_ratio: 0.5,
                ic_ratio: 1.0,
                cap_ratio: 0.7,
            };
            let limits = &fixture.config.limits;
            let count = styles.restyle_for_class_change(dom, &index, changed, "open", env, limits);
            assert!(count <= dom.node_count(), "restyle count out of bounds");
            assert_eq!(styles.node_styles.len(), dom.node_count(), "style count");
            assert!(styles.pseudo_styles.len() <= dom.node_count() * 8, "pseudo");
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(seed: u64, len: usize) -> Vec<u8> {
        let mut rng = Rng::new(seed);
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            out.extend_from_slice(&rng.next_u64().to_le_bytes());
        }
        out.truncate(len);
        out
    }

    fn run_all(data: &[u8]) {
        fuzz_css_parser(data);
        fuzz_selector_match(data);
        fuzz_calc_and_var(data);
        fuzz_dynamic_restyle(data);
    }

    #[test]
    fn xorshift_streams_cover_all_targets() {
        for seed in 1..=256u64 {
            let len = 32 + (seed as usize % 224);
            run_all(&stream(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15), len));
        }
    }

    fn billion_laughs_css() -> Vec<u8> {
        let mut css = String::from(":root { --a0: x;");
        for level in 1..12 {
            let previous = level - 1;
            let rule = format!("--a{level}: var(--a{previous}) var(--a{previous});");
            css.push_str(&rule);
        }
        css.push_str("} .x { width: var(--a11); }");
        css.into_bytes()
    }

    #[test]
    fn adversarial_seeds_do_not_panic() {
        let mut cases: Vec<Vec<u8>> = vec![
            vec![b'{'; 1000],
            vec![b'}'; 1000],
            billion_laughs_css(),
            vec![0u8; 64],
            b"a { content: \"unterminated".to_vec(),
            b"a { content: 'unterminated".to_vec(),
            b"a { width: calc(1px + (2px".to_vec(),
            b"\xff\xfe\x00{color:red}".to_vec(),
        ];
        for depth in [10u16, 100, 1000] {
            let open = ".a{".repeat(depth as usize);
            let close = "}".repeat(depth as usize);
            cases.push(format!("{open}{close}").into_bytes());
        }
        for data in &cases {
            run_all(data);
        }
    }

    fn parse_env_u64(name: &str, default: u64) -> u64 {
        let text = std::env::var(name).unwrap_or_else(|_| default.to_string());
        let text = text.trim();
        let hex = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"));
        let parsed = hex.map_or_else(|| text.parse::<u64>(), |h| u64::from_str_radix(h, 16));
        parsed.unwrap_or_else(|_| panic!("invalid {name}: {text}"))
    }

    fn derive_seed(base: u64, index: u64) -> u64 {
        base ^ index.wrapping_mul(0x9e37_79b9_7f4a_7c15)
    }

    fn run_sustained_iteration(seed: u64) {
        fuzz_css_parser(&stream(derive_seed(seed, 1), 256));
        fuzz_selector_match(&stream(derive_seed(seed, 2), 256));
        fuzz_calc_and_var(&stream(derive_seed(seed, 3), 512));
        fuzz_dynamic_restyle(&stream(derive_seed(seed, 4), 256));
        structured_css_fuzz(derive_seed(seed, 5));
        fuzz_growth(&stream(derive_seed(seed, 6), 64));
    }

    #[test]
    #[ignore]
    fn sustained() {
        let base = parse_env_u64("SAND_FUZZ_SEED", 1);
        let iters = parse_env_u64("SAND_FUZZ_ITERS", 2000);
        let mut failures = 0;
        for iter in 0..iters {
            let seed = base.wrapping_add(iter.wrapping_mul(0x9e37_79b9_7f4a_7c15));
            if let Err(payload) = std::panic::catch_unwind(|| run_sustained_iteration(seed)) {
                eprintln!("sustained iteration {iter} seed {seed:#x} failed");
                eprintln!("repeat with SAND_FUZZ_SEED={seed:#x} SAND_FUZZ_ITERS=1");
                failures += 1;
                if failures == 10 {
                    std::panic::resume_unwind(payload);
                }
            }
        }
        assert_eq!(failures, 0, "failing iterations");
    }

    #[test]
    fn structured_css_fuzz_covers_thousand_seeds() {
        for seed in 1..=1000u64 {
            structured_css_fuzz(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        }
    }

    #[test]
    fn billion_laughs_var_is_bounded() {
        let props = var_props(20);
        let lookup = |name: &str| lookup_in(&props, name);
        let input = "var(--laugh19)";
        let result = substitute_vars(input, &lookup, &FUZZ_LIMITS);
        check_var_result(input, &result);
        assert!(matches!(result, Err(VarError::LimitExceeded)));
    }

    #[test]
    fn restyle_oracle_compares_custom_properties_and_pseudo_styles() {
        let mut dom = TestDom::new();
        let div = dom.create_element("div");
        dom.append_child(dom.root(), div);
        let media = DefaultMediaEnv::default();
        let fonts = DefaultFontMetrics;
        let cfg = SandConfig::default();
        let names = custom_names("div { --x: 1; }");
        let one = resolve_document(&dom, &media, &fonts, &cfg, &["div { --x: 1; }"]);
        let two = resolve_document(&dom, &media, &fonts, &cfg, &["div { --x: 2; }"]);
        let rejected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert_styles_equal(&dom, &one, &two, &names)
        }))
        .is_err();
        assert!(
            rejected,
            "restyle oracle accepted styles with different custom properties"
        );
        let p1 = resolve_document(
            &dom,
            &media,
            &fonts,
            &cfg,
            &["div::before { content: \"a\"; }"],
        );
        let p2 = resolve_document(
            &dom,
            &media,
            &fonts,
            &cfg,
            &["div::before { content: \"b\"; }"],
        );
        assert!(p1
            .pseudo_style_for(div.as_usize(), PseudoElement::Before)
            .is_some());
        let rejected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert_styles_equal(&dom, &p1, &p2, &names)
        }))
        .is_err();
        assert!(
            rejected,
            "restyle oracle accepted styles with different pseudo-element styles"
        );
    }
}
