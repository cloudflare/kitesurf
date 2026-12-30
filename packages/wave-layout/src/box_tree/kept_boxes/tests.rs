// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::box_builder::build_box_tree;
use crate::fragment::{Fragment, FragmentPayload, FragmentTree, LineItem};
use crate::round_grid::LAYOUT_UNIT;
use crate::{FragmentId, LayoutEngine};
use markup5ever::LocalName;
use style::invalidation::element::restyle_hints::RestyleHint;
use wave_dom::element::{NamespaceId, ShadowRootMode};
use wave_dom::Document;
use wave_text::TextContext;

mod anchors;
mod counted_blocks;
mod empty_edits;
mod grown_blocks;
mod in_place;
mod left_behind;
mod shells;
mod text_edits;
mod trials;
mod undo_log;
mod waiting_boxes;
mod wiki_edits;

const BASE_CSS: &str =
    "body{margin:0;font:10px/12px Arimo} p,ul,ol{margin:0} ol{padding:0 0 0 30px}";

struct Page {
    doc: Document,
    text: TextContext,
    engine: LayoutEngine,
}

impl Page {
    fn new(css: &str, body: &str) -> Self {
        Self::from_html(&format!(
            "<!doctype html><style>{BASE_CSS}{css}</style><body>{body}</body>"
        ))
    }

    fn from_html(html: &str) -> Self {
        let mut page = Self {
            doc: Document::from_html(html),
            text: text_with_font(),
            engine: LayoutEngine::new(),
        };
        page.layout();
        page
    }

    fn layout(&mut self) {
        self.layout_once();
        for _ in 0..8 {
            let changed = self.update_container_sizes();
            if changed.is_empty() {
                return;
            }
            for node in changed {
                let hint = RestyleHint::restyle_subtree();
                self.doc.set_restyle_hint(node, hint);
            }
            self.layout_once();
        }
    }

    fn layout_once(&mut self) {
        let Self { doc, text, engine } = self;
        doc.resolve_styles();
        let _ = engine.layout_document_incremental(doc, text);
    }

    fn update_container_sizes(&mut self) -> Vec<NodeId> {
        let tree = self.engine.fragments();
        let size = |node: NodeId| {
            let fragment = tree.get(*tree.fragments_for_node(node).first()?)?;
            let content = fragment.content_rect(tree);
            Some((node, content.width, content.height))
        };
        let nodes = self.doc.size_container_nodes().into_iter();
        let sizes: Vec<_> = nodes.filter_map(size).collect();
        self.doc.set_container_sizes(&sizes)
    }

    fn select(&self, selector: &str) -> Vec<NodeId> {
        self.doc
            .query_selector_all(self.doc.root(), selector)
            .expect("valid selector")
    }

    fn create(&mut self, tag: &str, class: &str, html: &str) -> NodeId {
        let node = self
            .doc
            .create_element(LocalName::from(tag), NamespaceId::Html, None);
        self.set_attr(node, "class", class);
        assert!(self.doc.set_inner_html(node, html));
        node
    }

    fn set_attr(&mut self, node: NodeId, name: &str, value: &str) {
        let name = LocalName::from(name);
        self.doc
            .set_attr(node, name, NamespaceId::None, None, value);
    }

    fn parent(&self, node: NodeId) -> NodeId {
        let links = self.doc.links(node).expect("node");
        links.parent.expect("parent")
    }

    fn reused(&self) -> (usize, usize) {
        let hits = self.engine.last_cache_hits() as usize;
        (hits, self.engine.last_cache_misses() as usize)
    }

    fn shaper_work(&self) -> u64 {
        let shaper = &self.text.shaper;
        shaper.cache_hits() + shaper.cache_misses() + shaper.context_runs()
    }

    fn fresh_layout(&self) -> LayoutEngine {
        let (mut engine, mut text) = (LayoutEngine::new(), TextContext::new());
        text.fonts = self.text.fonts.clone();
        let _ = engine.layout_document(&self.doc, &mut text);
        engine
    }

    fn assert_fresh(&self, label: &str) {
        let (mut fresh, mut text) = (self.fresh_layout(), TextContext::new());
        text.fonts = self.text.fonts.clone();
        // Text gets its lines with its block, so they are only the same where no block was freed.
        let has_lines = !fresh.has_freed_blocks();
        fresh.ensure_all_blocks_materialized(&self.doc, &mut text);
        // Only what the live page has freed cannot be compared.
        let skip = freed_nodes(&self.engine);
        let describe = |engine: &LayoutEngine| {
            let mut rows = describe_skipping(engine, &skip);
            let is_box = |row: &str| row.starts_with(|c: char| c.is_ascii_digit());
            rows.retain(|row| has_lines || is_box(row) || row.starts_with("sticky"));
            rows
        };
        let (live, fresh) = (describe(&self.engine), describe(&fresh));
        let different = live.iter().zip(&fresh).find(|(a, b)| a != b);
        assert!(different.is_none(), "{label}: {different:#?}");
        assert_eq!(live.len(), fresh.len(), "{label}");
    }
}

