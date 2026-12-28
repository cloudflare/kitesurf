// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS 2.1 tables, wave 8: collapsed-border conflict ties, collapsed tables without
//! padding, fixed-layout cell clamping, the separated model's width floor, anonymous
//! table objects, captions outside a definite height, and row baseline alignment.
//! https://www.w3.org/TR/CSS21/tables.html

#![cfg(test)]

use wave_dom::NodeId;
use wave_layout::box_tree::{BoxKind, BoxTree};
use wave_layout::fragment::FragmentTree;
use wave_layout::style_extract::DisplayMode;
use wave_layout::{BoxId, FragmentId};

use crate::{DomHandle, test_support::query_selector_id};

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn rect(dom: &DomHandle, selector: &str) -> (f32, f32, f32, f32) {
    dom.test_get_inline_aware_rect(query_selector_id(dom, selector))
}

fn node_id(dom: &DomHandle, selector: &str) -> NodeId {
    dom.resolve_node_id(query_selector_id(dom, selector))
        .expect("selector resolves to a node")
}

fn close(got: f32, want: f32) -> bool {
    (got - want).abs() < 0.5
}

fn computed(dom: &DomHandle, selector: &str, property: &str) -> String {
    dom.computed_style_value(query_selector_id(dom, selector), property)
        .unwrap_or_else(|| panic!("{property} has no computed value for {selector}"))
}

fn find_box(tree: &BoxTree, node: NodeId) -> Option<BoxId> {
    let root = tree.root()?;
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if tree.get(id).is_some_and(|b| b.node_id == Some(node)) {
            return Some(id);
        }
        stack.extend(tree.children(id));
    }
    None
}

fn find_fragment_for_box(tree: &FragmentTree, box_id: BoxId) -> Option<FragmentId> {
    let root = tree.root()?;
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if tree
            .get(id)
            .is_some_and(|fragment| fragment.box_id == box_id)
        {
            return Some(id);
        }
        stack.extend(tree.children(id));
    }
    None
}

fn collect_kind(tree: &BoxTree, root: BoxId, kind: BoxKind, out: &mut Vec<BoxId>) {
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if tree.get(id).is_some_and(|b| b.kind == kind) {
            out.push(id);
        }
        let mut children: Vec<BoxId> = tree.children(id).collect();
        children.reverse();
        stack.extend(children);
    }
}

fn boxes_of_kind(dom: &DomHandle, selector: &str, kind: BoxKind) -> Vec<BoxId> {
    let node = node_id(dom, selector);
    let doc = dom.doc_for_test().borrow();
    let tree = doc.layout.boxes();
    let root = find_box(tree, node).expect("selector box");
    let mut out = Vec::new();
    collect_kind(tree, root, kind, &mut out);
    out
}

fn box_abs_rect(dom: &DomHandle, box_id: BoxId) -> (f32, f32, f32, f32) {
    let doc = dom.doc_for_test().borrow();
    let tree = doc.layout.fragments();
    let frag_id = find_fragment_for_box(tree, box_id).expect("box fragment");
    let layout = wave_layout::query::absolute_layout_rect(tree, frag_id).expect("box layout rect");
    (layout.x, layout.y, layout.width, layout.height)
}

fn fragment_border(dom: &DomHandle, selector: &str) -> (f32, f32, f32, f32) {
    let node = node_id(dom, selector);
    let doc = dom.doc_for_test().borrow();
    let tree = doc.layout.fragments();
    let frag_id = tree
        .fragments_for_node(node)
        .first()
        .copied()
        .expect("fragment");
    let fragment = tree.get(frag_id).expect("fragment");
    let border = fragment.border(tree);
    (border.top, border.right, border.bottom, border.left)
}

const RESET: &str = "body { margin: 0 } table { border-spacing: 0 } td { padding: 0 }";

