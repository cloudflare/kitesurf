// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Quirks Mode layout quirks: `<html>`/`<body>` height fill, auto-containing-block
//! percentage height, table color inheritance, and the blocks-ignore-line-height
//! strut quirk (list items excepted). Each case has a standards-mode control.

#![cfg(test)]

use crate::DomHandle;
use crate::test_support::query_selector_id;

fn document(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn rect(dom: &DomHandle, selector: &str) -> (f32, f32, f32, f32) {
    dom.test_get_inline_aware_rect(query_selector_id(dom, selector))
}

fn height(dom: &DomHandle, selector: &str) -> f32 {
    rect(dom, selector).3
}

fn computed(dom: &DomHandle, selector: &str, property: &str) -> String {
    let id = query_selector_id(dom, selector);
    dom.computed_style_value(id, property)
        .unwrap_or_else(|| panic!("{property} has no computed value for {selector}"))
}

fn assert_close(got: (f32, f32, f32, f32), want: (f32, f32, f32, f32), what: &str) {
    let close = |a: f32, b: f32| (a - b).abs() <= 0.5;
    assert!(
        close(got.0, want.0)
            && close(got.1, want.1)
            && close(got.2, want.2)
            && close(got.3, want.3),
        "{what}: got {got:?}, want {want:?}"
    );
}

// ---- html and body fill the viewport ------------------------------------

#[test]
fn quirks_html_and_body_fill_the_viewport() {
    let dom = document(
        r#"<style>html, body { margin: 0 }</style>
        <body><div style="height: 100px"></div></body>"#,
    );

    assert_close(
        rect(&dom, "html"),
        (0.0, 0.0, 800.0, 600.0),
        "html fills the viewport",
    );
    assert_close(
        rect(&dom, "body"),
        (0.0, 0.0, 800.0, 600.0),
        "body fills html",
    );
}

/// The fill subtracts the element's own margins, borders, and padding from the initial
/// containing block, and the border box never grows past it.
#[test]
fn quirks_html_fill_subtracts_its_own_margins_and_border() {
    let dom = document(
        r#"<style>
          html { margin: 10px 11px 12px 14px; border: 5px solid }
          body { margin: 0 }
        </style>
        <body></body>"#,
    );

    // Border box = viewport minus html's margins. `margin: 10px 11px 12px 14px`
    // is top/right/bottom/left, so the left edge is the 14px left margin.
    assert_close(
        rect(&dom, "html"),
        (14.0, 10.0, 800.0 - 25.0, 600.0 - 22.0),
        "html border box",
    );
    // Body fills html's content box (margin, border and padding removed).
    assert_close(
        rect(&dom, "body"),
        (
            14.0 + 5.0,
            10.0 + 5.0,
            800.0 - 25.0 - 10.0,
            600.0 - 22.0 - 10.0,
        ),
        "body fills html's content box",
    );
}

/// `body-fills-html-quirk-ref2.html`: body border box = html content box minus body margins.
#[test]
fn quirks_body_fill_subtracts_its_own_margins_and_border() {
    let dom = document(
        r#"<style>
          html { width: 200px; height: 200px; margin: 0 }
          body { margin: 10px 11px 12px 14px; border: 5px solid }
        </style>
        <body></body>"#,
    );

    assert_close(
        rect(&dom, "body"),
        (14.0, 10.0, 200.0 - 25.0, 200.0 - 22.0),
        "body border box",
    );
}

/// `body-fills-html-quirk-{float,inline,positioned}.html`: a floated, inline-block or
/// out-of-flow body keeps its content height.
/// A body with only inline content fills the content box of `<html>`, not the viewport.
#[test]
fn quirks_body_with_inline_content_fills_the_html_content_box() {
    let cases = [
        (
            "border: 3px solid; margin: 10px 11px 12px 14px",
            (14.0, 10.0, 775.0, 578.0),
            (17.0, 13.0, 769.0, 572.0),
        ),
        (
            "padding: 20px",
            (0.0, 0.0, 800.0, 600.0),
            (20.0, 20.0, 760.0, 560.0),
        ),
        (
            "padding: 20px; border: 5px solid; margin: 10px 0",
            (0.0, 10.0, 800.0, 580.0),
            (25.0, 35.0, 750.0, 530.0),
        ),
    ];
    for (style, html, body) in cases {
        let dom = document(&format!(
            "<style>html {{ {style} }} body {{ margin: 0 }}
            span {{ display: inline-block; width: 100px; height: 100px }}</style>
            <body><span></span></body>"
        ));
        assert_close(rect(&dom, "html"), html, style);
        assert_close(rect(&dom, "body"), body, style);
    }
}

#[test]
fn quirks_float_inline_block_and_abspos_body_do_not_fill_html() {
    for style in ["float: left", "display: inline-block", "position: absolute"] {
        let dom = document(&format!(
            r#"<style>html, body {{ margin: 0 }} body {{ {style} }}</style>
            <body><div style="width: 100px; height: 100px"></div></body>"#
        ));
        assert_eq!(
            height(&dom, "body"),
            100.0,
            "body {{ {style} }} must keep its content height"
        );
    }
}

/// The quirks "blocks ignore line-height" quirk: a line whose only content is an
/// inline-block does not get the block container's strut, so the floated body is
/// exactly as tall as the box (the `body-fills-html-quirk-{float,inline,positioned}`
/// reftests).
#[test]
fn quirks_inline_block_line_has_no_strut() {
    let dom = document(
        r#"<style>html, body { margin: 0 }</style>
        <body style="float: left"><span style="display: inline-block; width: 100px; height: 100px"></span></body>"#,
    );

    assert_eq!(
        height(&dom, "body"),
        100.0,
        "quirks inline-block line has no strut"
    );
}

/// Quirks Mode Standard § 3.4: limited-quirks mode also ignores the block's line-height
/// strut, so the HTML 4.01 Transitional doctype (limited quirks) sizes the floated body
/// to the inline-block alone.
#[test]
fn limited_quirks_inline_block_line_has_no_strut() {
    let dom = document(
        r#"<!DOCTYPE HTML PUBLIC "-//W3C//DTD HTML 4.01 Transitional//EN" "http://www.w3.org/TR/html4/loose.dtd">
        <style>html, body { margin: 0 }</style>
        <body style="float: left"><span style="display: inline-block; width: 100px; height: 100px"></span></body>"#,
    );

    assert_eq!(
        height(&dom, "body"),
        100.0,
        "limited-quirks inline-block line has no strut"
    );
}

/// Negative control: in standards mode the strut's descent still sits below the
/// inline-block, so the same body is taller than the box.
#[test]
fn standards_inline_block_line_keeps_the_strut() {
    let dom = document(
        r#"<!DOCTYPE html><style>html, body { margin: 0 }</style>
        <body style="float: left"><span style="display: inline-block; width: 100px; height: 100px"></span></body>"#,
    );

    assert!(
        height(&dom, "body") > 100.5,
        "standards inline-block line keeps the strut: got {}",
        height(&dom, "body")
    );
}

/// Negative control: visible text still gets the font's line metrics in quirks mode;
/// only strut-less lines lose height.
#[test]
fn quirks_visible_text_keeps_normal_line_metrics() {
    let dom = document(
        r#"<style>html, body { margin: 0 } #line { font-size: 16px }</style>
        <body><div id="line">x</div></body>"#,
    );

    assert!(
        height(&dom, "#line") >= 16.0,
        "quirks visible text keeps its line metrics: got {}",
        height(&dom, "#line")
    );
}

/// `line-height-preserved-segment-break.html`: a line box holding only a preserved segment
/// break is not empty (CSS Quirks Mode § 3.3), so it keeps the metrics of the span that
/// holds the break.
#[test]
fn quirks_preserved_segment_break_keeps_its_line_height() {
    let dom = document(
        r#"<style>
          html, body { margin: 0 }
          #container { width: 100px; white-space: pre-line }
          .inline-box { line-height: 100px }
        </style>
        <body><div id="container"><span class="inline-box">&#10;</span></div></body>"#,
    );

    assert_eq!(
        height(&dom, "#container"),
        100.0,
        "the preserved segment break keeps its span's line-height"
    );
}

/// In quirks mode, a `<br>` that is the sole content on its line keeps its span's line-height
/// (matching Chrome/Blink: `<div><span style="line-height:100px"><br></span></div>` is 100px).
#[test]
fn quirks_forced_break_keeps_line_height_when_alone() {
    let dom = document(
        r#"<style>
          html, body { margin: 0 }
          #container { width: 100px }
          .inline-box { line-height: 100px }
        </style>
        <body><div id="container"><span class="inline-box"><br></span></div></body>"#,
    );

    assert_eq!(
        height(&dom, "#container"),
        100.0,
        "a `<br>`-only line box keeps its span's line-height"
    );
}

/// `line-height-in-list-item.html`: list items force strict line height
/// (<https://github.com/whatwg/quirks/issues/38>), so their line boxes keep the strut even
/// when they hold only a forced break or an inline box.
#[test]
fn quirks_list_item_keeps_the_strut() {
    let dom = document(
        r#"<style>html, body { margin: 0 }</style>
        <div style="width: 100px; height: 100px">
          <li id="item" style="line-height: 50px"><br><div style="display: inline-block; width: 1px; height: 1px"></div></li>
        </div>"#,
    );

    assert_eq!(
        height(&dom, "#item"),
        100.0,
        "two 50px line boxes in the list item"
    );
}

/// Negative control: the same content in a plain block keeps the `<br>`-only line height (50px)
/// while the inline-block line stays strut-free (1px), matching Chrome/Blink (51px).
#[test]
fn quirks_plain_block_does_not_keep_the_strut() {
    let dom = document(
        r#"<style>html, body { margin: 0 }</style>
        <div style="width: 100px; height: 100px">
          <div id="item" style="line-height: 50px"><br><div style="display: inline-block; width: 1px; height: 1px"></div></div>
        </div>"#,
    );

    assert_eq!(
        height(&dom, "#item"),
        51.0,
        "50px `<br>`-only line plus 1px strut-free inline-block line"
    );
}

/// `line-height-trailing-collapsable-whitespace.html`: the collapsable whitespace before the
/// `<br>` and the forced break itself add no strut, so the 50px inline-block line and the
/// 50px block below make a 100px square.
#[test]
fn quirks_trailing_collapsable_whitespace_adds_no_strut() {
    let dom = document(
        r#"<style>html, body { margin: 0 }</style>
        <div id="box" style="font-size: 100px">
          <div style="display: inline-block; width: 100px; height: 50px"></div>
          <br>
          <div style="width: 100px; height: 50px"></div>
        </div>"#,
    );

    assert_eq!(
        height(&dom, "#box"),
        100.0,
        "the 50px line takes no 100px strut"
    );
}

/// Negative control: the same markup in standards mode stays content-sized.
#[test]
fn standards_html_and_body_stay_content_sized() {
    let dom = document(
        r#"<!DOCTYPE html><style>html, body { margin: 0 }</style>
        <body><div style="height: 100px"></div></body>"#,
    );

    assert_eq!(height(&dom, "html"), 100.0, "standards html does not fill");
    assert_eq!(height(&dom, "body"), 100.0, "standards body does not fill");
}

/// Negative control: standards mode also leaves the out-of-flow cases content-sized.
#[test]
fn standards_float_and_abspos_body_stay_content_sized() {
    for style in ["float: left", "display: inline-block", "position: absolute"] {
        let dom = document(&format!(
            r#"<!DOCTYPE html><style>html, body {{ margin: 0 }} body {{ {style} }}</style>
            <body><div style="width: 100px; height: 100px"></div></body>"#
        ));
        assert_eq!(height(&dom, "body"), 100.0, "standards body {{ {style} }}");
    }
}

// ---- percentage height calculation quirk --------------------------------

#[test]
fn quirks_percentage_height_resolves_against_the_viewport() {
    let dom = document(
        r#"<style>html, body { margin: 0 } #test { height: 50% }</style>
        <body><div><div id="test"></div></div></body>"#,
    );

    assert_eq!(height(&dom, "#test"), 300.0, "50% of the 600px viewport");
}

#[test]
fn quirks_percentage_height_uses_the_nearest_definite_ancestor() {
    let dom = document(
        r#"<style>
          html, body { margin: 0 }
          #outer { height: 400px }
          #test { height: 50% }
        </style>
        <body><div id="outer"><div><div id="test"></div></div></div></body>"#,
    );

    assert_eq!(height(&dom, "#test"), 200.0, "50% of the 400px ancestor");
}

#[test]
fn quirks_percentage_height_basis_does_not_resolve_relative_insets() {
    let dom = document(
        r#"<style>html, body { margin: 0 }
          #auto, #definite { width: 100px }
          #definite { height: 100px }
          .relative { position: relative; top: -50%; height: 20px }
        </style>
        <div id="auto"><div id="auto-child" class="relative"></div></div>
        <div id="definite"><div id="definite-child" class="relative"></div></div>"#,
    );

    assert_eq!(rect(&dom, "#auto-child").1 - rect(&dom, "#auto").1, 0.0);
    assert_eq!(
        rect(&dom, "#definite-child").1 - rect(&dom, "#definite").1,
        -50.0
    );
}

/// Negative control: standards mode treats the same percentage as `auto`.
#[test]
fn standards_percentage_height_stays_auto() {
    let dom = document(
        r#"<!DOCTYPE html><style>html, body { margin: 0 } #test { height: 50% }</style>
        <body><div><div id="test"></div></div></body>"#,
    );

    assert_eq!(
        height(&dom, "#test"),
        0.0,
        "auto height stays content-sized"
    );
}

/// The quirk does not traverse through a flex container: a percentage height inside one
/// resolves against the flex item, not the definite block ancestor above it.
#[test]
fn quirks_percentage_height_does_not_traverse_a_flex_container() {
    let dom = document(
        r#"<style>
          html, body { margin: 0 }
          #outer { height: 400px }
          #flex { display: flex }
          #test { height: 50% }
        </style>
        <body><div id="outer"><div id="flex"><div id="test"></div></div></div></body>"#,
    );

    assert_ne!(
        height(&dom, "#test"),
        200.0,
        "the 400px ancestor is not the percentage basis through a flex container"
    );
}

// ---- tables inherit color from body -------------------------------------

#[test]
fn quirks_table_color_comes_from_body() {
    let dom = document(
        r#"<style>
          body { color: rgb(0, 128, 0) }
          div { color: rgb(255, 0, 0) }
        </style>
        <body><div><table id="table"><tr><td>x</td></tr></table></div></body>"#,
    );

    assert_eq!(computed(&dom, "#table", "color"), "rgb(0, 128, 0)");
}

#[test]
fn standards_table_color_inherits_from_its_parent() {
    let dom = document(
        r#"<!DOCTYPE html><style>
          body { color: rgb(0, 128, 0) }
          div { color: rgb(255, 0, 0) }
        </style>
        <body><div><table id="table"><tr><td>x</td></tr></table></div></body>"#,
    );

    assert_eq!(computed(&dom, "#table", "color"), "rgb(255, 0, 0)");
}

// ---- quirks layout fixes ------------------------------------------------

#[test]
fn quirks_html_grows_with_tall_content() {
    let dom = document(
        r#"<!-- quirks mode --><style>body{margin:0}</style><div style="height:2000px"></div>"#,
    );
    assert_close(rect(&dom, "html"), (0.0, 0.0, 800.0, 2000.0), "html height");
    assert_close(rect(&dom, "body"), (0.0, 0.0, 800.0, 2000.0), "body height");
    assert_close(rect(&dom, "div"), (0.0, 0.0, 800.0, 2000.0), "div height");
}

#[test]
fn quirks_percentage_height_passes_through_inline_formatting() {
    let dom = document(
        r#"<!-- quirks mode --><style>body{margin:0} .pct{height:75%;min-height:10px;width:50px;display:inline-block}</style><div id=a style="height:40px"><div id=b><div id=p class=pct></div></div></div><div id=c><div id=d><div id=q class=pct></div></div></div>"#,
    );
    assert_close(rect(&dom, "#a"), (0.0, 0.0, 800.0, 40.0), "a height");
    assert_close(rect(&dom, "#b"), (0.0, 0.0, 800.0, 30.0), "b height");
    assert_close(rect(&dom, "#p"), (0.0, 0.0, 50.0, 30.0), "p height");
    assert_close(rect(&dom, "#c"), (0.0, 40.0, 800.0, 450.0), "c height");
    assert_close(rect(&dom, "#d"), (0.0, 40.0, 800.0, 450.0), "d height");
    assert_close(rect(&dom, "#q"), (0.0, 40.0, 50.0, 450.0), "q height");
}

#[test]
fn quirks_inline_block_line_uses_its_margin_box() {
    let dom = document(
        r#"<!-- quirks mode --><style>body{margin:0;font:20px/20px monospace} .ib{display:inline-block;width:10px;height:20px}</style><div id=c1><span id=s1 class=ib style="margin-top:-100px"></span></div><div id=c2><span id=s2 class=ib style="margin-top:-5px"></span></div><div id=c3><span id=s3 class=ib style="margin-top:10px"></span></div><div id=c4><span id=s4 class=ib style="margin-bottom:-5px"></span></div>"#,
    );
    assert_close(rect(&dom, "#c1"), (0.0, 0.0, 800.0, 0.0), "c1 height");
    assert_close(rect(&dom, "#s1"), (0.0, -100.0, 10.0, 20.0), "s1 box");
    assert_close(rect(&dom, "#c2"), (0.0, 0.0, 800.0, 15.0), "c2 height");
    assert_close(rect(&dom, "#s2"), (0.0, -5.0, 10.0, 20.0), "s2 box");
    assert_close(rect(&dom, "#c3"), (0.0, 15.0, 800.0, 30.0), "c3 height");
    assert_close(rect(&dom, "#s3"), (0.0, 25.0, 10.0, 20.0), "s3 box");
    assert_close(rect(&dom, "#c4"), (0.0, 45.0, 800.0, 15.0), "c4 height");
    assert_close(rect(&dom, "#s4"), (0.0, 45.0, 10.0, 20.0), "s4 box");
}

#[test]
fn quirks_list_item_keeps_its_line_strut() {
    let dom = document(
        r#"<!-- quirks mode --><style>body{margin:0;font:20px/50px monospace} #li{display:list-item;list-style:none} #s{display:inline-block;width:1px;height:1px}</style><li id=li><br><span id=s></span></li>"#,
    );
    assert_close(rect(&dom, "#li"), (0.0, 0.0, 800.0, 100.0), "li height");
    assert_close(rect(&dom, "#s"), (0.0, 81.0, 1.0, 1.0), "s box");
}

#[test]
fn quirks_reversed_list_skips_a_nested_list_reset() {
    let html = r#"<!doctype html><style>:root{font:10px/1 monospace} ol{list-style:none} ol::before,li::before{content:counters(list-item,".") "|"}</style><ol reversed><ol reversed><li style="counter-increment:list-item 3"></li><li style="counter-increment:list-item 1"></li><li style="counter-increment:list-item 8"></li></ol><li style="counter-increment:list-item 3"></li><li style="counter-increment:list-item 1"></li><li style="counter-increment:list-item 8"></li></ol>"#;
    let reference = html.replacen("<ol reversed>", r#"<ol start="-19">"#, 1);
    let reversed = document(html);
    let expected = document(&reference);
    let items = reversed.query_selector_all("li").expect("list items");
    let expected_items = expected.query_selector_all("li").expect("list items");
    assert_eq!(items.len(), expected_items.len(), "same list items");
    for (item, expected_item) in items.iter().zip(expected_items.iter()) {
        let got = reversed.test_bounding_rect(*item as u32);
        let want = expected.test_bounding_rect(*expected_item as u32);
        assert_close(got, want, "list item rect");
    }
}

#[test]
fn empty_inline_in_a_nonempty_line_keeps_its_edges() {
    let dom = document(
        r#"<!doctype html><style>body{margin:0;font:10px/1 monospace}</style><div id=d style="margin-left:40px">AB<span id=s></span><span id=q>x</span></div><div id=e style="margin-left:40px"><span id=t></span></div>"#,
    );
    let s = rect(&dom, "#s");
    let q = rect(&dom, "#q");
    assert!(s.2.abs() <= 0.5, "s width: got {}", s.2);
    let close = |a: f32, b: f32| (a - b).abs() <= 0.5;
    assert!(
        close(s.0, q.0) && close(s.1, q.1) && close(s.3, q.3),
        "s box {s:?} must match q box {q:?} in x, y and height"
    );
    assert_close(rect(&dom, "#t"), (40.0, 10.0, 0.0, 0.0), "t box");
}

// ---- default margins at the edge of a quirks container -------------------

const QUIRKS_PAGE_START: &str = "<html><style>p,ul{line-height:20px;font-size:16px}td{padding:0}table{border-spacing:0}</style>";

fn quirks_page(body_css: &str, html: &str) -> DomHandle {
    document(&format!(
        "{QUIRKS_PAGE_START}<style>body{{{body_css}}}</style>{html}"
    ))
}

fn assert_y(body_css: &str, html: &str, selector: &str, want: f32) {
    let dom = quirks_page(body_css, html);
    let got = rect(&dom, selector).1;
    assert!((got - want).abs() <= 0.5, "{html}: y={got}, want {want}");
}

#[test]
fn quirks_default_start_margins_are_dropped_at_the_body_edge() {
    assert_y("margin:0", "<p id=x>x</p>", "#x", 0.0);
    assert_y("margin:8px", "<p id=x>", "#x", 8.0);
    assert_y(
        "margin:0",
        r#"<p id=x style="margin-top:16px">"#,
        "#x",
        16.0,
    );
    assert_y(
        "margin:0",
        "<style>p{margin-top:16px}</style><p id=x>",
        "#x",
        16.0,
    );
    assert_y("margin:0", "<div><p id=x>", "#x", 0.0);
    assert_y(
        "margin:8px",
        r#"<div style="margin-top:5px"><p id=x>"#,
        "#x",
        8.0,
    );
    assert_y(
        "margin:8px",
        r#"<div style="margin-top:30px"><p id=x>"#,
        "#x",
        30.0,
    );
    assert_y("margin:0", "<p></p><p id=x>", "#x", 0.0);
    assert_y(
        "margin:8px",
        r#"<div style="overflow:hidden"><p id=x>"#,
        "#x",
        24.0,
    );
    assert_y(
        "margin:8px",
        r#"<div style="display:flex"><p id=x>"#,
        "#x",
        24.0,
    );
    assert_y("margin:0;overflow:hidden", "<p id=x>", "#x", 0.0);
    assert_y("margin:0", "<p id=x>a</p><p id=y>b</p>", "#y", 36.0);
}

#[test]
fn standards_default_start_margins_are_kept_at_the_body_edge() {
    let dom = document(
        r#"<!DOCTYPE html><html><style>p,ul{line-height:20px;font-size:16px}td{padding:0}table{border-spacing:0}</style><style>body{margin:0}</style><p id=x>x</p>"#,
    );
    assert_close(rect(&dom, "#x"), (0.0, 16.0, 800.0, 20.0), "x box");
}

fn assert_cell_height(cell: &str, want: f32) {
    let dom = quirks_page("margin:0", &format!("<table><tr>{cell}</tr></table>"));
    let got = height(&dom, "#t");
    assert!(
        (got - want).abs() <= 0.5,
        "{cell}: height={got}, want {want}"
    );
}

#[test]
fn quirks_default_end_margins_are_dropped_at_the_cell_edge() {
    assert_cell_height("<td id=t><p>x</p></td>", 20.0);
    assert_cell_height(r#"<td id=t><p style="margin:16px 0">x</p></td>"#, 52.0);
    assert_cell_height("<td id=t><div><p>x</p></div></td>", 20.0);
    assert_cell_height("<td id=t><ul><li>x</ul></td>", 36.0);
    assert_cell_height("<td id=t><p></p><p>x</p></td>", 20.0);
}

#[test]
fn a_pseudo_list_item_gets_a_marker() {
    let dom = document(
        r#"<!DOCTYPE html><style>li::before,li::after{display:list-item;content:"x"}</style><ol><li id=l>Foo</ol>"#,
    );
    let doc = dom.doc_for_test().borrow();
    let boxes = doc.layout.boxes();
    let root = boxes.root().expect("root box");
    let mut stack = vec![root];
    let mut markers = 0;
    while let Some(id) = stack.pop() {
        if boxes.get(id).is_some_and(|node| node.is_outside_marker()) {
            markers += 1;
        }
        stack.extend(boxes.children(id));
    }
    assert_eq!(markers, 3, "marker boxes: {markers}");
}
