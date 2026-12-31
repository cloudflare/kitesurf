// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Transitions start only for properties whose computed values changed.

#![cfg(test)]

use ::style::properties::LonghandId;

use crate::style::transitions::TransitionEvent;
use crate::DomHandle;

fn computed(dom: &DomHandle, node_id: u32, longhand: LonghandId) -> String {
    let doc = dom.doc.borrow();
    let node = doc
        .get_node(crate::blitz_node_id(node_id))
        .expect("node exists");
    let styles = node.primary_styles().expect("node has primary styles");
    let mut out = String::new();
    styles
        .computed_or_resolved_value(longhand, None, &mut out)
        .expect("longhand serializes");
    out
}

fn drain_events(dom: &DomHandle) -> Vec<TransitionEvent> {
    let mut events = dom.transition_events.borrow_mut();
    std::mem::take(&mut *events)
}

fn kinds(events: &[TransitionEvent]) -> Vec<&'static str> {
    events.iter().map(|event| event.kind).collect()
}

fn properties(events: &[TransitionEvent]) -> Vec<&str> {
    events
        .iter()
        .map(|event| event.property_name.as_str())
        .collect()
}

fn page(rule: &str) -> (DomHandle, u32) {
    let html = format!(
        r##"<!DOCTYPE html>
<html><head><style>
{rule}
</style></head><body><div id="t">x</div></body></html>"##
    );
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.resolve_layout();
    let id = dom.query_selector("#t").expect("query ok") as u32;
    drain_events(&dom);
    (dom, id)
}

#[test]
fn transition_all_starts_only_the_changed_property() {
    let (dom, id) = page(
        r##"#t { width: 100px; transition: all 1s linear; }
#t.wide { width: 200px; }"##,
    );

    assert!(dom.set_attribute(id, "class", "wide"));
    dom.resolve_layout();
    let events = drain_events(&dom);
    assert_eq!(
        kinds(&events),
        vec!["transitionrun", "transitionstart"],
        "the width change must start one transition"
    );
    assert_eq!(
        properties(&events),
        vec!["width", "width"],
        "no property other than width may start a transition"
    );
}

#[test]
fn transition_all_ignores_a_change_to_a_non_animatable_property() {
    let (dom, id) = page(
        r##"#t { will-change: auto; transition: all 1s linear; }
#t.changed { will-change: opacity; }"##,
    );

    assert!(dom.set_attribute(id, "class", "changed"));
    dom.resolve_layout();
    assert_eq!(computed(&dom, id, LonghandId::WillChange), "opacity");
    assert!(
        drain_events(&dom).is_empty(),
        "a non-animatable property cannot start a transition"
    );
    assert!(!dom.is_animating(), "nothing may be animating");
}

#[test]
fn transition_width_under_a_zoom_change_keeps_the_old_result() {
    let (dom, id) = page(
        r##"#t { width: 100px; zoom: 1; transition: width 100s linear; }
#t.zoomed { zoom: 2; }"##,
    );

    assert!(dom.set_attribute(id, "class", "zoomed"));
    dom.resolve_layout();
    assert_eq!(computed(&dom, id, LonghandId::Zoom), "2");
    assert!(
        drain_events(&dom).is_empty(),
        "equal unzoomed widths must not start a transition"
    );
    assert!(!dom.is_animating(), "nothing may be animating");
}

#[test]
fn transition_all_retargets_a_running_transition() {
    let (dom, id) = page(
        r##"#t { width: 100px; transition: all 1s linear; }
#t.a { width: 200px; }
#t.b { width: 300px; }"##,
    );

    assert!(dom.set_attribute(id, "class", "a"));
    dom.resolve_layout();
    assert_eq!(
        kinds(&drain_events(&dom)),
        vec!["transitionrun", "transitionstart"]
    );

    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(dom.set_attribute(id, "class", "b"));
    dom.resolve_layout();
    let events = drain_events(&dom);
    assert_eq!(
        kinds(&events),
        vec!["transitioncancel", "transitionrun", "transitionstart"],
        "a second change must retarget the running width transition"
    );
    assert_eq!(properties(&events), vec!["width", "width", "width"]);
    assert!(
        events[0].elapsed_time > 0.0 && events[0].elapsed_time < 1.0,
        "the cancelled run carries its active time, got {}",
        events[0].elapsed_time
    );
}