fn text_with_font() -> TextContext {
    let path = "packages/engine/public/fonts/Arimo.ttf";
    let from_crate = format!("{}/../../{path}", env!("CARGO_MANIFEST_DIR"));
    let bytes = std::fs::read(from_crate).or_else(|_| std::fs::read(path));
    let mut text = TextContext::new();
    text.fonts
        .register_font_bytes(bytes.expect("font file"), Some("Arimo"), Vec::new())
        .expect("font registers");
    text
}

/// Box ids stay out of this, as they only follow the order in which the boxes were built. That is
/// not the order of the tree once a list got new boxes.
fn describe(engine: &LayoutEngine) -> Vec<String> {
    describe_skipping(engine, &[])
}

fn freed_nodes(engine: &LayoutEngine) -> Vec<NodeId> {
    let tree = engine.fragments();
    let mut found = Vec::new();
    let mut stack: Vec<FragmentId> = tree.root().into_iter().collect();
    while let Some(id) = stack.pop() {
        let Some(fragment) = tree.get(id) else {
            continue;
        };
        if fragment.is_freed_block() {
            if let Some(node) = fragment.node_id {
                found.push(node);
            }
            continue;
        }
        stack.extend(tree.children(id));
    }
    found
}

fn describe_skipping(engine: &LayoutEngine, skip: &[NodeId]) -> Vec<String> {
    let (tree, boxes) = (engine.fragments(), engine.boxes());
    let mut out = Vec::new();
    let mut stack = vec![(tree.root().expect("root"), 0)];
    while let Some((id, depth)) = stack.pop() {
        let fragment = tree.get(id).expect("fragment");
        let (rect, margin) = (fragment.border_rect, fragment.margin(tree));
        let (scroll, ink) = (fragment.scroll_overflow(tree), fragment.ink_overflow(tree));
        // Only boxes are rounded, and a layout is reused for a size that rounds to the same. So an
        // overflow within a unit of its box is the box.
        let near = |value: f32, edge: f32| {
            let is_edge = (value - edge).abs() <= LAYOUT_UNIT.0;
            if is_edge {
                edge
            } else {
                value
            }
        };
        let overflow = [
            near(scroll.width, rect.width),
            near(scroll.height, rect.height),
            near(ink.x, 0.0),
            near(ink.y, 0.0),
            near(ink.width, rect.width),
            near(ink.height, rect.height),
        ];
        let kind = boxes.get(fragment.box_id).map(|node| node.kind);
        let baselines = [fragment.first_baseline(), fragment.last_baseline()];
        out.push(format!(
            "{depth}: {kind:?} {:?} {rect:?} {margin:?} {overflow:?} {baselines:?}",
            fragment.node_id
        ));
        out.extend(describe_sticky(tree, fragment));
        for line in tree.lines_for(fragment) {
            out.push(format!("line {:?}", line.rect));
            let items = tree.line_items(line).iter();
            out.extend(items.map(|item| describe_item(boxes, item)));
        }
        let skip_below = fragment.node_id.is_some_and(|node| skip.contains(&node));
        if !skip_below {
            stack.extend(tree.children(id).map(|child| (child, depth + 1)));
        }
    }
    out
}

fn describe_sticky(tree: &FragmentTree, fragment: &Fragment) -> Option<String> {
    let FragmentPayload::Sticky(index) = fragment.payload() else {
        return None;
    };
    let sticky = tree.sticky(index)?;
    let insets = (sticky.top, sticky.right, sticky.bottom, sticky.left);
    let around = [
        sticky.containing_block_fragment,
        sticky.scroll_container_fragment,
    ];
    let around = around.map(|id| tree.get(id?).map(|fragment| fragment.node_id));
    let area = sticky.containing_block;
    Some(format!("sticky {insets:?} {area:?} {around:?}"))
}

