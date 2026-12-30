// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Blocks far from the screen lose their children, and get the same layout back when read.

use super::{LayoutEngine, FragmentId};
use crate::fc::inline::{render_line_calls, reset_render_line_calls};
use crate::fragment::{FragmentPayload::EvictedInline, FragmentTree, FREE_VISITS};
use crate::geometry::{PhysicalPoint, PhysicalRect};
use crate::BoxId;
use markup5ever::LocalName;
use wave_dom::element::NamespaceId;
use wave_dom::{Document, NodeId, NodeKind};
use wave_text::TextContext;

const HEAD: &str = "<!doctype html><html><head><style>\
    body { margin: 0; } .spacer { height: 6000px; } section { margin: 0; }\
    ol { margin: 0; padding-left: 20px; } .f { float: left; width: 40px; height: 40px; }\
    .abs { position: absolute; top: 0; left: 0; width: 10px; height: 10px; }\
    #cnt { counter-reset: x 3; } #cnt span { counter-increment: x; }\
    #cnt p::before { content: counter(x); }\
    #c { container-type: inline-size; width: 120px; }\
    @container (min-width: 100px) { #c p { color: red; } }\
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

    /// A block that was not freed can still have text without lines, and like for a script that
    /// reads its rects, a text in an anonymous block needs those too.
    fn materialize(&mut self, node: NodeId) -> bool {
        let changed = self.materialize_block(node);
        self.shape(node);
        if let Some(text) = self.text_child(node) {
            self.shape(text);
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

    fn settle_containers(&mut self) {
        for _ in 0..8 {
            let sizes: Vec<_> = self
                .doc
                .size_container_nodes()
                .into_iter()
                .filter_map(|node| {
                    let tree = self.engine.fragments();
                    let id = *tree.fragments_for_node(node).first()?;
                    let rect = tree.get(id)?.content_rect(tree);
                    Some((node, rect.width, rect.height))
                })
                .collect();
            let changed = self.doc.set_container_sizes(&sizes);
            if changed.is_empty() {
                return;
            }
            self.doc.restyle_for_container_sizes(&changed);
            self.relayout();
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
fn a_far_container_keeps_its_fragment_and_size() {
    let paragraphs = "<p>line of text</p>".repeat(300);
    let body = format!(
        "<div id='top'>{paragraphs}</div>\
         <section id='kept'>\
         <div id='box'><div id='c'><p>inside</p><p>second</p></div><div><p>x</p><p>y</p></div></div>\
         <div id='sib'><p>free</p><p>second</p></div></section>"
    );
    let mut page = Page::new(&body, true);
    let container = page.node("c");
    let holder = page.node("box");
    let sib = page.node("sib");
    assert!(!page.is_freed(container), "the container keeps its block");
    assert!(
        !page.is_freed(holder),
        "the block holding it keeps its block"
    );
    assert!(page.is_freed(sib), "a block without a container is freed");
    page.settle_containers();
    let size = page.doc.container_size(container);
    assert!(size.is_some(), "the container has a size");
    let top = page.node("top");
    let text = page
        .doc
        .query_selector(top, "p")
        .expect("valid selector")
        .and_then(|p| page.doc.links(p).and_then(|links| links.first_child()))
        .expect("text");
    assert!(page.doc.set_text(text, "edited line"));
    page.relayout();
    assert!(!page
        .engine
        .fragments()
        .fragments_for_node(container)
        .is_empty());
    assert_eq!(page.doc.container_size(container), size);
    assert!(!page.is_freed(holder));
    assert!(page.is_freed(sib), "the plain sibling stays freed");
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
fn a_freed_block_keeps_its_text_sizes_when_boxes_before_it_come_and_go() {
    let body = "<div id='top'><b>a</b></div><div class='spacer'></div><section id='far'>\
                <p style='width:30px'>one two three four</p><p>two</p>\
                <p style='width:30px'>one two</p><p>four</p></section>";
    let mut page = Page::new(body, true);
    assert!(page.is_freed(page.node("far")));
    let top = page.node("top");
    for display in ["display:flex", "display:none", "display:block"] {
        let style = LocalName::from("style");
        assert!(page
            .doc
            .set_attr(top, style, NamespaceId::None, None, display));
        page.relayout();
        assert!(page.is_freed(page.node("far")), "{display}");
    }
    let style = LocalName::from("style");
    assert!(page
        .doc
        .set_attr(top, style, NamespaceId::None, None, "display:none"));
    page.relayout();
    page.materialize_all();
    page.assert_matches_fresh_layout();
}

#[test]
fn a_block_edited_while_freed_has_the_new_text_after_it_is_freed_again() {
    let body = "<div id='top'>a</div><div class='spacer'></div><section id='far'>\
                <p id='p' style='width:30px'>one</p><p>two</p></section>";
    let mut page = Page::new(body, true);
    let far = page.node("far");
    assert!(page.is_freed(far));
    let p = page.node("p");
    let links = page.doc.links(p);
    let text = links.and_then(|links| links.first_child()).expect("text");
    assert!(page.doc.set_text(text, "one two three"));
    page.relayout();
    assert!(!page.is_freed(far), "the block is laid out again");
    page.engine.evict_far_text();
    let top = page.node("top");
    let style = LocalName::from("style");
    assert!(page
        .doc
        .set_attr(top, style, NamespaceId::None, None, "height:120px"));
    page.relayout();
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

/// One block with more text than the budget stays while a script reads the nodes in it.
#[test]
fn reads_in_one_large_block_lay_it_out_once() {
    let words = "lorem ipsum dolor sit amet ".repeat(40);
    let rows = format!("<p>{words}</p>").repeat(1200);
    let body = format!("<div class='spacer'></div><section id='far'>{rows}</section>");
    let (mut page, kept) = (Page::new(&body, true), Page::new(&body, false));
    let all = kept.engine.fragments().text_bytes();
    assert!(all > 2 * crate::far_text::TEXT_BUDGET, "only {all} bytes");
    assert!(page.is_freed(page.node("far")));
    let mut layouts = 0;
    for node in page.select("p").into_iter().step_by(40) {
        page.engine.evict_far_text();
        layouts += usize::from(page.materialize(node));
        assert_eq!(page.rects(node), kept.rects(node), "{node:?}");
    }
    assert_eq!(layouts, 1);
}

#[test]
fn reads_in_one_section_keep_it_when_older_text_goes_over_budget() {
    let words = "lorem ipsum dolor sit amet ".repeat(40);
    let section = format!(
        "<section><p>{words}</p><p>{words}</p><p>{words}</p>\
        <p>{words}</p><p>{words}</p></section>"
    );
    let body = format!("<div class='spacer'></div>{}", section.repeat(70));
    let (mut page, kept) = (Page::new(&body, true), Page::new(&body, false));
    let all = kept.engine.fragments().text_bytes();
    assert!(all > 2 * crate::far_text::TEXT_BUDGET, "only {all} bytes");
    let texts = page.select("p");
    let mut layouts = 0;
    for &node in &texts {
        page.engine.evict_far_text();
        layouts += usize::from(page.materialize(node));
    }
    assert_eq!(layouts, texts.len() / 5, "one layout per section");
    for &node in &texts {
        assert_eq!(page.rects(node), kept.rects(node), "{node:?}");
    }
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

const FEATURE_STYLE: &str = "\
    p { margin: 0; width: 240px; } section { margin: 0; }\
    .pad { padding: 2px 4px; border: 1px solid black; } .rel { position: relative; top: 2px; left: 3px; }\
    .sup { vertical-align: super; } .indent { text-indent: 14px; } .center { text-align: center; } .rtl { direction: rtl; }\
    .pre { white-space: pre; } .f { float: left; width: 30px; height: 30px; } .ib { display: inline-block; width: 24px; height: 18px; }\
    ul { margin: 0; padding-left: 18px; } .first::first-letter { font-weight: bold; } .fl::first-line { font-weight: bold; }\
    .abs { position: absolute; top: 0; left: 0; }";

fn feature_blocks() -> String {
    let w = "words that wrap over several lines of the paragraph ";
    format!(
        "<section><p>{w}{w}</p><p>2</p></section><section><p>text <a href='#'>a</a> <code>c</code></p><p>2</p></section><section><p>one<br>two<wbr>three</p><p>2</p></section><section><p>   </p><p>2</p></section>\
         <section><ul><li>one<ul><li>a</li><li>b</li></ul></li><li>two</li></ul></section><section><table><tr><td>a</td><td>b</td></tr></table></section><section><p>a <span class='ib'></span> <img width='12' height='12'> b</p><p>2</p></section><section><div class='f'></div><p>beside {w}</p></section>\
         <section><p><span class='pad'>padded {w}</span></p><p>2</p></section><section><p class='indent'>{w}{w}</p><p>2</p></section><section><p class='first'>first {w}</p><p>2</p></section><section><p class='fl'>fl {w}</p><p>2</p></section>\
         <section><p class='rtl'>שלום עולם {w}</p><p>2</p></section><section><p>a <span class='rel'>rel</span> b {w}</p><p>2</p></section><section><p>a <span class='sup'>sup</span> b {w}</p><p>2</p></section><section><p><ruby>kan<rt>kan</rt></ruby> {w}</p><p>2</p></section>\
         <section><p class='pre'>pre  text\n  spaces</p><p>2</p></section><section><p class='center'>{w}{w}</p><p>2</p></section>\
         <section>loose {w}<a href='#'>link</a> <b>b</b><p>block</p> tail {w}</section><section class='rel'>a <i class='abs'>abs</i> {w}<p>2</p></section>\
         <section style='display:flex'>item {w}<p>2</p></section><section class='indent center'>{w}{w}<p>2</p><br>{w}</section>\
         <section style='overflow:hidden;height:30px'>cut {w}{w}<p>2</p></section><section class='first'>first {w}<p>2</p></section>\
         <section><div class='f'></div>beside {w}<p>2</p></section><section style='columns:2'>col {w}<p>2</p></section>\
         <section><p><a>a</a> <b>b</b> <i>c</i></p><p><a>a </a> <b>b</b> <i>c</i></p><p><a>a</a> <br> <b>b</b> </p></section>"
    )
}

fn build(style: &str, body: &str, doctype: bool, evict: bool) -> Page {
    let d = if doctype { "<!doctype html>" } else { "" };
    let base = format!("body,p{{margin:0}}.spacer{{height:6000px}}{style}");
    let html = format!("{d}<html><head><style>{base}</style></head><body>{body}</body></html>");
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    let (mut text, mut engine) = (TextContext::new(), LayoutEngine::new());
    engine.set_inline_eviction_enabled(evict);
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    Page { doc, text, engine }
}

impl Page {
    fn materialize_block(&mut self, node: NodeId) -> bool {
        let Self { doc, text, engine } = self;
        engine.ensure_block_materialized(doc, text, node)
    }

    fn shape(&mut self, node: NodeId) {
        let Self { doc, text, engine } = self;
        let tree = engine.fragments();
        let own = tree.fragments_for_node(node).iter().copied();
        let ids: Vec<_> = own.chain(tree.inline_fragments_for_node(node)).collect();
        for id in ids {
            engine.ensure_inline_shaped(doc, text, id);
        }
    }

    fn text_child(&self, node: NodeId) -> Option<NodeId> {
        let child = self.doc.links(node)?.first_child()?;
        (self.doc.links(child)?.kind == NodeKind::Text).then_some(child)
    }
}

fn rect(page: &Page, node: NodeId) -> Option<PhysicalRect> {
    page.engine.bounding_client_rect(node)
}
fn at(x: f32, y: f32) -> PhysicalPoint {
    PhysicalPoint { x, y }
}

fn evicted_inline(tree: &FragmentTree, node: NodeId) -> bool {
    let payload = |id| tree.get(id).map(|f| f.payload());
    let evicted = |id| matches!(payload(id), Some(EvictedInline { .. }));
    tree.fragments_for_node(node).iter().any(|&id| evicted(id))
}

fn assert_same_rects(p: &mut Page, k: &mut Page) {
    let (nodes, kept) = (p.select("*"), k.select("*"));
    assert_eq!(nodes.len(), kept.len());
    for (node, kn) in nodes.into_iter().zip(kept) {
        p.materialize_block(node);
        if evicted_inline(p.engine.fragments(), node) {
            assert_eq!(rect(p, node), rect(k, kn), "record {node:?}");
        }
        p.shape(node);
        assert_eq!(rect(p, node), rect(k, kn), "{node:?}");
        let (Some(text), Some(kt)) = (p.text_child(node), k.text_child(kn)) else {
            continue;
        };
        p.shape(text);
        k.shape(kt);
        let (got, want) = (p.engine.client_rects(text), k.engine.client_rects(kt));
        assert_eq!(got, want, "{node:?}");
    }
}

#[test]
fn replayed_far_blocks_match_an_engine_that_never_frees() {
    for doctype in [true, false] {
        let body = format!("<div class='spacer'></div>{}", feature_blocks().repeat(2));
        let mut page = build(FEATURE_STYLE, &body, doctype, true);
        let mut kept = build(FEATURE_STYLE, &body, doctype, false);
        let sections = page.select("section");
        let far = sections.into_iter().find(|&s| page.is_freed(s));
        assert!(page.materialize(far.expect("far")), "laid out");
        assert_same_rects(&mut page, &mut kept);
        for y in [7000.0, 0.0] {
            page.engine.drop_far_lines();
            for side in [&mut page, &mut kept] {
                side.engine.set_page_scroll(0.0, y);
                let Page { doc, text, engine } = side;
                engine.ensure_visible_inline_shaped(doc, text);
            }
            assert_same_rects(&mut page, &mut kept);
        }
    }
}

#[test]
fn a_rect_read_in_a_far_block_shapes_no_text_that_its_records_cover() {
    let body = "<div class='spacer'></div>\
        <section id='plain'><p>one two three four five six seven eight nine ten</p><p>two</p></section>\
        <section id='mixed'>loose text <a href='#'>link</a> more<p>block</p>tail text</section>\
        <section id='atomic'><p>a <span style='display:inline-block;width:20px;height:20px'></span> b</p>\
        <p>two</p></section>\
        <section id='spaced'><p><a>one</a> <b>two</b> <i>three</i></p><p>two</p></section>\
        <section id='partly'><p><a>one </a> <b>two</b> <i>three</i></p><p>two</p></section>";
    let mut page = build("", body, true, true);
    let (plain, atomic) = (page.node("plain"), page.node("atomic"));
    let mixed = page.node("mixed");
    assert!(page.is_freed(plain) && page.is_freed(atomic), "freed");
    assert!(page.is_freed(mixed), "freed");
    let reads = |page: &mut Page, selector: &str| {
        let p = page.select(selector)[0];
        reset_render_line_calls();
        assert!(page.materialize_block(p));
        let _ = rect(page, p);
        render_line_calls()
    };
    assert_eq!(reads(&mut page, "#plain p"), 0, "the records cover it");
    assert_eq!(reads(&mut page, "#mixed p"), 0, "and anonymous blocks");
    assert!(reads(&mut page, "#atomic p") > 0, "an atomic inline shapes");
    let is_spaced_freed = page.is_freed(page.node("spaced")) && page.is_freed(page.node("partly"));
    assert!(is_spaced_freed, "freed");
    assert_eq!(reads(&mut page, "#spaced p"), 0, "spaces between elements");
    assert!(reads(&mut page, "#partly p") > 0, "one space is gone");
}

#[test]
fn a_space_between_elements_is_found_after_its_block_was_laid_out_from_its_sizes() {
    let body = "<div class='spacer'></div>\
        <section><p><a>one</a> <b>two</b> <i>three</i></p><p>two</p></section>";
    let mut page = build("", body, true, true);
    let mut kept = build("", body, true, false);
    let (p, kept_p) = (page.select("p")[0], kept.select("p")[0]);
    assert!(page.materialize_block(p), "freed before");
    let pairs = page.doc.children(p).into_iter();
    for (node, kept_node) in pairs.zip(kept.doc.children(kept_p)) {
        page.shape(node);
        kept.shape(kept_node);
        let found = page.engine.client_rects(node);
        assert_eq!(found, kept.engine.client_rects(kept_node), "{node:?}");
        assert_eq!(found.len(), 1, "{node:?}");
    }
}

#[test]
fn hits_carets_and_selection_rects_in_a_replayed_block_match() {
    let body = format!("<div class='spacer'></div>{}", feature_blocks().repeat(2));
    let mut page = build(FEATURE_STYLE, &body, true, true);
    let mut kept = build(FEATURE_STYLE, &body, true, false);
    let (sections, kept_sections) = (page.select("section"), kept.select("section"));
    let index = sections.iter().position(|&s| page.is_freed(s));
    let index = index.expect("a far section is freed");
    let (section, kept_section) = (sections[index], kept_sections[index]);
    let ps = page.doc.query_selector_all(section, "p").expect("valid");
    let kept_ps = kept.doc.query_selector_all(kept_section, "p");
    let (p, kept_p) = (ps[0], kept_ps.expect("valid")[0]);
    assert!(page.materialize_block(p), "the block is laid out again");
    page.shape(p);
    kept.shape(kept_p);
    let (text, kept_text) = (page.text_child(p), kept.text_child(kept_p));
    let (text, kept_text) = (text.expect("text"), kept_text.expect("text"));
    let bounds = rect(&kept, kept_p).expect("rect");
    let (e, ke) = (&page.engine, &kept.engine);
    for fx in [0.1, 0.5, 0.9] {
        for fy in [0.25, 0.75] {
            let point = at(bounds.x + bounds.width * fx, bounds.y + bounds.height * fy);
            let (hit, kept_hit) = (e.hit_test(point), ke.hit_test(point));
            assert_eq!(hit.map(|h| h.node_id), kept_hit.map(|h| h.node_id));
            let caret = e.caret_from_point(&page.doc, point);
            let kept_caret = ke.caret_from_point(&kept.doc, point);
            assert_eq!(caret, kept_caret, "{point:?}");
        }
    }
    let offsets = 0..page.doc.text(text).map_or(0, |v| v.encode_utf16().count());
    let (doc, txt) = (&page.doc, &page.text);
    let found = e.text_rects(doc, txt, text, offsets.clone());
    let (kdoc, ktxt) = (&kept.doc, &kept.text);
    let expected = ke.text_rects(kdoc, ktxt, kept_text, offsets);
    assert_eq!(found, expected, "selection rects");
}

#[test]
fn changed_fonts_and_widths_drop_the_records() {
    let body = "<div class='spacer'></div>\
        <section><p>one two three four five six seven eight nine ten eleven twelve</p>\
        <p>more words that wrap over lines of this paragraph</p></section>";
    let mut page = build("", body, true, true);
    let mut kept = build("", body, true, false);
    let far = page.select("section")[0];
    assert!(page.is_freed(far), "the section is far");
    page.materialize(far);
    assert_same_rects(&mut page, &mut kept);
    for width in [320.0, 900.0] {
        for side in [&mut page, &mut kept] {
            let mut v = side.doc.viewport();
            v.width = width;
            side.doc.set_viewport(v);
            side.relayout();
        }
        assert_same_rects(&mut page, &mut kept);
    }
    for side in [&mut page, &mut kept] {
        let f = &mut side.text.fonts;
        let font = f.register_font_bytes(font_bytes(), Some("B"), Vec::new());
        font.expect("font");
        f.set_generic_family(wave_text::fonts::GenericFamily::Serif, "B");
        side.relayout();
    }
    assert_same_rects(&mut page, &mut kept);
}

fn font_bytes() -> Vec<u8> {
    let dir = env!("CARGO_MANIFEST_DIR");
    let path = format!("{dir}/../engine/public/fonts/Arimo.ttf");
    let fallback = std::fs::read("packages/engine/public/fonts/Arimo.ttf");
    let read = std::fs::read(&path);
    read.or(fallback).unwrap_or_else(|e| panic!("{path}: {e}"))
}

#[test]
fn far_text_across_the_page_flow_keeps_its_size() {
    let vertical = "<div style='writing-mode: vertical-rl'>sit narrow dolor lorem</div>";
    let columns = "style='columns: 2; column-gap: 3px; width: 70px'";
    for content in [
        format!("<div>{vertical}<div></div></div>"),
        format!("<p>a <span style='display: inline-block'>{vertical}</span></p>"),
        format!("<div {columns}><span>{vertical}</span></div>"),
        format!("<div {columns}><span>narrow lorem ipsum wide wide</span></div>"),
        format!(
            "<p style='display: inline-block'>a</p><span style='display: inline-block'>\
             <span style='display: block; columns: 3; width: 120px'>\
             lorem lorem narrow wide ipsum dolor sit amet lorem</span></span> after"
        ),
    ] {
        let body = format!("<div class='spacer'></div><section>{content}</section>");
        let mut page = Page::new(&body, true);
        let kept = Page::new(&body, false);
        let far = page.select("section")[0];
        let kept_far = kept.select("section")[0];
        assert_eq!(page.rects(far), kept.rects(kept_far), "{content}");
        page.materialize_all();
        page.assert_matches(&kept);
    }
}

#[test]
fn a_list_item_with_an_outside_marker_shapes_no_text_when_its_block_is_read() {
    let body = "<div class='spacer'></div>\
        <section id='s'><ol><li>one two three</li><li>four five</li></ol></section>";
    let mut page = build("", body, true, true);
    let section = page.node("s");
    let item = page.select("li")[0];
    assert!(page.is_freed(section), "the list is far");
    reset_render_line_calls();
    assert!(page.materialize_block(item), "laid out again");
    assert_eq!(render_line_calls(), 0, "the record covers the marker");
}

#[test]
fn far_lists_and_decorated_links_match_a_fresh_layout() {
    let cases = [
        (
            "nested",
            "<ol><li>one<ul><li>a</li><li>b</li></ul></li><li>two</li></ol>",
        ),
        (
            "inside",
            "<ul style='list-style-position:inside'><li>one two</li><li>three</li></ul>",
        ),
        (
            "position",
            "<ul><li>one</li><li style='list-style-position:inside'>two</li></ul>",
        ),
        (
            "image",
            "<ul style='list-style-image:linear-gradient(red,red)'>\
             <li>one</li><li>two</li></ul>",
        ),
        (
            "rtl",
            "<ol dir='rtl'><li>one two</li><li>three four</li></ol>",
        ),
        (
            "link",
            "<p>one <a href='#' style='padding:2px 4px;background:#eee'>link</a> two</p>",
        ),
    ];
    for (name, content) in cases {
        let body = format!("<div class='spacer'></div><section id='far'>{content}</section>");
        let mut page = build("", &body, true, true);
        let mut kept = build("", &body, true, false);
        assert!(
            page.is_freed(page.node("far")),
            "{name}: the section is far"
        );
        assert_same_rects(&mut page, &mut kept);
    }
}

#[test]
fn a_decorated_link_in_a_far_paragraph_shapes_no_text() {
    let body = "<div class='spacer'></div><section id='far'>\
        <p>one <a href='#' style='padding:2px 4px;background:#eee'>link</a> two</p>\
        <p>more</p></section>";
    let mut page = build("", body, true, true);
    let kept = build("", body, true, false);
    let paragraph = page.select("#far p")[0];
    let link = page.select("#far a")[0];
    let kept_link = kept.select("#far a")[0];
    assert!(page.is_freed(page.node("far")), "the section is far");
    reset_render_line_calls();
    assert!(page.materialize_block(paragraph), "laid out again");
    assert_eq!(rect(&page, link), rect(&kept, kept_link));
    assert_eq!(render_line_calls(), 0, "the piece rect covers the link");
}
