use crate::{Document, NamespaceId, NodeId};
use markup5ever::LocalName;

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
