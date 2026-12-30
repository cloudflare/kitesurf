// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Edits of text. They must cost the same on a longer page, build no boxes unless text can vanish,
//! and end up where a new page with that text would.

use super::*;
use crate::box_builder::TREE_BUILDS;
use crate::fc::LAID_OUT;
use crate::geometry::PhysicalPoint;
use crate::{fragment_visits, lookup_steps};

#[derive(Clone, Copy, Debug)]
pub(super) enum Edit {
    Set,
    Append,
    Replace,
}

pub(super) const EDITS: [Edit; 3] = [Edit::Set, Edit::Append, Edit::Replace];

impl Page {
    pub(super) fn only(&self, selector: &str) -> NodeId {
        let found = self.select(selector);
        assert_eq!(found.len(), 1, "{selector}");
        found[0]
    }

    fn add_text(&mut self, parent: NodeId, value: &str) -> NodeId {
        let text = self.doc.create_text(value);
        assert!(self.doc.append_child(parent, text));
        text
    }

    /// `Replace` does what `textContent` does: the old text goes, and a new node takes its place
    /// if there is any new text.
    pub(super) fn edit(&mut self, element: NodeId, edit: Edit, value: &str) {
        let mut children = self.doc.children(element).into_iter();
        let text = children.find(|&child| self.doc.text(child).is_some());
        match (edit, text) {
            (Edit::Set, Some(text)) => assert!(self.doc.set_text(text, value)),
            (Edit::Append, Some(text)) => assert!(self.doc.append_text_in_place(text, value)),
            (_, text) => {
                if let Some(text) = text {
                    self.doc.remove_node(text);
                }
                if !value.is_empty() {
                    self.add_text(element, value);
                }
            }
        }
    }

    /// Lay the page out, and count how often that built the boxes and how many of them it laid
    /// out.
    pub(super) fn work_of_layout(&mut self) -> (u32, u32) {
        TREE_BUILDS.with(|count| count.set(0));
        LAID_OUT.with(|count| count.set(0));
        self.layout();
        let builds = TREE_BUILDS.with(std::cell::Cell::get);
        (builds, LAID_OUT.with(std::cell::Cell::get))
    }

    fn builds_of_layout(&mut self) -> u32 {
        self.work_of_layout().0
    }

    pub(super) fn assert_same_as_fresh(&self, label: &str) {
        self.assert_fresh(label);
        let fresh = self.fresh_layout();
        let boxes = [&self.engine, &fresh].map(|engine| self.describe_boxes(engine));
        let different = boxes[0].iter().zip(&boxes[1]).find(|(a, b)| a != b);
        assert!(different.is_none(), "{label}: {different:#?}");
        assert_eq!(boxes[0].len(), boxes[1].len(), "{label}");
        // Nothing in a freed block has a rect until someone reads it.
        let freed = [freed_nodes(&self.engine), freed_nodes(&fresh)].concat();
        let parent = |&node: &NodeId| self.doc.links(node).and_then(|links| links.parent);
        for node in self.select("body *") {
            let mut around = std::iter::successors(parent(&node), parent);
            if around.any(|node| freed.contains(&node)) {
                continue;
            }
            let rects = [&self.engine, &fresh].map(|engine| engine.client_rects(node));
            assert_eq!(rects[0], rects[1], "{label}: {node:?}");
            let bounds = [&self.engine, &fresh].map(|engine| engine.bounding_client_rect(node));
            assert_eq!(bounds[0], bounds[1], "{label}: {node:?}");
        }
    }

    pub(super) fn describe_boxes(&self, engine: &LayoutEngine) -> Vec<String> {
        let tree = engine.boxes();
        let mut out = Vec::new();
        let mut stack = vec![(tree.root().expect("root"), 0)];
        while let Some((id, depth)) = stack.pop() {
            let node = tree.get(id).expect("box");
            let (style, meta) = (tree.style_hash(node.style_id), tree.meta_of(id, node));
            let text = tree.text(id, &self.doc);
            out.push(format!(
                "{depth}: {:?} {:?} {} {style} {meta:?} {text:?}",
                node.kind, node.node_id, node.flags
            ));
            stack.extend(tree.children(id).map(|child| (child, depth + 1)));
        }
        out
    }
}

