// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `:lang()` takes `lang` from HTML, SVG and MathML elements only, and the
//! XML-namespaced `xml:lang` from any element, with `xml:lang` winning over
//! `lang`. A literal HTML attribute named `xml:lang` has no XML namespace and
//! is not read: https://html.spec.whatwg.org/multipage/dom.html#the-lang-and-xml:lang-attributes

use crate::DomHandle;

/// A namespace that is not HTML, SVG or MathML, where `lang` does not apply.
const FOREIGN_NS: &str = "urn:kitesurf:lang-test";

fn page(body: &str) -> DomHandle {
    DomHandle::new(
        &format!("<!DOCTYPE html><html><body>{body}</body></html>"),
        "https://example.com/",
    )
}

fn element(dom: &DomHandle, selector: &str) -> u32 {
    u32::try_from(dom.query_selector(selector).expect("query parses")).expect("element")
}

fn matches(dom: &DomHandle, node: u32, selector: &str) -> bool {
    dom.matches_in_subtree(node, selector)
        .expect("selector parses")
}

/// Sets `xml:lang` through the same namespaced write path `setAttributeNS`
/// uses, which is distinct from a literal HTML `xml:lang` attribute.
fn set_xml_lang(dom: &DomHandle, node: u32, value: &str) {
    assert!(dom.set_attribute_ns(
        node,
        "http://www.w3.org/XML/1998/namespace",
        "xml:lang",
        value
    ));
}

#[test]
fn language_is_inherited_from_the_nearest_ancestor() {
    let dom = page(r#"<div lang="en-CA"><span id="child"></span></div>"#);
    let child = element(&dom, "#child");

    assert!(matches(&dom, child, ":lang(en-CA)"));
    assert!(matches(&dom, child, ":lang(en)"));
    assert!(!matches(&dom, child, ":lang(en-NZ)"));
}

#[test]
fn lang_on_an_html_element_sets_its_language() {
    let dom = page(r#"<div lang="en-CA"><span id="child" lang="en-NZ"></span></div>"#);
    let child = element(&dom, "#child");

    assert!(matches(&dom, child, ":lang(en-NZ)"));
    assert!(!matches(&dom, child, ":lang(en-CA)"));
}

#[test]
fn empty_lang_on_an_html_element_clears_the_inherited_language() {
    let dom = page(r#"<div lang="en-CA"><span id="child" lang=""></span></div>"#);
    let child = element(&dom, "#child");

    assert!(!matches(&dom, child, ":lang(en-CA)"));
    assert!(!matches(&dom, child, ":lang(en)"));
}

#[test]
fn lang_on_an_svg_element_sets_its_language() {
    let dom = page(r#"<div lang="en"><svg><g id="child" lang="fr"></g></svg></div>"#);
    let child = element(&dom, "#child");

    assert!(matches(&dom, child, ":lang(fr)"));
    assert!(!matches(&dom, child, ":lang(en)"));
}

#[test]
fn lang_on_an_element_in_another_namespace_does_not_set_its_language() {
    let dom = page(r#"<div id="parent" lang="en-CA"></div>"#);
    let parent = element(&dom, "#parent");
    let child = dom.create_element_ns(FOREIGN_NS, "test");
    assert!(dom.set_attribute(child, "lang", "en-NZ"));
    assert!(dom.append_child_node(parent, child));

    assert!(matches(&dom, child, ":lang(en-CA)"));
    assert!(!matches(&dom, child, ":lang(en-NZ)"));
}

#[test]
fn xml_lang_sets_the_language_of_any_element() {
    let dom = page(r#"<div id="parent" lang="en-CA"></div>"#);
    let parent = element(&dom, "#parent");
    let child = dom.create_element_ns(FOREIGN_NS, "test");
    assert!(dom.append_child_node(parent, child));
    set_xml_lang(&dom, child, "fr");

    assert!(matches(&dom, child, ":lang(fr)"));
    assert!(!matches(&dom, child, ":lang(en-CA)"));
}

#[test]
fn xml_lang_wins_over_lang() {
    let dom = page(r#"<div id="both" lang="de"></div>"#);
    let both = element(&dom, "#both");
    set_xml_lang(&dom, both, "fr");

    assert!(matches(&dom, both, ":lang(fr)"));
    assert!(!matches(&dom, both, ":lang(de)"));
}

/// A literal HTML `xml:lang` attribute has no XML namespace, so `:lang()`
/// must ignore it. This is WPT `the-lang-attribute-002`; the namespaced
/// `setAttributeNS(XML, "xml:lang", ...)` write is a different attribute and
/// is honored.
#[test]
fn a_literal_html_xml_lang_attribute_is_ignored() {
    let dom = page(r#"<div id="child"></div>"#);
    let root = element(&dom, "html");
    assert!(dom.set_attribute(root, "xml:lang", "ko"));
    let child = element(&dom, "#child");
    assert!(!matches(&dom, child, ":lang(ko)"));

    set_xml_lang(&dom, root, "ko");
    assert!(matches(&dom, child, ":lang(ko)"));
}

/// Replacing the document element detaches the old tree but leaves its own
/// `lang` in place, so descendants keep resolving from their actual ancestor.
#[test]
fn a_disconnected_subtree_keeps_its_ancestor_language() {
    let dom = page(r#"<div id="container"><span id="child"></span></div>"#);
    let root = element(&dom, "html");
    assert!(dom.set_attribute(root, "lang", "de"));
    let container = element(&dom, "#container");
    let child = element(&dom, "#child");
    assert!(matches(&dom, container, ":lang(de)"));

    let doc_id = dom.doc.borrow().root_node().id();
    assert!(dom.remove_node(root));
    let new_root = dom.create_element("html");
    assert!(dom.set_attribute(new_root, "lang", "zh"));
    let new_root_internal = dom.resolve_node_id(new_root).expect("live node");
    {
        let mut doc = dom.doc.borrow_mut();
        doc.mutate().append_children(doc_id, &[new_root_internal]);
    }

    assert!(matches(&dom, container, ":lang(de)"));
    assert!(!matches(&dom, container, ":lang(zh)"));
    assert!(matches(&dom, child, ":lang(de)"));
    assert!(!matches(&dom, child, ":lang(zh)"));
}
