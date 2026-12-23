// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Empty inlines, boxes beside floats, negative margins and `justify-self` on blocks.

#![cfg(test)]

use crate::test_support::query_selector_id;
use crate::DomHandle;
use std::time::{Duration, Instant};

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn rect(dom: &DomHandle, selector: &str) -> (f32, f32, f32, f32) {
    dom.test_get_inline_aware_rect(query_selector_id(dom, selector))
}

fn container_query_dom(html: &str) -> DomHandle {
    // Container queries are behind a stylo pref; production sets it in `start()`.
    crate::style::cssom::init_style_prefs();
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.02
}

#[test]
fn empty_and_whitespace_inlines_keep_a_box() {
    let css = "body{margin:0}div{padding:10px;font-size:20px;line-height:27px}";
    let dom = laid_out(&format!(
        "<!DOCTYPE html><style>{css}</style>\
         <div id=d1><span id=s1>a</span><span id=t1></span>b</div>\
         <div id=d2 style='line-height:50px'>a<span id=t2> </span>b</div>\
         <div id=d3><span id=t3 style='font-size:60px'></span></div>\
         <div id=d4>a<span id=t4 style='padding:3px;border:2px solid'> </span>b</div>\
         <div id=d5><span id=t5></span></div>"
    ));
    let (sx, _, sw, _) = rect(&dom, "#s1");
    let after_a = sx + sw;
    let (x, y, w, h) = rect(&dom, "#t1");
    assert!(
        close(x, after_a),
        "empty span starts after the a: {x} vs {after_a}"
    );
    assert_eq!(
        (w, h),
        (0.0, 27.0),
        "empty span keeps its own font line box"
    );
    assert!(close(y, 10.0), "empty span sits on the line: y {y}");

    let (_, _, _, h) = rect(&dom, "#t2");
    assert!(
        close(h, 27.0),
        "a space span keeps font metrics, not line-height 50: {h}"
    );

    let (_, _, w, h) = rect(&dom, "#t3");
    assert_eq!((w, h), (0.0, 0.0), "empty 60px span has no box");
    let (_, _, _, dh) = rect(&dom, "#d3");
    assert!(
        close(dh, 20.0),
        "nothing visible leaves only the padding: {dh}"
    );

    let (x, _, w, h) = rect(&dom, "#t4");
    assert!(
        close(x, after_a),
        "padded space span starts after the a: {x} vs {after_a}"
    );
    assert!(close(w, 15.2), "padded space span width {w}");
    assert!(close(h, 37.0), "padded space span height {h}");

    let (x, y, w, h) = rect(&dom, "#t5");
    let (dx, dy, _, _) = rect(&dom, "#d5");
    assert_eq!(
        (w, h),
        (0.0, 0.0),
        "empty span in an empty block has no box"
    );
    assert!(
        close(x, dx + 10.0) && close(y, dy + 10.0),
        "empty span sits at the content origin: {x},{y}"
    );
    let (_, _, _, dh) = rect(&dom, "#d5");
    assert!(close(dh, 20.0), "empty block keeps only its padding: {dh}");
}

/// `bfc` is the extra style of the block after the two floats inside the 100px wrapper.
fn beside_floats(bfc: &str) -> (f32, f32, f32, f32) {
    let html = format!(
        "<!DOCTYPE html><style>\
         body{{margin:0}}.w{{width:100px;display:flow-root}}\
         .f1{{float:left;width:50px;height:50px}}.f2{{float:left;width:100px;height:50px}}\
         </style>\
         <div class=w><div class=f1></div><div class=f2></div>\
         <div id=b style='{bfc}'></div></div>"
    );
    rect(&laid_out(&html), "#b")
}

