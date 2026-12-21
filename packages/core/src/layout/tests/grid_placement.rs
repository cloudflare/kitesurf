// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Grid items take the cells Chrome gives them. Expected values were measured in Chrome 159.

use crate::DomHandle;

const FOUR: &str = "grid-template-columns:repeat(4,50px);grid-auto-rows:20px;\
                    grid-auto-columns:50px;width:200px";

/// Rects of the `<i>` elements as `[x, y, width, height]`, relative to the page.
fn items(html: &str) -> Vec<[f32; 4]> {
    let dom = DomHandle::new(
        &format!("<!DOCTYPE html><body style='margin:0'>{html}"),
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

#[test]
fn a_fixed_column_does_not_jump_ahead_of_earlier_items() {
    assert_eq!(
        grid(FOUR, &["", "grid-column:1;grid-row:span 2"]),
        [[0.0, 0.0, 50.0, 20.0], [0.0, 20.0, 50.0, 40.0]]
    );
    assert_eq!(
        grid(
            FOUR,
            &[
                "grid-column:2",
                "grid-column:3 / span 2",
                "grid-column:1",
                "grid-column:3",
                "grid-column:span 2",
            ]
        ),
        [
            [50.0, 0.0, 50.0, 20.0],
            [100.0, 0.0, 100.0, 20.0],
            [0.0, 20.0, 50.0, 20.0],
            [100.0, 20.0, 50.0, 20.0],
            [0.0, 40.0, 100.0, 20.0],
        ]
    );
}

#[test]
fn dense_packing_starts_from_the_first_row_every_time() {
    let style = format!("{FOUR};grid-auto-flow:dense");
    assert_eq!(
        grid(
            &style,
            &["grid-column:3", "grid-column:1", "grid-column:span 2"]
        ),
        [
            [100.0, 0.0, 50.0, 20.0],
            [0.0, 0.0, 50.0, 20.0],
            [0.0, 20.0, 100.0, 20.0],
        ]
    );
}

#[test]
fn items_locked_to_one_row_keep_their_order() {
    assert_eq!(
        grid(
            FOUR,
            &[
                "grid-row:1",
                "grid-row:1;grid-column:3",
                "grid-row:1;grid-column:span 2",
                "grid-row:1",
            ]
        ),
        [
            [0.0, 0.0, 50.0, 20.0],
            [100.0, 0.0, 50.0, 20.0],
            [150.0, 0.0, 100.0, 20.0],
            [250.0, 0.0, 50.0, 20.0],
        ]
    );
}

#[test]
fn column_flow_locks_columns_first() {
    let style = format!("{FOUR};grid-auto-flow:column;grid-template-rows:repeat(4,20px)");
    assert_eq!(
        grid(
            &style,
            &["", "grid-row:1;grid-column:span 2", "grid-column:1", ""]
        ),
        [
            [0.0, 20.0, 50.0, 20.0],
            [50.0, 0.0, 100.0, 20.0],
            [0.0, 0.0, 50.0, 20.0],
            [50.0, 20.0, 50.0, 20.0],
        ]
    );
}

const NAMED: &str = "width:400px;grid-template-columns:[a] 40px [b] 40px [a] 40px;\
                     grid-auto-columns:30px;grid-auto-rows:10px";

#[test]
fn named_spans_continue_into_implicit_lines_on_their_own_side() {
    assert_eq!(
        grid(
            NAMED,
            &[
                "grid-column:2/span a",
                "grid-column:2/span a 2",
                "grid-column:2/span a 3",
                "grid-column:2/span z",
            ]
        ),
        [
            [40.0, 0.0, 40.0, 10.0],
            [40.0, 10.0, 110.0, 10.0],
            [40.0, 20.0, 140.0, 10.0],
            [40.0, 30.0, 110.0, 10.0],
        ]
    );
    assert_eq!(
        grid(
            NAMED,
            &[
                "grid-column:span a/4",
                "grid-column:span a 2/4",
                "grid-column:span b/6"
            ]
        ),
        [
            [80.0, 0.0, 40.0, 10.0],
            [0.0, 10.0, 120.0, 10.0],
            [40.0, 20.0, 140.0, 10.0],
        ]
    );
    assert_eq!(
        grid(NAMED, &["grid-column:span a 3/4"]),
        [[0.0, 0.0, 150.0, 10.0]]
    );
}

#[test]
fn subgrid_items_are_clamped_into_the_subgrid() {
    let html = "<div style='display:grid;width:400px;\
                grid-template-columns:repeat(5,20px) repeat(5,[a] 20px) [a]'>\
                <div style='display:grid;grid-column:span 5;grid-template-columns:subgrid;\
                grid-auto-rows:10px'>\
                <i style='grid-column:span a/a 8'></i>\
                <i style='grid-column:9'></i>\
                <i style='grid-column:-9/2'></i></div></div>";
    assert_eq!(
        items(html),
        [
            [80.0, 0.0, 20.0, 10.0],
            [80.0, 10.0, 20.0, 10.0],
            [0.0, 20.0, 20.0, 10.0],
        ]
    );
}

#[test]
fn collapsed_auto_fit_tracks_keep_the_implicit_tracks_of_a_span() {
    let style = "width:160px;grid-template-columns:repeat(auto-fit,40px);\
                 grid-auto-columns:30px;grid-auto-rows:10px";
    assert_eq!(
        grid(style, &["grid-column:2", "grid-column:4/span 3"]),
        [[0.0, 0.0, 40.0, 10.0], [40.0, 0.0, 100.0, 10.0]]
    );
}

#[test]
fn automatic_items_use_implicit_tracks_before_the_grid() {
    let style = "grid-template-columns:repeat(2,50px);grid-template-rows:repeat(2,20px);\
                 grid-auto-rows:20px;grid-auto-columns:30px;width:200px";
    assert_eq!(
        grid(style, &["", "grid-column:-4", "", "", ""]),
        [
            [0.0, 0.0, 30.0, 20.0],
            [0.0, 20.0, 30.0, 20.0],
            [30.0, 20.0, 50.0, 20.0],
            [80.0, 20.0, 50.0, 20.0],
            [0.0, 40.0, 30.0, 20.0],
        ]
    );
    let dense = format!("{style};grid-auto-flow:dense");
    assert_eq!(
        grid(&dense, &["", "grid-area:-4/-4", "", ""]),
        [
            [30.0, 0.0, 50.0, 20.0],
            [0.0, 0.0, 30.0, 20.0],
            [80.0, 0.0, 50.0, 20.0],
            [0.0, 20.0, 30.0, 20.0],
        ]
    );
}
