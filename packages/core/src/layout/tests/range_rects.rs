// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `getClientRects` of elements and ranges, by the rules of CSSOM View. Every letter has the same
//! width, so a rect is a number of letters wide and its place says which ones.

use crate::layout::client_rects::{element_rects, range_rects};
use crate::layout::geometry::bounding_rect_for_node;
use crate::test_support::query_selector_id;
use crate::DomHandle;

const STYLE: &str = "<!DOCTYPE html><style>body { margin: 0; font: 20px/30px monospace }\
    p { margin: 0 } #x { width: 400px }</style>";

type Rects = Vec<[f32; 4]>;

struct Page {
    dom: DomHandle,
    letter: f32,
    top: f32,
    height: f32,
}

impl Page {
    fn new(body: &str) -> Self {
        let html = format!("{STYLE}{body}<p id=line><span id=letter>m</span></p>");
        let dom = DomHandle::new(&html, "https://test.example/");
        dom.set_viewport(800, 600);
        dom.resolve_layout();
        let mut page = Self {
            dom,
            letter: 0.0,
            top: 0.0,
            height: 0.0,
        };
        let (line, letter) = (page.element("#line")[0], page.element("#letter")[0]);
        page.letter = letter[2];
        page.top = letter[1] - line[1];
        page.height = letter[3];
        page
    }

    fn id(&self, selector: &str) -> u32 {
        query_selector_id(&self.dom, selector)
    }

    /// The node at a path of child indices from the element with the id `x`.
    /// Its text nodes have no selector.
    fn at(&self, path: &[usize]) -> u32 {
        let down = |node, &index: &usize| self.dom.child_ids(node)[index];
        path.iter().fold(self.id("#x"), down)
    }

    fn element(&self, selector: &str) -> Rects {
        let node = self.dom.resolve_node_id(self.id(selector)).expect("node");
        let mut doc = self.dom.doc_for_test().borrow_mut();
        let rects = element_rects(&mut doc, node);
        let rects = rects.iter().map(|r| [r.x, r.y, r.width, r.height]);
        rects.collect()
    }

    fn range(&self, start: (&[usize], usize), end: (&[usize], usize)) -> Rects {
        let ends = [start, end].map(|(path, offset)| {
            let node = self.dom.resolve_node_id(self.at(path));
            (node.expect("node"), offset)
        });
        let mut doc = self.dom.doc_for_test().borrow_mut();
        let rects = range_rects(&mut doc, ends[0], ends[1]);
        let rects = rects.iter().map(|r| [r.x, r.y, r.width, r.height]);
        rects.collect()
    }

    /// The rect of `count` letters on a line, after `before` letters.
    /// It is as high as the font, in the middle of the line.
    fn letters(&self, line: f32, before: usize, count: usize) -> [f32; 4] {
        let width = |count: usize| count as f32 * self.letter;
        let top = line * 30.0 + self.top;
        [width(before), top, width(count), self.height]
    }
}

fn assert_rects(actual: &Rects, expected: &[[f32; 4]], case: &str) {
    let close = |(a, b): (&[f32; 4], &[f32; 4])| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.05);
    let same = actual.len() == expected.len() && actual.iter().zip(expected).all(close);
    assert!(same, "{case}: got {actual:?}, want {expected:?}");
}

#[test]
fn an_element_has_one_rect_for_each_box() {
    let page = Page::new(
        "<p id=x style='width:120px'>aa <a>bbbb cccc dddd</a> ee</p>\
         <p>a<br>b <b style='display:inline-block;width:50px;vertical-align:top'>a b c d e f</b>\
         </p><div id=contents style='display:contents'>text</div><div id=none hidden>text</div>\
         <table id=table style='border-spacing:0'><caption>c</caption><tr><td>d</td></tr></table>",
    );
    let lines = [page.letters(0.0, 3, 4), page.letters(1.0, 0, 9)];
    assert_rects(&page.element("a"), &lines, "a wrapped link");
    let line_break = page.element("br");
    assert_rects(&line_break, &[page.letters(3.0, 1, 0)], "a line break");
    assert_eq!(page.element("b").len(), 1, "an inline block with lines");
    assert!(page.element("#contents").is_empty(), "no box of its own");
    assert!(page.element("#none").is_empty(), "no box");
    assert_eq!(page.element("tr").len(), 1, "a table row");
    let (table, caption) = (page.element("#table"), page.element("caption"));
    assert_eq!(table.len(), 1, "a table and its caption");
    assert_eq!(table[0][1], caption[0][1], "the caption is inside");
}

