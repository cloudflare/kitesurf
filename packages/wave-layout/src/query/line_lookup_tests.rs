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
    .columns { columns: 2; width: 90px; } .skipped { content-visibility: hidden; }\
    .drop::first-letter { float: left; }\
    </style></head><body>";

const MIXED: &str = "<div class='columns'><p><span id='across'>one two three four five six seven \
    eight nine ten eleven</span> <b>twelve</b></p></div>\
    <p>ruby <ruby>base <span>of <b>it</b></span><rt>over <em>it</em></rt></ruby> end</p>\
    <div class='skipped'>unseen <span>text <b>box</b></span></div>\
    <details><summary>shown</summary>closed <span>text <b>box</b></span></details>\
    <p class='edit'>text <b>block <b>inner</b></b> <span>a <em>b</em></span></p>\
    <div class='row'><div>one <b>two</b></div><p>three</p><i>four</i></div>\
    <div class='column'><p>five <span>six</span></p><div class='row'><p>seven</p></div></div>\
    <div class='grid'><p>eight</p><div>nine <b>ten</b></div>\
    <div class='row'><p>x</p></div></div><table><caption>eleven</caption>\
    <tr><td class='pin'>twelve <b>y</b></td><td>z</td></tr></table>\
    <div class='table'>loose <b>cell</b></div><div class='pin'>pinned <b>atom</b></div>\
    <div class='left'>floated <span>text</span></div>\
    <p>beside <span class='rel'>r<i>s</i></span></p>\
    <div><a>before<div>split <span>link</span></div>after</a></div>\
    <p class='drop'>Drop <span>cap</span></p>";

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

    fn first_child(&self, node: NodeId) -> NodeId {
        let child = self.doc.links(node).and_then(|links| links.first_child());
        child.expect("child node")
    }

    fn read_every_link(&self) -> usize {
        let (tree, scroll) = (self.engine.fragments(), self.engine.scroll());
        let links = self.select("a");
        lookup_steps::during(|| {
            for &link in &links {
                let _ = bounding_client_rect(tree, link, scroll);
                let _ = inline_line_rects(tree, link, scroll);
                let space = self.first_child(link);
                assert_eq!(text_node_rect(tree, space, scroll), None);
            }
        })
    }

    fn read_every_label(&self) -> usize {
        let (tree, scroll) = (self.engine.fragments(), self.engine.scroll());
        let cards = self.select("a div").into_iter();
        let labels: Vec<NodeId> = cards.map(|card| self.first_child(card)).collect();
        lookup_steps::during(|| {
            for &label in &labels {
                let _ = bounding_client_rect(tree, label, scroll);
            }
        })
    }
}

/// Every node that a search of the whole tree would find in some line, with the fragment that
/// holds the line. A lookup by node has to give all of those, as a column can cut a node in two.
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
    let holders: Vec<FragmentId> = found.iter().map(|(_, holder)| *holder).collect();
    for (node, holder) in &found {
        let name = page.doc.text(*node).unwrap_or("element");
        let lookup = fragments_with_lines_for(tree, *node);
        let in_tree = lookup.iter().all(|id| holders.contains(id));
        let known = in_tree && lookup.contains(holder);
        assert!(known, "{stage}: {node:?} {name} gives {lookup:?}");
    }
}

fn assert_columns_cut_a_node(page: &Page, stage: &str) {
    let (tree, scroll) = (page.engine.fragments(), page.engine.scroll());
    let across = page.select("#across")[0];
    let pieces = fragments_with_lines_for(tree, across);
    assert!(pieces.len() > 1, "{stage}: a fragment for each column");
    let text = page.first_child(across);
    let all = union_rects(client_rects(tree, text, scroll).into_iter());
    assert_eq!(text_node_rect(tree, text, scroll), all, "{stage}");
}

#[test]
fn every_node_in_a_line_is_found_without_searching_the_tree() {
    let mut page = Page::new(MIXED, true);
    assert_lookups_find_every_line(&page, "first layout");
    assert_columns_cut_a_node(&page, "first layout");
    for (index, width) in ["300px", "120px"].into_iter().enumerate() {
        let edited = page.select(".edit")[0];
        let (name, style) = (LocalName::from("style"), format!("width:{width}"));
        let Page { doc, text, engine } = &mut page;
        assert!(doc.set_attr(edited, name, NamespaceId::None, None, &style));
        doc.resolve_styles();
        let _ = engine.layout_document_incremental(doc, text);
        assert!(engine.last_cache_hits() > 0, "clean boxes are copied");
        assert_lookups_find_every_line(&page, &format!("edit {index}"));
        assert_columns_cut_a_node(&page, &format!("edit {index}"));
    }
}

#[test]
fn an_inline_block_has_one_rect_after_its_layout_is_copied() {
    let mut page = Page::new("<p>text <b>block</b></p><p class='edit'>text</p>", false);
    let block = page.select("b")[0];
    let rects = |page: &Page| client_rects(page.engine.fragments(), block, page.engine.scroll());
    let before = rects(&page);
    assert_eq!(before.len(), 1);
    let edited = page.select(".edit")[0];
    let Page { doc, text, engine } = &mut page;
    let style = LocalName::from("style");
    assert!(doc.set_attr(edited, style, NamespaceId::None, None, "width:90px"));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(doc, text);
    assert!(
        engine.last_cache_hits() > 0,
        "the first paragraph is copied"
    );
    assert_eq!(rects(&page), before);
}

#[test]
fn reshaped_text_is_found_without_searching_the_tree() {
    let body = format!("<div style='height:5000px'></div>{MIXED}");
    let mut page = Page::new(&body, true);
    let shaped = nodes_in_lines(page.engine.fragments()).len();
    page.engine.set_inline_eviction_enabled(false);
    let Page { doc, text, engine } = &mut page;
    assert!(engine.ensure_visible_inline_shaped(doc, text) > 0);
    assert_lookups_find_every_line(&page, "reshaped");
    let all = nodes_in_lines(page.engine.fragments()).len();
    assert!(shaped * 2 < all, "{shaped} of {all} were not evicted");
}

#[test]
fn a_link_around_a_block_is_read_without_visiting_the_page() {
    let page = Page::new(&CARD.repeat(256), false);
    assert_eq!(page.read_every_link(), 0, "links");
    assert_eq!(page.read_every_label(), 0, "no text is evicted");
    for link in page.select("a") {
        let lookup = fragments_with_lines_for(page.engine.fragments(), link);
        assert!(lookup.is_empty(), "{link:?} gives {lookup:?}");
    }
    let spacer = "<div style='height:5000px'></div>";
    let [small, large] = [64, 256].map(|count| {
        let page = Page::new(&format!("{spacer}{}", CARD.repeat(count)), true);
        assert_eq!(page.read_every_link(), 0, "blocks place the links");
        page.read_every_label()
    });
    assert!(small > 0);
    assert!(
        large <= small * 5,
        "4x the labels took {small} -> {large} steps"
    );
}
