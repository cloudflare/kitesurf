// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Rows of columns (`column-height`, `column-wrap`) and column payloads across a split.

use crate::DomHandle;
use wave_layout::fragment::FragmentPayload;

fn payloads(dom: &DomHandle, selector: &str) -> Vec<FragmentPayload> {
    let id = dom.query_selector(selector).expect("query parses");
    assert!(id > 0, "selector must match: {selector}");
    let node = dom.resolve_node_id(id as u32).expect("live element");
    let doc = dom.doc_for_test().borrow();
    let tree = doc.layout.fragments();
    tree.fragments_for_node(node)
        .iter()
        .filter_map(|&frag_id| tree.get(frag_id).map(|f| f.payload()))
        .collect()
}

#[test]
fn split_multicol_keeps_column_payload() {
    let html = "<!DOCTYPE html><body style=\"margin:0\">\
        <div style=\"columns:2;column-gap:0;width:200px;height:100px;column-fill:auto\">\
        <div id=i style=\"columns:2;column-gap:20px;column-rule:4px solid red;column-fill:auto;\
        height:150px\"><div style=\"height:280px\"></div></div></div>";
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let found = payloads(&dom, "#i");
    assert_eq!(found.len(), 2, "fragment count: {found:?}");
    for payload in &found {
        assert!(
            matches!(payload, FragmentPayload::Columns(_)),
            "payload: {payload:?}"
        );
    }
}

fn rects(html: &str, selectors: &[&str]) -> Vec<(f32, f32, f32, f32)> {
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    selectors
        .iter()
        .map(|selector| {
            let id = dom.query_selector(selector).expect("query parses");
            assert!(id > 0, "selector must match: {selector}");
            dom.test_get_inline_aware_rect(id as u32)
        })
        .collect()
}

fn assert_rect(actual: (f32, f32, f32, f32), expected: (f32, f32, f32, f32), label: &str) {
    let near = |a: f32, b: f32| (a - b).abs() < 0.05;
    assert!(
        near(actual.0, expected.0)
            && near(actual.1, expected.1)
            && near(actual.2, expected.2)
            && near(actual.3, expected.3),
        "{label}: got {actual:?}, want {expected:?}"
    );
}

fn static_position_html(position: &str, first_height: f32) -> String {
    format!(
        "<!DOCTYPE html><body style=\"margin:0\">\
         <div id=m style=\"columns:2;column-gap:0;width:100px;height:100px;\
         column-fill:auto\"><div style=\"height:{first_height}px\"></div>\
         <div id=a style=\"position:{position};width:50px;height:80px\"></div></div>"
    )
}

#[test]
fn abspos_static_position_follows_its_column() {
    let split = static_position_html("absolute", 120.0);
    assert_rect(
        rects(&split, &["#a"])[0],
        (50.0, 20.0, 50.0, 80.0),
        "abs in second column",
    );
    let first = static_position_html("absolute", 40.0);
    assert_rect(
        rects(&first, &["#a"])[0],
        (0.0, 40.0, 50.0, 80.0),
        "abs in first column",
    );
}

#[test]
fn fixed_static_position_follows_its_column() {
    let split = static_position_html("fixed", 120.0);
    assert_rect(
        rects(&split, &["#a"])[0],
        (50.0, 20.0, 50.0, 80.0),
        "fixed in second column",
    );
    let first = static_position_html("fixed", 40.0);
    assert_rect(
        rects(&first, &["#a"])[0],
        (0.0, 40.0, 50.0, 80.0),
        "fixed in first column",
    );
}

#[test]
fn a_descendant_overflowing_the_column_continues_in_the_next() {
    let html = "<!DOCTYPE html><body style=\"margin:0\">\
        <div id=m style=\"columns:2;column-gap:0;width:100px;height:100px;column-fill:auto\">\
        <div style=\"height:50px\"><div id=i style=\"height:150px\"></div></div></div>";
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let id = dom.query_selector("#i").expect("query parses");
    assert!(id > 0, "selector must match");
    let got = dom.test_get_inline_aware_rect(id as u32);
    let want = (0.0, 0.0, 100.0, 100.0);
    let near = (got.0 - want.0).abs() < 0.05
        && (got.1 - want.1).abs() < 0.05
        && (got.2 - want.2).abs() < 0.05
        && (got.3 - want.3).abs() < 0.05;
    assert!(near, "inner rect: {got:?}, want {want:?}");
}

