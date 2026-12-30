// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::test_support::query_selector_id;
use crate::DomHandle;

const WIDTH: u32 = 400;
const HEIGHT: u32 = 300;
const STYLE: &str = "body{margin:0;background:#fff;color:#000;font:12px/16px monospace}\
p{margin:0 0 4px;padding:0 4px}ul{margin:0 0 4px;padding-left:16px}\
.sh{display:inline-block;box-shadow:0 0 6px #000}.ol{display:inline-block;outline:2px solid #06c}\
.tr{display:inline-block;transform:translate(4px,2px)}.st{position:sticky;top:0;background:#eee}\
.bleed{display:block;height:4px;box-shadow:0 0 300px 80px #000}";
const FILLER: &str = "lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod";
const FILLER_SHORT: &str = "lorem ipsum dolor sit amet consectetur";

fn render(dom: &DomHandle, y: i32) -> Vec<u8> {
    dom.render_scene_raw(0, y, 0, 0, false, false)
}

fn open(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(WIDTH, HEIGHT);
    dom.resolve_layout();
    dom
}

fn mixed_page() -> String {
    let mut body = String::from("<div class=st>sticky</div><div class=bleed></div>");
    let spans = [("sh", "shadow"), ("ol", "outline"), ("tr", "transform")];
    for i in 0..150 {
        body.push_str(&format!("<p>paragraph {i} {FILLER}</p>"));
        if let Some((class, label)) = spans.get(i % 6) {
            let span = format!("<p><span class={class}>{label}</span> {FILLER_SHORT}</p>");
            body.push_str(&span);
        } else if i % 6 == 3 {
            body.push_str(
                "<ul><li>one lorem ipsum dolor sit amet consectetur</li>\
                 <li>two lorem ipsum dolor sit amet consectetur</li>\
                 <ul><li>nested lorem ipsum dolor sit amet</li></ul></ul>",
            );
        }
    }
    format!("<!doctype html><style>{STYLE}</style>{body}")
}

fn plain_page() -> String {
    let mut body = String::new();
    for i in 0..240 {
        body.push_str(&format!("<p id=p{i}>paragraph {i} {FILLER}</p>"));
    }
    format!("<!doctype html><style>{STYLE}</style>{body}")
}

fn set_index_builds(dom: &DomHandle, value: u32) {
    let mut doc = dom.doc_for_test().borrow_mut();
    doc.plan_style_cache.as_mut().unwrap().index_builds = value;
}
fn index_builds(dom: &DomHandle) -> Option<u32> {
    let doc = dom.doc_for_test().borrow();
    doc.plan_style_cache.as_ref().map(|c| c.index_builds)
}

#[test]
fn scroll_reshape_matches_a_fresh_index() {
    let html = mixed_page();
    let (kept, fresh) = (open(&html), open(&html));
    let mut steps: Vec<i32> = (1..=30).map(|step| step * 120).collect();
    steps.extend((0..30).rev().map(|step| step * 120));
    for y in steps {
        let walked = render(&kept, y);
        fresh.doc_for_test().borrow_mut().clear_plan_style_cache();
        let fresh_scene = render(&fresh, y);
        assert!(!walked.is_empty(), "empty scene at scroll {y}");
        assert_eq!(walked, fresh_scene, "scene differs at scroll {y}");
    }
}

#[test]
fn plain_scroll_reshape_builds_the_index_once() {
    let dom = open(&plain_page());
    let _ = render(&dom, 120);
    set_index_builds(&dom, 100);
    for step in 2..=30 {
        let _ = render(&dom, step * 120);
    }
    assert_eq!(index_builds(&dom), Some(100), "reshape rebuilt it");
}

#[test]
fn style_change_still_rebuilds_the_index() {
    let dom = open(&plain_page());
    let _ = [120, 240, 360].map(|y| render(&dom, y));
    set_index_builds(&dom, 100);
    let node = query_selector_id(&dom, "#p0");
    dom.set_attribute(node, "style", "color:#c00");
    let _ = render(&dom, 360);
    assert_ne!(index_builds(&dom), Some(100), "stale index");
}
