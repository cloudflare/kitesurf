use super::*;
use crate::dom::{DomView, TestDom};

fn passes(dom: &TestDom, input: &str) -> bool {
    let presence = scan_doc_presence(dom);
    selector_passes_presence(&parse_one(input), &presence)
}

fn doc() -> TestDom {
    let mut dom = TestDom::new();
    let div = dom.create_element("div");
    dom.set_attr(div, "class", "present");
    dom.append_child(dom.root(), div);
    dom
}

#[test]
fn absent_states_are_pruned() {
    let dom = doc();
    for input in [":hover", ":focus-visible", ":disabled"] {
        assert!(!passes(&dom, input), "{input}");
    }
}

#[test]
fn present_state_passes() {
    let mut dom = doc();
    let div = dom.first_child(dom.root()).expect("div");
    dom.set_state(div, ElementState::HOVER);
    assert!(passes(&dom, ":hover"));
    assert!(!passes(&dom, ":focus-visible"));
}

#[test]
fn negated_missing_keeps_rule() {
    let dom = doc();
    assert!(passes(&dom, ":not(.missing)"));
}

#[test]
fn any_branch_present_keeps_rule() {
    let dom = doc();
    assert!(passes(&dom, ":is(.present, .missing)"));
}

#[test]
fn missing_ancestor_class_prunes_rule() {
    let dom = doc();
    assert!(!passes(&dom, ".missing .present"));
}
