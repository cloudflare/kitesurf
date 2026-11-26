// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Out-of-flow boxes whose containing block is a CSS grid container.
//!
//! A direct child of a grid container that also establishes its containing block uses the grid
//! area given by its grid-placement properties as both its containing block and its
//! static-position rectangle (CSS Position 3 §3.5.3, CSS Grid 1 §9.1). An `auto` grid line
//! resolves to the grid container's padding edge, not its content edge. A descendant that
//! bubbles through an in-flow box keeps its hypothetical position inside that box.

#![cfg(test)]

use crate::DomHandle;

fn rect_of(html: &str, selector: &str) -> (f32, f32, f32, f32) {
    let dom = DomHandle::new(html, "https://example.test/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom.resolve_layout();
    let id = dom.query_selector(selector).unwrap_or(-1);
    assert!(id > 0, "selector must match: {selector}");
    dom.test_get_inline_aware_rect(id as u32)
}

#[test]
fn direct_abspos_child_uses_its_grid_area_as_containing_block() {
    let (x, y, w, h) = rect_of(
        r#"<!DOCTYPE html><body style="margin:0">
          <div style="position:relative;display:grid;width:200px;height:200px;
                      grid-template-columns:100px 100px;grid-template-rows:100px 100px">
            <div id="t" style="position:absolute;grid-column:2/3;grid-row:2/3;width:50%;height:50%"></div>
          </div></body></html>"#,
        "#t",
    );
    assert_eq!(
        (x, y, w, h),
        (100.0, 100.0, 50.0, 50.0),
        "50% must resolve against the 100x100 grid area, not the 200x200 padding box"
    );
}

#[test]
fn direct_abspos_child_static_position_uses_the_padding_edge() {
    let (x, y, _, _) = rect_of(
        r#"<!DOCTYPE html><body style="margin:0">
          <div style="position:relative;display:grid;box-sizing:border-box;width:100px;height:100px;
                      border:5px solid;padding:10px 20px">
            <div id="t" style="position:absolute;width:10px;height:10px"></div>
          </div></body></html>"#,
        "#t",
    );
    assert_eq!(
        (x, y),
        (5.0, 5.0),
        "an auto grid line must resolve to the padding edge, not the content edge"
    );
}

#[test]
fn explicit_grid_placement_still_starts_at_the_content_edge() {
    let (x, y, _, _) = rect_of(
        r#"<!DOCTYPE html><body style="margin:0">
          <div style="position:relative;display:grid;box-sizing:border-box;width:100px;height:100px;
                      border:5px solid;padding:10px 20px;
                      grid-template-columns:50px;grid-template-rows:70px">
            <div id="t" style="position:absolute;grid-column:1/2;grid-row:1/2;width:10px;height:10px"></div>
          </div></body></html>"#,
        "#t",
    );
    assert_eq!(
        (x, y),
        (25.0, 15.0),
        "an explicit grid line must resolve to the content edge"
    );
}

#[test]
fn direct_abspos_child_centers_within_the_grid_area() {
    let (x, y, _, _) = rect_of(
        r#"<!DOCTYPE html><body style="margin:0">
          <div style="position:relative;display:grid;box-sizing:border-box;width:100px;height:100px;
                      border:5px solid;padding:10px 20px 30px 40px">
            <div id="t" style="position:absolute;width:10px;height:10px;
                               justify-self:center;align-self:center"></div>
          </div></body></html>"#,
        "#t",
    );
    assert_eq!(
        (x, y),
        (45.0, 45.0),
        "center alignment must use the 90x90 padding-box grid area, not the 30x50 content box"
    );
}

#[test]
fn abspos_grandchild_uses_its_grid_area_but_keeps_its_static_position() {
    let (x, y, w, h) = rect_of(
        r#"<!DOCTYPE html><body style="margin:0">
          <div style="position:relative;display:grid;width:200px;height:200px;
                      grid-template-columns:100px 100px;grid-template-rows:100px 100px">
            <div id="item">
              <div id="t" style="position:absolute;grid-column:2/3;grid-row:2/3;width:50%;height:50%"></div>
            </div>
          </div></body></html>"#,
        "#t",
    );
    assert_eq!(
        (x, y, w, h),
        (0.0, 0.0, 50.0, 50.0),
        "the grandchild's grid area is its containing block (50% of 100px), but its static \
         position stays at the in-flow parent item's content origin"
    );
}

#[test]
fn abspos_grandchild_keeps_the_grid_item_content_box_as_its_static_position() {
    // Mirrors css/css-grid/abspos/descendant-static-position-001.html case 1.
    let (x, y, w, h) = rect_of(
        r#"<!DOCTYPE html><body style="margin:0"><style>
          .grid { position:relative; display:grid; grid:40px/40px; border:2px solid;
                  border-top-width:5px; border-left-width:3px; width:20px; padding:2px 4px 6px 1px; }
          .absolute { position:absolute; grid-column:1/2; }
          .content { float:left; width:20px; height:40px; }
        </style>
        <div class="grid"><div><div id="t" class="absolute">
          <div class="content"></div><div class="content"></div>
        </div></div></div></body></html>"#,
        "#t",
    );
    assert_eq!(
        (x, y, w, h),
        (4.0, 7.0, 40.0, 40.0),
        "the grandchild must keep the in-flow grid item's content origin as its static position \
         and size against its own grid area"
    );
}