#[test]
fn an_edited_text_costs_the_same_on_a_longer_page() {
    for edit in EDITS {
        let [small, large] = [64, 256].map(|count| {
            let mut page = Page::new("", &thin_rows(count));
            let row = page.select(".row")[count / 2];
            page.edit(row, edit, "another");
            let before = page.shaper_work();
            let (builds, laid_out) = page.work_of_layout();
            let shaped = page.shaper_work() - before;
            assert_eq!(builds, 0, "{edit:?} in {count} rows");
            assert_eq!(page.reused(), (0, 0), "{edit:?} in {count} rows");
            page.assert_same_as_fresh(&format!("{edit:?} in {count} rows"));
            (laid_out, shaped)
        });
        assert_eq!(small, large, "{edit:?}: 4x the rows add no work");
        assert!(small.0 <= 8, "{edit:?}: {} boxes are laid out", small.0);
        assert!(small.1 > 0, "{edit:?}: no text was shaped");
    }
}

/// A cache with a fixed size would lose boxes at random on a page this large, and lay each of them
/// out again after every edit. The rows are empty, because only their number matters.
#[test]
fn a_change_lays_out_the_same_boxes_on_a_huge_page() {
    let work = [20_000, 60_000].map(|count| {
        let rows = "<p class='row'></p>".repeat(count / 2);
        let body = format!("<div>{rows}<p id='x'>one</p>{rows}</div>");
        let mut page = Page::new(".row{height:1px}", &body);
        let element = page.only("#x");
        page.edit(element, Edit::Set, "another");
        let (builds, edited) = page.work_of_layout();
        assert_eq!(builds, 0, "an edit among {count} rows");
        assert_eq!(page.reused().1, 0, "an edit among {count} rows");

        let row = page.create("p", "row", "new");
        assert!(page.doc.insert_before(element, row));
        let (builds, inserted) = page.work_of_layout();
        assert_eq!(builds, 0, "a new row among {count}");
        let boxes = page.engine.boxes().len();
        assert!(page.engine.cache.len() <= boxes, "one layout for each box");
        [edited, inserted]
    });
    assert_eq!(work[0], work[1], "3x the rows add no layouts");
    assert!(work[0].iter().all(|&boxes| boxes <= 8), "{work:?}");
}

/// Containers keep the sizes that they measured until something in the box is dirty. No new boxes
/// come with an edited text, so nothing else tells them that its size is out of date.
#[test]
fn an_edited_text_measures_only_the_boxes_around_it() {
    for list in [
        "display:grid;grid-template-columns:repeat(4,1fr)",
        "display:flex;flex-wrap:wrap",
        "display:flex;flex-direction:column;align-items:start",
    ] {
        for edit in EDITS {
            let [small, large] = [32, 128].map(|count| {
                let items = "<p class='item'>item</p>".repeat(count);
                let css = format!("#list{{{list};width:400px}}");
                let mut page = Page::new(&css, &format!("<div id='list'>{items}</div>"));
                let item = page.select(".item")[count / 2];
                page.edit(item, edit, "another");
                page.engine.cache.measures.misses = 0;
                assert_eq!(page.builds_of_layout(), 0, "{edit:?} in {list}");
                page.assert_same_as_fresh(&format!("{edit:?} in {list}"));
                page.engine.cache.measures.misses
            });
            assert!(small > 0, "{edit:?} in {list}: the old size was used");
            assert_eq!(small, large, "{edit:?} in {list}: 4x the items");
        }
    }
}

