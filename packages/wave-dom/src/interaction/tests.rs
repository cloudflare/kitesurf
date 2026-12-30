use crate::Document;
use crate::element::NamespaceId;
use markup5ever::{local_name, LocalName};
use stylo_dom::ElementState;

#[test]
fn plain_parent_refresh_keeps_state_and_reports_no_change() {
    let mut doc = Document::new();
    let parent = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    let text = doc.create_text("text");
    assert!(doc.append_child(parent, text));
    let before = doc.element(parent).expect("parent").state();
    assert!(!doc.refresh_element_state(parent));
    assert_eq!(doc.element(parent).expect("parent").state(), before);
}

#[test]
fn refresh_updates_links_and_form_controls_once() {
    let mut doc = Document::new();
    let link = doc.create_element(LocalName::from("a"), NamespaceId::Html, None);
    assert!(doc.set_attr(link, local_name!("href"), NamespaceId::None, None, "x"));
    let state = doc.element(link).expect("link").state();
    assert!(state.contains(ElementState::UNVISITED));
    assert!(!doc.refresh_element_state(link));

    let input = doc.create_element(LocalName::from("input"), NamespaceId::Html, None);
    assert!(doc.set_attr(input, local_name!("disabled"), NamespaceId::None, None, ""));
    let state = doc.element(input).expect("input").state();
    assert!(state.contains(ElementState::DISABLED));
    assert!(!doc.refresh_element_state(input));
}
