// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Table cell content, vertical alignment, used sizes, and column fragments.

#![cfg(test)]

use crate::DomHandle;

/// Rects of the matched elements as `[x, y, width, height]`, relative to the page.
fn rects(html: &str, selector: &str) -> Vec<[f32; 4]> {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let ids = dom.query_selector_all(selector).expect("valid selector");
    ids.iter()
        .map(|id| {
            let node = dom.resolve_node_id(*id as u32).expect("live element");
            let doc = dom.doc_for_test();
            let rect = crate::layout::geometry::bounding_rect_for_node(&doc.borrow(), node);
            [rect.x, rect.y, rect.width, rect.height]
        })
        .collect()
}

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

#[allow(dead_code)]
fn grid(style: &str, children: &[&str]) -> Vec<[f32; 4]> {
    let children: String = children
        .iter()
        .map(|style| format!("<i style='{style}'></i>"))
        .collect();
    items(&format!(
        "<div style='display:grid;{style}'>{children}</div>"
    ))
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.6
}

fn inline_block_width(font: &str, text: &str) -> f32 {
    let html = format!(
        "<!DOCTYPE html><body style=\"margin:0;{font}\">\
         <span style=\"display:inline-block\">{text}</span></body>"
    );
    rects(&html, "span")[0][2]
}

#[test]
fn anonymous_cell_spans_keep_the_space_between_them() {
    let html = "<!DOCTYPE html><body style=\"margin:0;font:16px monospace\">\
                <div id=\"t\" style=\"display:table\"><div style=\"display:table-row\">\
                <span>Col </span><span>3</span></div></div></body>";
    let spans = rects(html, "span");
    assert_eq!(spans[0][1], spans[1][1], "the spans share one line");
    let table_width = rects(html, "#t")[0][2];
    let want = inline_block_width("font:16px monospace", "Col 3");
    assert!(
        close(table_width, want),
        "table width {table_width} vs inline-block {want}"
    );

    let alone = "<!DOCTYPE html><body style=\"margin:0;font:16px monospace\">\
                 <div id=\"t\" style=\"display:table\"><div style=\"display:table-row\">\
                 <span>Col </span></div></div></body>";
    let alone_width = rects(alone, "#t")[0][2];
    let want = inline_block_width("font:16px monospace", "Col");
    assert!(
        close(alone_width, want),
        "table width {alone_width} vs inline-block {want}"
    );
}

#[test]
fn max_content_trims_the_trailing_space_inside_an_inline_box() {
    let html = "<!DOCTYPE html><body style=\"margin:0;font:20px/20px monospace\">\
                <div id=\"m\" style=\"width:max-content\"><span>Col </span></div></body>";
    let width = rects(html, "#m")[0][2];
    let want = inline_block_width("font:20px/20px monospace", "Col");
    assert!(
        close(width, want),
        "max-content {width} vs inline-block {want}"
    );
}

fn aligned_flow(style: &str) -> [f32; 4] {
    let html = format!(
        "<!DOCTYPE html><body style=\"margin:0;font:20px/20px monospace\">\
         <div style=\"display:table\"><div style=\"display:table-row\">\
         <div style=\"display:table-cell;width:100px;{style}\">\
         <div id=\"flow\" style=\"height:20px;width:10px\"></div>\
         </div></div></div></body>"
    );
    rects(&html, "#flow")[0]
}

#[test]
fn vertical_align_uses_the_in_flow_content_height() {
    assert_eq!(aligned_flow("height:100px;vertical-align:middle")[1], 40.0);
    assert_eq!(aligned_flow("height:100px;vertical-align:bottom")[1], 80.0);
    assert_eq!(aligned_flow("height:100px;vertical-align:top")[1], 0.0);
    assert_eq!(
        aligned_flow("height:100px;padding:10px;vertical-align:middle")[1],
        50.0
    );
    assert_eq!(aligned_flow("vertical-align:middle")[1], 0.0);
}

