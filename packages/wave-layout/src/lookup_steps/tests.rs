// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::during;
use crate::box_tree::{BoxKind, BoxNode, BoxTree};
use crate::far_text::TEXT_BUDGET;
use crate::fragment::FragmentTree;
use crate::style_extract::{BoxStyle, LengthPctAuto};
use crate::{FragmentId, LayoutEngine, KEPT_FOR_BUILD};
use markup5ever::LocalName;
use wave_dom::element::NamespaceId;
use wave_dom::{Damage, Document, NodeId};
use wave_text::TextContext;

const HEAD: &str = "<!doctype html><html><head><style>\
    body { margin: 0; } p { margin: 0; height: 20px; }\
    i { position: absolute; width: 5px; height: 5px; } b { display: inline-block; }\
    .column { display: flex; flex-direction: column; } .rtl { direction: rtl; }\
    </style></head>";

struct Page {
    doc: Document,
    text: TextContext,
    engine: LayoutEngine,
}

impl Page {
    fn new(body: &str) -> Self {
        let mut doc = Document::from_html(&format!("{HEAD}<body>{body}</body></html>"));
        doc.resolve_styles();
        let mut page = Self {
            doc,
            text: TextContext::new(),
            engine: LayoutEngine::new(),
        };
        page.layout();
        page
    }

    fn layout(&mut self) {
        let Self { doc, text, engine } = self;
        let _ = engine.layout_document_incremental(doc, text);
    }

    fn select(&self, selector: &str) -> Vec<NodeId> {
        self.doc
            .query_selector_all(self.doc.root(), selector)
            .expect("valid selector")
    }

    fn move_boxes(&mut self, boxes: &[NodeId], offset: usize) -> usize {
        self.place_boxes(boxes, |index| index + offset)
    }

    fn place_boxes(&mut self, boxes: &[NodeId], left: impl Fn(usize) -> usize) -> usize {
        let doc = &mut self.doc;
        for (index, &node) in boxes.iter().enumerate() {
            let style = format!("left:{}px", left(index));
            let name = LocalName::from("style");
            assert!(doc.set_attr(node, name, NamespaceId::None, None, &style));
        }
        doc.resolve_styles();
        during(|| self.layout())
    }

    fn assert_matches_fresh_layout(&self, nodes: &[NodeId]) {
        let mut fresh = LayoutEngine::new();
        fresh.set_inline_eviction_enabled(false);
        let _ = fresh.layout_document(&self.doc, &mut TextContext::new());
        for &node in nodes {
            let rect = self.engine.bounding_client_rect(node);
            assert!(rect.is_some(), "{node:?}");
            assert_eq!(rect, fresh.bounding_client_rect(node), "{node:?}");
        }
    }
}

fn absolute_boxes(count: usize, content: &str) -> String {
    (0..count)
        .map(|index| format!("<i style='left:{index}px'>{content}</i>"))
        .collect()
}

fn is_attached(tree: &FragmentTree, id: FragmentId) -> bool {
    let mut current = id;
    while let Some(parent) = tree.get(current).and_then(|fragment| fragment.parent) {
        if !tree.children(parent).any(|child| child == current) {
            return false;
        }
        current = parent;
    }
    tree.root() == Some(current)
}

#[test]
fn moving_every_absolute_box_looks_at_one_style_for_each() {
    let count = 200;
    let mut page = Page::new(&absolute_boxes(count, ""));
    let boxes = page.select("i");
    let built = page.engine.boxes().style_count();
    let all = page.engine.boxes().len();
    for (offset, limit, label) in [
        (1000, all, "the first restyle counts the boxes"),
        (0, count, "built"),
        (1000, count, "seen before"),
    ] {
        let steps = page.move_boxes(&boxes, offset);
        assert!(steps <= limit, "{label}: {steps} steps");
        let styles = page.engine.boxes().style_count();
        assert!(styles <= built + count, "{label}: {styles} styles");
        page.assert_matches_fresh_layout(&boxes);
    }
    let steps = page.place_boxes(&boxes, |_| 7);
    assert!(steps <= count, "one shared style: {steps} steps");
}

