// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Blocks far from the screen lose their children, and get the same layout back when read.

use super::{LayoutEngine, FragmentId};
use crate::fragment::FREE_VISITS;
use crate::geometry::PhysicalRect;
use crate::BoxId;
use markup5ever::LocalName;
use wave_dom::element::NamespaceId;
use wave_dom::{Document, NodeId};
use wave_text::TextContext;

const HEAD: &str = "<!doctype html><html><head><style>\
    body { margin: 0; } .spacer { height: 6000px; } section { margin: 0; }\
    ol { margin: 0; padding-left: 20px; } .f { float: left; width: 40px; height: 40px; }\
    .abs { position: absolute; top: 0; left: 0; width: 10px; height: 10px; }\
    #cnt { counter-reset: x 3; } #cnt span { counter-increment: x; }\
    #cnt p::before { content: counter(x); }\
    </style></head><body>";

const BODY: &str = "<div class='spacer'></div>\
    <section id='lists'><ol start='5' reversed><li>one<ul><li>a</li><li>b</li></ul></li><li>two</li></ol></section>\
    <section id='cnt'><span>a</span><p>read</p></section>\
    <section id='table'><table><tr><td>a</td><td>b</td></tr></table></section>\
    <section id='float'><div class='f'></div><p>beside</p></section>\
    <section id='abs'><div class='abs'></div><p>around</p></section>\
    <section id='margin' style='margin-top:12px'><p style='margin:20px 0'>collapse</p></section>\
    <section id='ruby'><ruby>kan<rt>kan</rt></ruby></section>\
    <section id='later'><div><p>later block</p></div><div><p>second</p></div></section>";

const MORE: &str = "<section><div><p>more block</p></div><div><p>second</p></div></section>";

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

    fn relayout(&mut self) {
        self.doc.resolve_styles();
        let Self { doc, text, engine } = self;
        let _ = engine.layout_document_incremental(doc, text);
    }

    fn select(&self, selector: &str) -> Vec<NodeId> {
        self.doc
            .query_selector_all(self.doc.root(), selector)
            .expect("valid selector")
    }

    fn node(&self, id: &str) -> NodeId {
        self.select(&format!("#{id}"))[0]
    }

    fn fragment(&self, node: NodeId) -> FragmentId {
        self.engine.fragments().fragments_for_node(node)[0]
    }

    fn box_of(&self, node: NodeId) -> BoxId {
        let boxes = self.engine.boxes();
        let mut stack = vec![boxes.root().expect("root")];
        while let Some(id) = stack.pop() {
            if boxes.get(id).is_some_and(|b| b.node_id == Some(node)) {
                return id;
            }
            stack.extend(boxes.children(id));
        }
        panic!("no box for {node:?}");
    }

    fn is_freed(&self, node: NodeId) -> bool {
        self.engine.fragments().is_freed_block(self.fragment(node))
    }

    fn materialize(&mut self, node: NodeId) -> bool {
        let Self { doc, text, engine } = self;
        let changed = engine.ensure_block_materialized(doc, text, node);
        // A block that was not freed can still have text without lines.
        for id in engine.fragments().fragments_for_node(node).to_vec() {
            engine.ensure_inline_shaped(doc, text, id);
        }
        changed
    }

    fn materialize_all(&mut self) {
        for node in self.select("*") {
            self.materialize(node);
        }
    }

    fn rects(&self, node: NodeId) -> Vec<PhysicalRect> {
        self.engine.client_rects(node)
    }

    fn assert_matches(&self, fresh: &Self) {
        let nodes = self.select("*");
        let fresh_nodes = fresh.select("*");
        assert_eq!(nodes.len(), fresh_nodes.len());
        for (node, fresh_node) in nodes.into_iter().zip(fresh_nodes) {
            assert_eq!(self.rects(node), fresh.rects(fresh_node), "{node:?}");
            let text = self.doc.links(node).and_then(|links| links.first_child());
            let fresh_text = fresh
                .doc
                .links(fresh_node)
                .and_then(|links| links.first_child());
            if let (Some(text), Some(fresh_text)) = (text, fresh_text) {
                assert_eq!(self.rects(text), fresh.rects(fresh_text), "{node:?}");
            }
        }
    }

    fn assert_matches_fresh_layout(&self) {
        let mut text = TextContext::new();
        let mut fresh = LayoutEngine::new();
        fresh.set_inline_eviction_enabled(false);
        let _ = fresh.layout_document(&self.doc, &mut text);
        for node in self.select("*") {
            let fresh_rects = fresh.client_rects(node);
            assert_eq!(self.rects(node), fresh_rects, "{node:?}");
        }
    }
}