fn describe_item(boxes: &BoxTree, item: &LineItem) -> String {
    let source = |id: &Option<BoxId>| id.and_then(|id| boxes.generating_pseudo(id));
    match item {
        LineItem::TextRun {
            node_id,
            generated_by,
            source_start,
            source_end,
            x,
            y,
            width,
            ..
        } => {
            let (range, by) = (source_start..source_end, source(generated_by));
            format!("text {node_id:?} {by:?} {range:?} {x} {y} {width}")
        }
        LineItem::AtomicBox { x, y, .. } => format!("box {x} {y}"),
        LineItem::InlineBoxDecoration {
            node_id,
            generated_by,
            rect,
            ..
        } => format!("inline {node_id:?} {:?} {rect:?}", source(generated_by)),
    }
}

fn first_text(doc: &Document, node: NodeId) -> Option<NodeId> {
    if doc.text(node).is_some() {
        return Some(node);
    }
    let children = doc.children(node);
    children
        .into_iter()
        .find_map(|child| first_text(doc, child))
}

fn thin_rows(count: usize) -> String {
    let rows = "<p class='row'>row</p>".repeat(count);
    format!("<style>.row{{height:2px}}</style><div id='list'>{rows}</div>")
}

#[test]
fn a_new_row_leaves_the_layouts_of_the_others_alone() {
    for place in [None, Some(0), Some(30)] {
        let [small, large] = [64, 256].map(|count| {
            let mut page = Page::new("", &thin_rows(count));
            let rows = page.select(".row");
            let row = page.create("p", "row", "another");
            let list = page.parent(rows[0]);
            assert!(match place {
                Some(index) => page.doc.insert_before(rows[index], row),
                None => page.doc.append_child(list, row),
            });
            let before = page.shaper_work();
            let (builds, laid_out) = page.work_of_layout();
            assert_eq!(builds, 0, "{count} rows, at {place:?}");
            assert!(laid_out <= 4, "{laid_out} boxes at {place:?}");
            page.shaper_work() - before
        });
        assert!(small > 0, "no text was shaped");
        assert_eq!(small, large, "at {place:?}, 4x the rows add no work");
    }
}

#[test]
fn a_removed_row_leaves_the_layouts_of_the_others_alone() {
    let count = 64;
    for index in [0, 30, count - 1] {
        let mut page = Page::new("", &thin_rows(count));
        let row = page.select(".row")[index];
        page.doc.remove_node(row);
        let (builds, laid_out) = page.work_of_layout();
        assert_eq!(builds, 0, "row {index}");
        assert!(laid_out <= 3, "{laid_out} boxes without row {index}");
        page.assert_fresh("a removed row");
    }
}

#[test]
fn changes_far_apart_leave_the_rows_between_them_alone() {
    let count = 64;
    let mut page = Page::new("", &thin_rows(count));
    let rows = page.select(".row");
    let list = page.parent(rows[0]);
    let row = page.create("p", "row", "another");
    assert!(page.doc.append_child(list, row));
    page.doc.remove_node(rows[1]);
    let (builds, laid_out) = page.work_of_layout();
    assert_eq!(builds, 0);
    assert!(laid_out <= 7, "{laid_out} boxes for two changes");
    page.assert_fresh("two changes");
}

#[test]
fn a_growing_list_leaves_what_follows_it_alone() {
    let mut page = Page::new(
        "",
        "<div id='list'><p>row</p></div><div><p>one</p><p>two</p></div>",
    );
    let list = page.select("#list")[0];
    let row = page.create("p", "", "another");
    assert!(page.doc.append_child(list, row));
    let (builds, laid_out) = page.work_of_layout();
    assert_eq!(builds, 0);
    assert!(laid_out <= 4, "{laid_out} boxes, none after the list");
    page.assert_fresh("content after the list");
}

#[test]
fn a_new_row_leaves_ruby_and_split_inlines_elsewhere_alone() {
    let elsewhere = "<p>elsewhere <ruby>a<rt>b</rt></ruby></p>\
                     <div><span>before <p>middle</p> after</span></div>";
    for place in [None, Some(0), Some(30)] {
        let mut page = Page::new("", &format!("{}{elsewhere}", thin_rows(64)));
        let rows = page.select(".row");
        let row = page.create("p", "row", "another");
        let list = page.parent(rows[0]);
        assert!(match place {
            Some(index) => page.doc.insert_before(rows[index], row),
            None => page.doc.append_child(list, row),
        });
        let (builds, laid_out) = page.work_of_layout();
        assert_eq!(builds, 0, "at {place:?}");
        assert!(laid_out <= 5, "{laid_out} boxes at {place:?}");
        page.assert_fresh("ruby and a split inline elsewhere");
    }
}