#[test]
fn absolute_percentage_table_cells_use_the_used_size() {
    let html = "<!DOCTYPE html><body style=\"margin:0;font:16px monospace\">\
                <div style=\"width:80px;height:76px;position:relative\">\
                <span style=\"display:table;position:absolute;left:0;top:0;width:50%;height:50%\">\
                <span id=\"cell\" style=\"display:table-cell\">abc</span></span></div></body>";
    let cell = rects(html, "#cell")[0];
    assert_eq!((cell[2], cell[3]), (40.0, 38.0));

    let fixed = "<!DOCTYPE html><body style=\"margin:0;font:16px monospace\">\
                 <div style=\"width:80px;height:76px;position:relative\">\
                 <span style=\"display:table;position:absolute;left:0;top:0;width:40px;height:38px\">\
                 <span id=\"cell\" style=\"display:table-cell\">abc</span></span></div></body>";
    let cell = rects(fixed, "#cell")[0];
    assert_eq!((cell[2], cell[3]), (40.0, 38.0));
}

#[test]
fn columns_and_column_groups_have_fragments() {
    let html = "<!DOCTYPE html><body style=\"margin:0;font:20px/20px monospace\">\
                <table style=\"border-spacing:0\"><colgroup><col><col></colgroup>\
                <tr><td style=\"width:40px;height:20px;padding:0\">\
                <td style=\"width:60px;padding:0\"></tr></table></body>";
    assert_eq!(rects(html, "colgroup"), vec![[0.0, 0.0, 100.0, 20.0]]);
    assert_eq!(
        rects(html, "col"),
        vec![[0.0, 0.0, 40.0, 20.0], [40.0, 0.0, 60.0, 20.0]]
    );
}

#[test]
fn collapsed_cell_content_starts_at_half_the_border() {
    let html = "<!DOCTYPE html><style>body{margin:0}\
                table{border-collapse:collapse;font:20px/1 serif}\
                td{border-left:120px solid orange;border-right:0;padding:0;width:80px}\
                </style><table><tbody><tr><td id=\"t\">\
                <b style=\"display:inline-block;width:5px;height:5px\"></b>\
                </td></tr></tbody></table>";
    let td = rects(html, "#t")[0];
    let b = rects(html, "b")[0];
    assert_eq!((td[0], td[2]), (60.0, 140.0));
    assert_eq!(b[0], 120.0);

    let separate = "<!DOCTYPE html><style>body{margin:0}\
                    table{border-collapse:separate;font:20px/1 serif}\
                    td{border-left:120px solid orange;border-right:0;padding:0;width:80px}\
                    </style><table><tbody><tr><td id=\"t\">\
                    <b style=\"display:inline-block;width:5px;height:5px\"></b>\
                    </td></tr></tbody></table>";
    let td = rects(separate, "#t")[0];
    let b = rects(separate, "b")[0];
    assert_eq!(b[0] - td[0], 120.0);
}

#[test]
fn a_percentage_width_table_flex_item_shrinks() {
    let html = "<!DOCTYPE html><style>html,body{margin:0}.c{display:flex;width:200px}\
                .l{width:200px}table{border-spacing:0}td{padding:0}\
                i{display:inline-block;width:10px;height:10px}</style>\
                <div class=\"c\"><div class=\"l\" id=\"l\"></div>\
                <table id=\"t\" style=\"width:100%\"><tbody><tr>\
                <td id=\"d1\"><i></i><i></i></td><td id=\"d2\"><i></i><i></i></td>\
                </tr></tbody></table></div>";
    assert_eq!(rects(html, "#l")[0][2], 100.0);
    let table = rects(html, "#t")[0];
    assert_eq!((table[0], table[2]), (100.0, 100.0));
}

/// A row inside a row is a table of its own in an anonymous cell: it does not fill the column.
#[test]
fn a_row_inside_a_row_keeps_its_own_width() {
    let got = items(
        "<style>i,b,div{display:block}.r{display:table-row}.c{display:table-cell}</style>\
         <div style='display:table;line-height:0'><div class=r>\
         <div class=c><b style='width:100px;height:10px'></b></div>\
         <i class=r><div class=c><b style='width:100px;height:10px'></b></div></i></div>\
         <div class=r><div class=c></div>\
         <div class=c><b style='width:200px;height:10px'></b></div></div></div>",
    );
    assert_eq!(got, [[100.0, 0.0, 100.0, 10.0]]);
}