// CSS 2.1 §17.6.2.1: on equal width, style and owner, the box further left and further
// top wins, i.e. the left cell's right border and the top cell's bottom border.
#[test]
fn collapsed_border_ties_go_to_the_left_and_top_cell() {
    let dom = laid_out(&format!(
        "<!doctype html><style>{RESET} table {{ border-collapse: collapse }}</style><body>\
         <table id=t>\
         <tr><td id=tl style='width:20px;height:20px;border:10px solid green'></td>\
             <td id=tr style='width:20px;height:20px;border:10px solid red'></td></tr>\
         <tr><td id=bl style='width:20px;height:20px;border:10px solid green'></td>\
             <td id=br style='width:20px;height:20px;border:10px solid red'></td></tr>\
         </table></body>"
    ));

    let left = fragment_border(&dom, "#tl");
    let right = fragment_border(&dom, "#tr");
    let bottom = fragment_border(&dom, "#bl");
    assert_eq!(
        left.1 + right.3,
        10.0,
        "the shared vertical line keeps the 10px collapsed width"
    );
    assert_eq!(
        left.2 + bottom.0,
        10.0,
        "the shared horizontal line keeps the 10px collapsed width"
    );
    assert_eq!(
        computed(&dom, "#tl", "border-right-color"),
        "rgb(0, 128, 0)",
        "the left cell's right border wins the shared vertical line"
    );
    assert_eq!(
        computed(&dom, "#tl", "border-bottom-color"),
        "rgb(0, 128, 0)",
        "the top cell's bottom border wins the shared horizontal line"
    );
}

// Negative control: a wider border still wins regardless of which side of the line it is
// on, so position only breaks exact ties.
#[test]
fn a_wider_collapsed_border_beats_position() {
    let dom = laid_out(&format!(
        "<!doctype html><style>{RESET} table {{ border-collapse: collapse }}</style><body>\
         <table id=t><tr>\
         <td id=left style='width:20px;height:20px;border-right:10px solid green'></td>\
         <td id=right style='width:20px;height:20px;border-left:20px solid red'></td>\
         </tr></table></body>"
    ));

    let left = fragment_border(&dom, "#left");
    let right = fragment_border(&dom, "#right");
    assert_eq!(
        left.1 + right.3,
        20.0,
        "the wider border wins the shared vertical line"
    );
    assert_eq!(
        computed(&dom, "#right", "border-left-color"),
        "rgb(255, 0, 0)",
        "the wider border's color wins"
    );
}

// CSS 2.1 §17.6.2: a table has no padding in the collapsed borders model.
#[test]
fn a_collapsed_table_ignores_its_padding() {
    let collapsed = laid_out(&format!(
        "<!doctype html><style>{RESET}</style><body>\
         <table id=t style='border-collapse:collapse;padding:20px'>\
         <tr><td id=cell style='width:10px;height:10px'></td></tr></table></body>"
    ));
    let (_, _, width, height) = rect(&collapsed, "#t");
    assert!(
        close(width, 10.0),
        "collapsed table width ignores padding: {width}"
    );
    assert!(
        close(height, 10.0),
        "collapsed table height ignores padding: {height}"
    );

    // Negative control: the separated model keeps the padding.
    let separate = laid_out(&format!(
        "<!doctype html><style>{RESET}</style><body>\
         <table id=t style='padding:20px'>\
         <tr><td id=cell style='width:10px;height:10px'></td></tr></table></body>"
    ));
    let (_, _, width, height) = rect(&separate, "#t");
    assert!(
        close(width, 50.0),
        "separated table width includes padding: {width}"
    );
    assert!(
        close(height, 50.0),
        "separated table height includes padding: {height}"
    );
}

// CSS 2.1 §17.5.2.1: in a fixed layout a cell's border box is its column's width, even
// when its padding alone is wider than the column.
#[test]
fn a_fixed_layout_cell_is_clamped_to_its_column() {
    let dom = laid_out(&format!(
        "<!doctype html><style>{RESET}</style><body>\
         <table id=t style='table-layout:fixed;width:100px'>\
         <tr><td id=left style='padding:0 10px;height:10px'></td>\
             <td id=middle style='width:50%;padding:0 10px;border:15px solid green;height:10px'></td>\
             <td id=right style='padding:0 10px;height:10px'></td></tr></table></body>"
    ));
    assert!(
        close(rect(&dom, "#left").2, 0.0),
        "a 0px column clamps the cell's 20px padding away: {:?}",
        rect(&dom, "#left")
    );
    assert!(
        close(rect(&dom, "#right").2, 0.0),
        "the trailing 0px column clamps its cell too: {:?}",
        rect(&dom, "#right")
    );
    assert!(
        close(rect(&dom, "#middle").2, 100.0),
        "the percentage column keeps its full width: {:?}",
        rect(&dom, "#middle")
    );
}