#[test]
fn only_text_that_can_vanish_builds_the_boxes_again() {
    for edit in [Edit::Set, Edit::Replace] {
        let mut page = Page::new("", "<p>before</p><p id='x'><b>one</b></p><p>after</p>");
        let element = page.only("b");
        for (value, builds) in [
            ("two", 0),
            ("\u{a0}", 0),
            ("three", 0),
            (" ", 1),
            ("\n", 1),
            ("four", 1),
            ("five", 0),
            ("", 1),
            ("six", 1),
            ("seven", 0),
        ] {
            page.edit(element, edit, value);
            assert_eq!(page.builds_of_layout(), builds, "{edit:?} {value:?}");
            page.assert_same_as_fresh(value);
        }
    }
}

#[test]
fn a_text_that_nothing_replaces_builds_the_boxes_again() {
    let mut page = Page::new("", "<p id='x'>one</p><p>after</p>");
    let element = page.only("#x");
    page.edit(element, Edit::Replace, "");
    assert_eq!(page.builds_of_layout(), 1, "the text is gone");
    page.assert_same_as_fresh("without text");
    page.add_text(element, "two");
    assert_eq!(page.builds_of_layout(), 1, "the element had no text");
    page.assert_same_as_fresh("with a new text");
    page.edit(element, Edit::Replace, "three");
    page.add_text(element, "four");
    assert_eq!(page.builds_of_layout(), 1, "a second text needs a box");
    page.assert_same_as_fresh("with two texts");
}

#[test]
fn texts_that_change_places_keep_the_boxes_of_both() {
    let mut page = Page::new("", "<p><i id='a'></i><br></p><p><i id='b'></i><br></p>");
    let [a, b] = ["#a", "#b"].map(|selector| page.only(selector));
    let first = page.add_text(a, "first");
    let second = page.add_text(b, "second");
    page.layout();
    page.doc.detach_node(first);
    page.add_text(a, "third");
    page.doc.detach_node(second);
    assert!(page.doc.append_child(b, first));
    page.edit(a, Edit::Replace, "fourth");
    assert_eq!(page.builds_of_layout(), 0);
    page.assert_same_as_fresh("after the first moved");
}

#[test]
fn only_text_around_a_first_letter_builds_the_boxes_again() {
    let mut page = Page::new(
        "#x::first-letter{font-size:20px}",
        "<div id='x'><p><b>one</b></p><p><i>two</i></p></div><p id='y'>three</p>",
    );
    for (selector, builds) in [("#y", 0), ("b", 1), ("i", 1), ("#y", 0)] {
        let element = page.only(selector);
        for edit in EDITS {
            page.edit(element, edit, "(more");
            assert_eq!(page.builds_of_layout(), builds, "{edit:?} in {selector}");
            page.assert_same_as_fresh(selector);
        }
    }
}

#[test]
fn a_control_outside_of_the_document_does_not_build_boxes() {
    let mut page = Page::new("", "<p>one</p>");
    let doc = &mut page.doc;
    let input = doc.create_element(LocalName::from("input"), NamespaceId::Html, None);
    page.layout();
    page.doc.mark_layout_dirty(input);
    let element = page.only("p");
    page.edit(element, Edit::Set, "two");
    assert_eq!(page.builds_of_layout(), 0);
}

#[test]
fn a_scrolled_box_keeps_its_offset_when_text_changes() {
    let rows = "<p>row</p>".repeat(9);
    let mut page = Page::new(
        "#box{height:20px;overflow:auto}",
        &format!("<p id='x'>one</p><div id='box'>{rows}</div>"),
    );
    let (element, scroller) = (page.only("#x"), page.only("#box"));
    let fragment = |page: &Page| page.engine.fragments().fragments_for_node(scroller)[0];
    for y in [15.0, 30.0, 0.0] {
        let offset = PhysicalPoint { x: 0.0, y };
        let id = fragment(&page);
        page.engine.scroll_mut().set(id, offset);
        for edit in EDITS {
            page.edit(element, edit, "two");
            page.layout();
            let id = fragment(&page);
            assert_eq!(page.engine.scroll().get(id), offset, "{edit:?}");
        }
    }
}

