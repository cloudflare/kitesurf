// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::LayoutEngine;
use markup5ever::LocalName;
use wave_dom::element::NamespaceId;
use wave_dom::Document;
use wave_text::TextContext;

const HEAD: &str = "<!doctype html><html><head><style>\
    body { margin: 0; } p { margin: 0; height: 20px; } td { padding: 0; }\
    .pin { position: sticky; padding-top: 5px; }\
    .port { position: sticky; top: 12px; height: 90px; overflow: auto; }\
    .tall { height: 3000px; }\
    </style></head>";

const MIXED: &str = "<div class='pin' style='top:4px'><div class='port' id='port'>\
    <div class='pin' style='top:6px'><table><tr><td class='pin' style='top:30px'>a</td></tr>\
    <tr><td><p></p></td></tr></table><p></p></div><p></p><p></p><p></p><p></p><p></p></div>\
    <p></p></div>";

struct Page {
    doc: Document,
    text: TextContext,
    engine: LayoutEngine,
}

impl Page {
    fn new(body: &str) -> Self {
        let html = format!("{HEAD}<body>{body}<div class='tall'></div></body></html>");
        let mut doc = Document::from_html(&html);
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

    fn pins(&self) -> Vec<FragmentId> {
        let (doc, tree) = (&self.doc, self.engine.fragments());
        let nodes = doc.query_selector_all(doc.root(), ".pin, .port");
        let first = |node| tree.fragments_for_node(node)[0];
        nodes.expect("pins").into_iter().map(first).collect()
    }

    fn scroll_page(&mut self, y: f32) {
        let root = self.engine.fragments().root().expect("root fragment");
        self.engine.scroll_mut().set(root, point(0.0, y));
    }

    fn scroll_port(&mut self, y: f32) {
        let port = self.doc.query_selector(self.doc.root(), "#port");
        let port = port.expect("valid selector").expect("scroll port");
        let port = self.engine.fragments().fragments_for_node(port)[0];
        self.engine.scroll_mut().set(port, point(0.0, y));
    }

    fn offsets(&self) -> Vec<PhysicalPoint> {
        let (tree, scroll) = (self.engine.fragments(), self.engine.scroll());
        let resolve = |id| compute_sticky_offset(tree, id, scroll);
        self.pins().into_iter().map(resolve).collect()
    }

    fn shifts(&self) -> Vec<f32> {
        self.offsets().iter().map(|offset| offset.y).collect()
    }
}

fn resolves_during(run: impl FnOnce()) -> usize {
    let before = STICKY_RESOLVES.get();
    run();
    STICKY_RESOLVES.get() - before
}

fn nested(depth: usize) -> String {
    let open = (0..depth).map(|level| {
        let top = 10 + 30 * level;
        format!("<div class='pin' style='top:{top}px'>")
    });
    let open: String = open.collect();
    format!("{open}x{}", "</div><p></p>".repeat(depth))
}

#[test]
fn nested_sticky_boxes_resolve_once_for_each_query() {
    for depth in [3, 9] {
        let mut page = Page::new(&nested(depth));
        page.scroll_page(100.0);
        let innermost = *page.pins().last().expect("nested pins");
        let (tree, scroll) = (page.engine.fragments(), page.engine.scroll());
        let offset = resolves_during(|| {
            let _ = compute_sticky_offset(tree, innermost, scroll);
        });
        assert_eq!(offset, depth, "one offset");
        let matrix = resolves_during(|| {
            assert!(absolute_border_rect(tree, innermost, scroll).is_some());
        });
        assert_eq!(matrix, depth, "one matrix");
    }
}

#[test]
fn nested_sticky_boxes_stack_their_offsets() {
    let mut page = Page::new(&nested(3));
    assert_eq!(page.shifts(), [10.0, 20.0, 20.0]);
    page.scroll_page(100.0);
    assert_eq!(page.shifts(), [110.0, 20.0, 20.0]);
    let innermost = *page.pins().last().expect("nested pins");
    let rect = absolute_border_rect(page.engine.fragments(), innermost, page.engine.scroll());
    assert_eq!(rect.expect("innermost rect").y, 60.0);
}

#[test]
fn known_offsets_match_resolving_every_outer_box_again() {
    for body in [nested(6), MIXED.to_owned()] {
        let mut page = Page::new(&body);
        page.scroll_page(130.0);
        if body == MIXED {
            page.scroll_port(35.0);
        }
        let (tree, scroll) = (page.engine.fragments(), page.engine.scroll());
        // Without known offsets each read of an outer box resolves it again, as the definition
        // does. Agreement at every level therefore covers the whole recursion.
        let context = StickyContext { scroll, outer: &[] };
        for id in page.pins() {
            let defined = resolve_sticky_offset(tree, id, context);
            assert_eq!(sticky_offset(tree, id, scroll), defined, "{id:?}");
        }
        let shifts = page.shifts();
        assert!(shifts.iter().all(|&shift| shift != 0.0), "{shifts:?}");
    }
}

#[test]
fn sticky_offsets_after_an_edit_match_a_fresh_layout() {
    let mut page = Page::new(MIXED);
    page.scroll_page(130.0);
    page.scroll_port(35.0);
    let cell = page.doc.query_selector(page.doc.root(), "td.pin");
    let cell = cell.expect("valid selector").expect("sticky cell");
    let before = page.offsets();
    let (name, style) = (LocalName::from("style"), "top:15px");
    let doc = &mut page.doc;
    assert!(doc.set_attr(cell, name, NamespaceId::None, None, style));
    doc.resolve_styles();
    page.layout();
    let edited = page.offsets();
    assert_ne!(edited, before);
    page.engine = LayoutEngine::new();
    page.layout();
    page.scroll_page(130.0);
    page.scroll_port(35.0);
    assert_eq!(edited, page.offsets());
}
