// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Marked damage reads share the document's one summary with the screencast's
//! partial frames: neither reader may take damage the other still needs.

#![cfg(test)]

use crate::DomHandle;

const STRIP: &str = r#"<!DOCTYPE html><style>.d{color:#333}.d.on{background:#c00;color:#fff}.d.hover{outline:2px solid #00c}</style>
<body><div><button id="mon" class="d on">Mon</button><button id="tue" class="d">Tue</button><button id="wed" class="d">Wed</button></div>"#;

fn strip() -> (DomHandle, u32, u32) {
    let dom = DomHandle::new(STRIP, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom.take_damage_summary();
    let mon = dom.query_selector("#mon").unwrap() as u32;
    let tue = dom.query_selector("#tue").unwrap() as u32;
    (dom, mon, tue)
}

fn marked_ids(json: &str) -> Vec<u32> {
    let v: serde_json::Value = serde_json::from_str(json).unwrap();
    v["ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_u64().unwrap() as u32)
        .collect()
}

fn screencast_ids(json: &str) -> Vec<u32> {
    let v: serde_json::Value = serde_json::from_str(json).unwrap();
    ["layout", "paint", "ink"]
        .iter()
        .flat_map(|k| {
            v[*k]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_u64().unwrap() as u32)
        })
        .collect()
}

fn select(dom: &DomHandle, from: u32, to: u32) {
    dom.set_attribute(from, "class", "d");
    dom.set_attribute(to, "class", "d on");
    dom.resolve_layout();
}

#[test]
fn a_sibling_restyled_by_the_click_is_damage_outside_the_control() {
    let (dom, mon, tue) = strip();
    dom.paint_damage_mark();
    select(&dom, mon, tue);
    let ids = marked_ids(&dom.paint_damage_since(tue));
    assert!(ids.contains(&mon), "mon lost its highlight: {ids:?}");
    assert!(
        !ids.contains(&tue),
        "the clicked control's own restyle is not the page's: {ids:?}"
    );
}

#[test]
fn a_marked_read_leaves_the_screencast_its_damage() {
    let (dom, mon, tue) = strip();
    dom.paint_damage_mark();
    select(&dom, mon, tue);
    dom.paint_damage_since(tue);
    let ids = screencast_ids(&dom.take_damage_summary());
    assert!(
        ids.contains(&mon) && ids.contains(&tue),
        "the next partial frame must repaint both: {ids:?}"
    );
}

#[test]
fn a_screencast_take_leaves_the_marked_reader_its_damage() {
    let (dom, mon, tue) = strip();
    dom.paint_damage_mark();
    select(&dom, mon, tue);
    dom.take_damage_summary();
    assert!(marked_ids(&dom.paint_damage_since(tue)).contains(&mon));
}

#[test]
fn damage_before_the_mark_and_inside_the_control_is_not_the_clicks() {
    let (dom, mon, tue) = strip();
    select(&dom, mon, tue);
    dom.paint_damage_mark();
    dom.set_attribute(tue, "class", "d on hover");
    dom.resolve_layout();
    assert_eq!(marked_ids(&dom.paint_damage_since(tue)), Vec::<u32>::new());
}

#[test]
fn a_read_without_a_mark_reports_nothing() {
    let (dom, mon, tue) = strip();
    select(&dom, mon, tue);
    assert_eq!(dom.paint_damage_since(tue), "");
}

#[test]
fn a_restyled_pseudo_element_is_damage_beside_another_restyle() {
    let page = "<!DOCTYPE html><style>#a.on{background:#c00} #b::before{content:'x';color:#333}\
        #b.on::before{color:#c00}</style><body><p id=a>a</p><p id=b>b</p>";
    let dom = DomHandle::new(page, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom.take_damage_summary();
    let ids = ["#a", "#b"].map(|id| dom.query_selector(id).unwrap() as u32);
    for id in ids {
        dom.set_attribute(id, "class", "on");
    }
    dom.resolve_layout();
    let summary = dom.take_damage_summary();
    assert!(
        summary.starts_with("{\"layout\":[],"),
        "colors must not relayout: {summary}"
    );
    let damaged = screencast_ids(&summary);
    assert!(
        ids.iter().all(|id| damaged.contains(id)),
        "a partial frame must repaint both: {summary}"
    );
}

#[test]
fn a_sibling_that_a_rule_restyles_is_damage() {
    let page = "<!DOCTYPE html><style>#a.on ~ #c{color:#c00}</style>\
        <body><p id=a>a</p><p id=b>b</p><p id=c>c</p>";
    let dom = DomHandle::new(page, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom.take_damage_summary();
    let [changed, between, restyled] =
        ["#a", "#b", "#c"].map(|id| dom.query_selector(id).unwrap() as u32);
    dom.set_attribute(changed, "class", "on");
    dom.resolve_layout();
    let summary = dom.take_damage_summary();
    let damaged = screencast_ids(&summary);
    assert!(
        damaged.contains(&restyled),
        "a partial frame must repaint it: {summary}"
    );
    assert!(!damaged.contains(&between), "only what changed: {summary}");
}

#[test]
fn recoloring_a_shadow_wrapper_damages_the_elements_slotted_in_it() {
    let page = "<!DOCTYPE html><body><div id=h><p id=x>slotted</p></div><p id=other>other</p>";
    let dom = DomHandle::new(page, "https://example.com/");
    dom.set_viewport(800, 600);
    let [host, slotted, other] =
        ["#h", "#x", "#other"].map(|id| dom.query_selector(id).unwrap() as u32);
    let root = dom.attach_shadow(host, "open") as u32;
    let html = "<style>.on{color:#c00}</style><div id=wrap><slot></slot></div>";
    let ops = serde_json::json!([{ "kind": "setInnerHtml", "node": root, "html": html }]);
    dom.apply_ops(&ops.to_string()).unwrap();
    dom.resolve_layout();
    dom.take_damage_summary();
    let wrapper = dom.query_selector_all_in_subtree(root, "#wrap").unwrap()[0] as u32;
    dom.set_attribute(wrapper, "class", "on");
    dom.resolve_layout();
    let summary = dom.take_damage_summary();
    let damaged = screencast_ids(&summary);
    assert!(
        damaged.contains(&wrapper) && damaged.contains(&slotted),
        "a partial frame must repaint both: {summary}"
    );
    assert!(!damaged.contains(&other), "only what changed: {summary}");
}