#[test]
fn widths_of_older_texts_do_not_pile_up_in_the_cache() {
    let row = "<tr><td>cell</td><td>cell</td></tr>";
    let table = format!("<table><tr><td id='x'>0</td></tr>{}</table>", row.repeat(9));
    let mut page = Page::new("", &table);
    let element = page.only("#x");
    let boxes = page.engine.boxes().len();
    for width in 1..=40 {
        page.edit(element, Edit::Set, &"w".repeat(width));
        page.layout();
        let layouts = page.engine.cache.len();
        assert!(layouts <= boxes, "{width} letters: {layouts} layouts");
    }
    page.assert_same_as_fresh("a wide cell");
}

/// Pages whose `.t` elements hold only text, which the random edits change. All of their other
/// texts are changed as well, which mostly are the spaces between elements.
const EDITED: &[(&str, &str, &str)] = &[
    (
        "numbered lists",
        "li b::before{content:counter(list-item) ' '}",
        "<ol><li class='t'>one</li> <li><b class='t'>two</b> and <i class='t'>three</i></li>\
         <li><p class='t'>four</p></li></ol> <ul><li class='t'>five</li></ul>",
    ),
    (
        "counters",
        "body{counter-reset:n} .t{counter-increment:n} .t::before{content:counter(n) open-quote}\
         .t::after{content:close-quote}",
        "<p class='t'>one</p><p><b class='t'>two</b> <i class='t'>three</i></p><p>end</p>",
    ),
    (
        "tables",
        "td{padding:1px} .low{vertical-align:bottom}",
        "<table> <tr><td class='t'>one</td> <td><p class='t'>two</p></td></tr>\
         <tr><td class='t low'>three</td><td class='t'>a longer cell</td></tr></table>\
         <table style='width:90px;border-collapse:collapse'><tr><th class='t'>four</th>\
         <td rowspan='2'><b class='t'>five</b><br>six</td></tr><tr><td>end</td></tr></table>",
    ),
    (
        "cells without a table",
        ".cell{display:table-cell;padding:2px}",
        "<div><span class='t cell'>one</span> <span class='t cell'>two</span></div>\
         <p>a <span class='t cell'>three</span> <b class='t'>four</b></p>",
    ),
    (
        "flex and grid",
        ".row{display:flex} .column{display:flex;flex-direction:column;align-items:center}\
         .grid{display:grid;grid-template-columns:auto 1fr} .grow{flex:1}",
        "<div class='row'><p class='t'>one</p> <p class='t grow'>two</p> loose</div>\
         <div class='column'><p class='t'>three</p> <div class='row'><b class='t'>four</b></div>\
         </div><div class='grid'><p class='t'>five</p> <p class='t'>six</p> <i>end</i></div>",
    ),
    (
        "inline elements",
        ".pad{padding:0 3px;border:1px solid} .box{display:inline-block;width:40px}\
         .caps{text-transform:capitalize} .up{position:relative;top:-2px}",
        "<p style='width:120px'>un<b class='t'>bro</b>ken <i class='t pad'>two</i> \
         <span class='t box'>three</span> <span class='caps'>o<b class='t'>ne w</b>ord</span></p>\
         <p><span class='t up'>four</span><br><a class='t'>five</a> </p>",
    ),
    (
        "blocks in inline elements",
        ".pad{padding:0 3px}",
        "<p><b class='t'>one</b></p><span class='pad'><i class='t'>two</i><div>block</div> \
         <i class='t'>three</i></span><div><p>block</p> <b class='t'>four</b> <p>end</p></div>",
    ),
    (
        "first letters",
        ".big::first-letter{font-size:20px} .drop::first-letter{float:left;font-size:24px}",
        "<p class='t big'>one</p><div class='drop'><b class='t'>(</b><i class='t'>two</i></div>\
         <p class='t'>three</p><pre class='t drop'>four\nfive</pre>",
    ),
    (
        "first lines",
        ".line::first-line{font-size:20px} .line{width:70px}",
        "<div class='line'><p class='t'>one</p><p class='t'>two</p></div>\
         <div class='line'> <b class='t'>three</b> four<p class='t'>five</p></div>",
    ),
    (
        "preserved spaces",
        ".wrap{white-space:pre-wrap;width:60px} .line{white-space:pre-line}",
        "<pre class='t'>one\n  two</pre>\
         <p class='wrap'><b class='t'>three</b> <i class='t'>4</i></p>\
         <p class='line'> <b class='t'>five</b>\n<i class='t'>six</i> </p>",
    ),
    (
        "both directions",
        ".rtl{direction:rtl;width:90px}",
        "<div class='rtl'><p class='t'>one</p><p>\u{5d0}\u{5d1} <b class='t'>two</b> 3</p></div>\
         <p class='t' dir='auto'>four</p><p dir='auto'><i class='t'>five</i> six</p>",
    ),
    (
        "floats",
        ".left{float:left;margin:2px} .clear{clear:left}",
        "<div style='width:120px'><p class='t left'>one</p><p class='t'>two</p>\
         <p class='t clear'>three</p></div><p><b class='t left'>four</b> five</p>",
    ),
    (
        "boxes as wide as their text",
        ".grid{display:inline-grid;grid-template-columns:auto min-content fit-content(60px)}\
         .wrap{display:flex;flex-wrap:wrap;max-width:150px} .left{float:left}\
         .fit{width:fit-content} .abs{position:absolute} .box{display:inline-block}",
        "<div class='grid'><p class='t'>one</p><p class='t'>two words</p><p class='t'>three</p>\
         <p>end</p></div><div class='left'><div class='wrap'><div><b class='t'>four</b></div>\
         <p class='t'>five</p> loose <i class='t'>six</i></div></div><p class='fit t'>seven</p>\
         <div class='abs'><p class='t'>eight</p><p>nine</p></div>\
         <p><span class='box'><b class='t'>ten</b> <i class='t'>eleven</i></span> end</p>",
    ),
    (
        "nested containers",
        ".flex{display:flex} .grow{flex:1} .column{display:flex;flex-direction:column}\
         .grid{display:grid;grid-template-columns:max-content 1fr} .left{float:left}\
         td{padding:1px}",
        "<div class='flex'><div class='grid'><p class='t'>one</p><div class='flex'>\
         <p class='t'>two</p><p class='grow'>three</p></div></div><p class='t'>four</p></div>\
         <div class='left'><table><tr><td class='t'>five</td><td><div class='column'>\
         <p class='t'>six</p><p>seven</p></div></td></tr></table></div>\
         <table><tr><td><div class='left'><p class='t'>eight</p></div>beside</td>\
         <td><div class='grid'><b class='t'>nine</b><i class='t'>ten</i></div></td></tr></table>",
    ),
    (
        "elements without boxes",
        ".none{display:none} .contents{display:contents}",
        "<div class='contents'> <b class='t'>one</b> <p class='t contents'>two</p></div>\
         <p class='t none'>three</p><div style='display:flex'><i class='t contents'>four</i></div>",
    ),
    (
        "controls",
        "",
        "<p><button class='t'>one</button> <select><option class='t'>two</option></select>\
         <textarea class='t'>three</textarea></p><div class='t' contenteditable>four</div>\
         <select size='2'><option class='t'>five</option> <option class='t'>six</option></select>",
    ),
];

