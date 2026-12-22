// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Reported rectangles of plain inline boxes, inside list markers and their line breaks.

use crate::DomHandle;

const PAGE_CSS: &str = "body{margin:0;font:16px/22px monospace}";

fn rect(dom: &DomHandle, selector: &str) -> (f32, f32, f32, f32) {
    let id = dom.query_selector(selector).expect(selector);
    assert!(id > 0, "{selector} must match");
    dom.test_get_inline_aware_rect(id as u32)
}

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

/// The span's top from the content top of its div, and its height.
fn span_box(span_css: &str, content: &str) -> (f32, f32) {
    let html = format!(
        "<!DOCTYPE html><style>{PAGE_CSS}</style>\
         <div id=d style=\"height:60px;padding-top:20px\">\
         <span id=s style=\"{span_css}\">{content}</span></div>"
    );
    let dom = laid_out(&html);
    let (_, div_y, _, _) = rect(&dom, "#d");
    let (_, span_y, _, span_h) = rect(&dom, "#s");
    (span_y - (div_y + 20.0), span_h)
}

fn bold(child_css: &str) -> String {
    format!("abc<b style=\"font-weight:400;{child_css}\">x</b>def")
}

fn assert_box(got: (f32, f32), want: (f32, f32), case: &str) {
    let close = (got.0 - want.0).abs() < 0.02 && (got.1 - want.1).abs() < 0.02;
    assert!(close, "{case}: got {got:?}, want {want:?}");
}

#[test]
fn a_bordered_child_grows_the_span_rect() {
    let font = span_box("", &bold(""));
    for span_css in [
        "",
        "color:red",
        "text-decoration:underline",
        "border-radius:3px",
    ] {
        let got = span_box(span_css, &bold("border:5px solid"));
        assert_box(got, (font.0 - 5.0, font.1 + 10.0), span_css);
    }
}

#[test]
fn a_plain_child_passes_its_union_up() {
    let font = span_box("", &bold(""));
    let content = "abc<i style=\"font-style:normal\">y\
                   <b style=\"font-weight:400;border:5px solid\">x</b></i>def";
    assert_box(
        span_box("", content),
        (font.0 - 5.0, font.1 + 10.0),
        "nested",
    );
}

#[test]
fn a_padded_child_grows_the_span_rect() {
    let font = span_box("", &bold(""));
    let got = span_box("", &bold("padding:10px 0"));
    assert_box(got, (font.0 - 10.0, font.1 + 20.0), "padding");
}

#[test]
fn a_child_off_the_baseline_keeps_the_span_rect() {
    let font = span_box("", &bold(""));
    let got = span_box("", &bold("border:5px solid;vertical-align:top"));
    assert_box(got, font, "vertical-align:top");
}

#[test]
fn a_child_with_another_font_keeps_the_span_height() {
    let font = span_box("", &bold(""));
    let (_, height) = span_box("", &bold("font-size:40px"));
    assert!((height - font.1).abs() < 0.02, "font-size:40px: {height}");
    let (_, bordered) = span_box("", &bold("border:5px solid;font-size:40px"));
    assert!(
        (bordered - font.1).abs() < 0.02,
        "bordered 40px: {bordered}"
    );
}

#[test]
fn a_child_line_height_does_not_leave_out_its_border() {
    let font = span_box("", &bold(""));
    let (_, height) = span_box("", &bold("line-height:40px;border:5px solid"));
    assert!(
        (height - (font.1 + 10.0)).abs() < 0.02,
        "line-height:40px: {height}"
    );
}

#[test]
fn a_relative_child_moves_the_union() {
    let font = span_box("", &bold(""));
    let moved = span_box("", &bold("position:relative;top:6px"));
    assert_box(moved, (font.0, font.1 + 6.0), "relative");
    let bordered = span_box("", &bold("border:5px solid;position:relative;top:6px"));
    assert_box(bordered, (font.0, font.1 + 11.0), "bordered relative");
}

#[test]
fn a_painted_or_positioned_span_keeps_its_own_rect() {
    let font = span_box("", &bold(""));
    assert_box(
        span_box("padding:1px", &bold("")),
        (font.0 - 1.0, font.1 + 2.0),
        "padding",
    );
    for span_css in [
        "background:red",
        "position:relative",
        "opacity:.9",
        "outline:1px solid",
    ] {
        let got = span_box(span_css, &bold("border:5px solid"));
        assert_box(got, font, span_css);
    }
}

#[test]
fn an_inline_block_child_keeps_the_span_height() {
    let font = span_box("", &bold(""));
    let content = "abc<b style=\"display:inline-block;width:10px;height:40px\"></b>def";
    let (_, height) = span_box("", content);
    assert!(
        (height - font.1).abs() < 0.02,
        "inline-block child: {height}"
    );
}

