// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A nested `<svg>` that usvg drops (a zero-width viewBox) still reports the
//! layout rect from its CSS size or its width/height attributes.

#![cfg(test)]

use crate::DomHandle;

fn rect_of(dom: &DomHandle, selector: &str) -> (f32, f32, f32, f32) {
    let id = dom.query_selector(selector).expect("query parses");
    assert!(id >= 0, "{selector} not found");
    dom.test_get_inline_aware_rect(id as u32)
}

fn dom_for(body: &str) -> DomHandle {
    let html =
        format!("<!DOCTYPE html><style>html,body{{margin:0}}svg{{display:block}}</style>{body}");
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(400, 400);
    dom.resolve_layout();
    dom
}

#[track_caller]
fn assert_rect(got: (f32, f32, f32, f32), want: (f32, f32, f32, f32), what: &str) {
    let close = |a: f32, b: f32| (a - b).abs() <= 0.5;
    assert!(
        close(got.0, want.0)
            && close(got.1, want.1)
            && close(got.2, want.2)
            && close(got.3, want.3),
        "{what}: got {got:?}, want {want:?}"
    );
}

#[test]
fn nested_svg_with_zero_viewbox_keeps_its_layout_rect() {
    let dom = dom_for(
        r#"<svg width="100" height="100">
             <svg id="n" width="100" height="100" viewBox="0 0 0 100">
               <rect width="100" height="100" fill="green"/>
             </svg>
           </svg>"#,
    );
    assert_rect(
        rect_of(&dom, "#n"),
        (0.0, 0.0, 100.0, 100.0),
        "zero viewBox",
    );
}

#[test]
fn nested_svg_with_a_valid_viewbox_keeps_its_layout_rect() {
    let dom = dom_for(
        r#"<svg width="100" height="100">
             <svg id="n" width="100" height="100" viewBox="0 0 100 100">
               <rect width="100" height="100" fill="green"/>
             </svg>
           </svg>"#,
    );
    assert_rect(
        rect_of(&dom, "#n"),
        (0.0, 0.0, 100.0, 100.0),
        "valid viewBox",
    );
}

#[test]
fn nested_svg_fallback_uses_css_lengths() {
    let dom = dom_for(
        r#"<svg width="100" height="100">
             <svg id="n" style="width:40px;height:30px" viewBox="0 0 0 100">
               <rect width="100" height="100" fill="green"/>
             </svg>
           </svg>"#,
    );
    assert_rect(rect_of(&dom, "#n"), (0.0, 0.0, 40.0, 30.0), "css size");
}

#[test]
fn hidden_nested_svg_keeps_an_empty_rect() {
    let dom = dom_for(
        r#"<svg width="100" height="100">
             <svg id="n" width="100" height="100" viewBox="0 0 0 100"
                  style="display:none">
               <rect width="100" height="100" fill="green"/>
             </svg>
           </svg>"#,
    );
    let (_, _, width, height) = rect_of(&dom, "#n");
    assert!(
        width <= 0.0 && height <= 0.0,
        "display:none nested svg: got {width}x{height}"
    );
}
