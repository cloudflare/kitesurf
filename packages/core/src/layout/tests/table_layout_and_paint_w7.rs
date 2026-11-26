// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS 2.1 table layout: `caption-side` tracks, collapsed border geometry, the
//! separated border model's table width, and `visibility: collapse` rows.
//! https://www.w3.org/TR/CSS21/tables.html

#![cfg(test)]

use crate::DomHandle;

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn rect(dom: &DomHandle, selector: &str) -> (f32, f32, f32, f32) {
    let id = dom.query_selector(selector).expect(selector);
    dom.test_get_inline_aware_rect(id as u32)
}

const RESET: &str = "body { margin: 0 } td { padding: 0 } table { border-spacing: 0 }";

#[test]
fn caption_side_bottom_puts_the_caption_below_the_content_rows() {
    let bottom = laid_out(&format!(
        "<!doctype html><html><head><style>{RESET} caption {{ caption-side: bottom }}</style>\
         </head><body><table><caption id='cap'>Cap</caption>\
         <tr><td id='cell' style='width:20px;height:20px'></td></tr></table></body></html>"
    ));
    let (_, cap_top, _, cap_height) = rect(&bottom, "#cap");
    let (_, cell_top, _, cell_height) = rect(&bottom, "#cell");
    assert!(
        cap_top >= cell_top + cell_height - 0.5,
        "a bottom caption follows the content rows: caption {cap_top}+{cap_height}, cell {cell_top}+{cell_height}"
    );

    // Negative control: the same document with `caption-side: top` keeps it above.
    let top = laid_out(&format!(
        "<!doctype html><html><head><style>{RESET} caption {{ caption-side: top }}</style>\
         </head><body><table><caption id='cap'>Cap</caption>\
         <tr><td id='cell' style='width:20px;height:20px'></td></tr></table></body></html>"
    ));
    let (_, cap_top, _, cap_height) = rect(&top, "#cap");
    let (_, cell_top, _, _) = rect(&top, "#cell");
    assert!(
        cap_top + cap_height <= cell_top + 0.5,
        "a top caption precedes the content rows: caption {cap_top}+{cap_height}, cell {cell_top}"
    );
}

#[test]
#[ignore = "blocked: taffy treats block-axis baseline alignment as start (compute/grid/alignment.rs), \
            and vertical-align is a shorthand whose initial value is already baseline, so an \
            explicit baseline cannot be told apart from the initial value here"]
fn baseline_aligned_cells_share_one_text_baseline() {
    let dom = laid_out(&format!(
        "<!doctype html><html><head><style>{RESET} td {{ vertical-align: baseline }}</style>\
         </head><body><table><tr>\
         <td style='padding-top:40px'><span id='a'>x</span></td>\
         <td style='padding-top:20px'><span id='b'>x</span></td>\
         <td><span id='c'>x</span></td>\
         </tr></table></body></html>"
    ));
    let a = rect(&dom, "#a").1;
    let b = rect(&dom, "#b").1;
    let c = rect(&dom, "#c").1;
    assert!(
        (a - b).abs() < 0.5 && (a - c).abs() < 0.5,
        "baseline alignment lines the cells' first lines up: a={a}, b={b}, c={c}"
    );
}

#[test]
fn a_collapsed_row_takes_no_height() {
    let dom = laid_out(&format!(
        "<!doctype html><html><head><style>{RESET} #hidden {{ visibility: collapse }}</style>\
         </head><body><table id='t'>\
         <tr id='hidden'><td style='width:20px;height:50px'></td></tr>\
         <tr><td id='cell' style='width:20px;height:10px'></td></tr>\
         </table></body></html>"
    ));
    let (_, table_top, _, table_height) = rect(&dom, "#t");
    let (_, cell_top, _, _) = rect(&dom, "#cell");
    assert!(
        (table_height - 10.0).abs() < 0.5,
        "the collapsed row is removed from the table's height, got {table_height}"
    );
    assert!(
        (cell_top - table_top).abs() < 0.5,
        "the following row starts at the table's top: cell {cell_top}, table {table_top}"
    );
}

#[test]
fn collapsed_borders_are_centred_once_on_each_grid_line() {
    let dom = laid_out(&format!(
        "<!doctype html><html><head><style>{RESET}</style></head><body>\
         <table id='t' style='border-collapse:collapse'>\
         <tr><td id='a' style='width:20px;height:20px;border:20px solid red'></td>\
         <td id='b' style='width:20px;height:20px;border:10px solid green'>\
         <div id='b-in' style='width:5px;height:5px'></div></td></tr>\
         <tr><td id='c' style='width:20px;height:20px'></td>\
         <td id='d' style='width:20px;height:20px'></td></tr>\
         </table></body></html>"
    ));
    let a = rect(&dom, "#a");
    let b = rect(&dom, "#b");
    let b_in = rect(&dom, "#b-in");
    let (_, _, table_width, table_height) = rect(&dom, "#t");

    // Column 1: 20px of content plus half of the 20px borders on both sides.
    assert_eq!(a.2, 40.0, "column 1 reserves half of each 20px border");
    // Column 2: 20px of content, half of the 20px shared border, half of the 10px
    // outer border. The table's outer edges add the other halves.
    assert_eq!(b.2, 35.0, "column 2 reserves half of its own edges");
    assert_eq!(table_width, 90.0, "borders are counted once, not twice");
    // Row 1: 20px of content plus 10px above and 10px below (a's borders win the
    // shared horizontal segment); row 2 adds only the 10px above it.
    assert_eq!(table_height, 80.0, "row borders are counted once");
    assert_eq!(
        (a.0, a.1),
        (10.0, 10.0),
        "the cell starts inside the half border"
    );

    // The shared vertical segment is a's 20px border, not b's 10px one: b's content
    // therefore starts 10px in, not 5px.
    assert_eq!(
        b_in.0 - b.0,
        10.0,
        "the wider of the two conflicting borders wins"
    );
}

#[test]
fn a_separated_fixed_table_width_includes_its_outer_border_spacing() {
    let dom = laid_out(&format!(
        "<!doctype html><html><head><style>{RESET}</style></head><body>\
         <div id='t' style='display:table;width:100px;border-spacing:2px;table-layout:fixed'>\
         <div style='display:table-row'>\
         <div id='a' style='display:table-cell'></div>\
         <div id='b' style='display:table-cell'></div>\
         </div></div></body></html>"
    ));
    let a = rect(&dom, "#a");
    let b = rect(&dom, "#b");
    let (_, _, table_width, _) = rect(&dom, "#t");

    assert_eq!(
        table_width, 100.0,
        "the set width includes the outer border spacing"
    );
    assert_eq!(a.0, 2.0, "the first column starts after the outer spacing");
    assert_eq!(a.2, 47.0, "the columns share the space between the spacing");
    assert_eq!(b.2, 47.0, "the columns share the space between the spacing");
}

#[test]
fn a_colspan_cell_width_covers_the_gutters_it_spans() {
    let dom = laid_out(&format!(
        "<!doctype html><html><head><style>body {{ margin: 0 }} td {{ padding: 0 }}</style></head><body>\
         <table id='t' style='border-spacing:20px'>\
         <tr><td id='c' colspan='3' style='width:100px;height:10px'></td></tr>\
         </table></body></html>"
    ));
    let c = rect(&dom, "#c");
    let (_, _, table_width, _) = rect(&dom, "#t");
    assert_eq!(
        c.2, 100.0,
        "the spanning cell's content box uses the whole set width"
    );
    assert_eq!(
        table_width, 140.0,
        "the table adds the outer border spacing around the spanned columns"
    );
}
