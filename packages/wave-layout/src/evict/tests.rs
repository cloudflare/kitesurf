// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A box that clips but cannot scroll does not move its text, so a band query serves it.

use rustc_hash::FxHashSet;
use wave_dom::{Document, NodeId};
use wave_text::TextContext;

use crate::evict::EvictedInlines;
use crate::fragment::FragmentPayload;
use crate::geometry::PhysicalPoint;
use crate::lookup_steps::during;
use crate::{FragmentId, LayoutEngine};

fn layout_page(body: &str, evict: bool) -> (Document, TextContext, LayoutEngine) {
    let html = format!(
        "<!doctype html><html><head><style>body,p{{margin:0}} p{{height:20px}}</style></head>\
         <body>{body}</body></html>"
    );
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    let (mut text, mut engine) = (TextContext::new(), LayoutEngine::new());
    engine.set_inline_eviction_enabled(evict);
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    (doc, text, engine)
}

fn paragraphs(count: usize) -> String {
    let mut out = String::new();
    for i in 0..count {
        out.push_str(&format!("<p>para {i} some words</p>"));
    }
    out
}

fn node_id(doc: &Document, selector: &str) -> NodeId {
    doc.query_selector(doc.root(), selector)
        .expect("valid selector")
        .expect("element found")
}

fn paragraph_node(doc: &Document, index: usize) -> NodeId {
    doc.query_selector_all(doc.root(), "p")
        .expect("valid selector")[index]
}

fn text_node(doc: &Document, node: NodeId) -> NodeId {
    doc.links(node)
        .and_then(|links| links.first_child())
        .expect("text")
}

fn fragment_id(engine: &LayoutEngine, node: NodeId) -> FragmentId {
    engine.fragments().fragments_for_node(node)[0]
}

fn collect(engine: &LayoutEngine) -> EvictedInlines {
    let (mut cut, mut candidates) = (FxHashSet::default(), Vec::new());
    engine.collect_tree_evicted(None, &mut cut, &mut candidates)
}

fn is_evicted(engine: &LayoutEngine, node: NodeId) -> bool {
    let id = fragment_id(engine, node);
    let fragment = engine.fragments().get(id).expect("fragment");
    matches!(fragment.payload(), FragmentPayload::EvictedInline { .. })
}

#[test]
fn clipped_box_without_scrollable_overflow_has_no_moving_ids() {
    let clipped = format!("<div style='overflow:hidden'>{}</div>", paragraphs(200));
    let plain = format!("<div>{}</div>", paragraphs(200));
    let (_, _, clipped_engine) = layout_page(&clipped, true);
    let (_, _, plain_engine) = layout_page(&plain, true);
    let mut clipped_cache = collect(&clipped_engine);
    let mut plain_cache = collect(&plain_engine);
    // The first paragraphs are near the screen and keep their lines.
    assert!(
        clipped_cache.simple.len() >= 100,
        "evicted {}",
        clipped_cache.simple.len()
    );
    assert!(
        clipped_cache.moving_ids.is_empty(),
        "a clipped box without scrollable overflow moved its text"
    );
    let mut cut = FxHashSet::default();
    let mut candidates = Vec::new();
    let clipped_steps = during(|| {
        clipped_engine.collect_cached_candidates(&mut clipped_cache, &mut cut, &mut candidates)
    });
    let mut cut = FxHashSet::default();
    let mut candidates = Vec::new();
    let plain_steps = during(|| {
        plain_engine.collect_cached_candidates(&mut plain_cache, &mut cut, &mut candidates)
    });
    assert!(
        clipped_steps <= plain_steps,
        "clipped view walked {clipped_steps} steps, plain {plain_steps}"
    );
}

#[test]
fn a_clipped_box_that_only_overflows_sideways_has_no_moving_ids() {
    let wide = "<div style='width:9000px;height:1px'></div>";
    let body = format!(
        "<div id='wrap' style='overflow:hidden'>{wide}{}</div>",
        paragraphs(200)
    );
    let (doc, mut text, mut engine) = layout_page(&body, true);
    let cache = collect(&engine);
    assert!(cache.simple.len() >= 100, "evicted {}", cache.simple.len());
    assert!(cache.moving_ids.is_empty(), "its rows never move");
    let wrap = fragment_id(&engine, node_id(&doc, "#wrap"));
    let paragraph = paragraph_node(&doc, 150);
    assert!(is_evicted(&engine, paragraph));
    let sideways = PhysicalPoint { x: 500.0, y: 0.0 };
    engine.scroll_mut().set(wrap, sideways);
    engine.set_page_scroll(0.0, 3000.0);
    engine.ensure_visible_inline_shaped(&doc, &mut text);
    assert!(!is_evicted(&engine, paragraph), "scrolled text shows");
}