#[test]
fn freed_blocks_keep_layout_and_free_fragments() {
    let body = format!("{BODY}{}", MORE.repeat(12));
    let mut page = Page::new(&body, true);
    let kept = Page::new(&body, false);
    assert!(page.is_freed(page.node("lists")), "lists is far");
    assert!(page.is_freed(page.node("cnt")), "counters is far");
    assert!(page.is_freed(page.node("table")), "table section is far");
    assert!(
        !page.is_freed(page.node("float")),
        "a float keeps its block"
    );
    assert!(
        !page.is_freed(page.node("abs")),
        "an out-of-flow keeps its block"
    );
    let (freed, all) = (page.engine.fragments().len(), kept.engine.fragments().len());
    assert!(freed * 3 < all, "live fragments {freed} of {all}");
    page.materialize_all();
    page.assert_matches(&kept);
}

#[test]
fn edits_inside_a_freed_block_match_a_fresh_layout() {
    let body = format!(
        "<div class='spacer'></div><section id='far'>\
         <div id='one'><p>first</p></div><div id='two'><p>second</p></div></section>"
    );
    let mut page = Page::new(&body, true);
    let far = page.node("far");
    assert!(page.is_freed(far));
    let child = page
        .doc
        .create_element(LocalName::from("div"), NamespaceId::Html, None);
    let text = page.doc.create_text("new");
    assert!(page.doc.append_child(child, text));
    assert!(page.doc.append_child(far, child));
    page.relayout();
    page.materialize_all();
    page.assert_matches_fresh_layout();
    let two = page.node("two");
    page.doc.remove_node(two);
    page.relayout();
    page.materialize_all();
    page.assert_matches_fresh_layout();
    let one = page.node("one");
    let style = LocalName::from("style");
    assert!(page
        .doc
        .set_attr(one, style, NamespaceId::None, None, "height:120px"));
    page.relayout();
    page.materialize_all();
    page.assert_matches_fresh_layout();
}

#[test]
fn a_text_edit_in_a_freed_block_matches_a_fresh_layout() {
    let body = "<div class='spacer'></div><section id='far'>\
                <p id='p' style='width:30px'>one</p><p>two</p></section>";
    let mut page = Page::new(body, true);
    let far = page.node("far");
    assert!(page.is_freed(far));
    let p = page.node("p");
    let text = page
        .doc
        .links(p)
        .and_then(|links| links.first_child())
        .expect("text");
    assert!(page.doc.set_text(text, "one two three"));
    page.relayout();
    page.materialize_all();
    page.assert_matches_fresh_layout();
}

#[test]
fn two_text_edits_in_a_freed_block_match_a_fresh_layout() {
    let body = "<div class='spacer'></div><section id='far'>\
                <p id='p' style='width:30px'>one</p><p>two</p></section>";
    let mut page = Page::new(body, true);
    let far = page.node("far");
    assert!(page.is_freed(far));
    let p = page.node("p");
    let text = page
        .doc
        .links(p)
        .and_then(|links| links.first_child())
        .expect("text");
    assert!(page.doc.set_text(text, "one two three"));
    page.relayout();
    assert!(!page.is_freed(far), "the block is laid out again");
    page.materialize_all();
    page.assert_matches_fresh_layout();
    assert!(page.doc.set_text(text, "one two three four five"));
    page.relayout();
    assert!(!page.is_freed(far), "the block stays laid out");
    page.materialize_all();
    page.assert_matches_fresh_layout();
}

#[test]
fn reads_after_freeing_match_a_fresh_layout_with_reused_ids() {
    let mut page = Page::new(BODY, true);
    let kept = Page::new(BODY, false);
    let first = page.node("lists");
    assert!(page.materialize(first));
    let later = page.node("later");
    page.materialize(later);
    page.materialize_all();
    page.assert_matches(&kept);
}

#[test]
fn a_read_of_the_page_lays_out_no_freed_block() {
    let mut page = Page::new(&format!("{BODY}{}", MORE.repeat(12)), true);
    let (before, body) = (page.engine.fragments().len(), page.select("body")[0]);
    assert!(!page.materialize(body));
    assert_eq!(page.engine.fragments().len(), before);
}

#[test]
fn blocks_that_reads_laid_out_are_freed_again_and_read_the_same() {
    let words = "lorem ipsum dolor sit amet ".repeat(40);
    let row = format!("<section><div><p>{words}</p></div><div><p>{words}</p></div></section>");
    let body = format!("<div class='spacer'></div>{}", row.repeat(300));
    let (mut page, kept) = (Page::new(&body, true), Page::new(&body, false));
    let before = page.engine.fragments().len();
    let texts = page.select("p");
    for _ in 0..2 {
        for &node in &texts {
            page.engine.evict_far_text();
            page.materialize(node);
            assert_eq!(page.rects(node), kept.rects(node), "{node:?}");
        }
        page.engine.drop_far_lines();
        assert_eq!(page.engine.fragments().len(), before, "freed again");
    }
    page.materialize_all();
    page.assert_matches(&kept);
}

