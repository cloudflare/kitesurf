// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![cfg(test)]

use crate::test_support::query_selector_id;
use crate::DomHandle;

fn rect(dom: &DomHandle, selector: &str) -> (f32, f32, f32, f32) {
    dom.test_get_inline_aware_rect(query_selector_id(dom, selector))
}

fn assert_close(got: (f32, f32, f32, f32), want: (f32, f32, f32, f32), what: &str) {
    let close = |a: f32, b: f32| (a - b).abs() <= 0.05;
    assert!(
        close(got.0, want.0)
            && close(got.1, want.1)
            && close(got.2, want.2)
            && close(got.3, want.3),
        "{what}: got {got:?}, want {want:?}"
    );
}

#[test]
fn perspective_transform_projects_root_and_body_client_rects() {
    let dom = DomHandle::new(
        r#"<style>html{height:8px;transform:matrix3d(0,866,1,0,0,0,1,628,1,0.46,0,868,0,0,8,0.33) rotateZ(180deg)}</style>"#,
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    assert_close(
        rect(&dom, "html"),
        (400.0, -133.92, 0.0, 275.83),
        "html rect",
    );
    assert_close(
        rect(&dom, "body"),
        (400.0, -131.16, 0.0, 270.32),
        "body rect",
    );
}

#[test]
fn rotated_root_rect_is_unchanged() {
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><style>html{transform:rotate(90deg)}body{margin:0;line-height:18px}</style><body>x"#,
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    assert_close(
        rect(&dom, "html"),
        (391.0, -391.0, 18.0, 800.0),
        "rotated html rect",
    );
}