#[test]
fn moving_boxes_on_every_frame_keeps_only_the_styles_in_use() {
    for (count, content, frames) in [(200, "", 300), (20, "x", 100)] {
        let mut page = Page::new(&absolute_boxes(count, content));
        let boxes = page.select("i");
        let all = page.engine.boxes().len();
        for frame in 1..=frames {
            page.move_boxes(&boxes, frame * count);
            let tree = page.engine.boxes();
            assert_eq!(tree.len(), all, "frame {frame}: the boxes stay");
            let (live, slots) = (tree.live_style_count(), tree.style_count());
            assert!(live <= all, "frame {frame}: {live} styles");
            assert!(slots <= 3 * all, "frame {frame}: {slots} slots");
            let layouts = page.engine.cache.len();
            assert!(layouts <= all, "frame {frame}: {layouts} layouts");
        }
        page.assert_matches_fresh_layout(&boxes);
    }
}

#[test]
fn styles_are_freed_when_their_boxes_share_one_again() {
    let count = 200;
    let mut page = Page::new(&absolute_boxes(count, ""));
    let boxes = page.select("i");
    page.move_boxes(&boxes, 1000);
    page.place_boxes(&boxes, |_| 7);
    let tree = page.engine.boxes();
    let others = tree.len() - count;
    let live = tree.live_style_count();
    assert!(live <= others + 1, "{live} styles are left");
    page.assert_matches_fresh_layout(&boxes);
}

#[test]
fn boxes_beside_one_that_takes_freed_slots_are_reused() {
    let count = 100;
    let mut page = Page::new(&format!("{}<i></i>", "<p>x</p>".repeat(count)));
    let moving = page.select("i");
    let built = page.engine.boxes().style_count();
    for frame in 1..=50 {
        page.move_boxes(&moving, frame);
        let hits = page.engine.last_cache_hits() as usize;
        assert!(hits >= count, "frame {frame}: {hits} boxes are reused");
    }
    let slots = page.engine.boxes().style_count();
    assert!(slots <= built + 1, "{built} -> {slots} slots");
    page.assert_matches_fresh_layout(&page.select("p, i"));
}

#[test]
fn a_restyle_costs_the_boxes_that_it_changes() {
    let [small, large] = [64, 1024].map(|count| {
        let mut page = Page::new(&absolute_boxes(count, ""));
        let boxes = page.select("i");
        let moving = &boxes[..8];
        let first = page.move_boxes(moving, 5000);
        assert!(first >= count, "the first restyle counts the boxes");
        let mut steps = 0;
        for frame in 0..20 {
            let offset = if frame % 2 == 0 { 8 } else { 5000 };
            steps += page.move_boxes(moving, offset);
        }
        steps
    });
    assert!(small > 0, "no lookup was counted");
    assert_eq!(small, large, "16x the boxes must not add steps");
}

#[test]
fn a_freed_style_is_forgotten_before_its_slot_is_reused() {
    let style = |width| BoxStyle {
        width: LengthPctAuto::Px(width),
        ..BoxStyle::default()
    };
    let mut tree = BoxTree::new();
    let old = tree.push_style(style(1.0));
    let old_text = tree.push_style(style(2.0));
    let block = tree.alloc_box(BoxNode::new(BoxKind::Block, None, old));
    tree.cache_inline_text_style(old, old_text);
    tree.cache_computed_style(8, old);
    let new = tree.push_style(style(3.0));
    tree.cache_computed_style(16, new);
    assert_eq!(tree.restyle_boxes(vec![(block, new)]), [block]);
    assert_eq!(tree.live_style_count(), 1);
    assert_eq!(tree.style_id_for_computed(8), None);
    assert_eq!(tree.style_id_for_computed(16), Some(new));
    assert_eq!(tree.inline_text_style(old), None);
    let hash = style(1.0).hash64();
    assert_eq!(tree.find_style_with_hash(&style(1.0), hash), None);
    let reused = [4.0, 5.0].map(|width| tree.push_style(style(width)));
    assert!(reused.contains(&old) && reused.contains(&old_text));
    assert_eq!(tree.style_count(), 3);
    assert!(tree.restyle_boxes(vec![(block, new)]).is_empty());
    assert_eq!(tree.live_style_count(), 1, "unused styles are freed too");
}

