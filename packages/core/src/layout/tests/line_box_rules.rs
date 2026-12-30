// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Line box rules: Unicode spaces, block abspos static positions, br clear, and
//! the quirks body-fills-html rule.

#![cfg(test)]

use crate::DomHandle;

/// Rects of the `<i>` elements as `[x, y, width, height]`, relative to the page.
fn items(html: &str) -> Vec<[f32; 4]> {
    let dom = DomHandle::new(
        &format!("<!DOCTYPE html><body style='margin:0;font:20px/20px monospace'>{html}"),
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let ids = dom.query_selector_all("i").expect("valid selector");
    ids.iter()
        .map(|id| {
            let node = dom.resolve_node_id(*id as u32).expect("live element");
            let doc = dom.doc_for_test();
            let rect = crate::layout::geometry::bounding_rect_for_node(&doc.borrow(), node);
            [rect.x, rect.y, rect.width, rect.height]
        })
        .collect()
}

fn grid(style: &str, children: &[&str]) -> Vec<[f32; 4]> {
    let children: String = children
        .iter()
        .map(|style| format!("<i style='{style}'></i>"))
        .collect();
    items(&format!(
        "<div style='display:grid;{style}'>{children}</div>"
    ))
}

/// The body rect `[x, y, width, height]` for a page with no doctype wrapper.
fn body_rect(html: &str) -> [f32; 4] {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let ids = dom.query_selector_all("body").expect("valid selector");
    let node = dom
        .resolve_node_id(ids[0] as u32)
        .expect("live body element");
    let doc = dom.doc_for_test();
    let rect = crate::layout::geometry::bounding_rect_for_node(&doc.borrow(), node);
    [rect.x, rect.y, rect.width, rect.height]
}

fn assert_near(got: f32, want: f32, what: &str) {
    assert!((got - want).abs() < 0.6, "{what}: got {got}, want {want}");
}

#[test]
fn unicode_spaces_are_not_collapsible() {
    let height = |text: &str| items(&format!("<i style='display:block'>{text}</i>"))[0][3];
    assert_near(height("&nbsp;"), 20.0, "nbsp line height");
    assert_near(height("\u{2003}"), 20.0, "em space line height");
    assert_near(height(" "), 0.0, "ascii space line height");
    assert_near(height("\u{000C}"), 0.0, "form feed line height");
}

#[test]
fn trailing_nbsp_is_kept_and_ascii_space_is_trimmed() {
    let width = |html: &str| items(html)[0][2];
    let double = width("<i style='display:inline-block'>AA</i>");
    assert_near(
        width("<i style='display:inline-block'>A&nbsp;</i>"),
        double,
        "nbsp width",
    );
    let single = width("<i style='display:inline-block'>A</i>");
    assert_near(
        width("<i style='display:inline-block'>A </i>"),
        single,
        "trailing ascii space width",
    );
}

#[test]
fn block_abspos_after_inline_content_starts_below_the_line() {
    let after = items(
        "<div style='position:relative;width:400px'>XX\
         <i style='position:absolute;display:block'>YY</i></div>",
    );
    assert_near(after[0][0], 0.0, "abspos after content x");
    assert_near(after[0][1], 20.0, "abspos after content y");
    let before = items(
        "<div style='position:relative;width:400px'>\
         <i style='position:absolute;display:block'>YY</i>XX</div>",
    );
    assert_near(before[0][0], 0.0, "abspos before content x");
    assert_near(before[0][1], 0.0, "abspos before content y");
}

#[test]
fn br_clear_advances_past_floats() {
    let both = items(
        "<div style='width:300px'>\
         <b style='float:left;width:34px;height:28px;margin:0 5px 5px 0'></b>\
         <br style='clear:both'><i style='display:block;height:10px'></i></div>",
    );
    assert_near(both[0][1], 33.0, "clear both y");
    let right = items(
        "<div style='width:300px'>\
         <b style='float:left;width:34px;height:28px;margin:0 5px 5px 0'></b>\
         <br style='clear:right'><i style='display:block;height:10px'></i></div>",
    );
    assert_near(right[0][1], 20.0, "clear right y");
}

#[test]
fn br_clear_names_physical_sides_in_rtl() {
    for (side, expected) in [("left", 33.0), ("right", 20.0)] {
        let html = format!(
            "<div style='width:300px;direction:rtl'>\
             <b style='float:left;width:34px;height:28px;margin:0 5px 5px 0'></b>\
             <br style='clear:{side}'><i style='display:block;height:10px'></i></div>"
        );
        assert_near(items(&html)[0][1], expected, side);
    }
}

#[test]
fn quirks_body_with_only_inline_content_fills_html() {
    let css = "<style>html{width:200px;height:200px}\
               body{border:3px solid;margin:10px 11px 12px 14px}</style>";
    let content = "<body><span style='display:inline-block;width:100px;height:100px'></span>";
    let quirks = body_rect(&format!("{css}{content}"));
    assert_eq!(quirks, [14.0, 10.0, 175.0, 178.0]);
    let standards = body_rect(&format!("<!DOCTYPE html>{css}{content}"));
    assert!(
        standards[3] < 120.0,
        "standards body height: {}",
        standards[3]
    );
}

#[test]
fn atomic_inline_percentage_height_uses_containing_block() {
    let pct = items(
        "<div style='width:100px;height:100px'>\
         <i style='display:inline-grid;width:100px;height:50%'></i></div>",
    );
    assert_eq!(pct[0][3], 50.0);
    let min = items(
        "<div style='width:100px;height:100px'>\
         <i style='display:inline-grid;width:100px;min-height:60%;grid-template-rows:10px'></i></div>",
    );
    assert_eq!(min[0][3], 60.0);
}
