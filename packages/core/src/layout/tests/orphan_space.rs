// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Collapsible whitespace next to orphan table parts, stretched grid-item tables,
//! inline-block baselines without a line, and sticky table row groups.

#![cfg(test)]

use crate::test_support::query_selector_id;
use crate::DomHandle;

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn rect(dom: &DomHandle, selector: &str) -> (f32, f32, f32, f32) {
    dom.test_bounding_rect(query_selector_id(dom, selector))
}

fn close(got: f32, want: f32, what: &str) {
    assert!((got - want).abs() < 0.1, "{what}: got {got}, want {want}");
}

fn orphan_space_page(space: &str) -> String {
    format!(
        "<!DOCTYPE html><style>body{{margin:0;font:20px/20px monospace}}</style>\
         <div><span id='t'>\
         <span style='display:table-cell;width:40px;height:10px'></span>\
         <span style='display:table-cell;width:40px;height:10px'></span>{space}\
         <span style='display:inline-block;width:30px;height:10px'></span>\
         </span></div>"
    )
}

#[test]
fn whitespace_after_orphan_table_parts_is_dropped() {
    let with_space = laid_out(&orphan_space_page(" "));
    let without_space = laid_out(&orphan_space_page(""));
    let spaced = rect(&with_space, "#t").2;
    let plain = rect(&without_space, "#t").2;
    close(spaced, plain, "space after orphan table parts");
    close(plain, 110.0, "inline width");
}

fn row_space_page(space: &str) -> String {
    format!(
        "<!DOCTYPE html><style>body{{margin:0;font:20px/20px monospace}}</style>\
         <div id='t' style='display:table'><span style='display:table-row'>\
         <span id='q1' style='display:inline-block;width:40px;height:10px'></span>{space}\
         <span id='q2' style='display:inline-block;width:30px;height:10px'></span>\
         </span></div>"
    )
}

#[test]
fn whitespace_between_row_children_is_dropped() {
    let with_space = laid_out(&row_space_page(" "));
    let without_space = laid_out(&row_space_page(""));
    let spaced = rect(&with_space, "#q2").0;
    let plain = rect(&without_space, "#q2").0;
    close(spaced, plain, "space between row children");
    close(plain, 40.0, "second child x");
    close(
        rect(&with_space, "#t").2,
        rect(&without_space, "#t").2,
        "table width",
    );
}

#[test]
fn a_stretched_grid_item_table_fills_its_grid_area() {
    let dom = laid_out(
        "<!DOCTYPE html><style>body{margin:0}div{display:grid}table{margin-top:100px}</style>\
         <div><table><thead id='head'><tr><th style='height:10px'></th></tr></thead></table></div>",
    );
    let head = rect(&dom, "#head");
    close(head.2, 796.0, "stretched table header width");
}

const BASELINE_STYLE: &str =
    "body{margin:0;font:16px/20px monospace}table{border-collapse:collapse}td{padding:0}\
     td>div{height:50px;width:50px}.g{display:inline-block;width:150px;height:200px}";

#[test]
fn inline_block_baseline_ignores_a_descendant_table() {
    let table_html = format!(
        "<!DOCTYPE html><style>{BASELINE_STYLE}</style>\
         <div class='g'><div><table><thead><tr><td><div></div></td></tr></thead></table></div></div>\
         <div id='after'></div>"
    );
    let div_html = format!(
        "<!DOCTYPE html><style>{BASELINE_STYLE}</style>\
         <div class='g'><div><div style='height:20px'></div></div></div>\
         <div id='after'></div>"
    );
    let with_table = rect(&laid_out(&table_html), "#after").1;
    let with_div = rect(&laid_out(&div_html), "#after").1;
    close(with_table, with_div, "block after inline-block");

    let line_html = "<!DOCTYPE html><style>\
        body{margin:0;font:16px/20px monospace}\
        .ib{display:inline-block;width:100px;height:100px}\
        </style><div>\
        <span id='a' class='ib'><div style='height:20px'>x</div></span>\
        <span id='b' class='ib'>x</span></div>";
    let dom = laid_out(line_html);
    let a = rect(&dom, "#a");
    let b = rect(&dom, "#b");
    close(a.1, b.1, "inline-block line baseline");
}

#[test]
fn a_sticky_footer_group_moves_its_rows_and_cells() {
    let dom = laid_out(
        r#"<!DOCTYPE html><style>
* { margin: 0; padding: 0 }
.scroller { width: 100px; height: 150px; overflow-y: auto }
table { border-spacing: 0; border-collapse: collapse }
td, th { padding: 0; height: 20px }
tfoot { position: sticky; bottom: 0 }
</style><div class="scroller"><table>
<tbody><tr><td style="height:300px"></td></tr></tbody>
<tfoot id="foot"><tr id="fr"><th id="fh"></th></tr></tfoot>
</table></div>"#,
    );
    let foot = rect(&dom, "#foot").1;
    let row = rect(&dom, "#fr").1;
    let cell = rect(&dom, "#fh").1;
    close(foot, 130.0, "footer y");
    close(row, foot, "row y");
    close(cell, foot, "cell y");
}
