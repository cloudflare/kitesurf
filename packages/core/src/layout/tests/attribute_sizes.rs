// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Attribute and presentational-hint sizing for text, frames, SVG and word breaks.

use crate::DomHandle;

fn rects(html: &str, selector: &str) -> Vec<[f32; 4]> {
    let dom = DomHandle::new(
        &format!("<!DOCTYPE html><body style='margin:0;font:20px/20px monospace'>{html}"),
        "https://test.example/",
    );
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
    rects(html, "i")
}

fn grid(style: &str, children: &[&str]) -> Vec<[f32; 4]> {
    let children: String = children
        .iter()
        .map(|style| format!("<i style='{style}'></i>"))
        .collect();
    items(&format!(
        "<div style='display:grid;{style}'>{children}</div>"
    ))
}

#[test]
fn anonymous_text_in_a_grid_item_keeps_no_parent_margin() {
    let markup = |inner: &str| {
        format!(
            "<style>.g{{display:grid;width:100px}}</style>\
             <div class=g><i style='margin:0 10px;display:grid;grid-template-columns:100%'>\
             {inner}</i></div>"
        )
    };
    let text = items(&markup("The cat can not be separated from milk"));
    let span = items(&markup(
        "<span>The cat can not be separated from milk</span>",
    ));
    assert_eq!(text.len(), 1);
    assert_eq!(span.len(), 1);
    assert_eq!(text[0][0], 10.0);
    assert!(
        (text[0][2] - span[0][2]).abs() < 0.6,
        "direct text width {} vs span {}",
        text[0][2],
        span[0][2]
    );
}

#[test]
fn break_word_wraps_without_overflow_wrap() {
    let broken = rects(
        "<div style='width:60px;word-break:break-word'>FillerFillerFiller</div>",
        "div",
    );
    assert!(broken[0][3] > 20.0, "height {}", broken[0][3]);
    let normal = rects(
        "<div style='width:60px;word-break:normal'>FillerFillerFiller</div>",
        "div",
    );
    assert_eq!(normal[0][3], 20.0);
}

#[test]
fn zoom_scales_svg_attribute_dimensions() {
    let single = rects(
        "<svg width=400 viewBox='-20 -20 40 40' style='zoom:.25'></svg>",
        "svg",
    );
    assert_eq!(single, [[0.0, 0.0, 100.0, 100.0]]);
    let mixed = rects(
        "<svg width=400 height=400 viewBox='0 0 10 10' style='zoom:.5;width:200px'></svg>",
        "svg",
    );
    assert_eq!(mixed, [[0.0, 0.0, 100.0, 200.0]]);
    let plain = rects(
        "<svg width=400 height=400 viewBox='0 0 10 10'></svg>",
        "svg",
    );
    assert_eq!(plain, [[0.0, 0.0, 400.0, 400.0]]);
}

#[test]
fn svg_display_attribute_controls_the_box() {
    let block = items(
        "<div style='height:10px'></div><svg width=4 height=2 display=block></svg>\
         <i style='display:block;height:10px'></i>",
    );
    assert_eq!(block[0][1], 12.0);
    let inline = items(
        "<div style='height:10px'></div>\
         <svg width=4 height=2 display=block style='display:inline'></svg>\
         <i style='display:block;height:10px'></i>",
    );
    assert!(inline[0][1] > 20.0, "i.y {}", inline[0][1]);
    let html_attr = items(
        "<div display=none style='height:10px'></div>\
         <i style='display:block;height:10px'></i>",
    );
    assert_eq!(html_attr[0][1], 10.0);
}
