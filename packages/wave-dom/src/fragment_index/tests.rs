use markup5ever::{local_name, LocalName};

use crate::{Document, NamespaceId, NodeId, ShadowRootMode};

fn page(html: &str) -> Document {
    Document::from_html(&format!("<!doctype html><body>{html}</body>"))
}

fn by_tag(doc: &Document, tag: &str) -> NodeId {
    doc.query_selector(doc.root(), tag)
        .expect("selector")
        .expect(tag)
}

fn create(doc: &mut Document, tag: &str, id: &str) -> NodeId {
    let node = doc.create_element(LocalName::from(tag), NamespaceId::Html, None);
    set_id(doc, node, id);
    node
}

fn set_id(doc: &mut Document, node: NodeId, id: &str) {
    doc.set_attr(node, LocalName::from("id"), NamespaceId::None, None, id);
}

/// Each answer as `tag#id`, so two documents compare without their node ids.
fn lookups(doc: &Document, ids: &[&str]) -> Vec<Option<String>> {
    ids.iter()
        .map(|id| {
            let node = doc.get_element_by_id(id)?;
            let tag = doc.element(node).map(|el| doc.tag_name(el).to_string());
            let name = doc.attr(node, &local_name!("id")).unwrap_or_default();
            Some(format!("{}#{name}", tag.unwrap_or_default()))
        })
        .collect()
}

#[test]
fn parsed_page_has_no_index_until_the_first_lookup() {
    let mut doc = page("<div id=\"a\"></div><p id=\"b\"></p>");
    assert!(!doc.id_index_built());
    doc.resolve_styles();
    assert!(!doc.id_index_built());
    assert!(doc.get_element_by_id("b").is_some());
    assert!(doc.id_index_built());
}

#[test]
fn edits_before_the_first_lookup_match_a_built_document() {
    let html = "<div id=\"a\"></div><span id=\"b\"></span><i id=\"c\"></i>";
    let mut lazy = page(html);
    let mut built = page(html);
    assert!(built.get_element_by_id("a").is_some());
    for doc in [&mut lazy, &mut built] {
        let a = by_tag(doc, "div");
        set_id(doc, a, "moved");
        let c = by_tag(doc, "i");
        set_id(doc, c, "");
        let fresh = create(doc, "b", "new");
        let body = by_tag(doc, "body");
        doc.append_child(body, fresh);
        let span = by_tag(doc, "span");
        doc.insert_before(span, fresh);
        doc.detach_node(span);
    }
    let ids = ["a", "b", "c", "moved", "new"];
    assert_eq!(lookups(&lazy, &ids), lookups(&built, &ids));
    assert_eq!(lazy.get_element_by_id("moved"), Some(by_tag(&lazy, "div")));
    assert_eq!(lazy.get_element_by_id("new"), Some(by_tag(&lazy, "b")));
    assert!(lazy.get_element_by_id("b").is_none());
}

#[test]
fn duplicate_ids_before_the_first_lookup() {
    let doc = page("<div id=\"dup\"></div><span id=\"dup\"></span>");
    let div = by_tag(&doc, "div");
    assert_eq!(doc.get_element_by_id("dup"), Some(div));

    let mut detached = page("<div id=\"dup\"></div><span id=\"dup\"></span>");
    let first = by_tag(&detached, "div");
    detached.detach_node(first);
    assert_eq!(
        detached.get_element_by_id("dup"),
        Some(by_tag(&detached, "span"))
    );
    set_id(&mut detached, first, "other");
    assert_eq!(detached.get_element_by_id("other"), None);
    assert_eq!(
        detached.get_element_by_id("dup"),
        Some(by_tag(&detached, "span"))
    );
}

#[test]
fn id_in_a_shadow_tree_before_the_first_lookup() {
    let mut doc = page("<div id=\"host\"></div>");
    let host = by_tag(&doc, "div");
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow");
    let inner = create(&mut doc, "span", "hidden");
    doc.append_child(shadow, inner);
    assert!(doc.get_element_by_id("hidden").is_none());
    assert!(doc.id_index_built());
    assert!(doc.has_id_descendant(shadow));
    assert_eq!(doc.get_element_by_id("host"), Some(host));
}
