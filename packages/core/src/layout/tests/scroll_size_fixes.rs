// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Margin collapse through zero used height, scrollable overflow end padding,
//! containment scroll ranges, and perspective projection.

#![cfg(test)]

use crate::DomHandle;

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn rect(dom: &DomHandle, selector: &str) -> [f64; 4] {
    let id = dom
        .query_selector(selector)
        .unwrap_or_else(|_| panic!("{selector} must match"));
    let (x, y, width, height) = dom.test_get_inline_aware_rect(id as u32);
    [
        f64::from(x),
        f64::from(y),
        f64::from(width),
        f64::from(height),
    ]
}

fn scroll_info(dom: &DomHandle, selector: &str) -> crate::layout::scroll::ScrollInfo {
    let id = dom
        .query_selector(selector)
        .unwrap_or_else(|_| panic!("{selector} must match")) as u32;
    dom.read_scroll_info(id)
        .unwrap_or_else(|| panic!("{selector} has scroll info"))
}

fn scroll_size(dom: &DomHandle, selector: &str) -> (f64, f64) {
    let info = scroll_info(dom, selector);
    (
        info.client_width + info.scroll_width,
        info.client_height + info.scroll_height,
    )
}

fn assert_close(got: f64, want: f64, label: &str) {
    assert!((got - want).abs() < 0.01, "{label}: got {got}, want {want}");
}

fn collapse_case(test_style: &str, parent_height: Option<&str>) -> (f64, f64) {
    let parent_style = parent_height
        .map(|height| format!("height:{height};"))
        .unwrap_or_default();
    let html = format!(
        "<!doctype html><style>body{{margin:0}}.before,.after{{overflow:hidden;height:20px}}\
         .wrapper{{border:1px solid}}.test{{margin:50px}}</style>\
         <div id=w class=wrapper style='{parent_style}'>\
         <div id=before class=before></div>\
         <div id=test class=test style='{test_style}'></div>\
         <div id=after class=after></div></div>"
    );
    let dom = laid_out(&html);
    let before = rect(&dom, "#before");
    let test = rect(&dom, "#test");
    let after = rect(&dom, "#after");
    (after[1] - (before[1] + before[3]) - test[3], test[3])
}

#[test]
fn zero_used_height_collapses_through_regardless_of_height_keyword() {
    let cases = [
        ("height:0% parent auto", "height:0%", None, 50.0, 0.0),
        (
            "height:0% parent 100px",
            "height:0%",
            Some("100px"),
            50.0,
            0.0,
        ),
        ("height:1% parent auto", "height:1%", None, 50.0, 0.0),
        (
            "height:1% parent 100px",
            "height:1%",
            Some("100px"),
            100.0,
            1.0,
        ),
        (
            "height:calc(0px + 0%)",
            "height:calc(0px + 0%)",
            None,
            50.0,
            0.0,
        ),
        (
            "min-height:0% height:auto",
            "min-height:0%",
            None,
            50.0,
            0.0,
        ),
        (
            "height:1px max-height:0px",
            "height:1px;max-height:0px",
            None,
            50.0,
            0.0,
        ),
        (
            "height:stretch parent auto",
            "height:stretch",
            None,
            50.0,
            0.0,
        ),
        ("height:1px", "height:1px", None, 100.0, 1.0),
        (
            "height:0px border-bottom:1px solid",
            "height:0px;border-bottom:1px solid",
            None,
            100.0,
            1.0,
        ),
    ];
    for (label, test_style, parent, expected_gap, expected_height) in cases {
        let (gap, height) = collapse_case(test_style, parent);
        assert_close(gap, expected_gap, label);
        assert_close(height, expected_height, label);
    }
}

fn scroller_extent(container_css: &str, child_style: &str) -> f64 {
    let html = format!(
        "<!doctype html><style>body{{margin:0}}#c{{{container_css}}}\
         .k{{width:250px;height:20px}}</style>\
         <div id=c><div class=k style='{child_style}'></div></div>"
    );
    let dom = laid_out(&html);
    scroll_size(&dom, "#c").0
}

#[test]
fn relative_offset_does_not_duplicate_scroller_end_padding() {
    let scroller = "overflow:auto;width:200px;height:50px;padding-right:40px";
    for (label, child_style, expected) in [
        ("no relative offset", "", 290.0),
        ("relative left 100px", "position:relative;left:100px", 350.0),
        ("width 100px", "width:100px", 240.0),
        (
            "width 100px left 300px",
            "width:100px;position:relative;left:300px",
            400.0,
        ),
        ("left -100px", "position:relative;left:-100px", 290.0),
    ] {
        assert_close(scroller_extent(scroller, child_style), expected, label);
    }

    let visible = "overflow:visible;width:200px;padding-right:40px";
    for (label, child_style, expected) in [
        ("visible no relative offset", "", 250.0),
        (
            "visible relative left 100px",
            "position:relative;left:100px",
            350.0,
        ),
    ] {
        assert_close(scroller_extent(visible, child_style), expected, label);
    }

    let rtl = "direction:rtl;overflow:auto;width:200px;height:50px;padding-left:40px";
    for (label, child_style, expected) in [
        ("rtl no relative offset", "", 290.0),
        (
            "rtl relative left -100px",
            "position:relative;left:-100px",
            350.0,
        ),
        (
            "rtl relative left 100px",
            "position:relative;left:100px",
            290.0,
        ),
    ] {
        assert_close(scroller_extent(rtl, child_style), expected, label);
    }

    let minimal = "<!doctype html><style>body{margin:0}</style>\
        <div id=c style=\"overflow:auto;width:500px;height:50px\">\
        <div style=\"padding-right:90%\">\
        <div style=\"position:relative;left:900%;width:50px;height:50px\"></div>\
        </div></div>";
    let dom = laid_out(minimal);
    let (width, height) = scroll_size(&dom, "#c");
    assert_close(width, 500.0, "minimal scroll width");
    assert_close(height, 50.0, "minimal scroll height");
}