#[test]
fn a_growing_list_leaves_ruby_and_split_inlines_elsewhere_alone() {
    let body = "<div id='list'><p>row</p></div><div><p>one</p><p>two</p></div>\
                <p><ruby>a<rt>b</rt></ruby></p>\
                <div><span>before <p>middle</p> after</span></div>";
    let mut page = Page::new("", body);
    let list = page.select("#list")[0];
    let row = page.create("p", "", "another");
    assert!(page.doc.append_child(list, row));
    let (builds, laid_out) = page.work_of_layout();
    assert_eq!(builds, 0);
    assert!(laid_out <= 4, "{laid_out} boxes, none after the list");
    page.assert_fresh("ruby and a split inline after the list");
}

/// Most scripts append to the body, which has all ruby and split inlines of the page in it.
#[test]
fn a_block_added_to_the_body_leaves_ruby_and_split_inlines_deeper_in_it_alone() {
    let body = "<div><p>first</p></div><p><ruby>a<rt>b</rt></ruby></p>\
                <div><span>before <p>middle</p> after</span></div>";
    let mut page = Page::new("", body);
    let body = page.select("body")[0];
    let first = page.select("body > div")[0];
    for before in [None, Some(first)] {
        let block = page.create("p", "", "another");
        assert!(match before {
            Some(next) => page.doc.insert_before(next, block),
            None => page.doc.append_child(body, block),
        });
        let (builds, _) = page.work_of_layout();
        assert_eq!(builds, 0, "before {before:?}");
        page.assert_fresh("ruby and a split inline deeper in the body");
    }
}

/// Ruby takes the space under the last line above it, which an edit there changes.
#[test]
fn an_edit_above_ruby_gives_its_annotation_the_same_space_as_a_fresh_page() {
    let body = "<p id='above' style='width:60px;line-height:30px'>one</p>\
                <p><ruby>a<rt>b</rt></ruby></p><p>after</p>";
    let mut page = Page::new("", body);
    let above = page.select("#above")[0];
    let text = page.doc.links(above).and_then(|links| links.first_child());
    let text = text.expect("text");
    for value in ["one two three four five", "one", ""] {
        assert!(page.doc.set_text(text, value));
        page.layout();
        page.assert_fresh(value);
    }
}

#[test]
fn text_out_of_sight_keeps_the_boxes_of_its_inline_elements() {
    let count = 200;
    let row = "<p class='row'><b>name</b> and <i>text</i></p>";
    let body = format!("<div id='list'>{}</div>", row.repeat(count));
    let mut page = Page::new("p{line-height:20px}", &body);
    let rows = page.select(".row");
    let (list, last) = (page.parent(rows[0]), rows[count - 1]);
    let new = page.create("p", "row", "<b>another</b> row");
    assert!(page.doc.append_child(list, new));
    assert_eq!(page.work_of_layout().0, 0);
    let tree = page.engine.fragments();
    let last = tree.get(tree.fragments_for_node(last)[0]);
    let payload = last.map(Fragment::payload);
    let is_evicted = matches!(payload, Some(FragmentPayload::EvictedInline { .. }));
    assert!(is_evicted, "the last row is far below the viewport");
    let fresh = page.fresh_layout();
    for node in page.select(".row") {
        let rects = page.engine.client_rects(node);
        assert!(!rects.is_empty(), "{node:?}");
        assert_eq!(rects, fresh.client_rects(node), "{node:?}");
        let offsets = page.engine.offset_metrics(node);
        assert_eq!(offsets, fresh.offset_metrics(node), "{node:?}");
    }
    for node in page.select(".row b, .row i") {
        assert!(
            page.engine.fragments().fragments_for_node(node).is_empty(),
            "{node:?} keeps no stand-in"
        );
    }
}

#[test]
fn a_restyled_parent_lays_its_rows_out_again() {
    let mut page = Page::new("p{width:50px}", "<div id='list'><p>a</p><p>b</p></div>");
    let list = page.select("#list")[0];
    let row = page.create("p", "", "c");
    assert!(page.doc.append_child(list, row));
    page.set_attr(list, "style", "justify-items:center");
    page.layout();
    assert_eq!(page.reused(), (0, 0));
    page.assert_fresh("justified rows");
}

