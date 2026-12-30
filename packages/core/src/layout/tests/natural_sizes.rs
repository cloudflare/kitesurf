// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Natural sizes of replaced boxes and the bounds of zero-height inline pieces.

use crate::DomHandle;

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://example.com/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn rect(dom: &DomHandle, selector: &str) -> (f32, f32, f32, f32) {
    let id = dom.query_selector(selector).expect("query parses");
    assert!(id > 0, "selector must match: {selector}");
    dom.test_get_inline_aware_rect(id as u32)
}

fn assert_rect(actual: (f32, f32, f32, f32), expected: (f32, f32, f32, f32), label: &str) {
    let close = (actual.0 - expected.0).abs() < 0.02
        && (actual.1 - expected.1).abs() < 0.02
        && (actual.2 - expected.2).abs() < 0.02
        && (actual.3 - expected.3).abs() < 0.02;
    assert!(close, "{label}: got {actual:?}, want {expected:?}");
}

#[test]
fn replaced_aspect_ratio_uses_natural_width_and_transfers_constraints() {
    let html = "<!DOCTYPE html><style>canvas{aspect-ratio:2;margin:2px;outline:1px solid}</style>\
        <canvas id=c0 width=15 height=15></canvas>\
        <canvas id=c1 width=15 height=15 style='min-width:20px'></canvas>\
        <canvas id=c2 width=15 height=15 style='max-height:5px'></canvas>\
        <canvas id=c3 width=15 height=15 style='min-width:30px;max-height:10px'></canvas>\
        <canvas id=c4 width=15 height=15 style='width:30px;min-height:20px'></canvas>";
    let dom = laid_out(html);
    let expected = [
        ("#c0", 15.0, 7.5),
        ("#c1", 20.0, 10.0),
        ("#c2", 10.0, 5.0),
        ("#c3", 30.0, 10.0),
        ("#c4", 30.0, 20.0),
    ];
    for (selector, width, height) in expected {
        let (x, y, w, h) = rect(&dom, selector);
        assert_rect((x, y, w, h), (x, y, width, height), selector);
    }
}

#[test]
fn zero_height_inline_pieces_bounds_use_the_first_rect() {
    let style = "<!DOCTYPE html><style>body{margin:8px}span{display:inline}</style>";
    let s7 = format!("{style}<span id=s><div style='width:100px;height:0'></div></span>");
    let dom = laid_out(&s7);
    assert_rect(rect(&dom, "#s"), (8.0, 8.0, 0.0, 0.0), "s7");

    let bug128 = format!(
        "{style}<span id=s style='columns:1'><div></div><div style='display:flex'></div>\
         <div style='display:table'></div><div style='display:grid'></div></span>"
    );
    let dom = laid_out(&bug128);
    assert_rect(rect(&dom, "#s"), (8.0, 8.0, 0.0, 0.0), "four empty blocks");
}

#[test]
fn zero_height_pieces_do_not_shrink_a_box_that_has_others() {
    let style = "<!DOCTYPE html><style>body{margin:8px}span{display:inline}</style>";
    let cases = [
        (
            "s1",
            "<div style='height:10px'></div>",
            (8.0, 8.0, 784.0, 10.0),
        ),
        (
            "s4",
            "<div style='height:10px'></div><div style='height:20px'></div>",
            (8.0, 8.0, 784.0, 30.0),
        ),
        (
            "s5",
            "<div style='width:0;height:10px'></div>",
            (8.0, 8.0, 784.0, 10.0),
        ),
    ];
    for (label, body, expected) in cases {
        let html = format!("{style}<span id=s>{body}</span>");
        let dom = laid_out(&html);
        assert_rect(rect(&dom, "#s"), expected, label);
    }
}

#[test]
fn limits_on_both_axes_keep_the_ratio() {
    for (width, height, style, want) in [
        (200, 100, "max-width:50px;max-height:50px", [50.0, 25.0]),
        (200, 100, "max-width:50px;max-height:10px", [20.0, 10.0]),
        (20, 10, "min-width:20px;min-height:15px", [30.0, 15.0]),
        (20, 10, "min-width:30px;min-height:30px", [60.0, 30.0]),
        (200, 100, "max-width:50px;min-height:200px", [50.0, 200.0]),
        (
            200,
            100,
            "max-width:50px;max-height:50px;min-height:40px",
            [50.0, 40.0],
        ),
        (
            20,
            10,
            "min-width:30px;min-height:30px;max-width:40px",
            [40.0, 30.0],
        ),
        (
            200,
            100,
            "max-width:50px;max-height:50px;box-sizing:border-box;padding:5px",
            [50.0, 30.0],
        ),
        (
            20,
            20,
            "aspect-ratio:2/1;min-width:30px;min-height:10px",
            [30.0, 15.0],
        ),
        (
            20,
            20,
            "aspect-ratio:2/1;min-width:50px;min-height:40px",
            [80.0, 40.0],
        ),
        (
            20,
            20,
            "aspect-ratio:2/1;max-width:10px;max-height:8px",
            [10.0, 5.0],
        ),
    ] {
        let dom = laid_out(&format!(
            "<!DOCTYPE html><canvas id=c width={width} height={height} style=\"{style}\"></canvas>"
        ));
        let rect = rect(&dom, "#c");
        let got = [rect.2, rect.3];
        assert!(
            (got[0] - want[0]).abs() < 0.05 && (got[1] - want[1]).abs() < 0.05,
            "{style}: got {got:?}, want {want:?}"
        );
    }
}