fn containment_case(contain: &str, child: &str) -> (f64, f64, f64, f64, f64) {
    let html = format!(
        "<!doctype html><style>body{{margin:0}}\
         #c{{width:100px;height:100px;overflow:auto;{contain}}}</style>\
         <div id=c>{child}</div>"
    );
    let dom = laid_out(&html);
    let info = scroll_info(&dom, "#c");
    let id = dom.query_selector("#c").expect("#c must match") as u32;
    let offset = dom
        .write_scroll_offset(id, 0.0, 100.0)
        .expect("#c accepts a scroll offset");
    (
        info.client_width,
        info.client_height,
        info.scroll_width,
        info.scroll_height,
        offset.y,
    )
}

#[test]
fn paint_containment_keeps_the_scroll_range_of_its_own_content() {
    let absolute = "<div id=k style=\"position:absolute;height:500%;width:100%\"></div>";
    for (label, contain) in [
        ("contain:paint", "contain:paint"),
        ("contain:layout", "contain:layout"),
        ("contain:content", "contain:content"),
        ("contain:strict", "contain:strict"),
        ("contain:paint relative", "contain:paint;position:relative"),
    ] {
        let (client_w, client_h, scroll_w, scroll_h, top) = containment_case(contain, absolute);
        assert_close(client_w, 100.0, label);
        assert_close(client_h, 100.0, label);
        assert_close(scroll_w, 0.0, label);
        assert_close(client_h + scroll_h, 500.0, label);
        assert_close(top, 100.0, label);
        if label == "contain:paint" {
            assert_close(scroll_h, 400.0, label);
        }
    }

    let in_flow = "<div style=\"height:500px\"></div>";
    let (client_w, client_h, scroll_w, scroll_h, top) = containment_case("contain:paint", in_flow);
    assert_close(client_w, 100.0, "contain:paint in-flow");
    assert_close(client_h, 100.0, "contain:paint in-flow");
    assert_close(scroll_w, 0.0, "contain:paint in-flow");
    assert_close(client_h + scroll_h, 500.0, "contain:paint in-flow");
    assert_close(top, 100.0, "contain:paint in-flow");

    let (_, client_h, scroll_w, scroll_h, top) = containment_case("contain:size", absolute);
    assert_close(scroll_w, 0.0, "contain:size");
    assert_close(client_h + scroll_h, 100.0, "contain:size");
    assert_close(top, 0.0, "contain:size");

    for (label, contained) in [
        ("contain:layout ancestor", "contain:layout"),
        ("contain:paint ancestor", "contain:paint;overflow:visible"),
    ] {
        let html = format!(
            "<!doctype html><style>body{{margin:0}}\
             #parent{{overflow:auto;width:100px;height:100px}}</style>\
             <div id=parent><div style='{contained};width:50px;height:50px'>\
             <div style='height:300px'></div></div></div>"
        );
        let dom = laid_out(&html);
        let (_, height) = scroll_size(&dom, "#parent");
        assert_close(height, 100.0, label);
    }
}

fn transformed_rect(style: &str) -> [f64; 4] {
    let html = format!(
        "<!doctype html><style>body{{margin:0}}\
         div{{position:absolute;top:0;left:0;width:100px;height:100px}}</style>\
         <div id=a style='{style}'></div>"
    );
    let dom = laid_out(&html);
    rect(&dom, "#a")
}

#[test]
fn perspective_projects_into_the_affine_transform() {
    for (label, style, expected) in [
        (
            "perspective(3px) translateZ(1px)",
            "transform:perspective(3px) translateZ(1px)",
            [-25.0, -25.0, 150.0, 150.0],
        ),
        (
            "perspective(10px) translateZ(5px)",
            "transform:perspective(10px) translateZ(5px)",
            [-50.0, -50.0, 200.0, 200.0],
        ),
        (
            "perspective(3px) translateZ(-1px)",
            "transform:perspective(3px) translateZ(-1px)",
            [12.5, 12.5, 75.0, 75.0],
        ),
        (
            "perspective(3px) origin 0 0",
            "transform:perspective(3px) translateZ(1px);transform-origin:0 0",
            [0.0, 0.0, 150.0, 150.0],
        ),
        (
            "translateZ without perspective",
            "transform:translateZ(1px)",
            [0.0, 0.0, 100.0, 100.0],
        ),
        (
            "perspective(none) translateZ",
            "transform:perspective(none) translateZ(1px)",
            [0.0, 0.0, 100.0, 100.0],
        ),
    ] {
        let got = transformed_rect(style);
        for (index, (got_value, expected_value)) in got.iter().zip(expected).enumerate() {
            assert_close(*got_value, expected_value, &format!("{label}[{index}]"));
        }
    }
}