// Negative control: a column wide enough for its cell's padding and border is untouched,
// as in fixed-table-layout-003a01 (80px width + 2 * 60px padding = 200px column).
#[test]
fn a_fixed_layout_cell_keeps_a_column_wide_enough_for_its_insets() {
    let dom = laid_out(&format!(
        "<!doctype html><style>{RESET}</style><body>\
         <table style='table-layout:fixed;width:400px'><col><col><col>\
         <tr><td></td><td id=middle style='width:80px;padding:0 60px'>A</td><td></td></tr>\
         </table></body>"
    ));
    assert!(
        close(rect(&dom, "#middle").2, 200.0),
        "the cell keeps its 200px column: {:?}",
        rect(&dom, "#middle")
    );
}

// CSS 2.1 §17.5.2: a separated table is at least as wide as its columns plus the
// border-spacing around and between them.
#[test]
fn a_separated_table_width_floors_at_its_columns_plus_spacing() {
    let two_columns = laid_out(&format!(
        "<!doctype html><style>{RESET}</style><body>\
         <div id=t style='display:table;border-spacing:20px;table-layout:fixed;width:70px'>\
         <div style='display:table-row'>\
         <div style='display:table-cell;width:20px'></div>\
         <div style='display:table-cell;width:20px'></div>\
         </div></div></body>"
    ));
    assert!(
        close(rect(&two_columns, "#t").2, 100.0),
        "2 * 20px columns + 3 * 20px spacing floors the 70px table at 100px: {:?}",
        rect(&two_columns, "#t")
    );

    let one_column = laid_out(&format!(
        "<!doctype html><style>{RESET}</style><body>\
         <div id=t style='display:table;border-spacing:42px 0;table-layout:fixed;width:9px'>\
         <div style='display:table-row'>\
         <div style='display:table-cell;width:16px'></div>\
         </div></div></body>"
    ));
    assert!(
        close(rect(&one_column, "#t").2, 100.0),
        "16px column + 2 * 42px spacing floors the 9px table at 100px: {:?}",
        rect(&one_column, "#t")
    );

    // Negative controls: a set width larger than the columns still wins.
    let spare = laid_out(&format!(
        "<!doctype html><style>{RESET}</style><body>\
         <div id=t style='display:table;border-spacing:2px;table-layout:fixed;width:100px'>\
         <div style='display:table-row'>\
         <div style='display:table-cell;width:40px'></div>\
         <div style='display:table-cell;width:40px'></div>\
         </div></div></body>"
    ));
    assert!(
        close(rect(&spare, "#t").2, 100.0),
        "the larger set width is kept: {:?}",
        rect(&spare, "#t")
    );

    let auto_column = laid_out(&format!(
        "<!doctype html><style>{RESET}</style><body>\
         <div id=t style='display:table;border-spacing:52px 0;width:200px'>\
         <div style='display:table-row'>\
         <div style='display:table-cell'></div>\
         </div></div></body>"
    ));
    assert!(
        close(rect(&auto_column, "#t").2, 200.0),
        "an auto column imposes no floor: {:?}",
        rect(&auto_column, "#t")
    );
}

// CSS 2.1 §17.2.1: stray cells and anonymous content in a row group share one implicit
// row (table-anonymous-objects-075).
#[test]
fn stray_cells_and_anonymous_content_share_one_row() {
    let dom = laid_out(
        "<!DOCTYPE html><body style='margin:0'>\
         <div id=t style='display:table'>\
         <div style='display:table-row-group'>\
         <span id=a style='display:table-cell'>A</span>\
         <span id=b style='display:block'>B</span>\
         <span id=c style='display:table-cell'>C</span>\
         </div></div></body>",
    );
    let (a, b, c) = (rect(&dom, "#a"), rect(&dom, "#b"), rect(&dom, "#c"));
    assert!(
        close(a.1, b.1) && close(a.1, c.1),
        "one row: {a:?} {b:?} {c:?}"
    );
    assert!(a.0 + a.2 <= b.0 + 0.5, "B follows A: {a:?} {b:?}");
    assert!(b.0 + b.2 <= c.0 + 0.5, "C follows B: {b:?} {c:?}");
    assert_eq!(
        boxes_of_kind(&dom, "#t", BoxKind::TableCell).len(),
        3,
        "three cells, not one row per child"
    );
}

