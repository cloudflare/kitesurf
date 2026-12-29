// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Rules written one by one into a `<style>` give the page that the same text written at once
//! gives. Nothing here depends on when a sheet is parsed, so older commits must pass it too.

use html5ever::local_name;
use wave_dom::{Document, NamespaceId, Viewport};

use crate::test_support::query_selector_id;
use crate::wave_doc::WaveDoc;
use crate::DomHandle;

const RULES: [&str; 10] = [
    "@layer low, high;",
    "@layer high { .card { color: rgb(1, 2, 3) } }",
    "@layer low { .card { color: rgb(9, 9, 9); margin-left: 7px } }",
    "@media screen { li { font-size: 21px } }",
    "@media print { li { font-size: 5px } }",
    ".list:has(.on) { margin-left: 11px }",
    ".on + li { margin-left: 13px }",
    "@keyframes grow { from { width: 1px } to { width: 9px } }",
    ".on { animation: grow 5s; list-style-type: ks }",
    "@counter-style ks { system: cyclic; symbols: x }",
];

const PROPERTIES: [&str; 5] = [
    "color",
    "margin-left",
    "font-size",
    "animation-name",
    "list-style-type",
];

/// A page whose `<style>` holds `css`, with the id of its text node. It is resolved, so the
/// changes that follow meet styles and a layout that exist.
fn page(css: &str) -> (DomHandle, u32) {
    let html = format!(
        r#"<!DOCTYPE html><html><head><style id="s">{css}</style></head><body>
<ul class="list"><li id="one" class="card">1</li><li id="two" class="card">2</li></ul>
</body></html>"#
    );
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let style = query_selector_id(&dom, "#s");
    let text = dom.child_ids(style)[0];
    (dom, text)
}

fn switch_on(dom: &DomHandle) {
    let one = query_selector_id(dom, "#one");
    assert!(dom.set_attribute(one, "class", "card on"));
}

fn styles(dom: &DomHandle) -> Vec<Option<String>> {
    dom.resolve_layout();
    let mut values = Vec::new();
    for selector in [".list", "#one", "#two"] {
        let node = query_selector_id(dom, selector);
        for property in PROPERTIES {
            values.push(dom.computed_style_value(node, property));
        }
    }
    values
}

#[test]
fn rules_written_one_by_one_equal_the_same_text_written_at_once() {
    let (at_once, _) = page(&format!("i {{}}\n{}", RULES.join("\n")));
    switch_on(&at_once);
    let expected = styles(&at_once);
    assert!(expected.contains(&Some("rgb(1, 2, 3)".to_string())));
    assert!(expected.contains(&Some("13px".to_string())));

    for read_every in [1, 3, RULES.len() + 1] {
        for switch_after in [0, 5, RULES.len() - 1] {
            let (dom, text) = page("i {}");
            for (index, rule) in RULES.iter().enumerate() {
                assert!(dom.append_node_text(text, &format!("\n{rule}")));
                if index == switch_after {
                    switch_on(&dom);
                }
                if (index + 1) % read_every == 0 {
                    styles(&dom);
                }
            }
            assert_eq!(
                styles(&dom),
                expected,
                "read every {read_every}, class set after {switch_after}"
            );
        }
    }
}

#[test]
fn a_pending_sheet_keeps_the_base_url_it_was_written_under() {
    let (dom, text) = page("i {}");
    assert!(dom.append_node_text(text, "#one { background-image: url(a.png) }"));
    let base = dom.create_element("base");
    dom.set_attribute(base, "href", "https://other.example/");
    let head = query_selector_id(&dom, "head");
    assert!(dom.append_child_node(head, base));
    dom.resolve_layout();
    let one = query_selector_id(&dom, "#one");
    let image = dom.computed_style_value(one, "background-image");
    let image = image.unwrap_or_default();
    assert!(image.contains("https://test.example/a.png"), "{image}");
}

fn font_document(css: &str) -> WaveDoc {
    crate::style::cssom::init_style_prefs();
    let html = format!("<!DOCTYPE html><style>{css}</style><p>text</p>");
    let base = url::Url::parse("https://fonts.test/").expect("base url parses");
    let dom = Document::parse_html_parts_deferred(&[&html], base, Viewport::default(), true);
    let mut doc = WaveDoc::from_document(dom, wave_text::fonts::FontRegistry::new());
    doc.scan_initial_resources();
    doc
}

fn declared_fonts(doc: &WaveDoc) -> Vec<&str> {
    let faces = doc.declared_font_faces.iter();
    faces.map(|face| face.url.as_str()).collect()
}

#[test]
fn font_faces_written_one_by_one_are_declared_at_the_next_style_resolution() {
    let faces = ["a", "b", "c"]
        .map(|name| format!("@font-face {{ font-family: {name}; src: url(/{name}.woff2) }} "));
    let mut at_once = font_document(&faces.join(""));
    let _ = at_once.resolve_style_only(0.0);
    let expected = declared_fonts(&at_once);
    assert_eq!(expected.len(), faces.len());

    let mut doc = font_document("i {}");
    let _ = doc.resolve_style_only(0.0);
    let style = doc.query_selector(doc.root(), "style");
    let style = style.expect("selector parses").expect("style exists");
    let text = doc.last_child(style).expect("style text");
    for face in &faces {
        assert!(doc.append_text_in_place(text, face));
        assert!(declared_fonts(&doc).is_empty());
    }
    let _ = doc.resolve_style_only(0.0);
    assert_eq!(declared_fonts(&doc), expected);
}

#[test]
fn removing_a_pending_style_resolves_the_page_like_any_other_style() {
    let mut doc = font_document("i {}");
    let find = |doc: &WaveDoc, selector: &str| {
        let found = doc.query_selector(doc.root(), selector);
        found.expect("selector parses").expect("element exists")
    };
    let style = find(&doc, "style");
    let paragraph = find(&doc, "p");
    let kind = local_name!("type");
    doc.set_attr(style, kind.clone(), NamespaceId::None, None, "text/plain");
    doc.remove_attr(style, &kind, NamespaceId::None);
    assert!(doc.computed_style(paragraph).is_none());
    doc.detach_node(style);
    let _ = doc.resolve_style_only(0.0);
    assert!(doc.computed_style(paragraph).is_some());
}
