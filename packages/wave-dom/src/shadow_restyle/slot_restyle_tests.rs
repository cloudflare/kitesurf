use crate::{Document, NamespaceId, ShadowRootMode};
use markup5ever::LocalName;

#[test]
fn an_unslotted_node_loses_the_style_of_its_slot() {
    let mut doc = Document::from_html(
        "<!doctype html><body><div id=h><span id=a>a</span><span id=b>b</span></div>",
    );
    let h = doc.get_element_by_id("h").expect("host");
    let a = doc.get_element_by_id("a").expect("a");
    let b = doc.get_element_by_id("b").expect("b");
    let shadow = doc.attach_shadow(h, ShadowRootMode::Open).expect("shadow");
    doc.add_shadow_stylesheet(
        shadow,
        "slot{color:rgb(0,0,255)}::slotted(#a){color:rgb(255,0,0)}\
             slot[name=second]{color:rgb(0,0,255)}",
    );
    let first = doc.create_element(LocalName::from("slot"), NamespaceId::Html, None);
    assert!(doc.append_child(shadow, first));
    let second = doc.create_element(LocalName::from("slot"), NamespaceId::Html, None);
    assert!(doc.set_attr(
        second,
        LocalName::from("name"),
        NamespaceId::None,
        None,
        "second"
    ));
    assert!(doc.append_child(shadow, second));
    assert!(doc.set_attr(
        b,
        LocalName::from("slot"),
        NamespaceId::None,
        None,
        "second"
    ));
    doc.resolve_styles();
    let color = |doc: &Document, node| *doc.computed_style(node).expect("style").get_color();
    let red = style::color::AbsoluteColor::srgb_legacy(255, 0, 0, 1.0);
    let blue = style::color::AbsoluteColor::srgb_legacy(0, 0, 255, 1.0);
    assert_eq!(doc.assigned_slot(a), Some(first));
    assert_eq!(color(&doc, a), red);
    assert_eq!(color(&doc, b), blue);

    doc.remove_node(first);
    doc.resolve_styles();
    assert_eq!(doc.assigned_slot(a), None);
    let style = doc.computed_style(a);
    assert!(style.is_none(), "it is not in the flat tree");
    assert!(
        doc.style_id(a).is_none(),
        "Sand released the unslotted style"
    );
    assert_eq!(doc.assigned_slot(b), Some(second));
    assert_eq!(
        color(&doc, b),
        blue,
        "a sibling in another slot keeps its style"
    );
}