#[test]
fn the_bounding_rect_is_around_the_rects_of_an_element() {
    let page = Page::new(
        "<div id=x style='width:120px'><a>aa bbbb cccc dddd</a><u>e<div>f</div>g</u></div>\
         <div id=columns style='columns:2;column-gap:0;width:200px;height:60px;column-fill:auto'>\
         <p>a<br>b<br>c</p></div>",
    );
    for selector in ["a", "u", "#columns p", "br", "#x"] {
        let rects = page.element(selector);
        let node = page.dom.resolve_node_id(page.id(selector));
        let doc = page.dom.doc_for_test().borrow();
        let bounds = bounding_rect_for_node(&doc, node.expect("node"));
        let ends = |start: usize| {
            let from = rects.iter().map(|rect| rect[start]);
            let to = rects.iter().map(|rect| rect[start] + rect[start + 2]);
            (from.fold(f32::MAX, f32::min), to.fold(f32::MIN, f32::max))
        };
        let ((left, right), (top, bottom)) = (ends(0), ends(1));
        let union = [left, top, right - left, bottom - top];
        let bounds = vec![[bounds.x, bounds.y, bounds.width, bounds.height]];
        assert_rects(&bounds, &[union], selector);
    }
    assert_eq!(page.element("u").len(), 3, "a block splits it");
    assert_eq!(page.element("#columns p").len(), 2, "in two columns");
}

#[test]
fn a_range_has_the_elements_it_selects_and_the_text_in_them() {
    let page = Page::new("<p id=x>one <b>two</b> three</p>");
    let (one, two, three) = (&[0][..], &[1, 0][..], &[2][..]);
    let two_rect = page.letters(0.0, 4, 3);
    let around = page.range((one, 2), (three, 3));
    let expected = [
        page.letters(0.0, 2, 2),
        two_rect,
        two_rect,
        page.letters(0.0, 7, 3),
    ];
    assert_rects(&around, &expected, "from text to text");
    let whole = page.range((&[], 1), (&[], 2));
    assert_rects(&whole, &[two_rect, two_rect], "an element and its text");
    let inside = page.range((two, 1), (two, 2));
    assert_rects(&inside, &[page.letters(0.0, 5, 1)], "in one text");
    let into = page.range((one, 4), (two, 1));
    let expected = [page.letters(0.0, 4, 0), page.letters(0.0, 4, 1)];
    assert_rects(&into, &expected, "an element that is cut has no rect");
    assert!(page.range((&[], 1), (&[], 1)).is_empty(), "between nodes");
}

#[test]
fn only_the_topmost_elements_in_a_range_have_rects() {
    let page = Page::new(
        "<div id=x><div><div>one</div><div>two <b>bold</b></div></div><div>three</div></div>",
    );
    let (one, three) = (&[0, 0, 0][..], &[1, 0][..]);
    let expected = [
        page.letters(0.0, 1, 2),
        [0.0, 30.0, 400.0, 30.0],
        page.letters(1.0, 0, 4),
        page.letters(1.0, 4, 4),
        page.letters(2.0, 0, 2),
    ];
    let rects = page.range((one, 1), (three, 2));
    assert_rects(&rects, &expected, "the bold element is inside another");
    let rects = page.range((one, 1), (three, 0));
    let touched = [&expected[..4], &[page.letters(2.0, 0, 0)]].concat();
    assert_rects(&rects, &touched, "text that is only touched");
}