// Consecutive inline siblings form ONE anonymous cell, and a nested `display: table-row`
// inside a row is anonymous content, not a new row (table-anonymous-objects-089).
#[test]
fn consecutive_inline_siblings_share_one_anonymous_cell() {
    let dom = laid_out(
        "<!DOCTYPE html><body style='margin:0'>\
         <div id=t style='display:table'><div style='display:table-row'>\
         <span>Row </span><span>1</span>\
         <span id=cell style='display:table-cell'>C2</span>\
         <span id=nested style='display:table-row'><span id=c3>C3</span></span>\
         </div></div></body>",
    );
    let cell = rect(&dom, "#cell");
    let nested = rect(&dom, "#c3");
    assert!(
        close(cell.1, nested.1),
        "both sit in the same row: {cell:?} {nested:?}"
    );
    assert!(
        cell.0 + cell.2 <= nested.0 + 0.5,
        "C3 follows C2: {cell:?} {nested:?}"
    );
    assert_eq!(
        boxes_of_kind(&dom, "#t", BoxKind::TableCell).len(),
        4,
        "one cell for the two leading spans, and one more inside the nested row's own table"
    );
}

// A text node between two cells becomes an anonymous cell in the same implicit row
// (table-anonymous-objects-163).
#[test]
fn text_between_cells_becomes_an_anonymous_cell() {
    let dom = laid_out(
        "<!DOCTYPE html><body style='margin:0'>\
         <div id=t style='display:table'><div style='display:table-row-group'>\
         <div style='display:table-row'><div style='display:table-cell'>A</div></div>\
         <div id=c1 style='display:table-cell'>B</div>\
         <span id=text>M</span>\
         <div id=c2 style='display:table-cell'>C</div>\
         <div style='display:table-row'><div style='display:table-cell'>D</div></div>\
         </div></div></body>",
    );
    let (c1, text, c2) = (rect(&dom, "#c1"), rect(&dom, "#text"), rect(&dom, "#c2"));
    assert!(
        close(c1.1, text.1) && close(c1.1, c2.1),
        "same implicit row: {c1:?} {text:?} {c2:?}"
    );
    assert!(
        c1.0 + c1.2 <= text.0 + 0.5,
        "text follows B: {c1:?} {text:?}"
    );
    assert!(
        text.0 + text.2 <= c2.0 + 0.5,
        "C follows text: {text:?} {c2:?}"
    );

    assert_eq!(
        boxes_of_kind(&dom, "#t", BoxKind::TableRow).len(),
        3,
        "row A, the implicit row, row D"
    );
    assert_eq!(boxes_of_kind(&dom, "#t", BoxKind::TableCell).len(), 5);
}

// CSS 2.1 §17.2.1 / css-display-3: a replaced element cannot be a table cell, so it and
// its inline neighbours become an anonymous cell (table-anonymous-objects-211).
#[test]
fn a_replaced_table_cell_is_wrapped_in_an_anonymous_cell() {
    let dom = laid_out(
        "<!DOCTYPE html><body style='margin:0'>\
         <div id=t style='display:table'><div style='display:table-row'>\
         <canvas id=replaced width=10 height=10 style='display:table-cell'></canvas>\
         <div id=real style='display:table-cell'>X</div>\
         </div></div></body>",
    );
    let replaced = rect(&dom, "#replaced");
    let real = rect(&dom, "#real");
    assert!(
        close(replaced.3, 10.0),
        "the canvas keeps its intrinsic height: {replaced:?}"
    );
    assert!(
        replaced.0 + replaced.2 <= real.0 + 0.5,
        "the real cell follows: {replaced:?} {real:?}"
    );
    assert!(
        replaced.1 >= real.1 - 0.5 && replaced.1 + replaced.3 <= real.1 + real.3 + 0.5,
        "the canvas sits vertically inside the real cell's row: {replaced:?} {real:?}"
    );

    let replaced_node = node_id(&dom, "#replaced");
    let parent = {
        let doc = dom.doc_for_test().borrow();
        let boxes = doc.layout.boxes();
        let canvas = find_box(boxes, replaced_node).expect("canvas box");
        let parent = boxes
            .get(canvas)
            .and_then(|b| b.parent)
            .expect("canvas has a layout parent");
        assert!(
            boxes.get(parent).is_some_and(|b| b.node_id.is_none()),
            "the canvas is wrapped in an anonymous cell"
        );
        assert_eq!(
            boxes.style(parent).expect("wrapper style").display,
            DisplayMode::TableCell,
            "the wrapper is a cell box"
        );
        parent
    };
    let (_, parent_y, _, _) = box_abs_rect(&dom, parent);
    assert!(
        close(parent_y, real.1),
        "the anonymous cell starts at the same row top as the real cell: {parent_y} {real:?}"
    );
}