#[test]
fn styles_that_share_a_hash_stay_distinct() {
    let style = |width| BoxStyle {
        width: LengthPctAuto::Px(width),
        ..BoxStyle::default()
    };
    let mut tree = BoxTree::new();
    let first = tree.push_style_hashed(style(1.0), 7);
    let other_hash = tree.push_style_hashed(style(3.0), 8);
    let second = tree.push_style_hashed(style(2.0), 7);
    let _ = tree.push_style_hashed(style(2.0), 7);
    assert_eq!(tree.find_style_with_hash(&style(1.0), 7), Some(first));
    assert_eq!(tree.find_style_with_hash(&style(2.0), 7), Some(second));
    assert_eq!(tree.find_style_with_hash(&style(3.0), 8), Some(other_hash));
    assert_eq!(tree.find_style_with_hash(&style(3.0), 7), None);
    assert_eq!(tree.find_style_with_hash(&style(1.0), 9), None);
    tree.clear();
    assert_eq!(tree.find_style_with_hash(&style(1.0), 7), None);
}

#[test]
fn reshaping_many_paragraphs_costs_one_walk_of_the_page() {
    let spacer = "<div style='height:5000px'></div>";
    let paragraph = "<p>text <b>block</b> <span>more</span></p>";
    let [small, large] = [64, 256].map(|count| {
        let body = format!("{spacer}{}", paragraph.repeat(count));
        let mut page = Page::new(&body);
        page.engine.set_inline_eviction_enabled(false);
        let Page { doc, text, engine } = &mut page;
        let mut reshaped = 0;
        let steps = during(|| reshaped = engine.ensure_visible_inline_shaped(doc, text));
        assert_eq!(reshaped, count, "an inline block goes with its paragraph");
        let blocks = page.select("b");
        let tree = page.engine.fragments();
        for &block in &blocks {
            let label = page.doc.links(block).and_then(|links| links.first_child());
            let shaped = label.and_then(|text| tree.inline_fragment_for_node(text));
            assert!(shaped.is_some_and(|id| is_attached(tree, id)), "{block:?}");
        }
        page.assert_matches_fresh_layout(&page.select("p, b, span"));
        steps
    });
    assert!(small > 0);
    assert!(
        large <= small * 5,
        "4x the paragraphs took {small} -> {large} steps"
    );
}

/// Put the page at `y` and shape what is there, as each frame does. This returns the steps and how
/// many texts got their lines.
fn frame_at(page: &mut Page, y: f32) -> (usize, usize) {
    let Page { doc, text, engine } = page;
    engine.set_page_scroll(0.0, y);
    let mut reshaped = 0;
    let steps = during(|| reshaped = engine.ensure_visible_inline_shaped(doc, text));
    (steps, reshaped)
}

#[test]
fn frames_look_for_text_without_lines_once_per_view() {
    const FAR: f32 = 6000.0;
    for count in [500, 2_000] {
        let mut page = Page::new(&"<p>text <span>more</span></p>".repeat(count));
        let (steps, reshaped) = frame_at(&mut page, FAR);
        assert!(steps > count && reshaped > 0, "text comes on screen");
        frame_at(&mut page, FAR);
        assert_eq!(frame_at(&mut page, FAR), (0, 0), "nothing changed");

        let first = page.select("p")[0];
        page.move_boxes(&[first], 1);
        assert!(frame_at(&mut page, FAR).0 > count, "a layout drops lines");
        frame_at(&mut page, FAR);
        assert_eq!(frame_at(&mut page, FAR), (0, 0), "nothing changed");

        page.engine.set_page_scroll(0.0, 0.0);
        page.engine.drop_far_lines();
        assert!(frame_at(&mut page, FAR).1 > 0, "lines went far away");
        let (steps, reshaped) = frame_at(&mut page, FAR / 2.0);
        assert!(steps > 0 && reshaped > 0, "a scroll");
    }
}

#[test]
fn a_layout_that_reuses_nothing_frees_the_last_one_before_it_builds_boxes() {
    let count = 200;
    let mut page = Page::new(&"<p>text</p>".repeat(count));
    page.doc.mark_damage(Damage::CONSTRUCT_BOX);
    page.layout();
    let kept = KEPT_FOR_BUILD.get();
    assert!(
        kept > count,
        "{kept} old boxes to compare with the new ones"
    );
    page.text.fonts.append_fallback_family("Arrived");
    page.doc.mark_damage(Damage::CONSTRUCT_BOX);
    page.layout();
    assert_eq!(KEPT_FOR_BUILD.get(), 0);
    page.assert_matches_fresh_layout(&page.select("p"));
}

