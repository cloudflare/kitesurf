// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::fragment::FragmentPayload;
use crate::geometry::{PhysicalPoint, PhysicalRect};
use crate::{lookup_steps, FragmentId, LayoutEngine};
use wave_dom::{Document, NodeId};
use wave_text::TextContext;

const HEAD: &str = "<!doctype html><html><head><style>\
    body { margin: 0; } p { margin: 0; } b { display: inline-block; text-align: center; }\
    #port { height: 200px; overflow: auto; }\
    </style></head><body><div style='height:5000px'></div>";

const PARAGRAPH: &str = "<p>text <b>one<br>longer</b> <span>more</span></p>";

struct Page {
    doc: Document,
    text: TextContext,
    engine: LayoutEngine,
}

impl Page {
    fn new(body: &str, evict: bool) -> Self {
        let mut doc = Document::from_html(&format!("{HEAD}{body}</body></html>"));
        doc.resolve_styles();
        let (mut text, mut engine) = (TextContext::new(), LayoutEngine::new());
        engine.set_inline_eviction_enabled(evict);
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
        Self { doc, text, engine }
    }

    fn select(&self, selector: &str) -> Vec<NodeId> {
        let nodes = self.doc.query_selector_all(self.doc.root(), selector);
        nodes.expect("valid selector")
    }

    fn fragment(&self, node: NodeId) -> FragmentId {
        self.engine.fragments().fragments_for_node(node)[0]
    }

    fn is_evicted(&self, node: NodeId) -> bool {
        let fragment = self.engine.fragments().get(self.fragment(node));
        let payload = fragment.expect("fragment").payload();
        matches!(payload, FragmentPayload::EvictedInline { .. })
    }

    fn shape(&mut self, node: NodeId) -> bool {
        let id = self.fragment(node);
        let Self { doc, text, engine } = self;
        engine.ensure_inline_shaped(doc, text, id)
    }

    fn assert_matches_page_without_eviction(&self, body: &str) {
        let fresh = Self::new(body, false);
        let nodes = self.select("p, b, span").into_iter();
        for (node, fresh_node) in nodes.zip(fresh.select("p, b, span")) {
            assert_eq!(self.rects(node), fresh.rects(fresh_node), "{node:?}");
        }
    }

    fn rects(&self, node: NodeId) -> [PhysicalRect; 2] {
        let label = self.doc.links(node).and_then(|links| links.first_child);
        let rect = |node| self.engine.bounding_client_rect(node).expect("rect");
        [rect(node), rect(label.expect("text"))]
    }
}

#[test]
fn shaping_each_paragraph_in_turn_costs_its_own_depth() {
    let [small, large] = [64, 256].map(|count| {
        let body = PARAGRAPH.repeat(count);
        let mut page = Page::new(&body, true);
        let paragraphs = page.select("p");
        let steps = lookup_steps::during(|| {
            for &paragraph in &paragraphs {
                assert!(page.shape(paragraph), "{paragraph:?}");
            }
        });
        page.assert_matches_page_without_eviction(&body);
        steps
    });
    assert!(small > 0);
    assert!(
        large <= small * 5,
        "4x the paragraphs took {small} -> {large} steps"
    );
}

#[test]
fn shaping_an_inline_block_lays_out_its_paragraph_and_no_other() {
    let body = PARAGRAPH.repeat(3);
    let mut page = Page::new(&body, true);
    let (paragraphs, blocks) = (page.select("p"), page.select("b"));
    let evicted = page.fragment(blocks[1]);
    assert!(page.shape(blocks[1]));
    let (tree, shaped) = (page.engine.fragments(), page.fragment(blocks[1]));
    assert!(tree.is_detached(evicted) && !tree.is_detached(shaped));
    let shaped = paragraphs.iter().map(|&node| !page.is_evicted(node));
    assert_eq!(shaped.collect::<Vec<_>>(), [false, true, false]);
    assert!(!page.shape(paragraphs[1]), "already shaped");
    page.shape(paragraphs[0]);
    page.shape(paragraphs[2]);
    page.assert_matches_page_without_eviction(&body);
}

#[test]
fn shaping_inside_a_scrolled_box_matches_a_page_without_eviction() {
    let body = format!("<div id='port'>{}</div>", PARAGRAPH.repeat(120));
    let mut page = Page::new(&body, true);
    let port = page.fragment(page.select("#port")[0]);
    let scrolled = PhysicalPoint { x: 0.0, y: 900.0 };
    page.engine.scroll_mut().set(port, scrolled);
    for paragraph in page.select("p") {
        page.shape(paragraph);
        assert!(!page.is_evicted(paragraph), "{paragraph:?}");
    }
    let top = PhysicalPoint::default();
    page.engine.scroll_mut().set(port, top);
    page.assert_matches_page_without_eviction(&body);
}