// Negative control: a normal `<td>` with an `<img>` inside stays one real cell.
#[test]
fn a_replaced_element_inside_a_normal_cell_keeps_the_cell() {
    let dom = laid_out(
        "<!DOCTYPE html><body style='margin:0'>\
         <table id=t><tr><td id=cell><canvas width=10 height=10></canvas></td></tr></table></body>",
    );
    let cells = boxes_of_kind(&dom, "#t", BoxKind::TableCell);
    assert_eq!(cells.len(), 1, "one cell");
    let cell_node = node_id(&dom, "#cell");
    let doc = dom.doc_for_test().borrow();
    let boxes = doc.layout.boxes();
    assert_eq!(
        boxes.get(cells[0]).and_then(|b| b.node_id),
        Some(cell_node),
        "the cell itself"
    );
    assert!(
        boxes.get(cells[0]).is_some_and(|b| b.node_id.is_some()),
        "a real `<td>` is not anonymous"
    );
}

// Negative control: collapsible whitespace between cells generates no anonymous cell.
#[test]
fn whitespace_between_cells_creates_no_cell() {
    let dom = laid_out(&format!(
        "<!doctype html><style>{RESET}</style><body><table id=t><tr>\
         <td id=a>a</td> <td id=b>b</td>\
         </tr></table></body>"
    ));
    let a = rect(&dom, "#a");
    let b = rect(&dom, "#b");
    assert_eq!(
        boxes_of_kind(&dom, "#t", BoxKind::TableCell).len(),
        2,
        "whitespace makes no third cell"
    );
    assert!(close(b.0, a.0 + a.2), "the cells are adjacent: {a:?} {b:?}");
}

// CSS 2.1 §17.4: a caption sits outside the table grid, so a definite height goes to
// its content rows.
#[test]
fn caption_rows_do_not_take_the_tables_definite_height() {
    let dom = laid_out(&format!(
        "<!doctype html><style>{RESET}</style><body>\
         <table id=t style='height:100px'>\
         <caption id=cap style='height:20px'>c</caption>\
         <tr><td id=cell></td></tr></table></body>"
    ));
    let (_, table_top, _, table_height) = rect(&dom, "#t");
    let (_, cap_top, _, cap_height) = rect(&dom, "#cap");
    let (_, cell_top, _, cell_height) = rect(&dom, "#cell");

    assert!(
        close(table_height, 120.0),
        "the caption adds to the table's height: {table_height}"
    );
    assert!(
        close(cap_height, 20.0),
        "the caption keeps its intrinsic height: {cap_height}"
    );
    assert!(
        close(cell_height, 100.0),
        "the content row takes the whole height: caption {cap_top}+{cap_height}, cell {cell_top}+{cell_height}"
    );
    assert!(
        close(cell_top + cell_height, table_top + table_height),
        "the content row reaches the table's bottom"
    );

    // Negative control: with no caption the single row takes the whole height.
    let no_caption = laid_out(&format!(
        "<!doctype html><style>{RESET}</style><body>\
         <table id=t style='height:100px'><tr><td id=cell></td></tr></table></body>"
    ));
    assert!(close(rect(&no_caption, "#cell").3, 100.0));
}

// CSS 2.1 §17.4: a caption spans the table's outer border box, including the outer
// half-borders of the collapsed model.
#[test]
fn a_collapsed_caption_spans_the_tables_outer_border_box() {
    let dom = laid_out(&format!(
        "<!doctype html><style>{RESET}</style><body>\
         <table id=t style='border-collapse:collapse;border:4px solid;width:100px'>\
         <caption id=cap>c</caption><tr><td>x</td></tr></table></body>"
    ));
    let table = rect(&dom, "#t");
    let caption = rect(&dom, "#cap");
    assert!(
        close(caption.2, table.2),
        "the caption is as wide as the table's border box: caption {caption:?}, table {table:?}"
    );
    assert!(
        close(caption.0, table.0),
        "the caption starts at the table's left border edge: {caption:?} {table:?}"
    );
}

