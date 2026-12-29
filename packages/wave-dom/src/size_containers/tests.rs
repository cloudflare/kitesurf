use crate::stylo_bridge::{reset_restyle_count, restyle_count};
use crate::{Document, NamespaceId, NodeId, ShadowRootMode};
use markup5ever::LocalName;
use style::color::AbsoluteColor;
use style::invalidation::element::restyle_hints::RestyleHint;

const PAGE: &str = "<!doctype html><html><head><style>\
        .c { container-type: inline-size }</style></head>\
        <body id=body><div id=a class=c></div></body></html>";

fn by_id(doc: &Document, id: &str) -> NodeId {
    doc.get_element_by_id(id).expect("element with the id")
}

#[test]
fn removed_container_is_pruned_and_readded() {
    let mut doc = Document::from_html(PAGE);
    doc.resolve_styles();
    let first = by_id(&doc, "a");
    assert_eq!(doc.size_container_nodes(), vec![first]);

    doc.remove_node(first);
    doc.resolve_styles();
    assert!(doc.size_container_nodes().is_empty());
    assert!(!doc.has_size_container());

    let again = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    assert!(doc.set_attr(
        again,
        LocalName::from("class"),
        NamespaceId::None,
        None,
        "c"
    ));
    let body = by_id(&doc, "body");
    doc.append_child(body, again);
    doc.resolve_styles();
    assert_eq!(doc.size_container_nodes(), vec![again]);
}

fn div(doc: &mut Document, class: &str) -> NodeId {
    let node = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    assert!(doc.set_attr(
        node,
        LocalName::from("class"),
        NamespaceId::None,
        None,
        class
    ));
    node
}

#[test]
fn a_restyle_hint_restyles_only_its_subtree_with_has_rules() {
    let mut doc =
        Document::from_html("<!doctype html><style>.x:has(p){color:blue}</style><body id=body>");
    let body = by_id(&doc, "body");
    let mut items = Vec::new();
    for _ in 0..200 {
        let item = div(&mut doc, "x");
        let p = doc.create_element(LocalName::from("p"), NamespaceId::Html, None);
        assert!(doc.append_child(item, p));
        assert!(doc.append_child(body, item));
        items.push(item);
    }
    doc.resolve_styles();
    let target = items[100];
    reset_restyle_count();
    doc.set_restyle_hint(target, RestyleHint::restyle_subtree());
    doc.resolve_styles();
    let count = restyle_count();
    assert!(count >= 2, "the hint restyles the subtree, got {count}");
    assert!(count <= 10, "restyled {count} elements");
}

#[test]
fn a_restyle_hint_on_a_slotted_container_applies_its_new_style() {
    let mut doc = Document::from_html(
        "<!doctype html><style>.c{container-type:inline-size;width:120px}\
         .x:has(p){color:blue}\
         @container (min-width:100px){.x p{color:red}}</style>\
         <body id=body><div id=host></div></body>",
    );
    let body = by_id(&doc, "body");
    for _ in 0..200 {
        let other = div(&mut doc, "x");
        let p = doc.create_element(LocalName::from("p"), NamespaceId::Html, None);
        assert!(doc.append_child(other, p));
        assert!(doc.append_child(body, other));
    }
    let host = by_id(&doc, "host");
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow");
    let slot = doc.create_element(LocalName::from("slot"), NamespaceId::Html, None);
    assert!(doc.append_child(shadow, slot));
    let container = div(&mut doc, "c x");
    let p = doc.create_element(LocalName::from("p"), NamespaceId::Html, None);
    assert!(doc.append_child(container, p));
    assert!(doc.append_child(host, container));
    doc.resolve_styles();
    let changed = doc.set_container_sizes(&[(container, 120.0, 0.0)]);
    assert!(!changed.is_empty());
    reset_restyle_count();
    assert!(doc.restyle_for_container_sizes(&changed));
    doc.resolve_styles();
    let color = *doc.computed_style(p).expect("style").get_color();
    assert_eq!(color, AbsoluteColor::srgb_legacy(255, 0, 0, 1.0));
    // The container has one descendant, and the hint is not for the container itself.
    let count = restyle_count();
    assert!((1..=12).contains(&count), "restyled {count} elements");
}

#[test]
fn a_container_that_loses_and_regains_its_type_restyles_its_content() {
    let mut doc = Document::from_html(
        "<!doctype html><style>#box{width:100px;height:100px}\
             #box.c{container-type:size}#child{color:rgb(0,0,0)}\
             @container (min-width:0px){#child{color:rgb(255,0,0)}}</style>\
             <div id=box class=c><span id=child>x</span></div>",
    );
    let red = style::color::AbsoluteColor::srgb_legacy(255, 0, 0, 1.0);
    let color = |doc: &Document, node| *doc.computed_style(node).expect("style").get_color();
    doc.resolve_styles();
    let container = by_id(&doc, "box");
    let child = by_id(&doc, "child");
    let changed = doc.set_container_sizes(&[(container, 100.0, 100.0)]);
    assert!(!changed.is_empty());
    assert!(doc.restyle_for_container_sizes(&changed));
    doc.resolve_styles();
    assert_eq!(color(&doc, child), red);

    assert!(doc.set_attr(
        container,
        LocalName::from("class"),
        NamespaceId::None,
        None,
        ""
    ));
    doc.resolve_styles();
    assert_ne!(color(&doc, child), red);
    assert!(doc.set_attr(
        container,
        LocalName::from("class"),
        NamespaceId::None,
        None,
        "c"
    ));
    doc.resolve_styles();
    let changed = doc.set_container_sizes(&[(container, 100.0, 100.0)]);
    assert!(!changed.is_empty(), "regaining container-type is a change");
    assert!(doc.restyle_for_container_sizes(&changed));
    doc.resolve_styles();
    assert_eq!(color(&doc, child), red);
}
