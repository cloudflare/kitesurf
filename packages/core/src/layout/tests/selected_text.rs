// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A selection of text without lines, and clicks on it. Both need the lines, and their offsets have
//! to count in the DOM, where the markup is indented.

use super::inline_eviction::{is_evicted, setup_with};
use crate::layout::client_rects::range_rects;
use crate::layout::hit_test::caret_at;
use crate::test_support::query_selector_id;
use crate::DomHandle;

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

/// Select from the second letter of a row to the second letter of its last text, and give the page
/// the layout that a selection asks for.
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