pub(super) const VALUES: &[&str] = &[
    "",
    " ",
    "\n",
    "x",
    "12",
    "two words",
    " padded ",
    "a longer text that needs more than one line",
    "(q",
    "\u{a0}",
    "\u{5e9}\u{5dc}\u{5d5}\u{5dd}",
    "one\ntwo",
];

pub(super) struct Random(pub(super) u64);

impl Random {
    pub(super) fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }

    pub(super) fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())]
    }
}

/// The texts of the body outside of `.t` elements. Unlike the texts in those, no edit replaces
/// them by another node.
fn other_texts(page: &Page) -> Vec<NodeId> {
    let edited = page.select(".t");
    let mut parents = page.select("body, body *");
    parents.retain(|parent| !edited.contains(parent));
    let children = parents.iter().flat_map(|&parent| page.doc.children(parent));
    children
        .filter(|&child| page.doc.text(child).is_some())
        .collect()
}

fn check_random_edits(name: &str, page: &mut Page) {
    let (elements, texts) = (page.select(".t"), other_texts(page));
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    for step in 0..80 {
        let mut done = Vec::new();
        for _ in 0..=random.below(2) {
            let value = random.pick(VALUES);
            if !texts.is_empty() && random.below(5) == 0 {
                let index = random.below(texts.len());
                assert!(page.doc.set_text(texts[index], value));
                done.push(format!("text {index} to {value:?}"));
                continue;
            }
            let (index, edit) = (random.below(elements.len()), random.pick(&EDITS));
            page.edit(elements[index], edit, value);
            done.push(format!("{edit:?} in {index}: {value:?}"));
        }
        page.layout();
        page.assert_same_as_fresh(&format!("{name}, step {step}: {done:?}"));
    }
}