#[test]
fn floats_keep_their_lines_only_near_the_screen() {
    let float = "<div class=f style='float:left;width:200px;height:200px'>some words</div>";
    let page = Page::new(&float.repeat(500));
    let floats = page.select(".f");
    let tree = page.engine.fragments();
    let mut kept = 0;
    for &node in &floats {
        let id = tree.fragments_for_node(node)[0];
        let has_lines = !tree.lines_for(tree.get(id).expect("fragment")).is_empty();
        let rect = page.engine.bounding_client_rect(node).expect("box");
        assert!(has_lines || rect.y > 1800.0, "no lines at {}", rect.y);
        kept += usize::from(has_lines);
    }
    assert!(kept < 50, "{kept} of 500 floats have their lines");
    page.assert_matches_fresh_layout(&floats);
}

#[test]
fn the_first_frame_keeps_all_lines_of_a_layout_and_walks_nothing() {
    // Text beside a float cannot lose its lines, as it would be laid out without the float when
    // it gets them back. So a layout can keep any amount of them.
    let paragraph = format!("<p>{}</p>", "some words beside a float ".repeat(12));
    let float = "<div style='float:left;width:50px;height:99999px'></div>";
    let mut page = Page::new(&format!("{float}{}", paragraph.repeat(500)));
    let bytes = page.engine.fragments().text_bytes();
    assert!(bytes > TEXT_BUDGET, "the page has only {bytes} bytes");
    let Page { doc, text, engine } = &mut page;
    let steps = during(|| {
        engine.evict_far_text();
        engine.ensure_visible_inline_shaped(doc, text);
    });
    assert_eq!((steps, engine.fragments().text_bytes()), (0, bytes));
}

#[test]
fn sticky_boxes_far_from_the_screen_cost_a_frame_no_offset() {
    let far = "<div style='height:9000px'></div>";
    let pin = |inset: &str| format!("<h2 style='position:sticky;{inset}:0'>pinned</h2>");
    let sections = |inset: &str| {
        let section = format!("<section>{}<p>text</p></section>", pin(inset));
        section.repeat(20)
    };
    let (top, bottom, pins) = (sections("top"), sections("bottom"), pin("top").repeat(20));
    let table = "<table><tr><th style='position:sticky;top:0'>head</th></tr></table>".repeat(20);
    for (name, body, scroll) in [
        ("below, in sections", format!("{far}{top}"), 0.0),
        ("below, in one block", format!("{far}{pins}"), 0.0),
        ("below, with a bottom", format!("{far}{bottom}"), 0.0),
        ("below, in tables", format!("{far}{table}"), 0.0),
        ("above, in sections", format!("{top}{far}{top}"), 5000.0),
    ] {
        let mut page = Page::new(&body);
        page.engine.set_page_scroll(0.0, scroll);
        let tree = page.engine.fragments();
        assert!(tree.has_evicted(), "{name}: there is nothing to look for");
        let fragments = count_fragments(tree);
        let steps = during(|| {
            page.engine.visit_frames(|_, _, _| true);
        });
        assert_eq!(steps, fragments, "{name}: one step for each fragment");
    }
}

fn count_fragments(tree: &FragmentTree) -> usize {
    let mut stack = Vec::from_iter(tree.root());
    let mut count = 0;
    while let Some(id) = stack.pop() {
        count += 1;
        stack.extend(tree.children(id));
    }
    count
}

#[test]
fn first_layout_looks_up_in_proportion_to_the_page() {
    for (name, open, repeated) in [
        ("flex column", "<div class='column'>", "<div>x</div>"),
        (
            "mixed directions",
            "<div class='rtl'>",
            "<span>abc \u{05D0}\u{05D1} 12</span> ",
        ),
    ] {
        let [small, large] = [64, 256].map(|count| {
            let body = format!("{open}{}</div>", repeated.repeat(count));
            during(|| {
                Page::new(&body);
            })
        });
        assert!(small > 0, "{name}: no lookup was counted");
        assert!(
            large <= small * 5,
            "{name}: 4x the boxes took {small} -> {large} steps"
        );
    }
}