#[test]
fn a_range_has_no_text_of_boxes_without_lines() {
    let page = Page::new(
        "<div id=x>a<br>b<b style='display:inline-block;width:10px;height:10px'></b>c\
         <i hidden>d</i><script>e</script><!-- f --></div>",
    );
    let rects = page.range((&[], 0), (&[], 3));
    let expected = [
        page.letters(0.0, 0, 1),
        page.letters(0.0, 1, 0),
        page.letters(1.0, 0, 1),
    ];
    assert_rects(&rects, &expected, "a line break");
    let block = page.range((&[], 3), (&[], 4));
    assert_eq!((block[0][2], block[0][3], block.len()), (10.0, 10.0, 1));
    assert!(page.range((&[], 5), (&[], 8)).is_empty(), "nothing shown");
    let empty = Page::new("<p id=x></p>");
    assert!(empty.range((&[], 0), (&[], 0)).is_empty(), "empty element");
}

#[test]
fn a_range_outside_the_document_has_no_rects() {
    let page = Page::new("<p id=x>text</p>");
    let detached = page.dom.create_element("p");
    let text = page.dom.create_text_node("detached");
    assert!(page.dom.append_child_node(detached, text));
    let read = |start, end| page.dom.range_rects(start, 0, end, 1);
    assert_eq!(read(text, text), Some(Vec::new()));
    assert_eq!(read(detached, detached), Some(Vec::new()));
    assert_eq!(page.dom.client_rects(detached), Some(Vec::new()));
    let shown = page.dom.range_rects(page.at(&[0]), 0, page.at(&[0]), 1);
    assert_eq!(shown.map(|numbers| numbers.len()), Some(4));
}

#[test]
fn rects_move_with_a_scroller_and_not_with_the_page() {
    let page = Page::new(
        "<div id=x style='height:40px;overflow:auto'><p>a</p><p>b</p><p>c</p></div>\
         <div style='height:2000px'></div>",
    );
    let text = [1, 0];
    let read = || page.range((&text, 0), (&text, 1));
    let before = read();
    page.dom.set_page_scroll(0.0, 50.0);
    assert_rects(&read(), &before, "document coordinates");
    assert!(page.dom.scroll_node_by(page.id("#x"), 0.0, 20.0));
    let [x, y, width, height] = before[0];
    assert_rects(&read(), &[[x, y - 20.0, width, height]], "in the scroller");
}

#[test]
fn a_range_in_svg_text_has_the_rect_of_the_text() {
    let page = Page::new(
        "<svg id=x width=200 height=50 style='display:block'><text x=5 y=20>abc</text></svg>",
    );
    let text = page.element("text");
    assert!(text.len() == 1 && text[0][2] > 0.0, "{text:?}");
    assert_rects(&page.range((&[0, 0], 0), (&[0, 0], 3)), &text, "its text");
}

#[test]
fn a_range_in_a_skipped_auto_box_has_the_same_rects_as_its_client_rects() {
    let html = "<!DOCTYPE html><style>body { margin: 0; font: 20px/30px monospace }\
        #spacer { height: 5000px }\
        #box { content-visibility: auto; contain-intrinsic-size: auto 40px; width: 100px }\
        #hidden { content-visibility: hidden; width: 100px }</style>\
        <p id=before>before</p><div id=spacer></div><div id=box>hello</div>\
        <div id=hidden>hello</div>";
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let box_id = query_selector_id(&dom, "#box");
    let text = dom.child_ids(box_id)[0];
    let range = dom.range_rects(text, 0, text, 5).expect("range rects");
    assert_eq!(range.len(), 4, "one rect for the skipped text: {range:?}");
    assert!(
        range[2] > 0.0 && range[3] > 0.0 && range[1] >= 5000.0,
        "{range:?}"
    );
    let before = dom.child_ids(query_selector_id(&dom, "#before"))[0];
    let across = dom.range_rects(before, 0, text, 4).expect("range rects");
    assert_eq!(
        across.len(),
        12,
        "before, spacer and the skipped text: {across:?}"
    );
    assert!(across[10] > 0.0 && across[11] > 0.0, "{across:?}");
    let hidden = dom.child_ids(query_selector_id(&dom, "#hidden"))[0];
    let hidden_range = dom.range_rects(hidden, 0, hidden, 5).expect("range rects");
    assert_eq!(hidden_range.len(), 4, "content-visibility:hidden control");
    assert!(
        hidden_range[2] > 0.0 && hidden_range[3] > 0.0,
        "{hidden_range:?}"
    );
}