#[test]
fn a_copy_of_text_in_columns_does_not_look_at_the_text_of_other_columns() {
    let [small, large] = [20, 200].map(|count| {
        let section = "<section><p>some words that need several lines in a column</p>\
            <div style='position:absolute;width:0;height:0'></div></section>";
        // A block with a float in it needs a pass if anything in it moves, and only a pass copies
        // the text in the columns.
        let css = "section{columns:2;width:120px} #x{width:60px}\
            i{float:left;width:5px;height:5px}";
        let body = format!("<i></i><p id='x'>one</p>{}", section.repeat(count));
        let mut page = Page::new(css, &body);
        let element = page.only("#x");
        page.edit(element, Edit::Set, "a text of several lines");
        let mut steps = 0;
        let visits = fragment_visits::during(|| {
            steps = lookup_steps::during(|| page.layout());
        });
        assert!(visits.copied >= count, "{visits:?}");
        let tree = page.engine.fragments();
        for paragraph in page.select("section p") {
            let text = first_text(&page.doc, paragraph).expect("text");
            let slices = tree.inline_fragments_for_node(text).count();
            let parts = tree.fragments_for_node(paragraph);
            // Text without lines is only where it starts until something shapes it.
            let is_far = matches!(
                tree.get(parts[0]).expect("part").payload(),
                FragmentPayload::EvictedInline { .. }
            );
            assert_eq!(slices, if is_far { 1 } else { 2 }, "one in each column");
        }
        page.assert_fresh(&format!("{count} sections"));
        steps
    });
    assert!(large <= 11 * small, "{small} steps grew to {large}");
}

#[test]
fn random_edits_match_a_fresh_page() {
    for (name, css, body) in EDITED {
        check_random_edits(name, &mut Page::new(css, body));
    }
}

#[test]
fn random_edits_in_slots_match_a_fresh_page() {
    let mut page = Page::new(
        "",
        "<div id='host'><p class='t'>one</p> <b class='t' slot='line'>two</b> loose</div>\
         <p class='t'>after</p>",
    );
    let host = page.only("#host");
    let shadow = page
        .doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    assert!(page.doc.set_inner_html(
        shadow,
        "<section style='padding:3px'>in <slot name='line'></slot></section>\
         <div><slot></slot></div><slot name='none'>fallback</slot>",
    ));
    page.layout();
    check_random_edits("slots", &mut page);
}
