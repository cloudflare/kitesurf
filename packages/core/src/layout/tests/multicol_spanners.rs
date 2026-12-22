// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Boxes that span all columns from inside other boxes, and lines kept together at a cut.

use crate::DomHandle;

type Rect = [f32; 4];

fn page(html: &str) -> DomHandle {
    let page = format!(
        "<!DOCTYPE html><style>body{{margin:0}}#m{{columns:2;column-gap:0;width:200px}}\
         s,b,u{{display:block}}s{{column-span:all;height:30px}}b{{height:20px}}</style>{html}"
    );
    let dom = DomHandle::new(&page, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn client_rects(dom: &DomHandle, selector: &str) -> Vec<Rect> {
    let ids = dom.query_selector_all(selector).expect("query parses");
    ids.iter()
        .flat_map(|&id| dom.test_client_rects(id as u32))
        .map(|r| [r.0, r.1, r.2, r.3])
        .collect()
}

/// Client rects of the wrapper `#w` and of the spanning boxes in it, for a set of columns.
fn assert_spanned(columns: &str, wrapper: &str, content: &str, height: f32, want: [&[Rect]; 2]) {
    let html = format!("<div id=m style='{columns}'><u id=w style='{wrapper}'>{content}</u></div>");
    let dom = page(&html);
    assert_eq!(client_rects(&dom, "#m")[0][3], height, "height: {html}");
    assert_eq!(client_rects(&dom, "#w"), want[0], "wrapper: {html}");
    assert_eq!(client_rects(&dom, "#w s"), want[1], "spanning: {html}");
}

#[test]
fn content_follows_a_spanning_box_that_overflows_its_parent() {
    let dom = page(
        "<div style='columns:4;column-gap:0;width:400px' id=c><u style='height:0'><b></b>\
         <b style='break-before:column;height:10px'></b>\
         <b style='break-before:column;height:10px'></b><s style='height:10px'></s></u>\
         <u id=t style='height:320px'></u></div>",
    );
    assert_eq!(client_rects(&dom, "#c")[0][3], 100.0);
    let columns = [0.0, 100.0, 200.0, 300.0].map(|x| [x, 20.0, 100.0, 80.0]);
    assert_eq!(client_rects(&dom, "#t"), columns);
}

/// Balanced columns, 400px wide, around columns that are filled one after the other.
fn nested_columns(before: u32, wrapper: &str, height: &str) -> String {
    format!(
        "<div id=k style='height:{before}px'></div>\
         <div style='columns:2;column-gap:0;width:400px'><u style='{wrapper}'>\
         <u style='columns:2;column-gap:0;column-fill:auto;{height}'>\
         <b style='height:40px'></b><b></b></u></u></div>"
    )
}

#[test]
fn uncut_columns_in_balanced_columns_keep_their_fill() {
    let in_order = [[0.0, 0.0, 100.0, 40.0], [0.0, 40.0, 100.0, 20.0]];
    for height in ["", "height:60px"] {
        let dom = page(&nested_columns(0, "overflow:hidden", height));
        assert_eq!(client_rects(&dom, "b"), in_order, "{height}");
    }
}

#[test]
fn nested_columns_stay_fresh_when_the_content_before_them_changes() {
    for wrapper in ["", "overflow:hidden"] {
        let dom = page(&nested_columns(10, wrapper, "height:60px"));
        let before = dom.query_selector("#k").expect("query parses") as u32;
        for height in [20, 30, 5] {
            dom.set_attribute(before, "style", &format!("height:{height}px"));
            dom.resolve_layout();
            let fresh = page(&nested_columns(height, wrapper, "height:60px"));
            for selector in ["b", "u"] {
                assert_eq!(
                    client_rects(&dom, selector),
                    client_rects(&fresh, selector),
                    "{wrapper} {height}"
                );
            }
        }
    }
}

/// Client rects of all boxes in three 50px columns, 60px high.
fn assert_columns(style: &str, content: &str, want: &[Rect]) {
    let html = format!(
        "<div style='columns:3;column-gap:0;width:150px;height:60px;{style}'>{content}</div>"
    );
    assert_eq!(client_rects(&page(&html), "b,u"), want, "{html}");
}

#[test]
fn a_margin_ends_with_its_column() {
    let auto = "column-fill:auto";
    let first = [0.0, 0.0, 50.0, 40.0];
    let next = [50.0, 0.0, 50.0, 20.0];
    for margin in [40, 90, 190] {
        let content = format!("<b style='height:40px;margin-bottom:{margin}px'></b><b></b>");
        assert_columns(auto, &content, &[first, next]);
    }
    let whole = [0.0, 0.0, 50.0, 60.0];
    let long = "<b style='height:40px;margin-bottom:40px'></b>";
    assert_columns(
        auto,
        &format!("<u>{long}<b></b></u>"),
        &[whole, next, first, next],
    );
    let border = format!("<u style='border-bottom:1px solid'>{long}</u>");
    assert_columns(auto, &border, &[whole, [50.0, 0.0, 50.0, 1.0], first]);
    let padding = "<b style='height:40px'></b><u style='padding-top:10px'>\
                   <b style='margin-top:50px'></b></u>";
    let last = [100.0, 0.0, 50.0, 20.0];
    let column = [50.0, 0.0, 50.0, 60.0];
    assert_columns(auto, padding, &[first, column, last, last]);
    // After a forced break the margin is kept.
    let forced = "<b style='height:40px;margin-bottom:10px;break-after:column'></b>\
                  <b style='margin-top:30px'></b>";
    assert_columns(auto, forced, &[first, [50.0, 30.0, 50.0, 20.0]]);
}

#[test]
fn a_float_keeps_its_margins_in_a_column() {
    let float = "float:left;width:10px;height:20px;contain:size";
    let dom = page(&format!(
        "<div id=m><u class=f style='{float};margin:40px 0'></u></div>\
         <div id=m style='width:50px'><u style='margin-bottom:-30px'></u>\
         <u class=f style='{float};margin:40px 0 70px'></u></div>"
    ));
    let rects = client_rects(&dom, "#m, .f");
    assert_eq!(rects[0][3], 100.0);
    assert_eq!(rects[1], [0.0, 40.0, 10.0, 20.0]);
    assert_eq!(rects[2][3], 100.0);
    assert_eq!(rects[3], [0.0, 110.0, 10.0, 20.0]);
    // The same in an ordinary block: a negative margin before it moves the float up.
    let dom = page(&format!(
        "<div style='overflow:hidden' id=c><u style='margin-bottom:-30px'></u>\
         <u class=f style='{float};margin:40px 0 70px'></u></div>"
    ));
    let rects = client_rects(&dom, "#c, .f");
    assert_eq!((rects[0][3], rects[1][1]), (100.0, 10.0));
}

#[test]
fn lines_from_right_to_left_stay_in_their_columns() {
    let dom = page(
        "<div style='position:absolute;left:100px;top:50px;columns:2;column-gap:10px;\
         inline-size:100px;line-height:20px;writing-mode:vertical-rl'><p style='margin:0'>\
         <i class=i></i><br><i class=i></i><br><i class=i></i><br><i class=i></i></p></div>\
         <style>.i{display:inline-block;width:20px;height:10px}</style>",
    );
    let rects = client_rects(&dom, ".i");
    let near = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() < 1.0 && (a[1] - b[1]).abs() < 1.0;
    let want = [[120.0, 50.0], [100.0, 50.0], [120.0, 105.0], [100.0, 105.0]];
    for (rect, want) in rects.iter().zip(want) {
        assert!(near([rect[0], rect[1]], want), "{rects:?}");
    }
}

#[test]
fn a_spanning_box_cuts_the_boxes_around_it() {
    let half = [[0.0, 0.0, 100.0, 10.0], [100.0, 0.0, 100.0, 10.0]];
    let rest = [[0.0, 40.0, 100.0, 10.0], [100.0, 40.0, 100.0, 10.0]];
    let both = [half[0], half[1], rest[0], rest[1]];
    let band = [[0.0, 10.0, 200.0, 30.0]];
    let around = "<b></b><s></s><b></b>";
    assert_spanned("", "", around, 50.0, [&both, &band]);
    assert_spanned("", "", "<u><b></b><s></s></u><b></b>", 50.0, [&both, &band]);
    let empty = [half[0], half[1], [0.0, 40.0, 100.0, 0.0]];
    assert_spanned("", "", "<b></b><s></s>", 40.0, [&empty, &band]);
    let first = [
        [0.0, 0.0, 100.0, 0.0],
        [0.0, 30.0, 100.0, 10.0],
        [100.0, 30.0, 100.0, 10.0],
    ];
    let top = [[0.0, 0.0, 200.0, 30.0]];
    assert_spanned("", "", "<s></s><b></b>", 40.0, [&first, &top]);
    // A percentage width is one of the whole row.
    let narrow = "<b></b><s style='width:50%'></s><b></b>";
    let part = [[0.0, 10.0, 100.0, 30.0]];
    assert_spanned("", "position:relative", narrow, 50.0, [&both, &part]);
}

#[test]
fn a_spanning_box_ignores_the_padding_around_it() {
    let edges = [[0.0, 0.0, 100.0, 4.0], [0.0, 40.0, 100.0, 4.0]];
    let content = "<s style='margin:3px 5px'></s>";
    let band = [[5.0, 7.0, 190.0, 30.0]];
    assert_spanned("", "padding:4px 6px", content, 44.0, [&edges, &band]);
}

#[test]
fn a_set_height_goes_on_behind_a_spanning_box() {
    let content = "<b></b><s></s><b></b>";
    let wrapper = [
        [0.0, 0.0, 100.0, 10.0],
        [100.0, 0.0, 100.0, 10.0],
        [0.0, 40.0, 100.0, 40.0],
        [100.0, 40.0, 100.0, 40.0],
    ];
    let band = [[0.0, 10.0, 200.0, 30.0]];
    assert_spanned("", "height:100px", content, 80.0, [&wrapper, &band]);
}

#[test]
fn content_before_a_spanning_box_is_balanced() {
    let wrapper = [
        [0.0, 0.0, 100.0, 10.0],
        [100.0, 0.0, 100.0, 10.0],
        [0.0, 40.0, 100.0, 20.0],
    ];
    let band = [[0.0, 10.0, 200.0, 30.0]];
    let columns = "height:100px;column-fill:auto";
    let content = "<b></b><s></s><b></b>";
    assert_spanned(columns, "", content, 100.0, [&wrapper, &band]);
}

#[test]
fn scroll_containers_and_edges_are_not_split() {
    let content = "<b></b><b></b><b></b>";
    let cases = [
        ("overflow:hidden", content, vec![60.0]),
        ("overflow-x:hidden", content, vec![60.0]),
        ("overflow:hidden;max-height:50px", content, vec![50.0]),
        ("overflow:clip", content, vec![30.0, 30.0]),
        ("display:flow-root", content, vec![30.0, 30.0]),
        ("padding-bottom:20px;height:0", "", vec![20.0]),
    ];
    for (style, content, want) in cases {
        let dom = page(&format!(
            "<div id=m><div id=w style='{style}'>{content}</div></div>"
        ));
        let rects = client_rects(&dom, "#w");
        let got: Vec<f32> = rects.iter().map(|rect| rect[3]).collect();
        assert_eq!(got, want, "{style}");
    }
}

/// Inside its own formatting context, and in one that holds fixed boxes, the box spans nothing.
#[test]
fn a_box_spans_only_the_columns_it_is_in_the_flow_of() {
    let whole = [[0.0, 0.0, 100.0, 70.0]];
    let band = [[0.0, 20.0, 100.0, 30.0]];
    let content = "<b></b><s></s><b></b>";
    assert_spanned("", "overflow:hidden", content, 70.0, [&whole, &band]);
    let dom = page(&format!(
        "<div id=m><u style='transform:rotate(0)'>{content}</u></div>"
    ));
    assert_eq!(client_rects(&dom, "s")[0][2], 100.0);
}

#[test]
fn a_spanning_box_counts_once_in_the_preferred_width() {
    let dom = page(
        "<div id=m style='columns:3;column-gap:16px;width:fit-content'>\
         <s><b style='width:100px'></b></s></div>\
         <div id=n style='columns:3;column-gap:16px;width:fit-content'>\
         <s><b style='width:20px'></b></s></div>",
    );
    assert_eq!(client_rects(&dom, "#m, #n")[0][2], 100.0);
    assert_eq!(client_rects(&dom, "#n")[0][2], 32.0);
}

/// The height of each piece of a paragraph, in 20px lines. All but the last fill their column.
fn lines(columns: &str, keep: &str, before: f32, count: usize) -> Vec<f32> {
    let line = "<i style='display:inline-block;width:100%;height:20px;vertical-align:top'></i>";
    let dom = page(&format!(
        "<div id=m style='{columns}'><div style='height:{before}px'></div>\
         <div id=p style='font-size:0;line-height:20px;{keep}'>{}</div></div>",
        line.repeat(count)
    ));
    let rects = client_rects(&dom, "#p");
    rects.iter().map(|rect| rect[3] / 20.0).collect()
}

#[test]
fn lines_stay_together_at_a_cut_where_they_can() {
    let filled = |height: u32| format!("height:{height}px;column-fill:auto");
    let keep = |orphans: u32, widows: u32| format!("orphans:{orphans};widows:{widows}");
    let cases = [
        (60, (2, 2), 0.0, 5, vec![3.0, 2.0]),
        (60, (3, 2), 0.0, 4, vec![3.0, 1.0]),
        (60, (1, 1), 0.0, 4, vec![3.0, 1.0]),
        // Two lines stay although only one is left behind them.
        (60, (2, 2), 20.0, 3, vec![2.0, 1.0]),
        (40, (2, 2), 0.0, 3, vec![2.0, 1.0]),
        (40, (3, 2), 0.0, 4, vec![2.0, 2.0]),
        (40, (2, 2), 0.0, 5, vec![2.0, 2.0, 1.0]),
    ];
    for (height, (orphans, widows), before, count, want) in cases {
        let got = lines(&filled(height), &keep(orphans, widows), before, count);
        assert_eq!(got, want, "{height}px, {orphans}/{widows}, {count} lines");
    }
    // Balanced columns grow instead of leaving too few lines behind.
    assert_eq!(lines("", &keep(2, 2), 0.0, 2), [2.0]);
    assert_eq!(lines("", &keep(3, 3), 0.0, 4), [3.0, 1.0]);
    assert_eq!(lines("", &keep(1, 3), 0.0, 4), [3.0, 3.0]);
}

/// Lines that do not fit in the rest of a column take a nested set of columns to the next one.
#[test]
fn nested_columns_start_where_their_first_lines_fit() {
    let nested = |keep: &str| {
        let html = format!(
            "<div id=m style='column-fill:auto;height:190px;width:100px;line-height:50px'>\
             <div style='height:100px'></div>\
             <div id=w style='columns:2;column-gap:0;column-fill:auto;{keep}'>\
             <s style='column-span:none;display:inline-block;height:50px;width:100%;\
             vertical-align:top'></s><br><s style='column-span:none;display:inline-block;\
             height:50px;width:100%;vertical-align:top'></s><br></div></div>"
        );
        client_rects(&page(&html), "#w")
    };
    assert_eq!(nested(""), [[50.0, 0.0, 50.0, 100.0]]);
    let split = [[0.0, 100.0, 50.0, 90.0]];
    assert_eq!(nested("orphans:1;widows:1"), split);
}