#[test]
fn bfc_beside_floats_sizes_from_the_band_it_lands_in() {
    assert_eq!(
        beside_floats("container-type:inline-size;min-width:30px;height:100px"),
        (0.0, 100.0, 100.0, 100.0),
        "the box takes the full band it moves down into"
    );
    assert_eq!(
        beside_floats("container-type:inline-size;height:100px"),
        (100.0, 0.0, 0.0, 100.0),
        "no room over the whole height leaves an empty band"
    );
    assert_eq!(
        beside_floats("container-type:inline-size;height:10px"),
        (50.0, 0.0, 50.0, 10.0),
        "a short box fits beside the first float"
    );
    assert_eq!(
        beside_floats("container-type:inline-size;min-width:30px"),
        (50.0, 0.0, 50.0, 0.0),
        "an auto height box still needs one pixel of band"
    );
    assert_eq!(
        beside_floats("overflow:hidden;height:100px"),
        (100.0, 0.0, 0.0, 100.0),
        "overflow hidden is a formatting context too"
    );
    assert_eq!(
        beside_floats("overflow:hidden;height:60px"),
        (100.0, 0.0, 0.0, 60.0),
        "a 60px box sees the second float across its whole height"
    );
}

#[test]
fn blocks_beside_floats_keep_their_own_sizing() {
    let plain = laid_out(
        "<!DOCTYPE html><style>body{margin:0}.w{width:100px;display:flow-root}\
         .f1{float:left;width:50px;height:50px}</style>\
         <div class=w><div class=f1></div><div id=p style='height:20px'></div></div>",
    );
    assert_eq!(
        rect(&plain, "#p"),
        (0.0, 0.0, 100.0, 20.0),
        "a plain block keeps the full width and overlaps the float"
    );
    let sized = laid_out(
        "<!DOCTYPE html><style>body{margin:0}.w{width:100px;display:flow-root}\
         .f1{float:left;width:50px;height:50px}.f2{float:left;width:100px;height:50px}</style>\
         <div class=w><div class=f1></div><div class=f2></div>\
         <div id=e style='overflow:hidden;width:30px;height:100px'></div></div>",
    );
    assert_eq!(
        rect(&sized, "#e"),
        (0.0, 100.0, 30.0, 100.0),
        "an explicit width is kept and the box still moves past the float"
    );
}

#[test]
fn oscillating_container_query_settles_at_the_largest_width() {
    let dom = container_query_dom(
        r#"<!DOCTYPE html><style>
        body{margin:0}
        .container{min-width:30px;container-type:inline-size}
        .scroller{overflow:scroll;width:100px;height:100px}
        @container (width = 100px){.scroller{display:none}}
        </style><div style="display:flow-root;width:100px">
        <div style="float:left;width:50px;height:50px"></div>
        <div style="float:left;width:100px;height:50px"></div>
        <div class="container" id="container"><div class="scroller" id="scroller">
        <div style="position:sticky;top:0"></div></div></div></div>"#,
    );
    let scroller = query_selector_id(&dom, "#scroller");
    assert!(
        dom.test_client_rects(scroller).is_empty(),
        "the scroller still has a box after the query matched"
    );
    let container = rect(&dom, "#container");
    assert_eq!(
        container.3, 0.0,
        "the container must settle at the matched height, got {container:?}"
    );
}

#[test]
fn settled_container_query_keeps_its_result() {
    let dom = container_query_dom(
        r#"<!DOCTYPE html><style>
        body{margin:0}
        .container{container-type:inline-size;width:100px}
        .scroller{height:10px}
        @container (width = 100px){.scroller{display:none}}
        </style><div class="container" id="container">
        <div class="scroller" id="scroller"></div></div>"#,
    );
    assert!(
        dom.test_client_rects(query_selector_id(&dom, "#scroller"))
            .is_empty(),
        "a query that settles at once must still hide the scroller"
    );
    assert_eq!(
        rect(&dom, "#container"),
        (0.0, 0.0, 100.0, 0.0),
        "a settled container keeps its old rect"
    );
}

#[test]
fn nested_boxes_beside_floats_stay_cheap() {
    let depth = 200;
    let css = "body{margin:0}div{display:flow-root}.f{float:left;width:800px;height:10px}";
    let open: String = (0..depth)
        .map(|_| "<div class=b><div class=f></div>".to_string())
        .collect();
    let html = format!(
        "<!DOCTYPE html><style>{css}</style>{open}{}",
        "</div>".repeat(depth)
    );
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(800, 600);
    let start = Instant::now();
    dom.resolve_layout();
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "{depth} boxes beside floats took {elapsed:?}"
    );
}

