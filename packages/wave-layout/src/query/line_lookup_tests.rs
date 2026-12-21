// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::{lookup_steps, LayoutEngine};
use markup5ever::LocalName;
use wave_dom::element::NamespaceId;
use wave_dom::Document;
use wave_text::TextContext;

const HEAD: &str = "<!doctype html><html><head><style>\
    body { margin: 0; } b { display: inline-block; } .pin { position: sticky; top: 0; }\
    .row { display: flex; } .column { display: flex; flex-direction: column; }\
    .grid { display: grid; grid-template-columns: 1fr 1fr; } .table { display: table; }\
    .rel { position: relative; } i { position: absolute; } .left { float: left; }\
    </style></head><body>";

const MIXED: &str = "<p class='edit'>text <b>block <b>inner</b></b> <span>a <em>b</em></span></p>\
    <div class='row'><div>one <b>two</b></div><p>three</p><i>four</i></div>\
    <div class='column'><p>five <span>six</span></p><div class='row'><p>seven</p></div></div>\
    <div class='grid'><p>eight</p><div>nine <b>ten</b></div>\
    <div class='row'><p>x</p></div></div><table><caption>eleven</caption>\
    <tr><td class='pin'>twelve <b>y</b></td><td>z</td></tr></table>\
    <div class='table'>loose <b>cell</b></div><div class='pin'>pinned <b>atom</b></div>\
    <div class='left'>floated <span>text</span></div>\
    <p>beside <span class='rel'>r<i>s</i></span></p>\
    <div><a>before<div>split <span>link</span></div>after</a></div>";

const CARD: &str = "<a>\n<div>card</div>\n</a>";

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

    fn read_every_link(&self) -> usize {
        let (tree, scroll) = (self.engine.fragments(), self.engine.scroll());
        let links = self.select("a");
        lookup_steps::during(|| {
            for &link in &links {
                let _ = bounding_client_rect(tree, link, scroll);
                let _ = inline_line_rects(tree, link, scroll);
                let space = self.doc.links(link).and_then(|links| links.first_child);
                assert_eq!(text_node_rect(tree, space.expect("text"), scroll), None);
            }
        })
    }
}

/// Every node that a search of the whole tree would find in some line, with the fragment that
/// holds the line. A lookup by node has to give such a fragment for each of them.
fn nodes_in_lines(tree: &FragmentTree) -> Vec<(NodeId, FragmentId)> {
    let mut found = Vec::new();
    let mut stack = vec![tree.root().expect("root fragment")];
    while let Some(id) = stack.pop() {
        stack.extend(tree.children(id));
        let lines = tree.lines_for(tree.get(id).expect("fragment")).iter();
        for item in lines.flat_map(|line| tree.line_items(line)) {
            let node = match item {
                LineItem::TextRun { node_id, .. } => *node_id,
                LineItem::InlineBoxDecoration { node_id, .. } => *node_id,
                LineItem::AtomicBox { fragment_id, .. } => {
                    tree.get(*fragment_id).and_then(|atom| atom.node_id)
                }
            };
            found.extend(node.map(|node| (node, id)));
        }
    }
    found
}

fn assert_lookups_find_every_line(page: &Page, stage: &str) {
    let tree = page.engine.fragments();
    let found = nodes_in_lines(tree);
    assert!(found.len() > 30, "{stage}: only {} nodes", found.len());
    for (node, _) in &found {
        let name = page.doc.text(*node).unwrap_or("element");
        let lookup = fragment_with_lines_for(tree, *node);
        let known = lookup.is_some_and(|id| found.contains(&(*node, id)));
        assert!(known, "{stage}: {node:?} {name} gives {lookup:?}");
    }
}

#[test]
fn every_node_in_a_line_is_found_without_searching_the_tree() {
    let mut page = Page::new(MIXED, true);
    assert_lookups_find_every_line(&page, "first layout");
    for (index, width) in ["300px", "120px"].into_iter().enumerate() {
        let edited = page.select(".edit")[0];
        let (name, style) = (LocalName::from("style"), format!("width:{width}"));
        let Page { doc, text, engine } = &mut page;
        assert!(doc.set_attr(edited, name, NamespaceId::None, None, &style));
        doc.resolve_styles();
        let _ = engine.layout_document_incremental(doc, text);
        assert!(engine.last_cache_hits() > 0, "clean boxes are copied");
        assert_lookups_find_every_line(&page, &format!("edit {index}"));
    }
}

#[test]
fn reshaped_text_is_found_without_searching_the_tree() {
    let body = format!("<div style='height:5000px'></div>{MIXED}");
    let mut page = Page::new(&body, true);
    let shaped = nodes_in_lines(page.engine.fragments()).len();
    assert!(shaped < 10, "only text beside the float stays shaped");
    page.engine.set_inline_eviction_enabled(false);
    let Page { doc, text, engine } = &mut page;
    assert!(engine.ensure_visible_inline_shaped(doc, text) > 0);
    assert_lookups_find_every_line(&page, "reshaped");
}

#[test]
fn a_link_around_a_block_is_read_without_visiting_the_page() {
    let page = Page::new(&CARD.repeat(256), false);
    assert_eq!(page.read_every_link(), 0, "no text is evicted");
    for link in page.select("a") {
        assert_eq!(fragment_with_lines_for(page.engine.fragments(), link), None);
    }
    let spacer = "<div style='height:5000px'></div>";
    let [small, large] = [64, 256].map(|count| {
        let page = Page::new(&format!("{spacer}{}", CARD.repeat(count)), true);
        page.read_every_link()
    });
    assert!(small > 0);
    assert!(
        large <= small * 5,
        "4x the links took {small} -> {large} steps"
    );
}