// A caption ahead of the row must not supply the content border: the cell's own green
// border wins instead.
#[test]
fn a_caption_does_not_supply_the_collapsed_border_style() {
    let dom = laid_out(
        "<!doctype html><body><table id=t><caption>c</caption>\
         <tr><td id=c style='border: 2px solid green'>x</td></tr></table></body>",
    );

    assert_eq!(
        computed(&dom, "#c", "border-top-color"),
        "rgb(0, 128, 0)",
        "the content cell supplies the border, not the caption"
    );
    assert_eq!(
        fragment_border(&dom, "#c").0,
        2.0,
        "the content cell keeps its 2px border width"
    );
    assert_eq!(
        computed(&dom, "caption", "border-top-width"),
        "0px",
        "the caption supplies no border"
    );
}

// CSS 2.1 §17.5.3: a row holds what its cells have above and below their shared baseline.
#[test]
fn a_row_grows_until_its_baseline_aligned_cells_fit() {
    let row_height = |cells: &str| {
        let dom = laid_out(&format!(
            "<!doctype html><style>table {{ border-spacing: 0; font-size: 10px; line-height: 20px }} \
             td {{ padding: 0; vertical-align: baseline }}</style>\
             <table><tr id=row>{cells}</tr></table>"
        ));
        rect(&dom, "#row").3
    };
    let cases = [
        (
            "<td style='padding-top:20px'>x<td style='padding-bottom:20px'>x",
            60.0,
        ),
        (
            "<td style='padding-top:20px'>x<td style='padding-bottom:20px;vertical-align:top'>x",
            40.0,
        ),
        (
            "<td style='padding-top:20px'>x<td style='padding-bottom:20px'>",
            40.0,
        ),
        ("<td>x<td style='height:40px'>", 40.0),
        (
            "<td style='padding-top:20px'>x<td style='height:40px'>x",
            40.0,
        ),
    ];
    for (cells, expected) in cases {
        let got = row_height(cells);
        assert!(
            close(got, expected),
            "{cells}: got {got}, expected {expected}"
        );
    }
    let with_block = row_height("<td>x<td><div style='height:60px;width:9px'></div>");
    assert!(
        with_block > 61.0 && with_block < 80.0,
        "the text hangs below the end of the block: {with_block}"
    );
}

// Negative control: `vertical-align: top` cells are not baseline aligned, so their
// padding still stacks their first lines apart.
#[test]
fn top_aligned_cells_keep_their_own_first_line_positions() {
    let dom = laid_out(&format!(
        "<!doctype html><style>{RESET} td {{ vertical-align: top }}</style><body>\
         <table><tr>\
         <td style='padding-top:40px'><span id=a>x</span></td>\
         <td style='padding-top:20px'><span id=b>x</span></td>\
         <td><span id=c>x</span></td>\
         </tr></table></body>"
    ));
    let a = rect(&dom, "#a").1;
    let b = rect(&dom, "#b").1;
    let c = rect(&dom, "#c").1;
    assert!(
        (a - b).abs() > 10.0 && (b - c).abs() > 10.0,
        "top-aligned cells are not shimmed: a={a}, b={b}, c={c}"
    );
}

