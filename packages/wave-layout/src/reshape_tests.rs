// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

mod containers;
mod far_text;

use std::rc::Rc;

use crate::fragment::{FragmentInit, FragmentPayload};
use crate::geometry::{PhysicalPoint, PhysicalRect, WritingMode};
use crate::{lookup_steps, FragmentId, LayoutEngine};
use markup5ever::LocalName;
use wave_dom::element::NamespaceId;
use wave_dom::{Document, NodeId};
use wave_text::TextContext;

const BLOCK_CHILDREN: &str = " blockquote dd details div dl dt fieldset figcaption figure \
    footer form h1 h2 h3 h4 h5 h6 header li main nav ol p pre section summary table ul ";

const INLINE_OR_TABLE: &str = " a abbr b bdi bdo br caption cite code col colgroup data del dfn \
    em font i img input ins kbd label mark q rb rp rt rtc ruby s samp small span strong sub \
    sup table tbody td tfoot th thead time tr u var wbr ";

/// A block with a child block far from the screen would free its children and take the evicted
/// text in them out of the tree. One zero-size out-of-flow box keeps its block open.
fn keep_blocks_open(doc: &mut Document) {
    let nodes = doc
        .query_selector_all(doc.root(), "body *")
        .expect("valid selector");
    let keep: Vec<NodeId> = nodes
        .into_iter()
        .filter(|&node| needs_keep_open(doc, node))
        .collect();
    for node in keep {
        let child = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        let style = LocalName::from("style");
        let value = "position:absolute;width:0;height:0";
        assert!(doc.set_attr(child, style, NamespaceId::None, None, value));
        assert!(doc.append_child(node, child));
    }
}

fn needs_keep_open(doc: &Document, node: NodeId) -> bool {
    let Some(element) = doc.element(node) else {
        return false;
    };
    let tag = &**doc.tag_name(element);
    if INLINE_OR_TABLE.split(' ').any(|name| name == tag) {
        return false;
    }
    let class = doc.attr(node, &LocalName::from("class")).unwrap_or("");
    if class.split_whitespace().any(|name| name == "columns") {
        return true;
    }
    let style = doc.attr(node, &LocalName::from("style")).unwrap_or("");
    if style.contains("columns:") {
        return true;
    }
    doc.children(node).into_iter().any(|child| {
        doc.element(child).is_some_and(|element| {
            BLOCK_CHILDREN
                .split(' ')
                .any(|name| name == &**doc.tag_name(element))
        })
    })
}

const HEAD: &str = "<!doctype html><html><head><style>\
    body { margin: 0; } p { margin: 0; } b { display: inline-block; text-align: center; }\
    #port { height: 200px; overflow: auto; } .narrow { width: 60px; }\
    .pin { position: sticky; top: 0; } .cards p { break-inside: avoid; }\
    .columns { columns: 3; column-gap: 0; column-fill: auto; width: 180px; height: 50px; }\
    .cards { height: auto; column-fill: balance; } .columns p { line-height: 20px; }\
    </style></head><body><div style='height:5000px'></div>";

const PARAGRAPH: &str = "<p>text <b>one<br>longer</b> <span>more</span></p>";

const LINKS: &str = "<p>one <a>line</a></p>\
    <p class='narrow'>a <a>link that is on many lines</a></p>\
    <p class='narrow'>an <a>element <i>inside another</i> on many lines</a></p>\
    <div class='pin'>pinned <a>link</a></div>";

const COLUMNS: &str = "<div class='columns'>\
    <p>some text that <a>columns cut in several</a> parts</p>\
    <p>after <a>it</a></p><div><p>nested text that <a>columns cut</a> too</p></div></div>\
    <div class='columns'>unnamed text that <a>columns cut</a> as well</div>";

struct Page {
    doc: Document,
    text: TextContext,
    engine: LayoutEngine,
}

