// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Observable transform geometry before the transform storage redesign.
// Expected values follow CSS Transforms 1 §2: percentages resolve against the
// border box after layout, including used min/max sizes.

use crate::DomHandle;

fn rect(html: &str, selector: &str) -> (f32, f32, f32, f32) {
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let id = dom.query_selector(selector).expect("selector must match");
    dom.test_get_inline_aware_rect(id as u32)
}

fn box_rect(style: &str) -> (f32, f32, f32, f32) {
    let html = format!(
        r#"<!DOCTYPE html><body style="margin:0"><div id="box" style="position:absolute;left:0;top:0;{style}"></div></body>"#
    );
    rect(&html, "#box")
}

fn assert_rect(got: (f32, f32, f32, f32), want: (f32, f32, f32, f32), label: &str) {
    let near = |g: f32, w: f32| (g - w).abs() < 0.01;
    assert!(
        near(got.0, want.0) && near(got.1, want.1) && near(got.2, want.2) && near(got.3, want.3),
        "{label}: got {got:?}, want {want:?}"
    );
}

#[test]
fn translate_percent_uses_border_box() {
    assert_rect(
        box_rect("width:200px;height:80px;transform:translate(50%,25%)"),
        (100.0, 20.0, 200.0, 80.0),
        "translate(50%,25%)",
    );
}

#[test]
fn translate_x_min_percent_and_length() {
    assert_rect(
        box_rect("width:200px;height:20px;transform:translateX(min(50%,30px))"),
        (30.0, 0.0, 200.0, 20.0),
        "translateX(min(50%,30px))",
    );
}

#[test]
fn translate_percent_uses_used_size_under_max_width() {
    assert_rect(
        box_rect("width:400px;max-width:100px;height:20px;transform:translateX(50%)"),
        (50.0, 0.0, 100.0, 20.0),
        "translateX(50%) under max-width",
    );
}

#[test]
fn table_cell_and_row_percent_translate_use_own_width() {
    let cell = rect(
        r#"<!DOCTYPE html><body style="margin:0">
          <table style="border-collapse:separate;border-spacing:0"><tr>
            <td id="cell" style="width:200px;height:20px;padding:0;font-size:0;transform:translateX(50%)">x</td>
          </tr></table></body>"#,
        "#cell",
    );
    assert_rect(cell, (100.0, 0.0, 200.0, 20.0), "table cell");
    let row = rect(
        r#"<!DOCTYPE html><body style="margin:0">
          <table style="border-collapse:separate;border-spacing:0"><tr id="row" style="transform:translateX(50%)">
            <td style="width:200px;height:20px;padding:0;font-size:0">x</td>
          </tr></table></body>"#,
        "#row",
    );
    assert_rect(row, (100.0, 0.0, 200.0, 20.0), "table row");
}

#[test]
fn scale_about_bottom_right_origin() {
    assert_rect(
        box_rect("width:100px;height:100px;transform-origin:100% 100%;transform:scale(0.5)"),
        (50.0, 50.0, 50.0, 50.0),
        "scale about 100% 100%",
    );
}

#[test]
fn percent_translate_follows_width_change_after_style_change() {
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><body style="margin:0">
          <div id="box" style="position:absolute;left:0;top:0;width:100px;height:20px"></div>
        </body>"#,
        "https://example.com/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let id = dom.query_selector("#box").expect("box") as u32;
    assert_eq!(
        dom.test_get_inline_aware_rect(id).0,
        0.0,
        "before transform"
    );
    for (width, want) in [(100.0, 50.0), (300.0, 150.0)] {
        let style = format!(
            "position:absolute;left:0;top:0;width:{width}px;height:20px;transform:translateX(50%)"
        );
        dom.set_attribute(id, "style", &style);
        dom.resolve_layout();
        assert_eq!(dom.test_get_inline_aware_rect(id).0, want, "width {width}");
    }
}

#[test]
fn untransformed_sibling_does_not_move() {
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><body style="margin:0">
          <div style="position:absolute;left:0;top:0;width:200px;height:80px;transform:translate(50%,25%)"></div>
          <div id="s1" style="position:absolute;left:300px;top:0;width:200px;height:80px"></div>
          <div style="position:absolute;left:0;top:100px;width:200px;height:20px;transform:translateX(min(50%,30px))"></div>
          <div id="s2" style="position:absolute;left:300px;top:100px;width:200px;height:20px"></div>
          <div style="position:absolute;left:0;top:140px;width:400px;max-width:100px;height:20px;transform:translateX(50%)"></div>
          <div id="s3" style="position:absolute;left:300px;top:140px;width:400px;max-width:100px;height:20px"></div>
          <div style="position:absolute;left:0;top:180px;width:100px;height:100px;transform-origin:100% 100%;transform:scale(0.5)"></div>
          <div id="s4" style="position:absolute;left:300px;top:180px;width:100px;height:100px"></div>
          <table style="position:absolute;left:0;top:300px;border-collapse:separate;border-spacing:0"><tr>
            <td style="width:200px;height:20px;padding:0;font-size:0;transform:translateX(50%)">x</td>
            <td id="s5" style="width:200px;height:20px;padding:0;font-size:0">x</td>
          </tr></table>
        </body>"#,
        "https://example.com/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let check = |selector: &str, want: (f32, f32, f32, f32)| {
        let id = dom.query_selector(selector).expect("sibling must match");
        assert_rect(dom.test_get_inline_aware_rect(id as u32), want, selector);
    };
    check("#s1", (300.0, 0.0, 200.0, 80.0));
    check("#s2", (300.0, 100.0, 200.0, 20.0));
    check("#s3", (300.0, 140.0, 100.0, 20.0));
    check("#s4", (300.0, 180.0, 100.0, 100.0));
    check("#s5", (200.0, 300.0, 200.0, 20.0));
}
