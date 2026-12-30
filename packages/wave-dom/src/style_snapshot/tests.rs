// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use markup5ever::{local_name, LocalName};
use style::color::AbsoluteColor;
use style::dom::OpaqueNode;
use style::properties::ComputedValues;
use style::selector_parser::PseudoElement;
use stylo_dom::ElementState;

use crate::stylo_bridge::{computed_style, matches_selector, reset_restyle_count, restyle_count};
use crate::{Document, NamespaceId, NodeId, NodeKind, ShadowRootMode};

fn create_with_attrs(doc: &mut Document, tag: &str, attrs: &[(String, String)]) -> NodeId {
    let node = doc.create_element(LocalName::from(tag), NamespaceId::Html, None);
    for (name, value) in attrs {
        assert!(doc.set_attr(
            node,
            LocalName::from(name.as_str()),
            NamespaceId::None,
            None,
            value,
        ));
    }
    node
}

fn create(doc: &mut Document, tag: &str) -> NodeId {
    create_with_attrs(doc, tag, &[])
}

fn set_attr(doc: &mut Document, node: NodeId, name: &str, value: &str) {
    assert!(doc.set_attr(node, LocalName::from(name), NamespaceId::None, None, value,));
}

fn remove_attr(doc: &mut Document, node: NodeId, name: &str) {
    doc.remove_attr(node, &LocalName::from(name), NamespaceId::None);
}

fn color(doc: &Document, node: NodeId) -> AbsoluteColor {
    *computed_style(doc, node)
        .expect("computed style")
        .get_color()
}