#[test]
fn margins_do_not_collapse_through_a_box_with_content_and_an_absolute_child() {
    let next_top = |inside: &str| {
        let dom = laid_out(&format!(
            "<!DOCTYPE html><style>body{{margin:0}}p{{margin:13px 0}}</style>\
             <div style='position:relative'><div style='height:100px'></div>\
             <div style='margin-top:-200px;height:100px'>{inside}</div></div><p id=p>x</p>"
        ));
        rect(&dom, "#p").1
    };
    let plain = next_top("");
    let with_absolute = next_top("<div style='position:absolute;height:10px'></div>");
    assert!(close(plain, 13.0), "{plain}");
    assert!(close(with_absolute, 13.0), "{with_absolute}");
    let empty = laid_out(
        "<!DOCTYPE html><style>body{margin:0}p{margin:13px 0}</style><p>x</p>\
         <div id=e style='position:relative'><div style='position:absolute'></div></div>\
         <p id=p>x</p>",
    );
    let gap = rect(&empty, "#p").1 - rect(&empty, "p").1 - rect(&empty, "p").3;
    assert!(close(gap, 13.0), "an empty box still collapses: {gap}");
}

#[test]
fn negative_margins_survive_self_collapsing_children() {
    let css = "pre{margin:13px 0}";
    let body_top = |content: &str| {
        let dom = laid_out(&format!("<!DOCTYPE html><style>{css}</style>{content}"));
        rect(&dom, "body").1
    };
    assert!(close(
        body_top("<div style='margin:-1px'><div style='margin:1px'></div></div><pre></pre>"),
        12.0
    ));
    assert!(close(
        body_top("<div style='margin:4px'><div style='margin:-1px'></div></div><pre></pre>"),
        12.0
    ));
    assert!(close(
        body_top("<div style='margin:1px'></div><pre></pre>"),
        13.0
    ));
    assert!(close(body_top("<pre></pre>"), 13.0));
    assert!(close(
        body_top("<div style='margin:-1px;padding-top:1px'></div><pre></pre>"),
        7.0
    ));
    let nested = laid_out(&format!(
        "<!DOCTYPE html><style>{css}</style>\
         <div id=p style='margin:-1px'><div id=c style='margin:1px'></div></div><pre></pre>"
    ));
    let (px, py, _, _) = rect(&nested, "#p");
    let (cx, cy, _, _) = rect(&nested, "#c");
    assert!(
        close(py, 12.0) && close(cy, 12.0),
        "both collapse to y=12: {py},{cy}"
    );
    assert!(
        close(px, 7.0) && close(cx, 8.0),
        "inline margins are unchanged: {px},{cx}"
    );
}

#[test]
fn block_justify_self_shrinks_and_aligns() {
    let css = "body{margin:8px;font-size:0;line-height:0}.b{height:10px}";
    let dom = laid_out(&format!(
        "<!DOCTYPE html><style>{css}</style>\
         <div class=b id=A style='justify-self:center'></div>\
         <div class=b id=B style='justify-self:end;width:100px'></div>\
         <div class=b id=C style='justify-self:left;width:100px'></div>"
    ));
    let (x, _, w, _) = rect(&dom, "#A");
    assert_eq!(
        (x, w),
        (400.0, 0.0),
        "an empty centered block shrinks to zero"
    );
    let (x, _, w, _) = rect(&dom, "#B");
    assert_eq!(
        (x, w),
        (692.0, 100.0),
        "end aligns the block at the inline end"
    );
    let (x, _, w, _) = rect(&dom, "#C");
    assert_eq!(
        (x, w),
        (8.0, 100.0),
        "left aligns the block at the left edge"
    );

    let plain = laid_out(&format!(
        "<!DOCTYPE html><style>{css}</style><div class=b id=D></div>"
    ));
    let (x, _, w, _) = rect(&plain, "#D");
    assert_eq!(
        (x, w),
        (8.0, 784.0),
        "normal and stretch still fill the containing block"
    );

    let inherited = laid_out(&format!(
        "<!DOCTYPE html><style>{css}</style>\
         <div style='justify-items:center'><div class=b id=E></div></div>"
    ));
    let (x, _, w, _) = rect(&inherited, "#E");
    assert_eq!(
        (x, w),
        (400.0, 0.0),
        "auto inherits the parent's justify-items"
    );
}