// CSS 2.1 §17.2.1: with `white-space: pre` the whitespace around replaced cells is
// preserved, so it joins their anonymous cell instead of collapsing away. Wrapping that
// run must terminate rather than recurse (table-anonymous-objects-211).
#[test]
fn replaced_table_cell_with_preserved_whitespace_does_not_recurse() {
    let dom = laid_out(&format!(
        "<!doctype html><style>{RESET}</style><body>\
         <div id=t style='display:table;white-space:pre'>\
         <div style='display:table-row'> \
         <img id=a style='display:table-cell;width:16px;height:16px'>\t \
         <img id=b style='display:table-cell;width:16px;height:16px'>\
         <div id=cell style='display:table-cell'>x</div>\
         </div></div></body>"
    ));

    let a = rect(&dom, "#a");
    let b = rect(&dom, "#b");
    let real = rect(&dom, "#cell");
    let finite_positive = |(x, y, w, h): (f32, f32, f32, f32)| {
        x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0
    };
    assert!(
        finite_positive(a),
        "image a keeps finite non-zero bounds: {a:?}"
    );
    assert!(
        finite_positive(b),
        "image b keeps finite non-zero bounds: {b:?}"
    );
    assert!(
        close(a.1, b.1),
        "both images sit on the anonymous cell's line: {a:?} {b:?}"
    );
    assert!(
        a.0 + a.2 <= b.0 + 0.5,
        "image b follows image a: {a:?} {b:?}"
    );
    assert!(
        real.0 >= b.0 + b.2 - 0.5,
        "the real cell sits to the right of the anonymous cell: {b:?} {real:?}"
    );

    let cells = boxes_of_kind(&dom, "#t", BoxKind::TableCell);
    assert_eq!(cells.len(), 2, "one anonymous cell and one real cell");
    let a_node = node_id(&dom, "#a");
    let b_node = node_id(&dom, "#b");
    let doc = dom.doc_for_test().borrow();
    let boxes = doc.layout.boxes();
    let a_box = find_box(boxes, a_node).expect("image a box");
    let b_box = find_box(boxes, b_node).expect("image b box");
    let a_cell = boxes
        .get(a_box)
        .and_then(|b| b.parent)
        .expect("image a has a layout parent");
    let b_cell = boxes
        .get(b_box)
        .and_then(|b| b.parent)
        .expect("image b has a layout parent");
    assert_eq!(a_cell, b_cell, "both images share one anonymous cell");
    assert_eq!(
        cells[0], a_cell,
        "the shared cell is the table's first cell"
    );
    assert!(
        boxes.get(a_cell).is_some_and(|b| b.node_id.is_none()),
        "the preserved run is wrapped in an anonymous cell"
    );
    assert_eq!(
        boxes.style(a_cell).expect("wrapper style").display,
        DisplayMode::TableCell,
        "the wrapper is a cell box"
    );
}

// A cell is returned in the table's `layout_children`, so it keeps its construction damage
// for `resolve_layout_children_recursive`. Stripping it there made `ks_gate_open` false on
// every later pass, and the cell kept the inline layout it shaped before the change: a
// larger font size or longer text never widened the column.
#[test]
fn a_cell_reshapes_after_a_font_size_change() {
    let dom = laid_out(&format!(
        "<!doctype html><style>{RESET}</style><body>\
         <table><tr><td id=c style='font-size:16px'>123</td></tr></table></body>"
    ));
    let before = rect(&dom, "#c").2;
    dom.set_attribute(query_selector_id(&dom, "#c"), "style", "font-size:40px");
    dom.resolve_layout();
    let after = rect(&dom, "#c").2;
    assert!(
        after > before + 10.0,
        "the cell's text must reshape at the larger font size: {before} -> {after}"
    );
}

// Same gate, reached through the text child instead of the cell's own style.
#[test]
fn a_cell_reshapes_after_its_text_grows() {
    let dom = laid_out(&format!(
        "<!doctype html><style>{RESET}</style><body>\
         <table><tr><td id=c>1</td></tr></table></body>"
    ));
    let before = rect(&dom, "#c").2;
    let cell = node_id(&dom, "#c");
    let text = {
        let doc = dom.doc_for_test().borrow();
        let children = doc.children(cell);
        let text = *children.first().expect("the cell has a text child");
        dom.external_node_id(text)
    };
    assert!(
        dom.set_node_text(text, "123456"),
        "the text child is replaced"
    );
    dom.resolve_layout();
    let after = rect(&dom, "#c").2;
    assert!(
        after > before + 10.0,
        "the cell must re-measure its longer text: {before} -> {after}"
    );
}