#[test]
fn rotated_box_outside_clipped_wrapper_has_no_moving_ids() {
    let body = format!(
        "<div id='wrap' style='overflow:hidden'>{}</div>\
         <div style='transform:rotate(0);width:20px;height:20px'></div>",
        paragraphs(200)
    );
    let (_, _, engine) = layout_page(&body, true);
    let cache = collect(&engine);
    assert!(cache.simple.len() >= 100, "evicted {}", cache.simple.len());
    assert!(
        cache.moving_ids.is_empty(),
        "a rotated box outside the wrapper moved its text"
    );
}

#[test]
fn transform_inside_clipped_box_makes_it_scrollable_and_moves_text() {
    let mover = "<div style='transform:translateY(3000px);height:10px'></div>";
    let body = format!(
        "<div id='wrap' style='overflow:hidden'>{}{mover}</div>",
        paragraphs(200)
    );
    let plain_body = format!(
        "<div id='wrap' style='overflow:hidden'>{}</div>",
        paragraphs(200)
    );
    let (_, _, plain_engine) = layout_page(&plain_body, true);
    assert!(
        collect(&plain_engine).moving_ids.is_empty(),
        "a box without overflow does not scroll"
    );
    let (doc, mut text, mut engine) = layout_page(&body, true);
    let wrap = fragment_id(&engine, node_id(&doc, "#wrap"));
    let cache = collect(&engine);
    assert!(cache.moving_ids.is_empty(), "a scroller is banded");
    assert!(
        !cache.scrolled.is_empty(),
        "a transform inside the box makes it scroll"
    );
    let paragraph = paragraph_node(&doc, 150);
    assert!(is_evicted(&engine, paragraph));
    engine
        .scroll_mut()
        .set(wrap, PhysicalPoint { x: 0.0, y: 3000.0 });
    engine.ensure_visible_inline_shaped(&doc, &mut text);
    assert!(!is_evicted(&engine, paragraph), "scrolled text shows");
    let (fresh_doc, _, mut fresh) = layout_page(&body, false);
    let fresh_wrap = fragment_id(&fresh, node_id(&fresh_doc, "#wrap"));
    fresh
        .scroll_mut()
        .set(fresh_wrap, PhysicalPoint { x: 0.0, y: 3000.0 });
    let fresh_paragraph = paragraph_node(&fresh_doc, 150);
    assert_eq!(
        engine.client_rects(paragraph),
        fresh.client_rects(fresh_paragraph)
    );
    assert_eq!(
        engine.client_rects(text_node(&doc, paragraph)),
        fresh.client_rects(text_node(&fresh_doc, fresh_paragraph))
    );
}

#[test]
fn scrollable_clipped_box_moves_text_and_matches_a_fresh_page_after_scroll_top() {
    let body = format!(
        "<div id='wrap' style='overflow:hidden;height:200px'>{}</div>",
        paragraphs(200)
    );
    let (doc, mut text, mut engine) = layout_page(&body, true);
    let wrap = fragment_id(&engine, node_id(&doc, "#wrap"));
    let cache = collect(&engine);
    assert!(cache.moving_ids.is_empty(), "a scrollable box is banded");
    assert!(
        !cache.scrolled.is_empty(),
        "a scrollable clipped box moves its text"
    );
    let paragraph = paragraph_node(&doc, 150);
    assert!(is_evicted(&engine, paragraph));
    engine
        .scroll_mut()
        .set(wrap, PhysicalPoint { x: 0.0, y: 3000.0 });
    engine.ensure_visible_inline_shaped(&doc, &mut text);
    assert!(!is_evicted(&engine, paragraph), "scrolled text shows");
    let (fresh_doc, _, mut fresh) = layout_page(&body, false);
    let fresh_wrap = fragment_id(&fresh, node_id(&fresh_doc, "#wrap"));
    fresh
        .scroll_mut()
        .set(fresh_wrap, PhysicalPoint { x: 0.0, y: 3000.0 });
    let fresh_paragraph = paragraph_node(&fresh_doc, 150);
    assert_eq!(
        engine.client_rects(paragraph),
        fresh.client_rects(fresh_paragraph)
    );
    assert_eq!(
        engine.client_rects(text_node(&doc, paragraph)),
        fresh.client_rects(text_node(&fresh_doc, fresh_paragraph))
    );
}