#[test]
fn a_change_that_reaches_every_line_keeps_nothing() {
    let keeps_boxes = |css: &str, added: &str| {
        let [old, new] = ["", added].map(|added| {
            let html = format!("<style>{css}</style><div><p>a</p><p>b</p></div>{added}");
            let mut doc = Document::from_html(&html);
            doc.resolve_styles();
            build_box_tree(&doc)
        });
        let kept = KeptBoxes::between(&old, &new);
        let count = kept.iter().count();
        count > 0
    };
    assert!(keeps_boxes("", "<p>c</p>"));
    assert!(!keeps_boxes("", "<p><ruby>c<rt>d</rt></ruby></p>"));
    assert!(!keeps_boxes("div::first-line{font-size:20px}", "<p>c</p>"));
}

struct Case {
    name: &'static str,
    css: &'static str,
    tags: (&'static str, &'static str),
    html: &'static str,
}

const CASES: &[Case] = &[
    Case {
        name: "plain rows",
        css: "",
        tags: ("div", "p"),
        html: "row #",
    },
    Case {
        name: "numbered list",
        css: "",
        tags: ("ol", "li"),
        html: "item #",
    },
    Case {
        name: "styled markers",
        css: ".r1::marker{content:'x ';font-size:20px} .row:last-child::marker{font-size:30px}",
        tags: ("ol", "li"),
        html: "item #",
    },
    Case {
        name: "counters and quotes",
        css: ".list{counter-reset:n} .row{counter-increment:n}\
            .row::before{content:counter(n) open-quote} .row::after{content:close-quote}\
            .r1::after{content:no-open-quote}",
        tags: ("div", "p"),
        html: "row <b>#</b>",
    },
    Case {
        name: "generated boxes",
        css: ".row::before{content:'';display:inline-block;width:9px;height:5px}\
            .row::after{content:'end';display:block}",
        tags: ("div", "div"),
        html: "<p>row #</p>",
    },
    Case {
        name: "first letters",
        css: "#list::first-letter{font-size:20px}\
            #other .row::first-letter{float:left;font-size:24px}",
        tags: ("div", "p"),
        html: "row #",
    },
    Case {
        name: "first lines",
        css: ".list::first-line{font-size:20px}",
        tags: ("div", "div"),
        html: "<p>row #</p>",
    },
    Case {
        name: "edge rows",
        css: ".row:first-child{margin-top:4px} .row:last-child{padding-bottom:9px}",
        tags: ("div", "p"),
        html: "row #",
    },
    Case {
        name: "alternating rows",
        css: ".row:nth-child(odd){margin-left:7px} .row:nth-last-child(2){height:30px}",
        tags: ("div", "p"),
        html: "row #",
    },
    Case {
        name: "inline rows beside blocks",
        css: ".r1{display:inline} .r2{display:inline-block;width:40px}",
        tags: ("div", "div"),
        html: "<b>row</b> #",
    },
    Case {
        name: "floats across rows",
        css: ".r1{float:left;width:40px;height:30px} i{float:right;width:20px;height:25px}",
        tags: ("div", "div"),
        html: "row # <i></i>",
    },
    Case {
        name: "collapsing margins",
        css: ".list{margin:6px 0} .row{margin:10px 0 20px} .r1{height:0;margin:15px 0}\
            .r2{margin-bottom:40px}",
        tags: ("div", "div"),
        html: "<p style='margin:12px 0'>row #</p>",
    },
    Case {
        name: "flex row",
        css: ".list{display:flex} .row{flex:1}",
        tags: ("div", "div"),
        html: "row # <p>with some more text</p>",
    },
    Case {
        name: "flex column",
        css: ".list{display:flex;flex-direction:column;height:200px} .row{flex:1 1 auto}",
        tags: ("div", "div"),
        html: "<p>row #</p>",
    },
    Case {
        name: "grid",
        css: ".list{display:grid;grid-template-columns:repeat(3,1fr);align-items:center}\
            .r1{grid-column:span 2} .r2{height:40px}",
        tags: ("div", "div"),
        html: "<p>row #</p>",
    },
    Case {
        name: "subgrid with line names",
        css: ".list{display:grid;grid-template-columns:[a] 40px [b] 40px [c] 40px [b] 40px}\
            .row{display:grid;grid-template-columns:subgrid;grid-column:span 2}\
            i{grid-column:b}",
        tags: ("div", "div"),
        html: "<i>#</i>",
    },
    Case {
        name: "rotated subgrid with line names",
        css: ".list{display:grid;grid-template-columns:[a] 40px [b] 50px [c] 60px [b] 70px}\
            .row{display:grid;writing-mode:vertical-rl;grid-template-rows:subgrid}\
            .row{grid-column:span 2} i{grid-row:b}",
        tags: ("div", "div"),
        html: "<i>#</i><b>x</b>",
    },
    Case {
        name: "grid baselines",
        css: ".list{display:grid;grid-template-columns:repeat(3,auto)}\
            .list{align-items:baseline;justify-items:baseline}\
            .r1{writing-mode:vertical-rl} .r2{font-size:20px}",
        tags: ("div", "div"),
        html: "row #",
    },
    Case {
        name: "percentage heights",
        css: ".list{display:flex;height:200px;align-items:start} .row{display:grid;min-height:50%}\
            .r1{display:flex;height:40%} p{height:50%}",
        tags: ("div", "div"),
        html: "<p>row #</p>",
    },
    Case {
        name: "size container queries",
        css: ".list{display:flex} .row{flex:1;container-type:inline-size}\
            @container (min-width:130px){p{font-size:20px;line-height:30px}}",
        tags: ("div", "div"),
        html: "<p>row #</p>",
    },
    Case {
        name: "form controls",
        css: ".r1 select{appearance:none}",
        tags: ("div", "div"),
        html: "<input type='image' alt='row #'><select><option>option #</option></select>",
    },
    Case {
        name: "sticky and absolute rows",
        css: ".list{position:relative} .r1{position:sticky;top:0} .r2{position:absolute;left:50px}",
        tags: ("div", "p"),
        html: "row #",
    },
    Case {
        name: "table rows",
        css: ".r1 td{vertical-align:baseline}",
        tags: ("table", "tr"),
        html: "<td>#</td><td>two<br>lines</td><td><p style='font-size:20px'>big</p></td>",
    },
    Case {
        name: "stretched table rows",
        css: "table{height:200px} .r1 td{position:sticky;top:0}",
        tags: ("table", "tr"),
        html: "<td>#</td><td>two<br>lines</td>",
    },
    Case {
        name: "sticky table rows and groups",
        css: "#list .r1,#other tbody{position:sticky;top:0} table{border-spacing:3px}",
        tags: ("table", "tr"),
        html: "<td>#</td> <td>two<br>lines</td> ",
    },
    Case {
        name: "rows without boxes",
        css: "#list,.r1{display:contents}",
        tags: ("div", "div"),
        html: "<p>row #</p>text",
    },
    Case {
        name: "columns",
        css: ".list{columns:2;width:200px}",
        tags: ("div", "p"),
        html: "row # is long enough to need more than one line, so that columns cut it",
    },
    Case {
        name: "numbered columns",
        css: ".list{columns:3;width:300px;height:60px;column-fill:auto}",
        tags: ("ol", "li"),
        html: "item # is long enough to need more than one line",
    },
    Case {
        name: "ruby",
        css: "",
        tags: ("div", "p"),
        html: "row # <ruby>a<rt>b</rt></ruby>",
    },
    Case {
        name: "anchored content",
        css: ".r1{anchor-name:--a}\
            #after{position:absolute;position-anchor:--a;top:anchor(bottom);left:0}",
        tags: ("div", "p"),
        html: "row #",
    },
    Case {
        name: "split inline and ruby next to the list",
        css: "#after{display:inline} #after::before{content:'';display:block}\
            #after::after{content:'';display:block-ruby}",
        tags: ("div", "p"),
        html: "row #",
    },
    Case {
        name: "split inline around the list",
        css: "",
        tags: ("span", "p"),
        html: "row #",
    },
    Case {
        name: "ruby around the list",
        css: "#list,#other{display:block-ruby}",
        tags: ("div", "p"),
        html: "row #",
    },
    Case {
        name: "split inline inside the rows",
        css: "",
        tags: ("div", "div"),
        html: "<span>before <p>row #</p> after</span>",
    },
];

