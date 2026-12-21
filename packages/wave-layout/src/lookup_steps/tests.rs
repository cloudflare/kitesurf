// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::during;
use crate::box_tree::BoxTree;
use crate::fragment::FragmentTree;
use crate::style_extract::{BoxStyle, LengthPctAuto};
use crate::{FragmentId, LayoutEngine};
use markup5ever::LocalName;
use wave_dom::element::NamespaceId;
use wave_dom::{Document, NodeId};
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
        let doc = &mut self.doc;
        for (index, &node) in boxes.iter().enumerate() {
            let style = format!("left:{}px", index + offset);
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

#[test]
fn moving_every_absolute_box_looks_at_one_style_for_each() {
    let count = 200;
    let body: String = (0..count)
        .map(|index| format!("<i style='left:{index}px'></i>"))
        .collect();
    let mut page = Page::new(&body);
    let boxes = page.select("i");
    let built = page.engine.boxes().style_count();
    for (offset, label) in [(1000, "new styles"), (0, "built"), (1000, "seen before")] {
        let steps = page.move_boxes(&boxes, offset);
        assert!(steps <= count, "{label}: {steps} steps");
        let styles = page.engine.boxes().style_count();
        assert_eq!(styles, built + count, "{label}: one style per position");
        page.assert_matches_fresh_layout(&boxes);
    }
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
