// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A point has to have the caret that a walk through the whole page finds, wherever the page and
//! the boxes in it are scrolled to.

use wave_dom::{Document, NodeId};
use wave_text::TextContext;

use super::*;
use crate::geometry::PhysicalPoint;
use crate::query::caret_from_point;
use crate::{lookup_steps, LayoutEngine};

const CSS: &str = "body,p{margin:0;font:20px/30px monospace}\
    .port{width:200px;height:90px;overflow:auto}.pin{position:sticky;top:0}\
    .turned{width:120px;transform:rotate(30deg)}.moved{transform:translate(40px,-20px)}\
    .fixed{position:fixed;left:150px;top:40px;width:90px;height:50px}\
    .placed{position:absolute;left:230px;width:60px;height:60px;z-index:1}\
    .up{margin-top:-25px}.low{height:5px}.hidden{visibility:hidden}\
    i{display:inline-block;width:30px;height:40px}.left{float:left}";

const PART: &str = "<p>one <b>two</b> <i></i></p><div class=low><p>three</p><p>four</p></div>\
    <div class=port><p class=pin>five</p><p>six</p><div class=fixed>seven</div>\
    <div class=port><p>eight</p><p>nine</p><p>ten</p><p>end</p></div><p>after</p></div>\
    <div class=turned><p>eleven</p><div class=port><p>a</p><p>b</p><p>c</p><p>d</p></div></div>\
    <div class=placed>twelve</div><p class=up>thirteen</p><i class=left></i>\
    <div class=moved><p>fourteen</p><p class=hidden>fifteen</p></div>";

fn layout(body: &str) -> (Document, LayoutEngine) {
    let html = format!("<!doctype html><style>{CSS}</style><body>{body}");
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    let mut engine = LayoutEngine::new();
    engine.layout_document(&doc, &mut TextContext::new());
    (doc, engine)
}

fn points() -> impl Iterator<Item = PhysicalPoint> {
    let rows = (-40..900).step_by(17).map(|y| y as f32);
    rows.flat_map(|y| {
        let columns = (0..420).step_by(35).map(|x| x as f32);
        columns.map(move |x| PhysicalPoint { x, y })
    })
}

/// The caret at a point if every fragment of the page is looked at.
fn caret_of_a_walk(
    doc: &Document,
    engine: &LayoutEngine,
    point: PhysicalPoint,
) -> Option<(NodeId, usize)> {
    let (tree, scroll) = (engine.fragments(), engine.scroll());
    let mut everything = Places::of(tree, Some(engine.boxes()));
    everything.has_vertical_text = true;
    caret_from_point(tree, doc, &everything, point, scroll)
}

#[test]
fn every_point_has_the_caret_that_a_walk_through_the_page_finds() {
    let (doc, mut engine) = layout(&PART.repeat(2));
    let ports = doc.query_selector_all(doc.root(), ".port");
    let ports = ports.expect("valid selector");
    let mut found = 0;
    for (page_scroll, port_scroll) in [(0.0, 0.0), (0.0, 35.0), (310.0, 0.0), (125.0, 60.0)] {
        engine.set_page_scroll(0.0, page_scroll);
        for &port in &ports {
            let id = engine.fragments().fragments_for_node(port)[0];
            let offset = PhysicalPoint {
                x: 0.0,
                y: port_scroll,
            };
            engine.scroll_mut().set(id, offset);
        }
        for point in points() {
            let caret = engine.caret_from_point(&doc, point);
            let label = format!("{point:?}, scrolled by {page_scroll} and {port_scroll}");
            assert_eq!(caret, caret_of_a_walk(&doc, &engine, point), "{label}");
            found += usize::from(caret.is_some());
        }
    }
    assert!(found > 500, "only {found} points have a caret");
}

#[test]
fn a_query_does_not_depend_on_the_length_of_the_page() {
    let point = PhysicalPoint { x: 30.0, y: 610.0 };
    let [short, long] = [2_000, 8_000].map(|count| {
        let (doc, engine) = layout(&"<p>one two</p>".repeat(count));
        let [first, next] = [(); 2].map(|()| {
            lookup_steps::during(|| {
                assert!(engine.caret_from_point(&doc, point).is_some());
            })
        });
        assert!(first < count + 50, "more than one walk: {first} steps");
        next
    });
    assert!(short > 0);
    assert_eq!(short, long);
}

/// Text far from the screen gets its lines from the first query that needs them. Its box stays
/// where it is, so the other boxes do not have to be found again, unless there are some in it.
#[test]
fn text_that_gets_its_lines_leaves_the_boxes_where_they_are() {
    let body = format!("{}<p>one <i></i></p>", "<p>one <b>two</b></p>".repeat(200));
    let (doc, mut engine) = layout(&body);
    let texts = doc.query_selector_all(doc.root(), "p");
    let texts = texts.expect("valid selector");
    engine.places();
    for (index, is_kept) in [(150, true), (200, false)] {
        let id = engine.fragments().fragments_for_node(texts[index])[0];
        assert!(engine.ensure_inline_shaped(&doc, &mut TextContext::new(), id));
        assert_eq!(engine.places.get().is_some(), is_kept, "{index}");
        let bounds = engine.bounding_client_rect(texts[index]).expect("a box");
        let point = PhysicalPoint {
            x: 5.0,
            y: bounds.y + 15.0,
        };
        let caret = engine.caret_from_point(&doc, point);
        assert!(caret.is_some(), "{index}");
        assert_eq!(caret, caret_of_a_walk(&doc, &engine, point), "{index}");
    }
}