fn rows_of(case: &Case, ids: std::ops::Range<usize>) -> String {
    let tag = case.tags.1;
    ids.map(|id| {
        let html = case.html.replace('#', &id.to_string());
        format!("<{tag} class='row r{}'>{html}</{tag}>", id % 3)
    })
    .collect()
}

fn page_with_rows(case: &Case, doctype: &str) -> Page {
    let (tag, css) = (case.tags.0, case.css);
    let (first, second) = (rows_of(case, 0..5), rows_of(case, 5..7));
    Page::from_html(&format!(
        "{doctype}<style>{BASE_CSS}{css}</style><body>\
         <{tag} id='list' class='list'>{first}</{tag}><p id='after'>after</p>\
         <{tag} id='other' class='list'>{second}</{tag}></body>"
    ))
}

fn change_rows(page: &mut Page, case: &Case, change: &str, id: usize) {
    let html = case.html.replace('#', &id.to_string());
    let new = page.create(case.tags.1, &format!("row r{}", id % 3), &html);
    let rows = page.select("#list .row");
    let other = page.select("#other .row");
    let (list, other_list) = (page.parent(rows[0]), page.parent(other[0]));
    let last = *rows.last().expect("rows");
    let text = first_text(&page.doc, rows[1]).expect("text");
    let doc = &mut page.doc;
    let is_done = match change {
        "append" => doc.append_child(list, new),
        "prepend" => doc.insert_before(rows[0], new),
        "insert" => doc.insert_before(rows[2], new),
        "edit" => doc.set_text(text, "an edited row"),
        "move to the end" => doc.append_child(list, rows[0]),
        "move away" => doc.append_child(other_list, rows[1]),
        "move back" => doc.insert_before(rows[1], other[1]),
        "add a blank" => {
            let blank = doc.create_text("  ");
            doc.append_child(list, blank)
        }
        "add text" => {
            let text = doc.create_text("some text");
            doc.append_child(list, text)
        }
        "remove the last" => {
            doc.remove_node(last);
            true
        }
        "remove the first" => {
            doc.remove_node(rows[0]);
            true
        }
        "remove another" => {
            doc.detach_node(rows[2]);
            true
        }
        "replace" => {
            let is_inserted = doc.insert_before(rows[1], new);
            doc.detach_node(rows[1]);
            is_inserted
        }
        _ => unreachable!("{change}"),
    };
    assert!(is_done, "{change}");
}