#[test]
fn dynamic_collapsed_border_width_relayouts_cells() {
    let (w, h) = (300u32, 300u32);
    let decode = |png: &[u8]| -> Vec<u8> {
        let decoder = png::Decoder::new(std::io::Cursor::new(png));
        let mut reader = decoder.read_info().expect("png info");
        let mut pixels = vec![0u8; reader.output_buffer_size().expect("buf")];
        reader.next_frame(&mut pixels).expect("frame");
        pixels
    };

    // Three owners: the table's own box border, a column, and a row whose border reaches
    // the render only through the collapsed border grid.
    for target in ["#t", "#col", "#r"] {
        let xht = |width: &str| {
            format!(
                r#"<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN" "http://www.w3.org/TR/xhtml1/DTD/xhtml1-strict.dtd"><html xmlns="http://www.w3.org/1999/xhtml"><head><style type="text/css"><![CDATA[
td {{ border: 10px green solid; }}
table {{ margin: 30px; border-collapse: collapse; }}
{target} {{ border: solid green {width}; }}
]]></style></head><body><table id="t">
<colgroup><col /></colgroup>
<colgroup id="cg"><col id="col" /></colgroup>
<colgroup><col /></colgroup>
<tbody><tr><td>c11</td><td>c12</td><td>c13</td></tr></tbody>
<tbody id="tb"><tr id="r"><td>c21</td><td>c22</td><td>c23</td></tr></tbody>
<tbody><tr><td>c31</td><td>c32</td><td>c33</td></tr></tbody>
</table></body></html>"#
            )
        };
        let expected = decode(&crate::paint::screenshot::ks_render_html_to_png(
            &xht("20px"),
            "https://test.example/",
            w,
            h,
        ));

        let dom = DomHandle::new(&xht("11px"), "https://test.example/");
        dom.prepare_for_paint(w, h);
        dom.resolve_layout();
        let node = query_selector_id(&dom, target);
        assert!(dom.set_attribute(node, "style", "border-width: 20px;"));
        dom.prepare_for_paint(w, h);
        dom.resolve_layout();
        let actual_png = {
            let mut guard = dom.doc_for_test().borrow_mut();
            crate::paint::screenshot::paint_document_to_image(
                &mut guard,
                w,
                h,
                crate::paint::screenshot::ImageFormat::Png,
                80,
            )
            .expect("png")
        };
        let actual = decode(&actual_png);
        let diffs: usize = actual
            .chunks_exact(4)
            .zip(expected.chunks_exact(4))
            .filter(|(a, b)| a != b)
            .count();
        assert_eq!(
            diffs, 0,
            "dynamic border-width on {target} render differed by {diffs} px"
        );
    }
}

// A cell's vertical-align offset measures its content height, so a float nested inside an
// in-flow block raises the cell unless that block clips its overflow.
#[test]
fn an_inline_table_baseline_is_the_bottom_of_its_first_row_content() {
    let dom = laid_out(
        "<!DOCTYPE html><style>body{margin:0;font:16px/20px monospace}\
         .probe{display:inline-block;width:1px;height:0}</style>\
         <div id=d style='display:flow-root'><u id=u><table style='display:inline-table'>\
         <tr><td>abc</table></u><span id=p class=probe></span></div>\
         <div id=e style='display:flow-root'><u><table style='display:inline-table'>\
         <tr><td></table></u><span id=q class=probe></span></div>",
    );
    assert!(
        close(rect(&dom, "#p").1, 23.0),
        "baseline: {:?}",
        rect(&dom, "#p")
    );
    assert!(
        close(rect(&dom, "#d").3, 27.0),
        "line height: {:?}",
        rect(&dom, "#d")
    );
    assert!(
        close(rect(&dom, "#u").1, 6.0),
        "underline top: {:?}",
        rect(&dom, "#u")
    );
    assert!(
        close(rect(&dom, "#e").3, 20.0),
        "empty table line: {:?}",
        rect(&dom, "#e")
    );
}

#[test]
fn cell_vertical_align_counts_nested_floats() {
    let dom = laid_out(
        "<!DOCTYPE html><style>html,body{margin:0}table{border-spacing:0}td{padding:0}</style>\
         <table id=a><tr><td id=ca><div id=da style=\"height:50px\">\
         <div style=\"float:left;width:20px;height:200px\"></div></div></td></tr></table>\
         <table id=b><tr><td id=cb><div id=db style=\"height:50px;overflow:hidden\">\
         <div style=\"float:left;width:20px;height:200px\"></div></div></td></tr></table>",
    );
    let ca = rect(&dom, "#ca");
    let da = rect(&dom, "#da");
    assert!(
        close(ca.0, 0.0) && close(ca.1, 0.0) && close(ca.2, 20.0) && close(ca.3, 200.0),
        "the cell holds the nested float: {ca:?}"
    );
    assert!(
        close(da.0, 0.0) && close(da.1, 0.0) && close(da.2, 20.0) && close(da.3, 50.0),
        "the block sits at the top of the tall cell: {da:?}"
    );
    let cb = rect(&dom, "#cb");
    let db = rect(&dom, "#db");
    assert!(
        close(cb.0, 0.0) && close(cb.1, 200.0) && close(cb.2, 20.0) && close(cb.3, 50.0),
        "the clipping block keeps the cell at 50: {cb:?}"
    );
    assert!(
        close(db.0, 0.0) && close(db.1, 200.0) && close(db.2, 20.0) && close(db.3, 50.0),
        "the clipping block stays at the cell top: {db:?}"
    );
}