fn elements_in_order(doc: &Document) -> Vec<NodeId> {
    fn walk(doc: &Document, node: NodeId, out: &mut Vec<NodeId>) {
        let Some(links) = doc.links(node) else {
            return;
        };
        if links.kind == NodeKind::Element {
            out.push(node);
        }
        let mut child = links.first_child();
        while let Some(id) = child {
            child = doc.links(id).and_then(|item| item.next_sibling);
            walk(doc, id, out);
        }
        if links.kind == NodeKind::Element {
            if let Some(shadow) = doc.element(node).and_then(|el| el.shadow_root()) {
                walk(doc, shadow, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(doc, doc.root(), &mut out);
    out
}

fn text_nodes_in_order(doc: &Document) -> Vec<NodeId> {
    fn walk(doc: &Document, node: NodeId, out: &mut Vec<NodeId>) {
        let Some(links) = doc.links(node) else {
            return;
        };
        if links.kind == NodeKind::Text {
            out.push(node);
        }
        let mut child = links.first_child();
        while let Some(id) = child {
            child = doc.links(id).and_then(|item| item.next_sibling);
            walk(doc, id, out);
        }
        if links.kind == NodeKind::Element {
            if let Some(shadow) = doc.element(node).and_then(|el| el.shadow_root()) {
                walk(doc, shadow, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(doc, doc.root(), &mut out);
    out
}

fn direct_text_child(doc: &Document, node: NodeId) -> Option<NodeId> {
    let mut child = doc.links(node)?.first_child();
    while let Some(id) = child {
        let links = doc.links(id)?;
        if links.kind == NodeKind::Text {
            return Some(id);
        }
        child = links.next_sibling;
    }
    None
}

#[test]
fn attribute_change_restyles_only_matching_elements() {
    let mut doc = Document::new();
    let body = create(&mut doc, "body");
    doc.append_child(doc.root(), body);
    let mut rows = Vec::new();
    for _ in 0..200 {
        let row = create_with_attrs(&mut doc, "div", &[("class".to_string(), "row".to_string())]);
        let child = create(&mut doc, "span");
        doc.append_child(row, child);
        doc.append_child(body, row);
        rows.push((row, child));
    }
    doc.add_author_stylesheet(
        ".hot ~ .row { color: red } .row:nth-child(2n) { margin: 1px } .x:has(.y) { color: blue }",
    );
    doc.resolve_styles();
    let default_color = color(&doc, rows[0].0);

    reset_restyle_count();
    set_attr(&mut doc, rows[100].0, "style", "color: rgb(0, 128, 0)");
    doc.resolve_styles();
    let style_restyles = restyle_count();
    assert!(
        style_restyles <= 3,
        "style change restyled {style_restyles} elements"
    );
    assert_eq!(
        color(&doc, rows[100].0),
        AbsoluteColor::srgb_legacy(0, 128, 0, 1.0)
    );
    assert_eq!(color(&doc, rows[99].0), default_color);

    reset_restyle_count();
    set_attr(&mut doc, rows[100].0, "class", "row hot");
    doc.resolve_styles();
    let class_restyles = restyle_count();
    let red = AbsoluteColor::srgb_legacy(255, 0, 0, 1.0);
    for (index, &(row, _)) in rows.iter().enumerate().take(100) {
        assert_eq!(color(&doc, row), default_color, "row {index} changed");
    }
    assert_eq!(
        color(&doc, rows[100].0),
        AbsoluteColor::srgb_legacy(0, 128, 0, 1.0)
    );
    for &(row, child) in &rows[101..] {
        assert_eq!(color(&doc, row), red);
        assert_eq!(color(&doc, child), red);
    }
    assert!(
        (199..=202).contains(&class_restyles),
        "class change restyled {class_restyles} elements"
    );
}

const TAGS: &[&str] = &[
    "div", "span", "p", "section", "b", "em", "a", "label", "button", "input",
];
const CLASSES: &[&str] = &["a", "b", "c", "d", "e", "f"];
const IDS: &[&str] = &["x", "y", "z", "w"];
const LANGS: &[&str] = &["en", "pt", "fr"];
const DIRS: &[&str] = &["ltr", "rtl", "auto"];
const STYLES: &[&str] = &[
    "color: rgb(7, 0, 0)",
    "margin-left: 5px",
    "padding-top: 6px",
    "font-size: 15px",
];

const DECLS: [&str; 12] = [
    "color: rgb(1, 0, 0)",
    "background-color: rgb(2, 0, 0)",
    "margin-left: 3px",
    "padding-top: 4px",
    "border-top-width: 5px",
    "font-size: 17px",
    "opacity: 0.5",
    "width: 11px",
    "height: 12px",
    "text-indent: 13px",
    "letter-spacing: 2px",
    "outline-width: 3px",
];

const SELECTORS: &[&str] = &[
    ".a .b",
    ".a > .b",
    ".a + .b",
    ".a ~ .b",
    ":has(> .a)",
    ":has(.a)",
    ":has(+ .a)",
    ":has(~ .a .b)",
    ":not(:has(.a))",
    ":nth-child(2n+1 of .a)",
    ":nth-last-child(2n)",
    ":first-child",
    ":empty",
    ":not(.a)",
    ":is(.a, #x) .b",
    "[data-k=\"1\"]",
    "[data-k] ~ .a",
    ":checked + *",
    ":disabled",
    ":lang(pt) .a",
    ":dir(rtl)",
    "*::before",
    "@scope (.a) to (.b)",
    "::slotted(.a)",
    ":host(.a)",
    ".a",
    ".b",
    "#x",
    "div",
    "span",
    ".a.b",
    ".a, .b",
    ":has(.a) .b",
    ":has(> .a) > .b",
    ".a:has(+ .b)",
    ".a:has(~ .b)",
    ":has(+ .a + .b)",
    ".a:has(+ .b + .c + .a)",
    ".a:has(+ .b ~ .a)",
    ":nth-child(3n)",
    ":nth-last-child(2)",
    ":last-child",
    ":only-child",
    ":first-of-type",
    ":last-of-type",
    ":not(.a):not(.b)",
    "[data-k=\"2\"]",
    "[data-k^=\"1\"]",
    "[class]",
    "[id]",
    ":link",
    ":enabled",
    ":hover",
    ":active",
    ":lang(en)",
    ":dir(ltr)",
    ":root",
    "body > *",
    ".a ~ .b .c",
];

#[derive(Clone, Copy)]
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }

    fn range(&mut self, lo: usize, hi: usize) -> usize {
        if hi <= lo {
            lo
        } else {
            lo + self.below(hi - lo)
        }
    }
}

fn rule_for(selector: &str, declaration: &str) -> String {
    if selector == "@scope (.a) to (.b)" {
        format!("@scope (.a) to (.b) {{ .b {{ {declaration} }} }}")
    } else if selector.contains("::before") {
        format!("{selector} {{ content: attr(data-k); {declaration} }}")
    } else {
        format!("{selector} {{ {declaration} }}")
    }
}

fn random_sheet(rng: &mut Rng) -> String {
    let mut indices: Vec<usize> = (0..SELECTORS.len()).collect();
    for index in (1..indices.len()).rev() {
        let swap = rng.below(index + 1);
        indices.swap(index, swap);
    }
    indices
        .into_iter()
        .take(12)
        .enumerate()
        .map(|(slot, index)| rule_for(SELECTORS[index], DECLS[slot]))
        .collect::<Vec<_>>()
        .join("\n")
}

fn random_class(rng: &mut Rng) -> String {
    let first = CLASSES[rng.below(CLASSES.len())];
    if rng.below(100) < 25 {
        let second = CLASSES[rng.below(CLASSES.len())];
        if second != first {
            return format!("{first} {second}");
        }
    }
    first.to_string()
}

fn random_element_attrs(rng: &mut Rng, tag: &str) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    if rng.below(100) < 70 {
        attrs.push(("class".to_string(), random_class(rng)));
    }
    if rng.below(100) < 40 {
        attrs.push(("id".to_string(), IDS[rng.below(IDS.len())].to_string()));
    }
    if rng.below(100) < 60 {
        attrs.push(("data-k".to_string(), rng.below(3).to_string()));
    }
    if rng.below(100) < 20 {
        attrs.push((
            "lang".to_string(),
            LANGS[rng.below(LANGS.len())].to_string(),
        ));
    }
    if rng.below(100) < 20 {
        attrs.push(("dir".to_string(), DIRS[rng.below(DIRS.len())].to_string()));
    }
    if rng.below(100) < 15 {
        attrs.push((
            "style".to_string(),
            STYLES[rng.below(STYLES.len())].to_string(),
        ));
    }
    if tag == "input" && rng.below(100) < 70 {
        let kind = if rng.below(2) == 0 {
            "checkbox"
        } else {
            "radio"
        };
        attrs.push(("type".to_string(), kind.to_string()));
        if rng.below(100) < 40 {
            attrs.push(("checked".to_string(), String::new()));
        }
    }
    if rng.below(100) < 15 {
        attrs.push(("disabled".to_string(), String::new()));
    }
    attrs
}

fn build_doc(rng: &mut Rng, sheet: &str, shadow: bool) -> Document {
    let mut doc = Document::new();
    let html = create_with_attrs(&mut doc, "html", &[]);
    doc.append_child(doc.root(), html);
    let body = create_with_attrs(&mut doc, "body", &[]);
    doc.append_child(html, body);
    let mut elements = vec![html, body];
    let total = rng.range(20, 61);
    let mut created = 2;
    while created < total {
        if rng.below(100) < 20 {
            let parent = elements[rng.below(elements.len())];
            let content = if rng.below(4) == 0 { "" } else { "t" };
            let text = doc.create_text(content);
            doc.append_child(parent, text);
        } else {
            let tag = TAGS[rng.below(TAGS.len())];
            let attrs = random_element_attrs(rng, tag);
            let element = create_with_attrs(&mut doc, tag, &attrs);
            let parent = elements[rng.below(elements.len())];
            doc.append_child(parent, element);
            elements.push(element);
        }
        created += 1;
    }
    if text_nodes_in_order(&doc).is_empty() {
        let text = doc.create_text("x");
        doc.append_child(body, text);
    }
    if shadow {
        set_attr(&mut doc, body, "class", "a");
        let shadow_root = doc
            .attach_shadow(body, ShadowRootMode::Open)
            .expect("shadow root");
        for class in ["a", "b"] {
            let element = create_with_attrs(
                &mut doc,
                "span",
                &[("class".to_string(), class.to_string())],
            );
            doc.append_child(shadow_root, element);
        }
        let slot = create(&mut doc, "slot");
        doc.append_child(shadow_root, slot);
        doc.add_shadow_stylesheet(
            shadow_root,
            &format!(
                "::slotted(.a) {{ {} }} :host(.a) {{ {} }} :host(.b) ::slotted(div) {{ {} }} \
                 .a ~ slot::slotted(.b) {{ {} }} .b {{ {} }}",
                DECLS[10], DECLS[11], DECLS[0], DECLS[1], DECLS[2]
            ),
        );
    }
    doc.add_author_stylesheet(sheet);
    doc.resolve_styles();
    doc
}

#[derive(Clone, Debug)]
enum Change {
    SetClass(usize, String),
    RemoveClass(usize),
    SetId(usize, String),
    RemoveId(usize),
    SetDataK(usize, String),
    RemoveDataK(usize),
    SetStyle(usize, String),
    RemoveStyle(usize),
    SetLang(usize, String),
    RemoveLang(usize),
    SetDir(usize, String),
    RemoveDir(usize),
    SetDisabled(usize, bool),
    SetChecked(usize, bool),
    SetHover(Option<usize>),
    Text(usize, String),
    Insert {
        parent: usize,
        tag: String,
        attrs: Vec<(String, String)>,
    },
    Move {
        parent: usize,
        child: usize,
    },
    Remove(usize),
}

fn can_move(doc: &Document, parent: NodeId, child: NodeId) -> bool {
    if parent == child {
        return false;
    }
    let mut current = Some(parent);
    while let Some(id) = current {
        if id == child {
            return false;
        }
        current = doc.links(id).and_then(|links| links.parent);
    }
    true
}

fn random_change(rng: &mut Rng, doc: &Document) -> Change {
    let elements = elements_in_order(doc);
    let count = elements.len();
    let index = rng.below(count);
    match rng.below(19) {
        0 => Change::SetClass(index, random_class(rng)),
        1 => Change::RemoveClass(index),
        2 => Change::SetId(index, IDS[rng.below(IDS.len())].to_string()),
        3 => Change::RemoveId(index),
        4 => Change::SetDataK(index, rng.below(3).to_string()),
        5 => Change::RemoveDataK(index),
        6 => Change::SetStyle(index, STYLES[rng.below(STYLES.len())].to_string()),
        7 => Change::RemoveStyle(index),
        8 => Change::SetLang(index, LANGS[rng.below(LANGS.len())].to_string()),
        9 => Change::RemoveLang(index),
        10 => Change::SetDir(index, DIRS[rng.below(DIRS.len())].to_string()),
        11 => Change::RemoveDir(index),
        12 => Change::SetDisabled(index, rng.below(2) == 0),
        13 => Change::SetChecked(index, rng.below(2) == 0),
        14 => Change::SetHover((rng.below(2) == 0).then_some(index)),
        15 => {
            let value = match direct_text_child(doc, elements[index]) {
                Some(text) => {
                    if doc.text(text).is_some_and(str::is_empty) {
                        "x".to_string()
                    } else {
                        String::new()
                    }
                }
                None if rng.below(2) == 0 => "x".to_string(),
                None => String::new(),
            };
            Change::Text(index, value)
        }
        16 => {
            let parent = rng.below(count);
            let tag = TAGS[rng.below(TAGS.len())].to_string();
            let attrs = random_element_attrs(rng, &tag);
            Change::Insert { parent, tag, attrs }
        }
        17 if count > 2 => {
            let child = rng.range(2, count);
            let parent = rng.below(count);
            if can_move(doc, elements[parent], elements[child]) {
                Change::Move { parent, child }
            } else {
                Change::SetClass(index, random_class(rng))
            }
        }
        18 if count > 2 => Change::Remove(rng.range(2, count)),
        _ => Change::SetClass(index, random_class(rng)),
    }
}

fn is_checkbox_like(doc: &Document, node: NodeId) -> bool {
    if !doc.is_html_tag(node, &local_name!("input")) {
        return false;
    }
    matches!(
        doc.attr(node, &LocalName::from("type"))
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
        "checkbox" | "radio"
    )
}

fn apply_change(doc: &mut Document, change: &Change) {
    match change {
        Change::SetClass(index, value) => {
            let node = elements_in_order(doc)[*index];
            set_attr(doc, node, "class", value);
        }
        Change::RemoveClass(index) => {
            let node = elements_in_order(doc)[*index];
            remove_attr(doc, node, "class");
        }
        Change::SetId(index, value) => {
            let node = elements_in_order(doc)[*index];
            set_attr(doc, node, "id", value);
        }
        Change::RemoveId(index) => {
            let node = elements_in_order(doc)[*index];
            remove_attr(doc, node, "id");
        }
        Change::SetDataK(index, value) => {
            let node = elements_in_order(doc)[*index];
            set_attr(doc, node, "data-k", value);
        }
        Change::RemoveDataK(index) => {
            let node = elements_in_order(doc)[*index];
            remove_attr(doc, node, "data-k");
        }
        Change::SetStyle(index, value) => {
            let node = elements_in_order(doc)[*index];
            set_attr(doc, node, "style", value);
        }
        Change::RemoveStyle(index) => {
            let node = elements_in_order(doc)[*index];
            remove_attr(doc, node, "style");
        }
        Change::SetLang(index, value) => {
            let node = elements_in_order(doc)[*index];
            set_attr(doc, node, "lang", value);
        }
        Change::RemoveLang(index) => {
            let node = elements_in_order(doc)[*index];
            remove_attr(doc, node, "lang");
        }
        Change::SetDir(index, value) => {
            let node = elements_in_order(doc)[*index];
            set_attr(doc, node, "dir", value);
        }
        Change::RemoveDir(index) => {
            let node = elements_in_order(doc)[*index];
            remove_attr(doc, node, "dir");
        }
        Change::SetDisabled(index, disabled) => {
            let node = elements_in_order(doc)[*index];
            if *disabled {
                set_attr(doc, node, "disabled", "");
            } else {
                remove_attr(doc, node, "disabled");
            }
        }
        Change::SetChecked(index, checked) => {
            let node = elements_in_order(doc)[*index];
            if is_checkbox_like(doc, node) {
                doc.set_checkbox_checked(node, *checked);
            } else {
                doc.set_element_state(node, ElementState::CHECKED, *checked);
            }
        }
        Change::SetHover(Some(index)) => {
            let node = elements_in_order(doc)[*index];
            doc.set_hover_node(Some(node));
        }
        Change::SetHover(None) => {
            doc.clear_hover();
        }
        Change::Text(index, value) => {
            let node = elements_in_order(doc)[*index];
            if let Some(text) = direct_text_child(doc, node) {
                doc.set_text(text, value);
            } else {
                let text = doc.create_text(value);
                doc.append_child(node, text);
            }
        }
        Change::Insert { parent, tag, attrs } => {
            let parent = elements_in_order(doc)[*parent];
            let element = create_with_attrs(doc, tag, attrs);
            doc.append_child(parent, element);
        }
        Change::Move { parent, child } => {
            let elements = elements_in_order(doc);
            doc.append_child(elements[*parent], elements[*child]);
        }
        Change::Remove(index) => {
            let node = elements_in_order(doc)[*index];
            doc.remove_node(node);
        }
    }
}

fn same_style_structs(a: &ComputedValues, b: &ComputedValues) -> bool {
    a.get_background() == b.get_background()
        && a.get_border() == b.get_border()
        && a.get_box() == b.get_box()
        && a.get_column() == b.get_column()
        && a.get_counters() == b.get_counters()
        && a.get_effects() == b.get_effects()
        && a.get_font() == b.get_font()
        && a.get_inherited_box() == b.get_inherited_box()
        && a.get_inherited_svg() == b.get_inherited_svg()
        && a.get_inherited_table() == b.get_inherited_table()
        && a.get_inherited_text() == b.get_inherited_text()
        && a.get_inherited_ui() == b.get_inherited_ui()
        && a.get_list() == b.get_list()
        && a.get_margin() == b.get_margin()
        && a.get_outline() == b.get_outline()
        && a.get_padding() == b.get_padding()
        && a.get_page() == b.get_page()
        && a.get_position() == b.get_position()
        && a.get_svg() == b.get_svg()
        && a.get_table() == b.get_table()
        && a.get_text() == b.get_text()
        && a.get_ui() == b.get_ui()
        && a.get_xul() == b.get_xul()
}

fn first_different_struct(a: &ComputedValues, b: &ComputedValues) -> Option<&'static str> {
    let checks: [(&'static str, bool); 23] = [
        ("background", a.get_background() == b.get_background()),
        ("border", a.get_border() == b.get_border()),
        ("box", a.get_box() == b.get_box()),
        ("column", a.get_column() == b.get_column()),
        ("counters", a.get_counters() == b.get_counters()),
        ("effects", a.get_effects() == b.get_effects()),
        ("font", a.get_font() == b.get_font()),
        (
            "inherited_box",
            a.get_inherited_box() == b.get_inherited_box(),
        ),
        (
            "inherited_svg",
            a.get_inherited_svg() == b.get_inherited_svg(),
        ),
        (
            "inherited_table",
            a.get_inherited_table() == b.get_inherited_table(),
        ),
        (
            "inherited_text",
            a.get_inherited_text() == b.get_inherited_text(),
        ),
        ("inherited_ui", a.get_inherited_ui() == b.get_inherited_ui()),
        ("list", a.get_list() == b.get_list()),
        ("margin", a.get_margin() == b.get_margin()),
        ("outline", a.get_outline() == b.get_outline()),
        ("padding", a.get_padding() == b.get_padding()),
        ("page", a.get_page() == b.get_page()),
        ("position", a.get_position() == b.get_position()),
        ("svg", a.get_svg() == b.get_svg()),
        ("table", a.get_table() == b.get_table()),
        ("text", a.get_text() == b.get_text()),
        ("ui", a.get_ui() == b.get_ui()),
        ("xul", a.get_xul() == b.get_xul()),
    ];
    checks
        .into_iter()
        .find_map(|(name, equal)| (!equal).then_some(name))
}

fn pseudo_style(
    doc: &Document,
    node: NodeId,
    pseudo: PseudoElement,
) -> Option<style::servo_arc::Arc<ComputedValues>> {
    doc.stylo_data(node)?
        .borrow()
        .styles
        .pseudos
        .get(&pseudo)
        .cloned()
}

fn compare_documents(
    doc: &Document,
    twin: &Document,
    seed: u64,
    sheet: &str,
    changes: &[String],
) -> Result<(), String> {
    let left = elements_in_order(doc);
    let right = elements_in_order(twin);
    if left.len() != right.len() {
        return Err(format!(
            "seed {seed}: element count {} != {}\nsheet:\n{sheet}\nchanges:\n{}\nhtml:\n{}",
            left.len(),
            right.len(),
            changes.join("\n"),
            doc.outer_html(doc.root()),
        ));
    }
    for (index, (&left_node, &right_node)) in left.iter().zip(&right).enumerate() {
        let left_primary = computed_style(doc, left_node);
        let right_primary = computed_style(twin, right_node);
        let mismatch = match (&left_primary, &right_primary) {
            (None, None) => None,
            (Some(left_style), Some(right_style)) => {
                first_different_struct(left_style, right_style).map(|name| name.to_string())
            }
            (None, Some(_)) => Some("missing primary style".to_string()),
            (Some(_), None) => Some("extra primary style".to_string()),
        };
        if let Some(diff) = mismatch {
            let tag = doc
                .element(left_node)
                .map(|el| doc.tag_name(el).to_string())
                .unwrap_or_default();
            return Err(format!(
                "seed {seed}: element {index} <{tag}> primary differs in {diff}\nsheet:\n{sheet}\nchanges:\n{}\nhtml:\n{}",
                changes.join("\n"),
                doc.outer_html(doc.root()),
            ));
        }
        if let (Some(left_style), Some(right_style)) = (&left_primary, &right_primary) {
            if !same_style_structs(left_style, right_style) {
                let diff = first_different_struct(left_style, right_style).unwrap_or("unknown");
                let tag = doc
                    .element(left_node)
                    .map(|el| doc.tag_name(el).to_string())
                    .unwrap_or_default();
                return Err(format!(
                    "seed {seed}: element {index} <{tag}> primary differs in {diff}\nsheet:\n{sheet}\nchanges:\n{}\nhtml:\n{}",
                    changes.join("\n"),
                    doc.outer_html(doc.root()),
                ));
            }
        }
        for pseudo in [PseudoElement::Before, PseudoElement::After] {
            let left_pseudo = pseudo_style(doc, left_node, pseudo);
            let right_pseudo = pseudo_style(twin, right_node, pseudo);
            let mismatch = match (&left_pseudo, &right_pseudo) {
                (None, None) => None,
                (Some(left_style), Some(right_style)) => {
                    first_different_struct(left_style, right_style).map(|name| name.to_string())
                }
                (None, Some(_)) => Some("missing pseudo style".to_string()),
                (Some(_), None) => Some("extra pseudo style".to_string()),
            };
            if let Some(diff) = mismatch {
                let tag = doc
                    .element(left_node)
                    .map(|el| doc.tag_name(el).to_string())
                    .unwrap_or_default();
                return Err(format!(
                    "seed {seed}: element {index} <{tag}> {pseudo:?} differs in {diff}\nsheet:\n{sheet}\nchanges:\n{}\nhtml:\n{}",
                    changes.join("\n"),
                    doc.outer_html(doc.root()),
                ));
            }
        }
    }
    Ok(())
}

#[test]
fn incremental_matches_fresh_after_random_changes() {
    for seed in 1..=300u64 {
        let mut sheet_rng = Rng::new(seed);
        let sheet = random_sheet(&mut sheet_rng);
        let shadow = seed % 4 == 0;
        let mut doc = build_doc(&mut Rng::new(seed ^ 0x1111), &sheet, shadow);
        let mut twin = build_doc(&mut Rng::new(seed ^ 0x1111), &sheet, shadow);
        let mut rng = Rng::new(seed ^ 0x2222);
        let mut changes = Vec::new();
        if let Err(error) = compare_documents(&doc, &twin, seed, &sheet, &changes) {
            panic!("initial mismatch: {error}");
        }
        for round in 0..12 {
            let count = 1 + rng.below(4);
            for _ in 0..count {
                let change = random_change(&mut rng, &doc);
                changes.push(format!("round {round}: {change:?}"));
                apply_change(&mut doc, &change);
                crate::style_snapshot::set_precise_invalidation_for_test(false);
                apply_change(&mut twin, &change);
                crate::style_snapshot::set_precise_invalidation_for_test(true);
            }
            doc.resolve_styles();
            twin.full_restyle_needed = true;
            twin.resolve_styles();
            if let Err(error) = compare_documents(&doc, &twin, seed, &sheet, &changes) {
                panic!("{error}");
            }
        }
    }
}

#[test]
fn change_and_change_back_before_a_flush() {
    let mut doc = Document::new();
    let body = create(&mut doc, "body");
    doc.append_child(doc.root(), body);
    let first = create_with_attrs(&mut doc, "div", &[("class".to_string(), "row".to_string())]);
    let second = create_with_attrs(&mut doc, "div", &[("class".to_string(), "row".to_string())]);
    doc.append_child(body, first);
    doc.append_child(body, second);
    doc.add_author_stylesheet(".hot ~ .row { color: rgb(255, 0, 0) }");
    doc.resolve_styles();
    let before = color(&doc, second);
    reset_restyle_count();
    set_attr(&mut doc, first, "class", "row hot");
    set_attr(&mut doc, first, "class", "row");
    doc.resolve_styles();
    assert_eq!(color(&doc, second), before);
    let restyles = restyle_count();
    assert!(restyles <= 1, "change and change back restyled {restyles}");
}

#[test]
fn snapshot_dropped_with_removed_node() {
    let mut doc = Document::new();
    let body = create(&mut doc, "body");
    doc.append_child(doc.root(), body);
    let parent = create_with_attrs(&mut doc, "div", &[("class".to_string(), "row".to_string())]);
    let child = create(&mut doc, "span");
    doc.append_child(parent, child);
    doc.append_child(body, parent);
    let other = create_with_attrs(&mut doc, "div", &[("class".to_string(), "row".to_string())]);
    doc.append_child(body, other);
    doc.add_author_stylesheet(".hot { color: rgb(255, 0, 0) }");
    doc.resolve_styles();
    set_attr(&mut doc, parent, "class", "hot");
    set_attr(&mut doc, child, "class", "hot");
    set_attr(&mut doc, other, "class", "hot");
    let parent_key = OpaqueNode(parent.raw() as usize);
    let child_key = OpaqueNode(child.raw() as usize);
    let other_key = OpaqueNode(other.raw() as usize);
    {
        let map = doc.style_snapshots.as_ref().expect("snapshots");
        assert!(map.contains_key(&parent_key));
        assert!(map.contains_key(&child_key));
        assert!(map.contains_key(&other_key));
    }
    doc.remove_node(parent);
    {
        let map = doc.style_snapshots.as_ref().expect("snapshots");
        assert!(!map.contains_key(&parent_key));
        assert!(!map.contains_key(&child_key));
        assert!(map.contains_key(&other_key));
    }
    doc.resolve_styles();
    assert_eq!(
        color(&doc, other),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );
}

#[test]
fn state_change_without_an_attribute() {
    let mut doc = Document::new();
    let body = create(&mut doc, "body");
    doc.append_child(doc.root(), body);
    let div = create(&mut doc, "div");
    doc.append_child(body, div);
    doc.add_author_stylesheet("div:hover { color: rgb(255, 0, 0) }");
    doc.resolve_styles();
    let initial = color(&doc, div);
    assert!(doc.set_element_state(div, ElementState::HOVER, true));
    doc.resolve_styles();
    assert_eq!(color(&doc, div), AbsoluteColor::srgb_legacy(255, 0, 0, 1.0));
    assert!(doc.set_element_state(div, ElementState::HOVER, false));
    doc.resolve_styles();
    assert_eq!(color(&doc, div), initial);

    let checkbox = create_with_attrs(
        &mut doc,
        "input",
        &[("type".to_string(), "checkbox".to_string())],
    );
    let sibling = create(&mut doc, "span");
    doc.append_child(body, checkbox);
    doc.append_child(body, sibling);
    doc.add_author_stylesheet("input:checked + span { color: rgb(0, 0, 255) }");
    doc.request_full_restyle();
    doc.resolve_styles();
    let sibling_initial = color(&doc, sibling);
    assert!(doc.set_checkbox_checked(checkbox, true));
    doc.resolve_styles();
    assert_eq!(
        color(&doc, sibling),
        AbsoluteColor::srgb_legacy(0, 0, 255, 1.0)
    );
    assert!(doc.set_checkbox_checked(checkbox, false));
    doc.resolve_styles();
    assert_eq!(color(&doc, sibling), sibling_initial);
}

#[test]
fn resolving_twice_restyles_nothing() {
    let mut doc = Document::new();
    let body = create(&mut doc, "body");
    doc.append_child(doc.root(), body);
    let first = create_with_attrs(&mut doc, "div", &[("class".to_string(), "row".to_string())]);
    let second = create_with_attrs(&mut doc, "div", &[("class".to_string(), "row".to_string())]);
    doc.append_child(body, first);
    doc.append_child(body, second);
    doc.add_author_stylesheet(".hot ~ .row { color: rgb(255, 0, 0) }");
    doc.resolve_styles();
    reset_restyle_count();
    doc.resolve_styles();
    assert_eq!(restyle_count(), 0);

    set_attr(&mut doc, first, "class", "row hot");
    doc.resolve_styles();
    assert!(restyle_count() > 0);
    reset_restyle_count();
    doc.resolve_styles();
    assert_eq!(restyle_count(), 0);
    assert_eq!(text_nodes_in_order(&doc).len(), 0);
}

struct Parity {
    doc: Document,
    twin: Document,
    sheet: &'static str,
    changes: Vec<String>,
}

impl Parity {
    fn initial(&self) {
        if let Err(error) = compare_documents(&self.doc, &self.twin, 0, self.sheet, &self.changes) {
            panic!("initial: {error}");
        }
    }

    fn edit<N>(
        &mut self,
        doc_nodes: &mut N,
        twin_nodes: &mut N,
        label: &str,
        edit: impl Fn(&mut Document, &mut N),
    ) {
        self.changes.push(label.to_string());
        crate::style_snapshot::set_precise_invalidation_for_test(false);
        edit(&mut self.doc, doc_nodes);
        crate::style_snapshot::set_precise_invalidation_for_test(true);
        edit(&mut self.twin, twin_nodes);
        self.doc.resolve_styles();
        self.twin.full_restyle_needed = true;
        self.twin.resolve_styles();
        if let Err(error) = compare_documents(&self.doc, &self.twin, 0, self.sheet, &self.changes) {
            panic!("{label}: {error}");
        }
    }
}

struct EmptyNodes {
    empty_box: NodeId,
    list: NodeId,
    s_empty: NodeId,
    inserted: Vec<NodeId>,
    text: Option<NodeId>,
    list_inserted: Vec<NodeId>,
    list_text: Option<NodeId>,
    s_inserted: Vec<NodeId>,
    s_text: Option<NodeId>,
    light_p_empty: NodeId,
    light_p_empty_text: NodeId,
    light_p_text_text: NodeId,
    light_p_inserted: Option<NodeId>,
    shadow_p_empty: NodeId,
    shadow_p_empty_text: NodeId,
    shadow_p_text_text: NodeId,
    shadow_p_inserted: Option<NodeId>,
}

const EMPTY_SHEET: &str = ".empty-box:empty + .after-empty { color: rgb(255, 0, 0) } \
    .list:empty + .hint { color: rgb(0, 0, 255) } \
    p:empty + q { color: rgb(0, 128, 0) } \
    p:not(:empty) + q { color: rgb(128, 0, 128) }";

const EMPTY_SHADOW_SHEET: &str = ".s-empty:empty + .s-after { color: rgb(0, 128, 0) } \
    p:empty + q { color: rgb(255, 128, 0) } \
    p:not(:empty) + q { color: rgb(128, 0, 255) }";

fn build_empty_doc() -> (Document, EmptyNodes) {
    let mut doc = Document::new();
    let body = create(&mut doc, "body");
    doc.append_child(doc.root(), body);
    let empty_box = create_with_attrs(
        &mut doc,
        "div",
        &[("class".to_string(), "empty-box".to_string())],
    );
    let after_empty = create_with_attrs(
        &mut doc,
        "div",
        &[("class".to_string(), "after-empty".to_string())],
    );
    let list = create_with_attrs(
        &mut doc,
        "div",
        &[("class".to_string(), "list".to_string())],
    );
    let hint = create_with_attrs(
        &mut doc,
        "div",
        &[("class".to_string(), "hint".to_string())],
    );
    let light_p_empty = create(&mut doc, "p");
    let light_p_empty_text = doc.create_text("");
    doc.append_child(light_p_empty, light_p_empty_text);
    let light_q_empty = create(&mut doc, "q");
    let light_p_text = create(&mut doc, "p");
    let light_p_text_text = doc.create_text("x");
    doc.append_child(light_p_text, light_p_text_text);
    let light_q_text = create(&mut doc, "q");
    for node in [
        empty_box,
        after_empty,
        list,
        hint,
        light_p_empty,
        light_q_empty,
        light_p_text,
        light_q_text,
    ] {
        doc.append_child(body, node);
    }
    let shadow_host = create(&mut doc, "div");
    doc.append_child(body, shadow_host);
    let shadow = doc
        .attach_shadow(shadow_host, ShadowRootMode::Open)
        .expect("shadow root");
    let s_empty = create_with_attrs(
        &mut doc,
        "div",
        &[("class".to_string(), "s-empty".to_string())],
    );
    let s_after = create_with_attrs(
        &mut doc,
        "div",
        &[("class".to_string(), "s-after".to_string())],
    );
    let shadow_p_empty = create(&mut doc, "p");
    let shadow_p_empty_text = doc.create_text("");
    doc.append_child(shadow_p_empty, shadow_p_empty_text);
    let shadow_q_empty = create(&mut doc, "q");
    let shadow_p_text = create(&mut doc, "p");
    let shadow_p_text_text = doc.create_text("x");
    doc.append_child(shadow_p_text, shadow_p_text_text);
    let shadow_q_text = create(&mut doc, "q");
    for node in [
        s_empty,
        s_after,
        shadow_p_empty,
        shadow_q_empty,
        shadow_p_text,
        shadow_q_text,
    ] {
        doc.append_child(shadow, node);
    }
    doc.add_author_stylesheet(EMPTY_SHEET);
    doc.add_shadow_stylesheet(shadow, EMPTY_SHADOW_SHEET);
    let nodes = EmptyNodes {
        empty_box,
        list,
        s_empty,
        inserted: Vec::new(),
        text: None,
        list_inserted: Vec::new(),
        list_text: None,
        s_inserted: Vec::new(),
        s_text: None,
        light_p_empty,
        light_p_empty_text,
        light_p_text_text,
        light_p_inserted: None,
        shadow_p_empty,
        shadow_p_empty_text,
        shadow_p_text_text,
        shadow_p_inserted: None,
    };
    (doc, nodes)
}

#[test]
fn empty_sibling_edits_match_fresh_restyle() {
    let (mut doc, mut nodes) = build_empty_doc();
    let (mut twin, mut twin_nodes) = build_empty_doc();
    doc.resolve_styles();
    twin.full_restyle_needed = true;
    twin.resolve_styles();
    let mut parity = Parity {
        doc,
        twin,
        sheet: EMPTY_SHEET,
        changes: Vec::new(),
    };
    parity.initial();
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "empty box insert element",
        |doc, nodes| {
            let child = create(doc, "div");
            doc.append_child(nodes.empty_box, child);
            nodes.inserted.push(child);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "empty box append second",
        |doc, nodes| {
            let child = create(doc, "div");
            doc.append_child(nodes.empty_box, child);
            nodes.inserted.push(child);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "empty box append third",
        |doc, nodes| {
            let child = create(doc, "div");
            doc.append_child(nodes.empty_box, child);
            nodes.inserted.push(child);
        },
    );
    for label in [
        "empty box remove to two",
        "empty box remove to one",
        "empty box remove to zero",
    ] {
        parity.edit(&mut nodes, &mut twin_nodes, label, |doc, nodes| {
            let child = nodes.inserted.pop().expect("inserted child");
            doc.remove_node(child);
        });
    }
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "empty box insert comment",
        |doc, nodes| {
            let comment = doc.create_comment("c");
            doc.append_child(nodes.empty_box, comment);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "empty box insert empty text",
        |doc, nodes| {
            let text = doc.create_text("");
            doc.append_child(nodes.empty_box, text);
            nodes.text = Some(text);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "empty box text to x",
        |doc, nodes| {
            let text = nodes.text.expect("empty text");
            assert!(doc.set_text(text, "x"));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "empty box text to empty",
        |doc, nodes| {
            let text = nodes.text.expect("empty text");
            assert!(doc.set_text(text, ""));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "empty box set_inner_html span",
        |doc, nodes| {
            assert!(doc.set_inner_html(nodes.empty_box, "<span></span>"));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "empty box set_inner_html empty",
        |doc, nodes| {
            assert!(doc.set_inner_html(nodes.empty_box, ""));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "list insert element",
        |doc, nodes| {
            let child = create(doc, "div");
            doc.append_child(nodes.list, child);
            nodes.list_inserted.push(child);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "list remove element",
        |doc, nodes| {
            let child = nodes.list_inserted.pop().expect("list child");
            doc.remove_node(child);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "list insert empty text",
        |doc, nodes| {
            let text = doc.create_text("");
            doc.append_child(nodes.list, text);
            nodes.list_text = Some(text);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "list text to x",
        |doc, nodes| {
            let text = nodes.list_text.expect("list text");
            assert!(doc.set_text(text, "x"));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "list text to empty",
        |doc, nodes| {
            let text = nodes.list_text.expect("list text");
            assert!(doc.set_text(text, ""));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "list set_inner_html span",
        |doc, nodes| {
            assert!(doc.set_inner_html(nodes.list, "<span></span>"));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "list set_inner_html empty",
        |doc, nodes| {
            assert!(doc.set_inner_html(nodes.list, ""));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow empty insert element",
        |doc, nodes| {
            let child = create(doc, "div");
            doc.append_child(nodes.s_empty, child);
            nodes.s_inserted.push(child);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow empty append second",
        |doc, nodes| {
            let child = create(doc, "div");
            doc.append_child(nodes.s_empty, child);
            nodes.s_inserted.push(child);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow empty append third",
        |doc, nodes| {
            let child = create(doc, "div");
            doc.append_child(nodes.s_empty, child);
            nodes.s_inserted.push(child);
        },
    );
    for label in [
        "shadow empty remove to two",
        "shadow empty remove to one",
        "shadow empty remove to zero",
    ] {
        parity.edit(&mut nodes, &mut twin_nodes, label, |doc, nodes| {
            let child = nodes.s_inserted.pop().expect("shadow child");
            doc.remove_node(child);
        });
    }
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow empty insert comment",
        |doc, nodes| {
            let comment = doc.create_comment("c");
            doc.append_child(nodes.s_empty, comment);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow empty insert empty text",
        |doc, nodes| {
            let text = doc.create_text("");
            doc.append_child(nodes.s_empty, text);
            nodes.s_text = Some(text);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow empty text to x",
        |doc, nodes| {
            let text = nodes.s_text.expect("shadow text");
            assert!(doc.set_text(text, "x"));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow empty text to empty",
        |doc, nodes| {
            let text = nodes.s_text.expect("shadow text");
            assert!(doc.set_text(text, ""));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow empty set_inner_html span",
        |doc, nodes| {
            assert!(doc.set_inner_html(nodes.s_empty, "<span></span>"));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow empty set_inner_html empty",
        |doc, nodes| {
            assert!(doc.set_inner_html(nodes.s_empty, ""));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "light p empty text to x",
        |doc, nodes| {
            assert!(doc.set_text(nodes.light_p_empty_text, "x"));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "light p empty text to empty",
        |doc, nodes| {
            assert!(doc.set_text(nodes.light_p_empty_text, ""));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "light p not empty text to empty",
        |doc, nodes| {
            assert!(doc.set_text(nodes.light_p_text_text, ""));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "light p not empty text to x",
        |doc, nodes| {
            assert!(doc.set_text(nodes.light_p_text_text, "x"));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "light p empty insert element",
        |doc, nodes| {
            let child = create(doc, "span");
            doc.append_child(nodes.light_p_empty, child);
            nodes.light_p_inserted = Some(child);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "light p empty remove element",
        |doc, nodes| {
            let child = nodes.light_p_inserted.take().expect("light p child");
            doc.remove_node(child);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow p empty text to x",
        |doc, nodes| {
            assert!(doc.set_text(nodes.shadow_p_empty_text, "x"));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow p empty text to empty",
        |doc, nodes| {
            assert!(doc.set_text(nodes.shadow_p_empty_text, ""));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow p not empty text to empty",
        |doc, nodes| {
            assert!(doc.set_text(nodes.shadow_p_text_text, ""));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow p not empty text to x",
        |doc, nodes| {
            assert!(doc.set_text(nodes.shadow_p_text_text, "x"));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow p empty insert element",
        |doc, nodes| {
            let child = create(doc, "span");
            doc.append_child(nodes.shadow_p_empty, child);
            nodes.shadow_p_inserted = Some(child);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow p empty remove element",
        |doc, nodes| {
            let child = nodes.shadow_p_inserted.take().expect("shadow p child");
            doc.remove_node(child);
        },
    );
}

const LIGHT_SHEET: &str = ".a + .a { color: rgb(1, 2, 3) } \
    .a ~ .a { background-color: rgb(4, 5, 6) } \
    .a:nth-child(2n) { color: rgb(10, 20, 30) } \
    .a:hover + .a { color: rgb(40, 50, 60) } \
    .a:active + .a { color: rgb(70, 80, 90) } \
    .a:focus-within + .a { color: rgb(100, 110, 120) } \
    [dir=auto]:dir(rtl) + .dir-after { color: rgb(130, 140, 150) } \
    select:valid + .sel-after { color: rgb(160, 170, 180) } \
    select:invalid + .sel-after { color: rgb(190, 200, 210) } \
    textarea:valid + .ta-after { color: rgb(220, 230, 240) } \
    textarea:invalid + .ta-after { color: rgb(250, 10, 20) } \
    textarea:placeholder-shown + .ta-after { background-color: rgb(30, 40, 50) } \
    .styled { color: rgb(60, 70, 80) } \
    .cell[data-k] { background-color: rgb(90, 100, 110) }";

struct LightNodes {
    list: NodeId,
    rows: Vec<NodeId>,
    cells: Vec<NodeId>,
    select: NodeId,
    options: Vec<NodeId>,
    textarea: NodeId,
    textarea_text: NodeId,
    dir_text: NodeId,
    extra: Option<NodeId>,
    new_row: Option<NodeId>,
}

fn build_light_doc() -> (Document, LightNodes) {
    let mut rows = String::new();
    for index in 0..30 {
        let text = if index == 0 { "deep" } else { "r" };
        rows.push_str(&format!(
            "<div class=a><span class=cell>{text}</span></div>"
        ));
    }
    let html = format!(
        "<!doctype html><body><div id=list>{rows}</div>\
         <select id=sel required><option id=opt1 selected>a</option><option id=opt2>b</option></select>\
         <div class=sel-after></div>\
         <textarea id=ta required placeholder=p>initial</textarea>\
         <div class=ta-after></div>\
         <div id=dirbox dir=auto><span id=dirspan>abc</span></div>\
         <div class=dir-after></div></body>"
    );
    let mut doc = Document::from_html(&html);
    doc.add_author_stylesheet(LIGHT_SHEET);
    let list = doc.get_element_by_id("list").expect("list");
    let rows = doc
        .query_selector_all(doc.root(), "#list > .a")
        .expect("valid selector");
    let cells = doc
        .query_selector_all(doc.root(), "#list > .a > .cell")
        .expect("valid selector");
    let select = doc.get_element_by_id("sel").expect("select");
    let options = doc
        .query_selector_all(doc.root(), "#sel > option")
        .expect("valid selector");
    let textarea = doc.get_element_by_id("ta").expect("textarea");
    let textarea_text = direct_text_child(&doc, textarea).expect("textarea text");
    let dirspan = doc.get_element_by_id("dirspan").expect("dirspan");
    let dir_text = direct_text_child(&doc, dirspan).expect("dir text");
    let nodes = LightNodes {
        list,
        rows,
        cells,
        select,
        options,
        textarea,
        textarea_text,
        dir_text,
        extra: None,
        new_row: None,
    };
    (doc, nodes)
}

const HAS_SHEET: &str = ".box:has(.flag) + .after { color: rgb(255, 0, 0) } \
    .box:has(> .item:hover) ~ .after { background-color: rgb(0, 255, 0) }";

struct HasNodes {
    box_node: NodeId,
    flag: NodeId,
    item: NodeId,
    extra_flag: Option<NodeId>,
}

fn build_has_doc() -> (Document, HasNodes) {
    let mut doc = Document::from_html(
        "<!doctype html><body><div class=box><span class=flag></span>\
         <div class=item>x</div></div><div class=after>after</div></body>",
    );
    doc.add_author_stylesheet(HAS_SHEET);
    let box_node = doc
        .query_selector(doc.root(), ".box")
        .expect("valid selector")
        .expect("box");
    let flag = doc
        .query_selector(doc.root(), ".flag")
        .expect("valid selector")
        .expect("flag");
    let item = doc
        .query_selector(doc.root(), ".item")
        .expect("valid selector")
        .expect("item");
    (
        doc,
        HasNodes {
            box_node,
            flag,
            item,
            extra_flag: None,
        },
    )
}

const SHADOW_LIGHT_SHEET: &str = ".host-wrap + .light-after { color: rgb(1, 2, 3) } \
    .a + .b { color: rgb(4, 5, 6) } \
    .a ~ .b { background-color: rgb(7, 8, 9) }";

const SHADOW_SHEET: &str = ".s-a + .s-b { color: rgb(255, 0, 0) } \
    .s-a ~ .s-c { background-color: rgb(0, 255, 0) } \
    .s-row:nth-child(odd) { color: rgb(0, 0, 255) } \
    .s-item:hover + .s-after { color: rgb(255, 255, 0) } \
    :host(.on) .s-b { color: rgb(0, 255, 255) } \
    ::slotted(.pick) { color: rgb(255, 0, 255) } \
    ::slotted(.a) { background-color: rgb(128, 128, 0) }";

const SHADOW_HAS_SHEET: &str = ".a:has(.x) + .b { color: rgb(10, 20, 30) } \
    .a:has(.x) ~ .b { background-color: rgb(40, 50, 60) } \
    .s-wrap:has(.s-flag) + .s-after { color: rgb(70, 80, 90) }";

struct ShadowNodes {
    host: NodeId,
    shadow: NodeId,
    s_a: NodeId,
    s_b: NodeId,
    s_rows: Vec<NodeId>,
    s_item_inner: NodeId,
    s_wrap: NodeId,
    s_flag: NodeId,
    x: NodeId,
    slot_a: NodeId,
    slot_b: NodeId,
    slot_c: NodeId,
    inserted: Option<NodeId>,
    inserted_row: Option<NodeId>,
    inserted_flag: Option<NodeId>,
}

fn build_shadow_doc() -> (Document, ShadowNodes) {
    let mut doc = Document::from_html(
        "<!doctype html><body><div id=host class=\"host-wrap a\">\
         <span id=slot-a class=\"a pick\">A</span>\
         <span id=slot-b class=\"b pick\">B</span>\
         <span id=slot-c class=c>C</span></div>\
         <div class=light-after>after</div></body>",
    );
    doc.add_author_stylesheet(SHADOW_LIGHT_SHEET);
    let host = doc.get_element_by_id("host").expect("host");
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    let s_a = create_with_attrs(
        &mut doc,
        "div",
        &[("class".to_string(), "a s-a".to_string())],
    );
    let x = create_with_attrs(&mut doc, "span", &[("class".to_string(), "x".to_string())]);
    doc.append_child(s_a, x);
    doc.append_child(shadow, s_a);
    let s_b = create_with_attrs(
        &mut doc,
        "div",
        &[("class".to_string(), "b s-b".to_string())],
    );
    doc.append_child(shadow, s_b);
    let s_c = create_with_attrs(&mut doc, "div", &[("class".to_string(), "s-c".to_string())]);
    doc.append_child(shadow, s_c);
    let s_list = create_with_attrs(
        &mut doc,
        "div",
        &[("class".to_string(), "s-list".to_string())],
    );
    doc.append_child(shadow, s_list);
    let mut s_rows = Vec::new();
    for _ in 0..5 {
        let row = create_with_attrs(
            &mut doc,
            "div",
            &[("class".to_string(), "s-row".to_string())],
        );
        doc.append_child(s_list, row);
        s_rows.push(row);
    }
    let s_item = create_with_attrs(
        &mut doc,
        "div",
        &[("class".to_string(), "s-item".to_string())],
    );
    let s_item_inner = create(&mut doc, "span");
    doc.append_child(s_item, s_item_inner);
    doc.append_child(shadow, s_item);
    let s_after_item = create_with_attrs(
        &mut doc,
        "div",
        &[("class".to_string(), "s-after".to_string())],
    );
    doc.append_child(shadow, s_after_item);
    let s_wrap = create_with_attrs(
        &mut doc,
        "div",
        &[("class".to_string(), "s-wrap".to_string())],
    );
    let s_flag = create_with_attrs(
        &mut doc,
        "span",
        &[("class".to_string(), "s-flag".to_string())],
    );
    doc.append_child(s_wrap, s_flag);
    doc.append_child(shadow, s_wrap);
    let s_after_wrap = create_with_attrs(
        &mut doc,
        "div",
        &[("class".to_string(), "s-after".to_string())],
    );
    doc.append_child(shadow, s_after_wrap);
    let slot = create(&mut doc, "slot");
    doc.append_child(shadow, slot);
    doc.add_shadow_stylesheet(shadow, SHADOW_SHEET);
    let slot_a = doc.get_element_by_id("slot-a").expect("slot-a");
    let slot_b = doc.get_element_by_id("slot-b").expect("slot-b");
    let slot_c = doc.get_element_by_id("slot-c").expect("slot-c");
    let nodes = ShadowNodes {
        host,
        shadow,
        s_a,
        s_b,
        s_rows,
        s_item_inner,
        s_wrap,
        s_flag,
        x,
        slot_a,
        slot_b,
        slot_c,
        inserted: None,
        inserted_row: None,
        inserted_flag: None,
    };
    (doc, nodes)
}

#[test]
fn narrowed_ancestor_sibling_edits_match_fresh_restyle() {
    let (doc, mut nodes) = build_light_doc();
    let (twin, mut twin_nodes) = build_light_doc();
    let mut parity = Parity {
        doc,
        twin,
        sheet: LIGHT_SHEET,
        changes: Vec::new(),
    };
    parity.doc.resolve_styles();
    parity.twin.full_restyle_needed = true;
    parity.twin.resolve_styles();
    parity.initial();
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "cell add styled class",
        |doc, nodes| {
            set_attr(doc, nodes.cells[0], "class", "cell styled");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "cell remove styled class",
        |doc, nodes| {
            set_attr(doc, nodes.cells[0], "class", "cell");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "cell add data-k",
        |doc, nodes| {
            set_attr(doc, nodes.cells[0], "data-k", "1");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "cell remove data-k",
        |doc, nodes| {
            remove_attr(doc, nodes.cells[0], "data-k");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "insert unstyled descendant",
        |doc, nodes| {
            let child = create(doc, "span");
            doc.append_child(nodes.rows[0], child);
            nodes.extra = Some(child);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "new descendant add styled class",
        |doc, nodes| {
            let child = nodes.extra.expect("extra");
            set_attr(doc, child, "class", "styled");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "new descendant remove class",
        |doc, nodes| {
            let child = nodes.extra.expect("extra");
            remove_attr(doc, child, "class");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "remove unstyled descendant",
        |doc, nodes| {
            let child = nodes.extra.take().expect("extra");
            doc.remove_node(child);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "hover deep child",
        |doc, nodes| {
            doc.set_hover_node(Some(nodes.cells[0]));
        },
    );
    parity.edit(&mut nodes, &mut twin_nodes, "clear hover", |doc, _| {
        doc.clear_hover();
    });
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "active deep child",
        |doc, nodes| {
            doc.set_active_node(Some(nodes.cells[0]));
        },
    );
    parity.edit(&mut nodes, &mut twin_nodes, "clear active", |doc, _| {
        doc.set_active_node(None::<NodeId>);
    });
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "focus deep child",
        |doc, nodes| {
            doc.set_focus_to(nodes.cells[0]);
        },
    );
    parity.edit(&mut nodes, &mut twin_nodes, "clear focus", |doc, _| {
        doc.clear_focus();
    });
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "dir text to rtl",
        |doc, nodes| {
            assert!(doc.set_text(nodes.dir_text, "\u{05d0}"));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "dir text to ltr",
        |doc, nodes| {
            assert!(doc.set_text(nodes.dir_text, "abc"));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "select opt2 selected",
        |doc, nodes| {
            set_attr(doc, nodes.options[1], "selected", "");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "select opt2 unselected",
        |doc, nodes| {
            remove_attr(doc, nodes.options[1], "selected");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "select disable opt1",
        |doc, nodes| {
            set_attr(doc, nodes.options[0], "disabled", "");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "select enable opt1",
        |doc, nodes| {
            remove_attr(doc, nodes.options[0], "disabled");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "select remove opt2",
        |doc, nodes| {
            let option = nodes.options.pop().expect("option");
            doc.remove_node(option);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "select remove opt1",
        |doc, nodes| {
            let option = nodes.options.pop().expect("option");
            doc.remove_node(option);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "select insert option",
        |doc, nodes| {
            let option = create(doc, "option");
            let text = doc.create_text("n");
            doc.append_child(option, text);
            doc.append_child(nodes.select, option);
            nodes.options.push(option);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "select new option selected",
        |doc, nodes| {
            let option = *nodes.options.last().expect("option");
            set_attr(doc, option, "selected", "");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "textarea text empty",
        |doc, nodes| {
            assert!(doc.set_text(nodes.textarea_text, ""));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "textarea text initial",
        |doc, nodes| {
            assert!(doc.set_text(nodes.textarea_text, "initial"));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "textarea value empty",
        |doc, nodes| {
            assert!(doc.set_text_input_value(nodes.textarea, ""));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "textarea value hi",
        |doc, nodes| {
            assert!(doc.set_text_input_value(nodes.textarea, "hi"));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "textarea value empty again",
        |doc, nodes| {
            assert!(doc.set_text_input_value(nodes.textarea, ""));
        },
    );
    parity.edit(&mut nodes, &mut twin_nodes, "insert row", |doc, nodes| {
        let row = create_with_attrs(doc, "div", &[("class".to_string(), "a".to_string())]);
        let cell = create_with_attrs(doc, "span", &[("class".to_string(), "cell".to_string())]);
        let text = doc.create_text("new");
        doc.append_child(cell, text);
        doc.append_child(row, cell);
        doc.append_child(nodes.list, row);
        nodes.new_row = Some(row);
    });
    parity.edit(&mut nodes, &mut twin_nodes, "remove row", |doc, nodes| {
        let row = nodes.new_row.take().expect("new row");
        doc.remove_node(row);
    });

    let (doc, mut nodes) = build_has_doc();
    let (twin, mut twin_nodes) = build_has_doc();
    let mut parity = Parity {
        doc,
        twin,
        sheet: HAS_SHEET,
        changes: Vec::new(),
    };
    parity.doc.resolve_styles();
    parity.twin.full_restyle_needed = true;
    parity.twin.resolve_styles();
    parity.initial();
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "has flag remove class",
        |doc, nodes| {
            remove_attr(doc, nodes.flag, "class");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "has flag add class",
        |doc, nodes| {
            set_attr(doc, nodes.flag, "class", "flag");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "has hover item",
        |doc, nodes| {
            doc.set_hover_node(Some(nodes.item));
        },
    );
    parity.edit(&mut nodes, &mut twin_nodes, "has clear hover", |doc, _| {
        doc.clear_hover();
    });
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "has insert flag element",
        |doc, nodes| {
            let flag = create_with_attrs(doc, "span", &[("class".to_string(), "flag".to_string())]);
            doc.append_child(nodes.box_node, flag);
            nodes.extra_flag = Some(flag);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "has remove flag element",
        |doc, nodes| {
            let flag = nodes.extra_flag.take().expect("extra flag");
            doc.remove_node(flag);
        },
    );

    let (doc, mut nodes) = build_shadow_doc();
    let (twin, mut twin_nodes) = build_shadow_doc();
    let mut parity = Parity {
        doc,
        twin,
        sheet: SHADOW_SHEET,
        changes: Vec::new(),
    };
    parity.doc.resolve_styles();
    parity.twin.full_restyle_needed = true;
    parity.twin.resolve_styles();
    parity.initial();
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow s-a remove class",
        |doc, nodes| {
            set_attr(doc, nodes.s_a, "class", "a");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow s-a add class",
        |doc, nodes| {
            set_attr(doc, nodes.s_a, "class", "a s-a");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow insert row",
        |doc, nodes| {
            let row = create_with_attrs(doc, "div", &[("class".to_string(), "s-row".to_string())]);
            assert!(doc.insert_before(nodes.s_rows[0], row));
            nodes.inserted_row = Some(row);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow remove row",
        |doc, nodes| {
            let row = nodes.inserted_row.take().expect("row");
            doc.remove_node(row);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow insert s-a before s-b",
        |doc, nodes| {
            let s_a = create_with_attrs(doc, "div", &[("class".to_string(), "a s-a".to_string())]);
            assert!(doc.insert_before(nodes.s_b, s_a));
            nodes.inserted = Some(s_a);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow remove inserted s-a",
        |doc, nodes| {
            let s_a = nodes.inserted.take().expect("s-a");
            doc.remove_node(s_a);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "slot b remove class",
        |doc, nodes| {
            set_attr(doc, nodes.slot_b, "class", "pick");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "slot b add class",
        |doc, nodes| {
            set_attr(doc, nodes.slot_b, "class", "b pick");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "slot a remove class",
        |doc, nodes| {
            set_attr(doc, nodes.slot_a, "class", "pick");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "slot a add class",
        |doc, nodes| {
            set_attr(doc, nodes.slot_a, "class", "a pick");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "slot a remove pick",
        |doc, nodes| {
            set_attr(doc, nodes.slot_a, "class", "a");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "slot a add pick",
        |doc, nodes| {
            set_attr(doc, nodes.slot_a, "class", "a pick");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "slot c add a class",
        |doc, nodes| {
            set_attr(doc, nodes.slot_c, "class", "c a");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "slot c remove a class",
        |doc, nodes| {
            set_attr(doc, nodes.slot_c, "class", "c");
        },
    );
    parity.edit(&mut nodes, &mut twin_nodes, "host add on", |doc, nodes| {
        set_attr(doc, nodes.host, "class", "host-wrap a on");
    });
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "host remove on",
        |doc, nodes| {
            set_attr(doc, nodes.host, "class", "host-wrap a");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "host remove host-wrap",
        |doc, nodes| {
            set_attr(doc, nodes.host, "class", "a");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "host add host-wrap",
        |doc, nodes| {
            set_attr(doc, nodes.host, "class", "host-wrap a");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow hover inner",
        |doc, nodes| {
            doc.set_hover_node(Some(nodes.s_item_inner));
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow clear hover",
        |doc, _| {
            doc.clear_hover();
        },
    );
    parity
        .doc
        .add_shadow_stylesheet(nodes.shadow, SHADOW_HAS_SHEET);
    parity
        .twin
        .add_shadow_stylesheet(twin_nodes.shadow, SHADOW_HAS_SHEET);
    parity.sheet = SHADOW_HAS_SHEET;
    parity.changes.push("shadow add has sheet".to_string());
    parity.doc.request_full_restyle();
    parity.twin.full_restyle_needed = true;
    parity.doc.resolve_styles();
    parity.twin.resolve_styles();
    if let Err(error) = compare_documents(
        &parity.doc,
        &parity.twin,
        0,
        SHADOW_HAS_SHEET,
        &parity.changes,
    ) {
        panic!("shadow add has sheet: {error}");
    }
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow x remove class",
        |doc, nodes| {
            remove_attr(doc, nodes.x, "class");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow x add class",
        |doc, nodes| {
            set_attr(doc, nodes.x, "class", "x");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow s-a remove a class",
        |doc, nodes| {
            set_attr(doc, nodes.s_a, "class", "s-a");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow s-a add a class",
        |doc, nodes| {
            set_attr(doc, nodes.s_a, "class", "a s-a");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow s-flag remove class",
        |doc, nodes| {
            remove_attr(doc, nodes.s_flag, "class");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow s-flag add class",
        |doc, nodes| {
            set_attr(doc, nodes.s_flag, "class", "s-flag");
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow insert s-flag element",
        |doc, nodes| {
            let flag =
                create_with_attrs(doc, "span", &[("class".to_string(), "s-flag".to_string())]);
            doc.append_child(nodes.s_wrap, flag);
            nodes.inserted_flag = Some(flag);
        },
    );
    parity.edit(
        &mut nodes,
        &mut twin_nodes,
        "shadow remove s-flag element",
        |doc, nodes| {
            let flag = nodes.inserted_flag.take().expect("flag");
            doc.remove_node(flag);
        },
    );
}

#[test]
fn auto_dir_scope_added_after_load_still_restyles_text() {
    for cloned in [false, true] {
        let mut doc = Document::from_html(
            "<!doctype html><body><div id=box><span id=t>abc</span></div></body>",
        );
        doc.resolve_styles();
        let box_node = doc.get_element_by_id("box").expect("box");
        let span = doc.get_element_by_id("t").expect("t");
        let text = direct_text_child(&doc, span).expect("text");
        if cloned {
            let bdi = create(&mut doc, "bdi");
            let copy = doc.deep_clone_node(bdi);
            doc.append_child(box_node, copy);
            doc.append_child(copy, span);
        } else {
            set_attr(&mut doc, box_node, "dir", "AUTO");
        }
        assert!(doc.set_text(text, "\u{05d0}"));
        doc.resolve_styles();
        assert_eq!(matches_selector(&doc, span, ":dir(rtl)"), Ok(true));
        assert!(doc.set_text(text, "abc"));
        doc.resolve_styles();
        assert_eq!(matches_selector(&doc, span, ":dir(rtl)"), Ok(false));
    }
}

/// Each element keeps its old map of variables when the new one is equal, but never by giving up
/// the style it shares with a sibling: the children would no longer share theirs.
#[test]
fn equal_variables_keep_their_map_and_siblings_still_share_a_style() {
    let mut doc = Document::from_html(
        "<!doctype html><style>.a{--x:1} .b{--x:1;color:red} .c{--x:1;color:blue}</style>\
         <body><p id=one class=a></p><p id=two class=b></p></body>",
    );
    doc.resolve_styles();
    let one = doc.get_element_by_id("one").expect("one");
    let two = doc.get_element_by_id("two").expect("two");
    let old = doc.computed_style(one).expect("old style");
    set_attr(&mut doc, one, "class", "c");
    set_attr(&mut doc, two, "class", "c");
    doc.resolve_styles();
    let new = doc.computed_style(one).expect("new style");
    let shared = doc.computed_style(two).expect("shared style");
    assert!(new
        .custom_properties()
        .inherits_from(old.custom_properties()));
    assert!(std::ptr::eq(&*new, &*shared));
}
