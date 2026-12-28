// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::{DomHandle, test_support::query_selector_id};

const PAGE: &str = r#"<!DOCTYPE html>
<html><head><style>
  body { margin: 0; font: 16px/1.2 monospace; }
  #g { display: grid; grid-template-columns: repeat(4, auto); }
</style></head><body>
<div id="g">
  <div>one</div><div>two</div><div>three</div>
  <div><span id="dot" style="display:inline-block; transform: translate(0px); opacity: .3">x</span></div>
</div>
</body></html>"#;

fn setup() -> (DomHandle, u32, u32) {
    let dom = DomHandle::new(PAGE, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let grid = query_selector_id(&dom, "#g");
    let dot = query_selector_id(&dom, "#dot");
    (dom, grid, dot)
}

fn rect(dom: &DomHandle, selector: &str) -> (f32, f32, f32, f32) {
    let id = dom.query_selector(selector).expect(selector) as u32;
    dom.test_get_inline_aware_rect(id)
}

fn cache_hits(dom: &DomHandle) -> u32 {
    dom.doc_for_test().borrow().layout.last_cache_hits()
}

#[test]
fn transform_and_opacity_keep_the_grid_cache() {
    let (dom, _grid, dot) = setup();
    dom.set_attribute(
        dot,
        "style",
        "display:inline-block; transform: translate(3px, 2px); opacity: .6",
    );
    dom.resolve_layout();
    assert!(
        cache_hits(&dom) > 0,
        "paint-only damage cleared the grid's layout cache"
    );
}

#[test]
fn width_change_lays_the_grid_out_again() {
    const STYLE: &str = "display: grid; grid-template-columns: repeat(4, auto); width: 300px";
    let rects = |dom: &DomHandle| {
        ["#g", "#g > :nth-child(2)", "#g > :nth-child(4)", "#dot"]
            .map(|selector| rect(dom, selector))
    };
    let (dom, grid, _dot) = setup();
    dom.set_attribute(grid, "style", STYLE);
    dom.resolve_layout();
    let fresh = DomHandle::new(PAGE, "https://test.example/");
    fresh.set_viewport(800, 600);
    fresh.set_attribute(query_selector_id(&fresh, "#g"), "style", STYLE);
    fresh.resolve_layout();
    assert_eq!(rects(&dom), rects(&fresh));
}
