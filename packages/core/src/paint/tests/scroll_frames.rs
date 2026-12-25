// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A frame after a series of scrolls must be the same as the frame of a fresh page that is opened
//! and scrolled straight to the same place, and every frame must show its text.

use crate::test_support::query_selector_id;
use crate::DomHandle;

const WIDTH: u32 = 400;
const HEIGHT: u32 = 300;
/// Text pixels a frame or a range needs, so two blank frames cannot be equal.
const MIN_INK: usize = 40;
const STYLE: &str = "body{margin:0;background:#fff;color:#000;font:12px/16px monospace}\
    p{margin:0 0 4px}table{border-collapse:collapse;margin:0;width:380px}td{padding:0}\
    .on{color:#06c;letter-spacing:2px}";

#[derive(Clone)]
enum Step {
    By(f64, f64),
    To(f64, f64),
    Node(&'static str, f64, f64),
    Width(u32),
    Text(&'static str, &'static str),
    Class(&'static str, &'static str),
}

fn wheels(dy: f64, count: usize) -> Vec<Step> {
    vec![Step::By(0.0, dy); count]
}

/// Rows of a fixed height, so that the row in view at a given scroll is known.
fn rows(count: usize, style: &str) -> String {
    let row = |i: usize| {
        let dir = if i.is_multiple_of(3) { " dir=rtl" } else { "" };
        format!("<p id=r{i}{dir} style='height:30px;margin:0;{style}'>row {i} text</p>")
    };
    (0..count).map(row).collect()
}

fn paragraphs(count: usize) -> String {
    let w = "lorem ipsum dolor sit amet consectetur adipiscing elit ".repeat(2);
    let p = |i: usize| format!("<p id=p{i} class=c{}>{w}<b>{i}</b></p>", i % 3);
    (0..count).map(p).collect()
}

fn page(extra: &str, body: &str) -> String {
    format!("<!doctype html><style>{STYLE}{extra}</style>{body}")
}

fn render(dom: &DomHandle, width: u32) -> (Vec<u8>, (f64, f64)) {
    dom.resolve_layout();
    let doc = dom.doc_for_test().borrow();
    let point = doc.layout.with_view(&doc.dom, |view| {
        let clamped = view.clamped_root_scroll(width as f32, HEIGHT as f32);
        let root = view
            .root_piece()
            .map(|p| view.scroll_offset_in(&clamped, p));
        root.unwrap_or_default()
    });
    drop(doc);
    let (x, y) = (point.x.round() as i32, point.y.round() as i32);
    let scene = dom.render_scene_raw(x, y, 0, 0, false, false);
    let raster = crate::paint::scene_replay::SceneRasterizer::new();
    raster.put_resources(&dom.render_scene_inline_resources(&scene, &[], &[]));
    let image = raster.rasterize(&scene, "rgba", 80, false);
    assert_eq!(
        image.len(),
        8 + (width * HEIGHT * 4) as usize,
        "raster size"
    );
    (
        image[8..].to_vec(),
        (f64::from(point.x), f64::from(point.y)),
    )
}

fn is_ink(pixel: &[u8]) -> bool {
    pixel[..3].iter().any(|&channel| channel < 150)
}

fn ink(pixels: &[u8]) -> usize {
    pixels.chunks_exact(4).filter(|p| is_ink(p)).count()
}

/// Text pixels inside the rects of a range, moved by the page scroll and clipped to the screen.
fn ink_in(pixels: &[u8], width: u32, rects: &[f32], scroll: (f64, f64)) -> usize {
    let inside = |x: f32, y: f32| {
        let moved = |r: &[f32]| [r[0] - scroll.0 as f32, r[1] - scroll.1 as f32, r[2], r[3]];
        rects.chunks_exact(4).any(|r| {
            let [rx, ry, rw, rh] = moved(r);
            x >= rx && x < rx + rw && y >= ry && y < ry + rh
        })
    };
    let hits = |(index, pixel): (usize, &[u8])| {
        let at = [
            (index % width as usize) as f32,
            (index / width as usize) as f32,
        ];
        usize::from(is_ink(pixel) && inside(at[0], at[1]))
    };
    pixels.chunks_exact(4).enumerate().map(hits).sum()
}

fn target_rects(dom: &DomHandle, selector: &str) -> Vec<f32> {
    let text = dom.child_ids(query_selector_id(dom, selector))[0];
    let end = dom.text_content(text).encode_utf16().count() as u32;
    dom.range_rects(text, 0, text, end).expect("a layout")
}

/// The edits a case makes, which both pages apply: only the walked one has frames around them.
fn edit(dom: &DomHandle, step: &Step) -> bool {
    match *step {
        Step::Text(s, text) => dom.set_node_text(query_selector_id(dom, s), text),
        Step::Class(s, class) => dom.set_attribute(query_selector_id(dom, s), "class", class),
        _ => false,
    }
}

/// Walks the steps: the fresh page scrolls only at the end, and only the walked one renders frames.
fn play(html: &str, steps: &[Step], target: &str, walked: bool) -> (DomHandle, u32, (f64, f64)) {
    let (mut width, mut page_at) = (WIDTH, (0.0, 0.0));
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(WIDTH, HEIGHT);
    dom.resolve_layout();
    for step in steps {
        let scrolls = matches!(*step, Step::By(..) | Step::To(..) | Step::Node(..));
        match *step {
            Step::By(dx, dy) => page_at = (page_at.0 + dx, page_at.1 + dy),
            Step::To(x, y) => page_at = (x, y),
            Step::Width(w) => width = resize(&dom, w),
            Step::Node(s, dx, dy) => {
                let id = query_selector_id(&dom, s);
                assert!(dom.scroll_node_by(id, dx, dy), "{s} does not scroll");
            }
            _ => assert!(edit(&dom, step), "{target}: an edit"),
        }
        dom.resolve_layout();
        if walked && scrolls {
            dom.set_page_scroll(page_at.0, page_at.1);
            let (pixels, _) = render(&dom, width);
            let text = ink(&pixels);
            assert!(text >= MIN_INK, "{target}: {text} pixels at {page_at:?}");
        }
    }
    (dom, width, page_at)
}

fn resize(dom: &DomHandle, width: u32) -> u32 {
    dom.set_viewport(width, HEIGHT);
    width
}

fn run(html: String, steps: Vec<Step>, target: &'static str) {
    let (walked, width, at) = play(&html, &steps, target, true);
    let (fresh, _, _) = play(&html, &steps, target, false);
    fresh.set_page_scroll(at.0, at.1);
    let (a, scroll) = render(&walked, width);
    let (b, fresh_scroll) = render(&fresh, width);
    assert_eq!(scroll, fresh_scroll, "{target}: the scrolls differ");
    assert_eq!(a, b, "{target}: the frames differ");
    let rects = target_rects(&walked, target);
    let fresh_rects = target_rects(&fresh, target);
    let close = |l: &f32, r: &f32| (l - r).abs() <= 0.05;
    let same = rects.len() == fresh_rects.len()
        && rects.iter().zip(&fresh_rects).all(|(l, r)| close(l, r));
    assert!(same, "{target}: rects {rects:?} vs {fresh_rects:?}");
    let visible = ink_in(&a, width, &rects, scroll);
    assert!(visible >= MIN_INK, "{target}: {visible} text pixels");
}

#[test]
fn a_wheel_through_the_page_and_back_to_the_top() {
    let mut steps = wheels(100.0, 120);
    steps.extend(wheels(-100.0, 120));
    let html = page(".c1{text-align:center}.c2{color:#06c}", &paragraphs(300));
    run(html, steps, "#p0");
}

#[test]
fn a_jump_to_the_end_to_the_middle_and_to_the_top() {
    let steps: Vec<Step> = [1e9, 1500.0, 0.0].map(|y| Step::To(0.0, y)).to_vec();
    run(page("", &rows(100, "")), steps, "#r1");
}

#[test]
fn an_overflow_container_scrolls_while_the_page_does() {
    let pair = [Step::By(0.0, 30.0), Step::Node("#box", 0.0, 150.0)];
    let mut steps: Vec<Step> = (0..4).flat_map(|_| pair.clone()).collect();
    steps.swap(0, 1);
    let rules = "#box{overflow:auto;height:120px;width:200px;margin:0 0 0 20px}";
    let top = "<p style='height:100px;margin:0'>text above the box</p>";
    let body = format!("{top}<div id=box>{}</div><div id=tail></div>", rows(40, ""));
    let html = page(&format!("{rules}#tail{{height:2000px}}"), &body);
    run(html, steps, "#r21");
}

#[test]
fn a_sticky_header_and_a_fixed_bar_stay_put() {
    let rules = "#head{position:sticky;top:0;height:30px;background:#eee}\
        #bar{position:fixed;bottom:0;left:0;right:0;height:20px;background:#ddd}";
    let body = format!("<div id=head>header text</div>{}", rows(100, ""));
    let mut steps = wheels(100.0, 20);
    steps.extend(wheels(-100.0, 5));
    run(page(rules, &body), steps, "#r51");
}

#[test]
fn a_long_table_and_a_two_column_block() {
    let tr = |i: usize| format!("<tr><td id=t{i}>row {i} text</td></tr>");
    let table: String = (0..120).map(tr).collect();
    let cols = "<div style='column-count:2;height:600px'>";
    let body = format!("{cols}{}</div><table>{table}</table>", rows(40, ""));
    run(page("tr{height:30px}", &body), wheels(100.0, 24), "#t61");
}

#[test]
fn an_edit_far_from_the_view_then_scrolled_to() {
    let mut steps = wheels(100.0, 3);
    steps.push(Step::Text("#r80", "changed text far below the view"));
    steps.push(Step::Class("#r80", "on"));
    steps.extend(wheels(100.0, 21));
    run(page("", &rows(100, "")), steps, "#r80");
}

#[test]
fn a_new_width_while_scrolled_to_the_middle() {
    let mut steps = wheels(100.0, 15);
    steps.push(Step::Width(260));
    steps.extend(wheels(100.0, 2));
    run(page("", &rows(100, "")), steps, "#r57");
}

#[test]
fn a_horizontal_scroll_of_a_long_nowrap_line() {
    let line = "the quick brown fox jumps over the lazy dog ".repeat(40);
    let body = format!("<p id=line>{line}</p>");
    let html = page("#line{white-space:nowrap}", &body);
    let mut steps = vec![Step::By(150.0, 0.0); 10];
    steps.extend(vec![Step::By(-150.0, 0.0); 4]);
    run(html, steps, "#line");
}

#[test]
fn letter_spacing_and_right_to_left_text() {
    let mut steps = wheels(100.0, 12);
    steps.extend(wheels(-100.0, 3));
    run(page("", &rows(80, "")), steps, "#r30");
}
