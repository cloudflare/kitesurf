// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `::before` and `::after` of shadow hosts and slotted elements. A page changed after its first
//! layout must look exactly like a page that was built with the change.

use super::{pixels, HEIGHT, WIDTH};
use crate::DomHandle;

const LIGHT: &str = "<style>#h{width:100px}p::before{content:'';display:block;height:10px;\
    background:red}p.tall::before{height:40px}p.on::after{content:'';display:block;height:20px;\
    background:green}</style><div id=h><p id=x></p><p id=y></p></div>";
const SHADOW: &str = "<style>:host(.on)::before{content:'';display:block;height:15px;\
    background:green}.on::slotted(p)::before{background:green!important}</style>\
    <div style='padding-bottom:30px'><slot name=a></slot></div><div><slot id=rest></slot></div>";

fn page(html: &str) -> DomHandle {
    let html = format!("<!doctype html><style>body,p{{margin:0}}</style>{html}");
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(WIDTH, HEIGHT);
    dom
}

fn attach(dom: &DomHandle, html: &str) -> u32 {
    let host = dom.query_selector("#h").unwrap() as u32;
    let root = dom.attach_shadow(host, "open") as u32;
    let ops = serde_json::json!([{ "kind": "setInnerHtml", "node": root, "html": html }]);
    dom.apply_ops(&ops.to_string()).unwrap();
    root
}

fn set_attribute(dom: &DomHandle, root: u32, target: &str, name: &str, value: &str) {
    let in_shadow = dom.query_selector_all_in_subtree(root, target).unwrap();
    let node = match in_shadow.first() {
        Some(node) => *node,
        None => dom.query_selector(target).unwrap(),
    };
    assert!(dom.set_attribute(node as u32, name, value), "{target}");
}

#[test]
fn hosts_and_slotted_elements_paint_their_pseudos() {
    let half = "content:'';display:block;height:50px;background:green";
    let cases = [
        (
            format!("p{{height:50px;background:red}}[slot=a]::before{{{half}}}"),
            "<p slot=a></p><p slot=b></p><p slot=a></p>",
            "<slot name=a></slot>".to_string(),
        ),
        (
            format!("#h::before,#h::after{{{half}}}"),
            "<p>not slotted</p>",
            "<div></div>".to_string(),
        ),
        (
            String::new(),
            "",
            format!("<style>:host::before,:host::after{{{half}}}</style>"),
        ),
        (
            String::new(),
            "<p></p><p></p>",
            format!("<style>::slotted(p)::before{{{half}}}</style><div><slot></slot></div>"),
        ),
        (
            "#h::before{background:green}".to_string(),
            "",
            "<style>:host::before{content:'';display:block;height:100px;background:red}</style>"
                .to_string(),
        ),
    ];
    let square = page("<div style='width:100px;height:100px;background:green'></div>");
    square.resolve_layout();
    let square = pixels(&square);
    for (rules, children, shadow) in cases {
        let style = format!("<style>#h{{width:100px;height:100px;background:red}}{rules}</style>");
        let dom = page(&format!("{style}<div id=h>{children}</div>"));
        attach(&dom, &shadow);
        dom.resolve_layout();
        assert!(pixels(&dom) == square, "{rules} around {shadow}");
    }
}

#[test]
fn changes_after_layout_match_a_fresh_page() {
    for (target, name, value) in [
        ("#h", "class", "on"),
        ("#x", "class", "on"),
        ("#x", "class", "tall"),
        ("#x", "slot", "a"),
        ("#rest", "class", "on"),
        ("#rest", "name", "b"),
    ] {
        let fresh = page(LIGHT);
        set_attribute(&fresh, attach(&fresh, SHADOW), target, name, value);
        fresh.resolve_layout();
        let live = page(LIGHT);
        let root = attach(&live, SHADOW);
        live.resolve_layout();
        let before = pixels(&live);
        set_attribute(&live, root, target, name, value);
        live.resolve_layout();
        let after = pixels(&live);
        assert!(after != before, "{target} {name}={value} changes the page");
        assert!(after == pixels(&fresh), "{target} {name}={value}");
    }
}

#[test]
fn a_shadow_root_attached_after_layout_matches_a_fresh_page() {
    let fresh = page(LIGHT);
    attach(&fresh, SHADOW);
    fresh.resolve_layout();
    let live = page(LIGHT);
    live.resolve_layout();
    let before = pixels(&live);
    attach(&live, SHADOW);
    live.resolve_layout();
    let after = pixels(&live);
    assert!(after != before, "the shadow tree changes the page");
    assert!(after == pixels(&fresh));
}
