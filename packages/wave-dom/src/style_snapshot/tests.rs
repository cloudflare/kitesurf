// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use markup5ever::{local_name, LocalName};
use style::color::AbsoluteColor;
use style::dom::OpaqueNode;
use style::properties::ComputedValues;
use style::selector_parser::PseudoElement;
use stylo_dom::ElementState;

use crate::stylo_bridge::{computed_style, reset_restyle_count, restyle_count};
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
    let element = doc.element(node)?;
    element
        .stylo_data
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
                .map(|el| el.local_name.to_string())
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
                    .map(|el| el.local_name.to_string())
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
                    .map(|el| el.local_name.to_string())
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