/// Container height, then the client rects of each child relative to the container.
fn rows(style: &str, children: &str) -> (f32, Vec<Vec<[f32; 4]>>) {
    let html = format!(
        "<!DOCTYPE html><body style=\"margin:0\">\
         <div id=m style=\"columns:2;column-gap:0;width:100px;{style}\">{children}</div>"
    );
    let dom = DomHandle::new(&html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let node = |selector: &str| {
        let id = dom.query_selector(selector).expect("query parses");
        (id > 0).then_some(id as u32)
    };
    let container = dom.test_get_inline_aware_rect(node("#m").expect("container"));
    let rects = (1..)
        .map_while(|index| node(&format!("#m > :nth-child({index})")))
        .map(|child| {
            let rects = dom.test_client_rects(child);
            rects.iter().map(|r| [r.0, r.1, r.2, r.3]).collect()
        })
        .collect();
    (container.3, rects)
}

fn assert_rows(style: &str, children: &str, height: f32, want: &[&[[f32; 4]]]) {
    let (got_height, got) = rows(style, children);
    let near = |a: f32, b: f32| (a - b).abs() < 0.05;
    let same = got.len() == want.len()
        && got.iter().zip(want).all(|(got, want)| {
            got.len() == want.len()
                && got
                    .iter()
                    .zip(want.iter())
                    .all(|(a, b)| a.iter().zip(b).all(|(a, b)| near(*a, *b)))
        });
    assert!(
        near(got_height, height) && same,
        "{style}: {got_height} {got:?}, want {height} {want:?}"
    );
}

const TALL: &str = "<div style=\"height:60px\"></div>";

#[test]
fn a_column_height_puts_columns_in_rows() {
    let balanced: &[[f32; 4]] = &[
        [0.0, 0.0, 50.0, 25.0],
        [50.0, 0.0, 50.0, 25.0],
        [0.0, 41.0, 50.0, 5.0],
        [50.0, 41.0, 50.0, 5.0],
    ];
    let filled: &[[f32; 4]] = &[
        [0.0, 0.0, 50.0, 25.0],
        [50.0, 0.0, 50.0, 25.0],
        [0.0, 41.0, 50.0, 10.0],
    ];
    assert_rows("column-height:25px", TALL, 66.0, &[balanced]);
    assert_rows("column-height:25px;column-fill:auto", TALL, 66.0, &[filled]);
    assert_rows("column-height:25px;height:40px", TALL, 40.0, &[balanced]);
    let low = "column-wrap:wrap;height:25px;column-fill:auto";
    assert_rows(low, TALL, 25.0, &[filled]);
}

#[test]
fn the_last_row_keeps_its_full_height() {
    let small = "<div style=\"height:10px\"></div>";
    let halves: &[[f32; 4]] = &[[0.0, 0.0, 50.0, 5.0], [50.0, 0.0, 50.0, 5.0]];
    assert_rows("column-height:25px;row-gap:7px", small, 25.0, &[halves]);
}

#[test]
fn columns_without_wrapping_stay_in_one_row() {
    let nowrap: &[[f32; 4]] = &[
        [0.0, 0.0, 50.0, 25.0],
        [50.0, 0.0, 50.0, 25.0],
        [100.0, 0.0, 50.0, 10.0],
    ];
    let style = "column-height:25px;column-wrap:nowrap";
    assert_rows(style, TALL, 25.0, &[nowrap]);
    let capped: &[[f32; 4]] = &[[0.0, 0.0, 50.0, 30.0], [50.0, 0.0, 50.0, 30.0]];
    assert_rows("column-height:50px;height:40px", TALL, 40.0, &[capped]);
}

#[test]
fn forced_breaks_fill_rows_of_their_own_height() {
    let children = "<div style=\"break-after:column;height:20px\"></div>\
        <div style=\"break-after:column;height:10px\"></div>\
        <div style=\"break-after:column;height:50px\"></div>\
        <div style=\"height:10px\"></div>";
    assert_rows(
        "column-wrap:wrap;row-gap:10px",
        children,
        80.0,
        &[
            &[[0.0, 0.0, 50.0, 20.0]],
            &[[50.0, 0.0, 50.0, 10.0]],
            &[[0.0, 30.0, 50.0, 50.0]],
            &[[50.0, 30.0, 50.0, 10.0]],
        ],
    );
}

#[test]
fn a_row_goes_on_after_a_spanner() {
    let children = "<div style=\"height:10px\"></div>\
        <div style=\"column-span:all;height:5px\"></div><div style=\"height:60px\"></div>";
    assert_rows(
        "column-height:25px",
        children,
        66.0,
        &[
            &[[0.0, 0.0, 50.0, 5.0], [50.0, 0.0, 50.0, 5.0]],
            &[[0.0, 5.0, 100.0, 5.0]],
            &[
                [0.0, 10.0, 50.0, 15.0],
                [50.0, 10.0, 50.0, 15.0],
                [0.0, 41.0, 50.0, 15.0],
                [50.0, 41.0, 50.0, 15.0],
            ],
        ],
    );
}

/// Client rects of `#n` and `#i` in a page of 0 margins, for a container `#m` at its start.
fn assert_cut(html: &str, height: f32, outer: &[[f32; 4]], inner: &[[f32; 4]]) {
    let page = format!("<!DOCTYPE html><body style=\"margin:0\">{html}");
    let dom = DomHandle::new(&page, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let rects = |selector: &str| -> Vec<[f32; 4]> {
        let id = dom.query_selector(selector).expect("query parses");
        assert!(id > 0, "{selector} must match");
        let rects = dom.test_client_rects(id as u32);
        rects.iter().map(|r| [r.0, r.1, r.2, r.3]).collect()
    };
    assert_eq!(rects("#m")[0][3], height, "height: {html}");
    assert_eq!(rects("#n"), outer, "#n: {html}");
    assert_eq!(rects("#i"), inner, "#i: {html}");
}

#[test]
fn nested_columns_go_on_in_the_next_outer_column() {
    let outer = "columns:2;column-fill:auto;column-gap:0;width:100px";
    let inner = "columns:2;column-fill:auto;column-gap:0";
    assert_cut(
        &format!(
            "<div id=m style=\"{outer};height:100px\"><div style=\"height:50px\"></div>\
             <div id=n style=\"{inner}\"><div id=i style=\"height:300px\"></div></div></div>"
        ),
        100.0,
        &[[0.0, 50.0, 50.0, 50.0], [50.0, 0.0, 50.0, 100.0]],
        &[
            [0.0, 50.0, 25.0, 50.0],
            [25.0, 50.0, 25.0, 50.0],
            [50.0, 0.0, 25.0, 100.0],
            [75.0, 0.0, 25.0, 100.0],
        ],
    );
    assert_cut(
        &format!(
            "<div id=m style=\"{outer};height:120px\"><div style=\"height:100px\"></div>\
             <div id=n style=\"{inner};height:100px\">\
             <div id=i style=\"height:100px;contain:size\"></div></div></div>"
        ),
        120.0,
        &[[50.0, 0.0, 50.0, 100.0]],
        &[[50.0, 0.0, 25.0, 100.0]],
    );
}

#[test]
fn a_box_cut_by_a_forced_break_fills_its_column() {
    let outer = "columns:3;column-fill:auto;column-gap:0;width:150px;height:100px";
    let page = |style: &str| {
        format!(
            "<div id=m style=\"{outer}\"><div id=n style=\"{style}\">\
             <div id=i style=\"height:20px\"></div>\
             <div style=\"break-before:column;height:40px\"></div></div></div>"
        )
    };
    let first = [0.0, 0.0, 50.0, 100.0];
    let inner = [[0.0, 0.0, 50.0, 20.0]];
    assert_cut(&page(""), 100.0, &[first, [50.0, 0.0, 50.0, 40.0]], &inner);
    let set = [first, [50.0, 0.0, 50.0, 50.0]];
    assert_cut(&page("height:150px"), 100.0, &set, &inner);
}

fn table_in_columns(content: &str, selectors: &[&str]) -> Vec<(f32, f32, f32, f32)> {
    let html = format!(
        "<!DOCTYPE html><style>body{{margin:0;font-size:10px;line-height:20px}}td{{padding:0}}\
         table{{width:100%}}#m{{columns:2;column-gap:20px;width:320px}}</style>\
         <div id=m>{content}</div>"
    );
    rects(&html, selectors)
}

#[test]
fn the_space_around_table_rows_is_not_a_piece_of_its_own() {
    let first = table_in_columns(
        "<table id=t><tr id=r><td>a</table>text",
        &["#m", "#t", "#r"],
    );
    assert_rect(first[0], (0.0, 0.0, 320.0, 22.0), "columns");
    assert_rect(
        first[1],
        (0.0, 0.0, 150.0, 22.0),
        "table in the first column",
    );
    assert_rect(first[2], (2.0, 2.0, 146.0, 20.0), "row in the first column");

    let second = table_in_columns(
        "text<table id=t><tr id=r><td>a</table>",
        &["#m", "#t", "#r"],
    );
    assert_rect(second[0], (0.0, 0.0, 320.0, 22.0), "columns");
    assert_rect(
        second[1],
        (170.0, 0.0, 150.0, 22.0),
        "table in the second column",
    );
    assert_rect(
        second[2],
        (172.0, 2.0, 146.0, 20.0),
        "row in the second column",
    );
}

// Negative control: a table still breaks between its rows, without the space at the break.
#[test]
fn a_table_breaks_between_its_rows() {
    let rows = "<table><tr id=a><td>a<tr id=b><td>b<tr id=c><td>c</table>";
    let found = table_in_columns(rows, &["#m", "#a", "#b", "#c"]);
    assert_rect(found[0], (0.0, 0.0, 320.0, 42.0), "columns");
    assert_rect(found[1], (2.0, 2.0, 146.0, 20.0), "first row");
    assert_rect(found[2], (172.0, 0.0, 146.0, 20.0), "second row");
    assert_rect(found[3], (172.0, 22.0, 146.0, 20.0), "third row");
}

// Negative control: a row is no solid box. It breaks between its lines.
#[test]
fn a_tall_table_row_breaks_between_its_lines() {
    let row = "<table><tr id=r><td>a<br>b<br>c<br>d</table>";
    let found = table_in_columns(row, &["#m", "#r"]);
    assert_rect(found[0], (0.0, 0.0, 320.0, 42.0), "columns");
    assert_rect(found[1], (2.0, 0.0, 316.0, 42.0), "both pieces of the row");
}

#[test]
fn a_forced_break_at_the_end_of_a_box_splits_it() {
    assert_cut(
        "<div id=m style=\"columns:2;column-gap:0;width:100px\"><div id=n>\
         <div style=\"height:100px;contain:size\"></div>\
         <div id=i style=\"break-before:column\"></div></div></div>",
        100.0,
        &[[0.0, 0.0, 50.0, 100.0], [50.0, 0.0, 50.0, 0.0]],
        &[[50.0, 0.0, 50.0, 0.0]],
    );
}

#[test]
fn columns_in_balanced_columns_get_the_height_that_holds_them() {
    // Lines in the inner columns, content after them, the height of the outer box, and how many
    // outer columns the inner box is in.
    for (lines, after, height, pieces) in [
        (2, "", 20.0, 1),
        (3, "", 20.0, 2),
        (4, "", 20.0, 2),
        (6, "", 40.0, 2),
        (4, "x", 40.0, 1),
        (5, "x", 40.0, 2),
        (6, "x", 60.0, 1),
        (7, "x", 60.0, 2),
        (5, "y<br>y", 60.0, 1),
    ] {
        let text = vec!["a"; lines].join("<br>");
        let html = format!(
            "<!DOCTYPE html><style>body{{margin:0;font-size:10px;line-height:20px}}\
             #m{{columns:2;column-gap:20px;width:320px}}#n{{columns:2;column-gap:10px}}</style>\
             <div id=m><div id=n>{text}</div>{after}</div>"
        );
        let what = format!("{lines} lines and {after:?}");
        let dom = DomHandle::new(&html, "https://example.com/");
        dom.set_viewport(800, 600);
        dom.resolve_layout();
        let outer = dom.query_selector("#m").expect("query parses");
        let inner = dom.query_selector("#n").expect("query parses");
        let rect = dom.test_get_inline_aware_rect(outer as u32);
        assert_rect(rect, (0.0, 0.0, 320.0, height), &what);
        assert_eq!(dom.test_client_rects(inner as u32).len(), pieces, "{what}");
    }
}

#[test]
fn the_margin_before_an_empty_box_at_the_end_counts_once() {
    for (end, height) in [
        ("", 72.0),
        ("\n", 72.0),
        ("<div></div>", 72.0),
        ("<div style=\"float:left\"></div>", 72.0),
        ("<div style=\"margin-top:20px\"></div>", 79.0),
        ("<div style=\"margin-bottom:30px\"></div>", 84.0),
    ] {
        let boxes = "<p></p>".repeat(6);
        let html = format!(
            "<!DOCTYPE html><style>body{{margin:0}}p{{height:18px;margin:0 0 6px}}</style>\
             <div id=m style=\"columns:2;width:400px\">{boxes}{end}</div>"
        );
        let found = rects(&html, &["#m"]);
        assert_rect(found[0], (0.0, 0.0, 400.0, height), end);
    }
}

#[test]
fn the_columns_shorthand_sets_the_row_height() {
    assert_cut(
        "<div id=m style=\"columns:2 / 40px;column-gap:0;width:100px\">\
         <div id=n style=\"height:80px\"><div id=i style=\"height:10px\"></div></div></div>",
        40.0,
        &[[0.0, 0.0, 50.0, 40.0], [50.0, 0.0, 50.0, 40.0]],
        &[[0.0, 0.0, 50.0, 10.0]],
    );
}

#[test]
fn a_spanner_that_ends_in_a_row_gap_uses_up_the_gap() {
    assert_cut(
        "<div id=m style=\"columns:2;column-gap:0;column-height:40px;row-gap:20px;width:100px\">\
         <div id=n style=\"column-span:all;height:50px\"></div>\
         <div id=i style=\"height:80px\"></div></div>",
        100.0,
        &[[0.0, 0.0, 100.0, 50.0]],
        &[[0.0, 60.0, 50.0, 40.0], [50.0, 60.0, 50.0, 40.0]],
    );
}