impl Page {
    fn new(body: &str, evict: bool) -> Self {
        let mut doc = Document::from_html(&format!("{HEAD}{body}</body></html>"));
        keep_blocks_open(&mut doc);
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

    fn scroll_to(&mut self, y: f32) -> usize {
        let Self { doc, text, engine } = self;
        engine.set_page_scroll(0.0, y);
        engine.ensure_visible_inline_shaped(doc, text)
    }

    fn assert_matches_page_without_eviction(&self, body: &str) {
        let fresh = Self::new(body, false);
        self.assert_matches(&fresh, "p, b, span, a, i, .columns, .pin");
    }

    fn assert_matches(&self, fresh: &Self, selector: &str) {
        let nodes = self.select(selector).into_iter();
        for (node, fresh_node) in nodes.zip(fresh.select(selector)) {
            let rects = self.rects(node);
            assert!(!rects[0].is_empty(), "{node:?}");
            assert_eq!(rects, fresh.rects(fresh_node), "{node:?}");
        }
    }

    fn rects(&self, node: NodeId) -> [Vec<PhysicalRect>; 2] {
        let content = self.doc.links(node).and_then(|links| links.first_child());
        let content = content.expect("content");
        [node, content].map(|node| self.engine.client_rects(node))
    }
}

#[test]
fn shifted_evicted_text_keeps_its_lines_after_compaction_and_rollback() {
    let body = format!(
        "{}<table style='width:400px'><tr>\
         <td style='height:150px;vertical-align:bottom'>one <b>two</b> three four\
         <td style='width:300px'>five</table>",
        containers::STYLE
    );
    let (mut page, mut kept) = (Page::new(&body, true), Page::new(&body, false));
    let cell = page.select("td")[0];
    let id = page.fragment(cell);
    assert!(page.is_evicted(cell));
    let space = page
        .engine
        .fragments()
        .evicted_layout(id)
        .expect("layout")
        .space
        .clone();
    let Page { engine, .. } = &mut page;
    let mark = engine.fragments.mark();
    let box_id = engine.fragments.get(id).expect("cell").box_id;
    let f = &mut engine.fragments;
    let dummy = f.alloc_fragment(FragmentInit::new(box_id, None, Default::default()));
    f.keep_evicted_layout(dummy, &space, 0.0);
    f.shift_lines_and_items(dummy, 10.0, WritingMode::HorizontalTb);
    assert!(f.evicted_shift(dummy).is_some() && f.evicted_shift(id).is_some());
    f.rollback(mark);
    assert!(f.get(dummy).is_none() && f.evicted_shift(dummy).is_none());
    assert!(f.evicted_shift(id).is_some());
    engine.compact_line_storage();
    page.scroll_to(5000.0);
    kept.scroll_to(5000.0);
    let kept_cell = kept.select("td")[0];
    let kept_lines = containers::describe_lines(kept.engine.fragments(), kept.fragment(kept_cell));
    assert_eq!(
        containers::describe_lines(page.engine.fragments(), id),
        kept_lines
    );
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
fn evicted_text_shares_the_space_it_was_laid_out_in() {
    let row = "<tr><td>one</td><td>two three</td></tr>";
    let body = format!("{}<table>{}</table>", PARAGRAPH.repeat(9), row.repeat(9));
    let page = Page::new(&body, true);
    let space = |node: NodeId| {
        let layout = page.engine.fragments().evicted_layout(page.fragment(node));
        Rc::clone(&layout.expect("evicted text").space)
    };
    let paragraphs = page.select("p").into_iter().map(space);
    let paragraphs: Vec<_> = paragraphs.collect();
    assert!(paragraphs.iter().all(|p| Rc::ptr_eq(p, &paragraphs[0])));
    let cells: Vec<_> = page.select("td").into_iter().map(space).collect();
    let columns = cells.chunks(2).map(|row| (&row[0], &row[1]));
    for (first, second) in columns {
        assert!(Rc::ptr_eq(first, &cells[0]) && Rc::ptr_eq(second, &cells[1]));
        assert!(!Rc::ptr_eq(first, second), "columns differ in width");
    }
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
fn scrolling_to_text_leaves_one_box_for_each_line_of_an_inline_element() {
    let (mut page, mut fresh) = (Page::new(LINKS, true), Page::new(LINKS, false));
    assert!(page.scroll_to(5000.0) > 0);
    assert_eq!(fresh.scroll_to(5000.0), 0);
    page.assert_matches(&fresh, "p, a, i, .pin");
    let links = page.select("a").into_iter();
    let lines = links.map(|link| page.engine.client_rects(link).len());
    let lines: Vec<usize> = lines.collect();
    assert_eq!((lines[0], lines[3]), (1, 1));
    assert!(lines[1] > 1 && lines[2] > 1, "{lines:?}");
    let Page { doc, text, engine } = &mut page;
    let _ = engine.layout_document_incremental(doc, text);
    assert!(engine.last_cache_hits() > 0, "shaped text is copied");
    page.assert_matches(&fresh, "p, p a, i");
}

#[test]
fn text_that_columns_cut_is_laid_out_once_with_all_of_them() {
    let mut page = Page::new(COLUMNS, true);
    let cut = page.select("p")[0];
    let parts = page.engine.fragments().fragments_for_node(cut).to_vec();
    assert!(parts.len() > 1, "the first paragraph is cut");
    let Page { doc, text, engine } = &mut page;
    let shaped: Vec<bool> = parts
        .iter()
        .map(|&part| engine.ensure_inline_shaped(doc, text, part))
        .collect();
    assert!(shaped[0] && !shaped[1..].contains(&true), "{shaped:?}");
    for paragraph in page.select("p") {
        assert!(!page.is_evicted(paragraph) && !page.shape(paragraph));
    }
    assert_eq!(page.scroll_to(0.0), 0, "the rest is out of sight");
    assert_eq!(page.scroll_to(5000.0), 1);
    page.scroll_to(0.0);
    page.assert_matches_page_without_eviction(COLUMNS);
}

#[test]
fn scrolling_to_columns_lays_each_of_them_out_once() {
    let mut page = Page::new(COLUMNS, true);
    assert_eq!(page.scroll_to(5000.0), 2);
    assert_eq!(page.scroll_to(5000.0), 0);
    page.scroll_to(0.0);
    page.assert_matches_page_without_eviction(COLUMNS);
}

#[test]
fn reading_cards_that_no_column_cuts_shapes_one_at_a_time() {
    let [small, large] = [64, 256].map(|count| {
        let cards = "<p>card</p>".repeat(count);
        let mut page = Page::new(&format!("<div class='columns cards'>{cards}</div>"), true);
        let cards = page.select("p");
        assert!(page.shape(cards[0]) && page.is_evicted(cards[1]));
        lookup_steps::during(|| {
            for &card in &cards[1..] {
                assert!(page.shape(card), "{card:?}");
            }
        })
    });
    assert!(small > 0);
    assert!(
        large <= small * 5,
        "4x the cards took {small} -> {large} steps"
    );
}

#[test]
fn evicted_ruby_takes_the_space_that_shaped_ruby_takes() {
    let body = "<p>text <ruby>base<rt>longer note</rt></ruby></p>".repeat(3);
    let (evicted, shaped) = (Page::new(&body, true), Page::new(&body, false));
    for paragraph in evicted.select("p") {
        assert!(evicted.is_evicted(paragraph), "{paragraph:?}");
    }
    let nodes = evicted.select("p, ruby, rt").into_iter();
    for (node, shaped_node) in nodes.zip(shaped.select("p, ruby, rt")) {
        let rect = evicted.engine.bounding_client_rect(node).expect("rect");
        assert!(rect.width > 0.0 && rect.height > 0.0, "{node:?}: {rect:?}");
        let on_screen = shaped.engine.bounding_client_rect(shaped_node);
        assert_eq!(Some(rect), on_screen, "{node:?}");
    }
}

#[test]
fn scrolling_past_an_evicted_sticky_reshapes_its_text() {
    let body = "<div class='pin'><p>sticky <a>link</a></p></div>\
        <div style='height:10000px'></div>";
    let mut page = Page::new(body, true);
    let paragraph = page.select("p")[0];
    assert!(page.is_evicted(paragraph), "far sticky text is evicted");
    assert!(page.scroll_to(9000.0) > 0, "the stuck text is reshaped");
    assert!(!page.is_evicted(paragraph));
    let mut fresh = Page::new(body, false);
    fresh.scroll_to(9000.0);
    page.assert_matches(&fresh, "p, a, .pin");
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

#[test]
fn reading_the_middle_of_a_trimmed_giant_inline_lays_its_lines_out_again() {
    let words = "aaaa ".repeat(4000);
    let html = format!(
        "<!doctype html><html><head><style>body{{margin:0}} #spacer{{height:5000px}} #p{{margin:0;width:200px;font:16px/16px monospace}}</style></head><body><div id=spacer></div><p id=p>{words}</p></body></html>"
    );
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let p = doc
        .query_selector(doc.root(), "#p")
        .expect("selector")
        .expect("p");
    let id = *engine
        .fragments()
        .fragments_for_node(p)
        .first()
        .expect("p fragment");
    engine.set_page_scroll(0.0, 5000.0);
    assert!(
        engine.ensure_visible_inline_shaped(&doc, &mut text) > 0,
        "reshape"
    );
    assert!(matches!(
        engine.fragments().get(id).expect("p").payload(),
        FragmentPayload::LineRange { .. }
    ));
    assert!(
        engine.fragments().partial_lines(id).is_some(),
        "middle lines dropped"
    );
    let is_evicted = engine.with_view(&doc, |view| view.is_evicted_inline(view.piece(id)));
    assert!(is_evicted, "partial text is shaped on demand");
    assert!(
        engine.ensure_inline_shaped(&doc, &mut text, id),
        "a read reshapes it"
    );
    let t = doc.links(p).and_then(|l| l.first_child()).expect("text");
    let rects = engine.text_rects(&doc, &text, t, 10000..10004);
    assert!(!rects.is_empty(), "rects in the middle of the text");
    assert!(
        rects[0].width > 0.0 && rects[0].height > 0.0,
        "{:?}",
        rects[0]
    );
    // Negative control: short text has all its lines and needs no reshape.
    let short = "<!doctype html><html><head><style>body{margin:0} #p{margin:0;width:200px;font:16px/16px monospace}</style></head><body><p id=p>short text</p></body></html>";
    let mut doc = Document::from_html(short);
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let p = doc
        .query_selector(doc.root(), "#p")
        .expect("selector")
        .expect("p");
    let id = *engine
        .fragments()
        .fragments_for_node(p)
        .first()
        .expect("p fragment");
    assert!(!engine.with_view(&doc, |view| view.is_evicted_inline(view.piece(id))));
    let t = doc.links(p).and_then(|l| l.first_child()).expect("text");
    assert!(!engine.text_rects(&doc, &text, t, 0..5).is_empty());
}