#[test]
fn text_in_clipped_box_without_scroll_matches_a_fresh_page_after_root_scroll() {
    let body = format!(
        "<div id='wrap' style='overflow:hidden'>{}</div>",
        paragraphs(200)
    );
    let (doc, mut text, mut engine) = layout_page(&body, true);
    let paragraph = paragraph_node(&doc, 150);
    assert!(is_evicted(&engine, paragraph));
    engine.set_page_scroll(0.0, 3000.0);
    engine.ensure_visible_inline_shaped(&doc, &mut text);
    assert!(!is_evicted(&engine, paragraph), "scrolled text shows");
    let (fresh_doc, _, mut fresh) = layout_page(&body, false);
    fresh.set_page_scroll(0.0, 3000.0);
    let fresh_paragraph = paragraph_node(&fresh_doc, 150);
    assert_eq!(
        engine.client_rects(paragraph),
        fresh.client_rects(fresh_paragraph)
    );
    assert_eq!(
        engine.client_rects(text_node(&doc, paragraph)),
        fresh.client_rects(text_node(&fresh_doc, fresh_paragraph))
    );
}

#[test]
fn text_in_tall_clipped_box_with_transform_is_shaped_after_root_scroll() {
    let mover = "<div style='transform:translateY(3000px);height:10px'></div>";
    let body = format!(
        "<div id='wrap' style='overflow:hidden;height:3000px'>{}{mover}</div>",
        paragraphs(200)
    );
    let (doc, mut text, mut engine) = layout_page(&body, true);
    let mut cache = collect(&engine);
    assert!(cache.moving_ids.is_empty(), "the box is banded");
    assert!(
        !cache.scrolled.is_empty(),
        "its transformed child scrolls it"
    );
    let paragraph = paragraph_node(&doc, 140);
    assert!(is_evicted(&engine, paragraph));
    engine.set_page_scroll(0.0, 2400.0);
    let (mut cut, mut candidates) = (FxHashSet::default(), Vec::new());
    let steps = during(|| engine.collect_cached_candidates(&mut cache, &mut cut, &mut candidates));
    assert!(
        steps <= cache.simple.len(),
        "root scroll walked {steps} steps"
    );
    assert!(candidates
        .iter()
        .any(|c| c.id == fragment_id(&engine, paragraph)));
    engine.ensure_visible_inline_shaped(&doc, &mut text);
    assert!(!is_evicted(&engine, paragraph), "scrolled text shows");
    let (fresh_doc, _, mut fresh) = layout_page(&body, false);
    fresh.set_page_scroll(0.0, 2400.0);
    let fresh_paragraph = paragraph_node(&fresh_doc, 140);
    assert_eq!(
        engine.client_rects(paragraph),
        fresh.client_rects(fresh_paragraph)
    );
    assert_eq!(
        engine.client_rects(text_node(&doc, paragraph)),
        fresh.client_rects(text_node(&fresh_doc, fresh_paragraph))
    );
}

#[test]
fn text_in_scrolled_box_is_shaped_after_wrap_and_root_scrolls() {
    let body = format!(
        "<div id='wrap' style='overflow:auto;height:200px'>{}</div>\
         <div style='height:3000px'></div>",
        paragraphs(200)
    );
    let (doc, mut text, mut engine) = layout_page(&body, true);
    let cache = collect(&engine);
    assert!(cache.moving_ids.is_empty(), "the box is banded");
    assert!(!cache.scrolled.is_empty(), "the box can scroll");
    let wrap = fragment_id(&engine, node_id(&doc, "#wrap"));
    let (fresh_doc, _, mut fresh) = layout_page(&body, false);
    let fresh_wrap = fragment_id(&fresh, node_id(&fresh_doc, "#wrap"));
    let check = |engine: &LayoutEngine, fresh: &mut LayoutEngine, index: usize| {
        let paragraph = paragraph_node(&doc, index);
        let fresh_paragraph = paragraph_node(&fresh_doc, index);
        assert!(!is_evicted(engine, paragraph), "paragraph {index} shows");
        assert_eq!(
            engine.client_rects(paragraph),
            fresh.client_rects(fresh_paragraph)
        );
        assert_eq!(
            engine.client_rects(text_node(&doc, paragraph)),
            fresh.client_rects(text_node(&fresh_doc, fresh_paragraph))
        );
    };
    engine
        .scroll_mut()
        .set(wrap, PhysicalPoint { x: 0.0, y: 3000.0 });
    fresh
        .scroll_mut()
        .set(fresh_wrap, PhysicalPoint { x: 0.0, y: 3000.0 });
    engine.ensure_visible_inline_shaped(&doc, &mut text);
    check(&engine, &mut fresh, 150);
    engine.set_page_scroll(0.0, 100.0);
    fresh.set_page_scroll(0.0, 100.0);
    engine.ensure_visible_inline_shaped(&doc, &mut text);
    check(&engine, &mut fresh, 155);
    engine
        .scroll_mut()
        .set(wrap, PhysicalPoint { x: 0.0, y: 1500.0 });
    fresh
        .scroll_mut()
        .set(fresh_wrap, PhysicalPoint { x: 0.0, y: 1500.0 });
    engine.ensure_visible_inline_shaped(&doc, &mut text);
    check(&engine, &mut fresh, 80);
}