/// The bordered span splits around the block, so its border sits on the first and the last line.
#[test]
fn a_split_inline_span_counts_its_bordered_child_on_every_line() {
    let page = |border: &str| {
        let html = format!(
            "<!DOCTYPE html><html><body><span id=outer>First line\
             <span id=inner style=\"border:{border} solid blue\">\
             <span id=block style=\"display:block\">Second line</span></span>\
             Third line, yes</span></body></html>"
        );
        laid_out(&html)
    };
    let control = page("0px");
    let (_, outer_y, _, outer_h) = rect(&control, "#outer");
    let dom = page("5px");
    let (_, y, _, h) = rect(&dom, "#outer");
    let want_y = outer_y - 5.0;
    let want_bottom = outer_y + outer_h + 5.0;
    assert!((y - want_y).abs() < 0.02, "top {y}, want {want_y}");
    assert!(
        (y + h - want_bottom).abs() < 0.02,
        "bottom {}, want {want_bottom}",
        y + h
    );
}

fn marker_page(list_style: &str, blocks: usize) -> DomHandle {
    let filler = "<i style=\"display:inline-block;width:12px;height:10px\"></i>".repeat(blocks);
    let html = format!(
        "<!DOCTYPE html><style>body{{margin:0;font:20px/20px Ahem}}div{{width:100px}}</style>\
         <div id=d>{filler}<span id=li style=\"display:inline list-item;{list_style}\">\
         <b id=c style=\"display:inline-block;width:12px;height:10px\"></b></span></div>"
    );
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(800, 600);
    super::form_control_baseline::deliver_ahem(&dom);
    dom.resolve_layout();
    dom
}

#[test]
fn an_inside_marker_stays_on_the_line_of_its_content() {
    for blocks in [4usize, 5, 6, 7] {
        let dom = marker_page("", blocks);
        let li = dom.query_selector("#li").expect("li") as u32;
        let rects = dom.test_client_rects(li);
        let content = rect(&dom, "#c");
        assert_eq!(
            rects.len(),
            1,
            "{blocks}: the item is on one line: {rects:?}"
        );
        let (_, y, _, h) = rects[0];
        let inside = content.1 >= y - 0.02 && content.1 + content.3 <= y + h + 0.02;
        assert!(
            inside,
            "{blocks}: content {content:?} off the item's line {rects:?}"
        );
    }
}

/// A 20px Ahem has a 16px ascent: the symbol box is 7px and the advance 26px.
#[test]
fn an_inside_symbol_marker_takes_its_advance_from_the_font_size() {
    let dom = marker_page("list-style-type:disc", 0);
    let (x, _, _, _) = rect(&dom, "#c");
    assert!(
        (x - 26.0).abs() < 0.02,
        "symbol marker advance {x}, want 26"
    );
}

#[test]
fn an_inside_decimal_marker_keeps_its_text_width() {
    let dom = marker_page("list-style-type:decimal", 0);
    let (x, _, _, _) = rect(&dom, "#c");
    assert!((x - 60.0).abs() < 0.02, "decimal marker width {x}, want 60");
}

/// A symbol marker draws its glyph from a fallback font, but its line box keeps the marker's
/// own font metrics, so the marker adds no height to the item.
#[test]
fn an_inside_symbol_marker_adds_no_line_height() {
    let height = |list_style: &str| {
        let html = format!(
            "<!DOCTYPE html><style>body{{margin:0}}</style>\
             <ul style=\"list-style:{list_style}\"><li id=li>Filler</li></ul>"
        );
        rect(&laid_out(&html), "#li").3
    };
    let circle = height("circle inside");
    let none = height("none");
    assert!(
        (circle - none).abs() < 0.02,
        "circle inside {circle}, none {none}"
    );
}

#[test]
fn a_wrapped_plain_inline_has_a_rect_on_every_line() {
    let dom = crate::DomHandle::new(
        "<!DOCTYPE html><style>body{margin:0}p{margin:0;width:60px;font:10px/20px Ahem}</style>\
         <p>XX <a id=a>XX <b id=b style=\"font-size:16px\">XX XX</b> XX XX</a></p>",
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    for selector in ["#a", "#b"] {
        let id = crate::test_support::query_selector_id(&dom, selector);
        let rects = dom.test_client_rects(id);
        let tops: Vec<f32> = rects.iter().map(|rect| rect.1).collect();
        assert!(tops.len() >= 2, "{selector}: {rects:?}");
        assert!(
            tops.windows(2).all(|pair| pair[1] > pair[0]),
            "{selector}: {rects:?}"
        );
        assert!(
            rects.iter().all(|rect| rect.3 < 30.0),
            "{selector}: {rects:?}"
        );
    }
}
