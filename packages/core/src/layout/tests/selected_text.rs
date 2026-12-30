// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A selection of text without lines, and clicks on it. Both need the lines, and their offsets have
//! to count in the DOM, where the markup is indented.

use super::inline_eviction::{is_evicted, setup_with};
use crate::layout::caret_moves::{caret_on_line_of, caret_rect};
use crate::layout::client_rects::range_rects;
use crate::layout::hit_test::caret_at;
use crate::test_support::query_selector_id;
use crate::DomHandle;
use wave_layout::query::LineStep;

const SPACE: usize = "\n          ".len();

fn page() -> String {
    let rows: String = (0..200)
        .map(|i| {
            format!(
                "<p id=p{i}>\n          caf\u{e9} number <b>\n          {i}</b>\n          \
                 and more</p>\n"
            )
        })
        .collect();
    format!("<!DOCTYPE html><style>body{{margin:0;font:16px/20px monospace}}</style>{rows}")
}

fn both() -> [DomHandle; 2] {
    [None, Some(2.0)].map(|eviction| setup_with(&page(), eviction))
}

/// Select from the second letter of a row to the second letter of its last text, and bring the page
/// up to date.
fn select_row(dom: &DomHandle, row: &str) {
    let texts = dom.child_ids(query_selector_id(dom, row));
    let from = SPACE as u32 + 1;
    assert!(dom.set_dom_selection(texts[0], from, texts[2], from));
    dom.resolve_layout();
}

#[test]
fn offscreen_text_gets_its_highlight_when_it_comes_into_view() {
    let y = 170 * 36;
    let [plain, selected] = [false, true].map(|is_selected| {
        let [keep, evict] = both();
        if is_selected {
            select_row(&keep, "#p170");
            select_row(&evict, "#p170");
        }
        assert!(is_evicted(&evict, "p170"), "the row starts without lines");
        let scenes = [&keep, &evict].map(|dom| dom.render_scene(0, y, 0, 0, false, true));
        assert!(scenes[0] == scenes[1], "selected: {is_selected}");
        let [scene, _] = scenes;
        scene
    });
    assert!(plain != selected, "the selection is not painted");
}

#[test]
fn a_caret_goes_down_through_text_without_lines() {
    let [keep, evict] = both();
    for dom in [&keep, &evict] {
        let text_in = |row: usize| {
            let texts = dom.child_ids(query_selector_id(dom, &format!("#p{row}")));
            dom.resolve_node_id(texts[0]).expect("text")
        };
        let offset = SPACE + 5;
        let texts: Vec<_> = (0..200).map(text_in).collect();
        let (mut caret, mut goal) = ((texts[0], offset), None);
        for (row, &text) in texts.iter().enumerate().skip(1) {
            let mut doc = dom.doc_for_test().borrow_mut();
            let next = caret_on_line_of(&mut doc, caret, LineStep::Next, goal);
            let (found, at) = next.expect("a next row");
            assert_eq!(found, (text, offset), "row {row}");
            (caret, goal) = (found, Some(at));
        }
    }
}

#[test]
fn the_caret_rect_of_a_field_is_where_a_click_finds_it() {
    let html = "<!DOCTYPE html><style>body{margin:0}textarea{font:16px/20px monospace;width:90px;\
        height:80px;padding:3px;border:2px solid}</style><textarea>caf\u{e9} and more</textarea>";
    let dom = setup_with(html, None);
    let field = dom.resolve_node_id(query_selector_id(&dom, "textarea"));
    let field = field.expect("field");
    let mut doc = dom.doc_for_test().borrow_mut();
    for offset in 0..=13 {
        let rect = caret_rect(&mut doc, (field, offset)).expect("a caret has a rect");
        assert_eq!((rect.width, rect.height), (0.0, 20.0));
        let caret = caret_at(&mut doc, rect.x, rect.y + 10.0);
        assert_eq!(caret, Some((field, offset)));
    }
}

#[test]
fn a_click_on_text_without_lines_finds_its_letters() {
    let [keep, evict] = both();
    assert!(is_evicted(&evict, "p170"), "the row starts without lines");
    let text_in = |dom: &DomHandle| {
        let texts = dom.child_ids(query_selector_id(dom, "#p170"));
        dom.resolve_node_id(texts[0]).expect("text")
    };
    let offset = SPACE + 5;
    let ends = [(text_in(&keep), offset); 2];
    let rects = range_rects(&mut keep.doc_for_test().borrow_mut(), ends[0], ends[1]);
    let rect = rects.first().expect("a caret has a rect");
    for dom in [&keep, &evict] {
        let wanted = Some((text_in(dom), offset));
        let mut doc = dom.doc_for_test().borrow_mut();
        let middle = rect.y + rect.height / 2.0;
        assert_eq!(caret_at(&mut doc, rect.x, middle), wanted);
    }
}