#[test]
fn kept_rows_reach_text_in_a_scrolled_box() {
    let body = format!(
        "<div id='wrap' style='overflow:auto;height:200px'>{}</div>",
        paragraphs(200)
    );
    let (doc, mut text, mut engine) = layout_page(&body, true);
    let wrap = fragment_id(&engine, node_id(&doc, "#wrap"));
    engine
        .scroll_mut()
        .set(wrap, PhysicalPoint { x: 0.0, y: 1000.0 });
    engine.ensure_visible_inline_shaped(&doc, &mut text);
    let paragraph = paragraph_node(&doc, 150);
    assert!(is_evicted(&engine, paragraph), "it is far down in the box");
    engine.set_inline_keep_extent(Some((2950.0, 3050.0)));
    engine.ensure_visible_inline_shaped(&doc, &mut text);
    assert!(!is_evicted(&engine, paragraph), "its rows are kept");
}

/// Every frame keeps some rows, so those must not make it look at all the text of the page.
#[test]
fn a_frame_with_kept_rows_looks_only_near_them_beside_a_box_that_can_scroll() {
    let scroller = format!(
        "<div style='overflow:auto;height:200px'>{}</div>",
        paragraphs(200)
    );
    let (_, _, mut engine) = layout_page(&format!("{scroller}{}", paragraphs(600)), true);
    engine.set_inline_keep_extent(Some((0.0, 100.0)));
    let mut cache = collect(&engine);
    assert!(!cache.scrolled.is_empty(), "the box can scroll");
    let (mut cut, mut candidates) = (FxHashSet::default(), Vec::new());
    engine.collect_cached_candidates(&mut cache, &mut cut, &mut candidates);
    let steps = during(|| engine.collect_cached_candidates(&mut cache, &mut cut, &mut candidates));
    assert!(
        steps * 2 < cache.simple.len(),
        "looked at {steps} of {}",
        cache.simple.len()
    );
}

#[test]
fn sticky_text_stays_moving_and_matches_a_fresh_page_after_root_scroll() {
    let body = format!(
        "{}<div style='position:sticky;top:0'><p>sticky words</p></div>{}",
        paragraphs(200),
        paragraphs(20)
    );
    let (doc, mut text, mut engine) = layout_page(&body, true);
    let sticky = paragraph_node(&doc, 200);
    let cache = collect(&engine);
    assert!(
        cache
            .moving_ids
            .contains(fragment_id(&engine, sticky).index()),
        "sticky text is walked"
    );
    assert!(is_evicted(&engine, sticky));
    engine.set_page_scroll(0.0, 4000.0);
    engine.ensure_visible_inline_shaped(&doc, &mut text);
    assert!(!is_evicted(&engine, sticky), "sticky text shows");
    let (fresh_doc, _, mut fresh) = layout_page(&body, false);
    fresh.set_page_scroll(0.0, 4000.0);
    let fresh_sticky = paragraph_node(&fresh_doc, 200);
    assert_eq!(
        engine.client_rects(sticky),
        fresh.client_rects(fresh_sticky)
    );
    assert_eq!(
        engine.client_rects(text_node(&doc, sticky)),
        fresh.client_rects(text_node(&fresh_doc, fresh_sticky))
    );
}

#[test]
fn a_second_shape_call_in_one_scroll_frame_walks_nothing() {
    let (doc, mut text, mut engine) = layout_page(&paragraphs(400), true);
    let height = engine.fragments().viewport().height;
    engine.set_scroll_and_keep_extent(0.0, 0.0, Some((0.0, height)));
    engine.ensure_visible_inline_shaped(&doc, &mut text);
    engine.finish_scroll_frame(None, false);
    let steps = during(|| {
        engine.ensure_visible_inline_shaped(&doc, &mut text);
    });
    assert_eq!(steps, 0);
}

#[test]
fn a_small_removal_keeps_the_band_index() {
    let (_, _, engine) = layout_page(&paragraphs(400), true);
    let mut cache = collect(&engine);
    let (mut cut, mut candidates) = (FxHashSet::default(), Vec::new());
    engine.collect_cached_candidates(&mut cache, &mut cut, &mut candidates);
    engine.collect_cached_candidates(&mut cache, &mut cut, &mut candidates);
    assert!(cache.band_valid, "bands built");
    let id = cache.simple.last().expect("evicted").id;
    let mut removed = FxHashSet::default();
    removed.insert(id);
    cache.remove_ids(&removed);
    assert!(cache.band_valid, "one gone entry keeps the bands");
    assert!(cache.gone.contains(id.index()), "the entry waits");
}