#[test]
fn freeing_table_blocks_drops_their_box_caches() {
    let body = format!("{BODY}{}", MORE.repeat(12));
    let mut page = Page::new(&body, true);
    let table = page.node("table");
    assert!(page.is_freed(table), "table section is far");
    let cell = page.select("#table td")[0];
    let box_id = page.box_of(cell);
    assert!(!page.engine.cache.measures.has_box_answers(box_id));
    assert!(!page.engine.cache.prepared.has_box(box_id));
    let kept = Page::new(&body, false);
    let kept_box = kept.box_of(cell);
    assert!(kept.engine.cache.measures.has_box_answers(kept_box));
    let cell = page.select("#table td")[0];
    let _ = page.materialize(cell);
    assert!(
        !page.is_freed(page.node("table")),
        "the block is laid out again"
    );
    for (node, kept_node) in page
        .select("#table *")
        .into_iter()
        .zip(kept.select("#table *"))
    {
        assert_eq!(page.rects(node), kept.rects(kept_node), "{node:?}");
    }
}

fn far_table(rows: usize, table_style: &str, cell_style: &str, row_style: &str) -> String {
    let mut body = String::from("<div class='spacer'></div>");
    body.push_str(&format!("<table style='{table_style}'>"));
    for i in 0..rows {
        body.push_str(&format!(
            "<tr style='{row_style}'><td style='{cell_style}'><p>a{i}</p><p>b{i}</p></td>\
             <td style='{cell_style}'><p>c{i}</p><p>d{i}</p></td></tr>"
        ));
    }
    body.push_str("</table>");
    body
}

fn far_cell_paragraph(page: &Page) -> (NodeId, NodeId) {
    let cells = page.select("td");
    let idx = cells
        .iter()
        .position(|&cell| page.is_freed(cell))
        .expect("a far cell is freed");
    let paragraphs = page
        .doc
        .query_selector_all(cells[idx], "p")
        .expect("valid selector");
    (cells[idx], paragraphs[0])
}

#[test]
fn far_table_cells_free_their_children_and_read_back_the_same() {
    let body = far_table(40, "", "vertical-align: top", "");
    let mut page = Page::new(&body, true);
    let kept = Page::new(&body, false);
    let (cell, paragraph) = far_cell_paragraph(&page);
    assert!(page.is_freed(cell), "a far cell loses its children");
    let cells = page.select("td");
    let idx = cells.iter().position(|&c| c == cell).expect("the cell");
    let kept_cell = kept.select("td")[idx];
    let kept_paragraph = kept
        .doc
        .query_selector_all(kept_cell, "p")
        .expect("valid selector")[0];
    page.materialize(paragraph);
    assert_eq!(page.rects(paragraph), kept.rects(kept_paragraph));
    page.materialize_all();
    page.assert_matches(&kept);
}

#[test]
fn a_middle_aligned_cell_in_a_stretched_row_keeps_its_children() {
    let body = far_table(40, "", "vertical-align: middle", "height: 120px");
    let mut page = Page::new(&body, true);
    let kept = Page::new(&body, false);
    let cells = page.select("td");
    assert!(
        cells
            .iter()
            .any(|&cell| page.rects(cell).iter().any(|rect| rect.y > 6000.0)),
        "cells reach past the band"
    );
    assert!(
        cells.iter().all(|&cell| !page.is_freed(cell)),
        "a cell that its row shifts keeps its children"
    );
    page.materialize_all();
    page.assert_matches(&kept);
}

#[test]
fn far_border_collapsed_cells_free_and_read_back_the_same() {
    let body = far_table(
        40,
        "border-collapse: collapse",
        "vertical-align: top; border: 1px solid black; padding: 2px",
        "",
    );
    let mut page = Page::new(&body, true);
    let kept = Page::new(&body, false);
    let (cell, paragraph) = far_cell_paragraph(&page);
    assert!(page.is_freed(cell), "a far cell loses its children");
    let cells = page.select("td");
    let idx = cells.iter().position(|&c| c == cell).expect("the cell");
    let kept_cell = kept.select("td")[idx];
    let kept_paragraph = kept
        .doc
        .query_selector_all(kept_cell, "p")
        .expect("valid selector")[0];
    page.materialize(paragraph);
    assert_eq!(page.rects(paragraph), kept.rects(kept_paragraph));
    page.materialize_all();
    page.assert_matches(&kept);
}
#[test]
fn nested_freed_blocks_visit_each_node_twice() {
    let body = "<div class='spacer'></div>\
        <section id='far'><span>a</span>one\
        <div><span>b</span>two\
        <div><span>c</span>three\
        <div><span>d</span>four\
        <div><span>e</span>five</div></div></div></div></section>";
    let kept = Page::new(body, false);
    FREE_VISITS.with(|count| count.set(0));
    let mut page = Page::new(body, true);
    let far = page.node("far");
    assert!(page.is_freed(far), "the outer block is far");
    let mut stack = vec![far];
    let mut nodes = 0usize;
    while let Some(node) = stack.pop() {
        nodes += 1;
        wave_dom::flat_tree::for_each_flat_child(&page.doc, node, |child| stack.push(child));
    }
    let visits = FREE_VISITS.with(std::cell::Cell::get);
    assert!(
        visits as usize <= 2 * nodes,
        "{visits} visits for {nodes} nodes"
    );
    page.materialize_all();
    page.assert_matches(&kept);
}
