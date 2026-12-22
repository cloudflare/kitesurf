// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Grid areas that contain absolutely positioned children.

use crate::DomHandle;

/// `[x, width]` of every `<b>` in a relative 400px grid with two 20px rows.
fn spans(style: &str, children: &str) -> Vec<[f32; 2]> {
    let html = format!(
        "<!DOCTYPE html><style>body{{margin:0}}b{{position:absolute;inset:0}}</style>\
         <div style='display:grid;position:relative;width:400px;height:60px;\
         grid-template-columns:100px 50px;grid-template-rows:20px 20px;{style}'>{children}</div>"
    );
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let ids = dom.query_selector_all("b").expect("valid selector");
    ids.iter()
        .map(|id| {
            let node = dom.resolve_node_id(*id as u32).expect("live element");
            let doc = dom.doc_for_test();
            let rect = crate::layout::geometry::bounding_rect_for_node(&doc.borrow(), node);
            [rect.x, rect.width]
        })
        .collect()
}

fn columns(style: &str, columns: &[&str]) -> Vec<[f32; 2]> {
    let children: String = columns
        .iter()
        .map(|column| format!("<b style='grid-column:{column}'></b>"))
        .collect();
    spans(style, &children)
}

fn assert_close(actual: &[[f32; 2]], expected: &[[f32; 2]]) {
    assert_eq!(actual.len(), expected.len());
    for (a, e) in actual.iter().zip(expected) {
        let near = (a[0] - e[0]).abs() < 0.04 && (a[1] - e[1]).abs() < 0.04;
        assert!(near, "got {actual:?}, expected {expected:?}");
    }
}

#[test]
fn alignment_space_lies_between_the_two_sides_of_a_line() {
    assert_close(
        &columns(
            "justify-content:space-between",
            &["auto/2", "2/auto", "1/2", "2/3", "1/3", "3/auto"],
        ),
        &[
            [0.0, 100.0],
            [350.0, 50.0],
            [0.0, 100.0],
            [350.0, 50.0],
            [0.0, 400.0],
            [400.0, 0.0],
        ],
    );
    assert_close(
        &columns(
            "justify-content:space-evenly",
            &["auto/1", "auto/2", "2/auto", "3/auto"],
        ),
        &[
            [0.0, 83.33],
            [0.0, 183.33],
            [266.66, 133.34],
            [316.66, 83.34],
        ],
    );
}

#[test]
fn gaps_lie_between_the_two_sides_of_a_line() {
    assert_close(
        &columns("column-gap:30px", &["auto/2", "2/auto", "3/auto"]),
        &[[0.0, 100.0], [130.0, 270.0], [180.0, 220.0]],
    );
}

#[test]
fn right_to_left_grids_mirror_the_sides() {
    assert_close(
        &columns(
            "direction:rtl;justify-content:space-between",
            &["auto/2", "2/auto"],
        ),
        &[[300.0, 100.0], [0.0, 50.0]],
    );
}

#[test]
fn implicit_tracks_before_the_explicit_grid_have_lines() {
    let children = "<i style='grid-column:-5/span 8'></i>\
                    <b style='grid-column:-3/span 6'></b><b style='grid-column:-9/2'></b>\
                    <b style='grid-column:2/auto'></b><b style='grid-column:-4/auto'></b>";
    assert_close(
        &spans(
            "grid-template-columns:none;grid-auto-columns:40px",
            children,
        ),
        &[[80.0, 240.0], [0.0, 200.0], [200.0, 200.0], [40.0, 360.0]],
    );
}

#[test]
fn safe_alignment_falls_back_when_the_area_overflows() {
    let html = "<!DOCTYPE html><style>\
        html,body{margin:0}\
        .c{display:grid;padding:2px 1px;border:1px solid black;position:relative;width:30px;height:25px;grid:3px 14px 3px / 2px 20px 2px}\
        .c > *{position:absolute;grid-area:2/2/3/3;width:21px;height:21px}\
        </style>\
        <div class=c id=c1><div id=s style='justify-self:safe end;align-self:safe center'></div></div>\
        <div class=c id=c2><div id=u style='justify-self:end;align-self:center'></div></div>";
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let rect = |selector: &str| {
        let id = dom.query_selector(selector).expect("query parses");
        assert!(id > 0, "selector must match: {selector}");
        dom.test_get_inline_aware_rect(id as u32)
    };
    let (c1, s, c2, u) = (rect("#c1"), rect("#s"), rect("#c2"), rect("#u"));
    assert_eq!((c1.2, c1.3), (34.0, 31.0), "c1 size");
    assert_eq!((c2.2, c2.3), (34.0, 31.0), "c2 size");
    assert_eq!(
        (s.0 - c1.0, s.1 - c1.1),
        (4.0, 6.0),
        "safe alignment starts at the area"
    );
    assert_eq!(
        (u.0 - c2.0, u.1 - c2.1),
        (3.0, 2.5),
        "unsafe alignment centers in the area"
    );
}

#[test]
fn unnamed_area_cells_still_create_columns() {
    let style = "grid-template-columns:repeat(2,30px);grid-auto-columns:50px;\
                 grid-template-areas:\". . .\"";
    assert_close(
        &columns(style, &["2/-1", "4/auto"]),
        &[[30.0, 80.0], [110.0, 290.0]],
    );
}