const CHANGES: &[&[&str]] = &[
    &["append"],
    &["remove the last"],
    &["append"],
    &["prepend"],
    &["edit"],
    &["remove the first"],
    &["insert"],
    &["remove another"],
    &["move to the end"],
    &["move away"],
    &["move back"],
    &["replace"],
    &["remove the first", "append"],
    &["prepend", "edit"],
    &["move away", "remove another"],
    &["add a blank"],
    &["append"],
    &["add text"],
    &["prepend"],
    &["append"],
];

fn check_changes(case: &Case, doctype: &str) {
    let mut page = page_with_rows(case, doctype);
    page.assert_fresh(case.name);
    for (step, changes) in CHANGES.iter().enumerate() {
        for (index, change) in changes.iter().enumerate() {
            change_rows(&mut page, case, change, 10 + 2 * step + index);
        }
        page.layout();
        page.assert_fresh(&format!("{}, step {step}: {changes:?}", case.name));
    }
}

#[test]
fn changed_lists_match_a_fresh_page() {
    for case in CASES {
        check_changes(case, "<!doctype html>");
    }
}

#[test]
fn changed_lists_match_a_fresh_page_in_quirks_mode() {
    let case = Case {
        name: "default margins",
        css: "",
        tags: ("div", "div"),
        html: "<pre>row #</pre>",
    };
    check_changes(&case, "");
    let margin_case = CASES.iter().find(|case| case.name == "collapsing margins");
    check_changes(margin_case.expect("case"), "");
}

#[test]
fn changed_slots_match_a_fresh_page() {
    let mut page = Page::new(
        "",
        "<div id='host'><p>a</p><b>b</b></div><p id='after'>after</p>",
    );
    let host = page.select("#host")[0];
    let shadow = page
        .doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    assert!(page.doc.set_inner_html(
        shadow,
        "<section style='padding:3px'><slot name='top'></slot></section>\
         <div>in <slot name='line' style='display:inline'>none</slot></div>\
         <div><slot></slot></div>",
    ));
    page.layout();
    page.assert_fresh("slots");
    let rows = ["", "top", "line", "line"].map(|slot| {
        let row = page.create("span", "", "a row");
        page.set_attr(row, "slot", slot);
        assert!(page.doc.append_child(host, row));
        page.layout();
        page.assert_fresh(&format!("append to slot {slot:?}"));
        row
    });
    for (row, slot) in rows.into_iter().zip(["top", "line", "", "top"]) {
        page.set_attr(row, "slot", slot);
        page.layout();
        page.assert_fresh(&format!("change to slot {slot:?}"));
    }
    for row in rows {
        page.doc.remove_node(row);
        page.layout();
        page.assert_fresh("remove a slotted row");
    }
}

fn direct_text(doc: &Document, parent: NodeId) -> NodeId {
    doc.children(parent)
        .into_iter()
        .find(|&child| doc.text(child).is_some())
        .expect("a text child")
}

#[test]
fn a_space_between_words_rebuilds_only_its_parent() {
    let rows = "<p class='row'> </p>".repeat(300);
    let mut page = Page::new("", &format!("<div id='list'>{rows}</div>"));
    let row = page.select(".row")[150];
    let text = direct_text(&page.doc, row);
    let check = |page: &mut Page, label: &str| {
        let (builds, laid_out) = page.work_of_layout();
        assert_eq!(builds, 0, "{label}");
        assert!(laid_out <= 8, "{laid_out} boxes for {label}");
        page.assert_same_as_fresh(label);
    };
    for edit in [text_edits::Edit::Set, text_edits::Edit::Append] {
        let is_set = matches!(edit, text_edits::Edit::Set);
        assert!(if is_set {
            page.doc.set_text(text, "words")
        } else {
            page.doc.append_text_in_place(text, "words")
        });
        check(&mut page, &format!("{edit:?} to words"));
        assert!(page.doc.set_text(text, " "));
        check(&mut page, &format!("{edit:?} back to space"));
    }
    assert!(page.doc.set_text(text, "words"));
    assert!(page.doc.set_text(text, " "));
    check(&mut page, "two edits before one layout");
}

#[test]
fn a_space_in_a_structural_parent_matches_a_fresh_page() {
    // Few enough rows that none is so far away that its text is dropped.
    let rows = "<p>row</p>".repeat(100);
    let css = ".f{display:flex} i{display:inline-block} #x:empty{display:none}";
    let cases = [
        ("between inlines", "<p id=x><b>a</b> <i>b</i></p>"),
        ("flex item", "<div class=f><p id=x> </p></div>"),
        ("inline block", "<p>a <i id=x> </i></p>"),
        ("table cell", "<table><tr><td id=x> </td></tr></table>"),
        ("empty rule", "<p id=x> </p>"),
    ];
    for (name, html) in cases {
        let mut page = Page::new(css, &format!("<div>{html}{rows}</div>"));
        let element = page.only("#x");
        let text = direct_text(&page.doc, element);
        for value in ["words", " "] {
            assert!(page.doc.set_text(text, value));
            let (builds, _) = page.work_of_layout();
            assert!(builds <= 1, "{name} {value:?}: {builds}");
            page.assert_same_as_fresh(&format!("{name}: {value:?}"));
        }
    }
}

#[test]
fn white_space_between_blocks_matches_a_fresh_layout() {
    let html = "<div id='host'><p>a</p> <p>b</p></div>";
    let mut page = Page::new("", html);
    let host = page.only("#host");
    let space = direct_text(&page.doc, host);
    assert!(page
        .engine
        .text_rects(&page.doc, &page.text, space, 0..1)
        .is_empty());
    assert!(page.doc.set_text(space, "x"));
    page.layout();
    page.assert_same_as_fresh("space becomes text");
    assert!(page.doc.set_text(space, " "));
    page.layout();
    page.assert_same_as_fresh("text becomes space");
}

#[test]
fn white_space_change_on_a_parent_matches_a_fresh_layout() {
    let html = "<div id='host'><p>a</p> <p>b</p></div>";
    let mut page = Page::new("", html);
    let host = page.only("#host");
    let space = direct_text(&page.doc, host);
    page.set_attr(host, "style", "white-space:pre-wrap");
    page.layout();
    page.assert_same_as_fresh("pre-wrap keeps the space");
    assert!(!page
        .engine
        .text_rects(&page.doc, &page.text, space, 0..1)
        .is_empty());
    page.set_attr(host, "style", "white-space:normal");
    page.layout();
    page.assert_same_as_fresh("normal drops the space");
    assert!(page
        .engine
        .text_rects(&page.doc, &page.text, space, 0..1)
        .is_empty());
}

#[test]
fn removing_a_block_lets_its_space_join_inline_content() {
    let html = "<div id='host'><p>a</p> <p>b</p><span>c</span></div>";
    let mut page = Page::new("", html);
    let second = page.select("#host > p")[1];
    page.doc.remove_node(second);
    page.layout();
    page.assert_same_as_fresh("space before inline content");
}

#[test]
fn a_space_directly_in_the_body_matches_a_fresh_page() {
    let rows = "<p>row</p>".repeat(100);
    let mut page = Page::new("", &format!("<div>a</div> <div>b</div>{rows}"));
    let body = page.only("body");
    let text = direct_text(&page.doc, body);
    for value in ["words", " "] {
        assert!(page.doc.set_text(text, value));
        let (builds, _) = page.work_of_layout();
        assert!(builds <= 1, "body {value:?}: {builds}");
        page.assert_same_as_fresh(&format!("body text {value:?}"));
    }
}
