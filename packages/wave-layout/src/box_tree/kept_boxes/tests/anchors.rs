// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Boxes that are placed by an anchor somewhere else. They move with it, and all other boxes on the
//! page keep their layouts.

use super::*;

const CSS: &str = ".a{anchor-name:--a} .row{height:2px} .cb{position:relative}\
    i{position:absolute;left:anchor(--a right,1px);top:anchor(--a bottom,2px)}";

fn append_row(page: &mut Page, class: &str) -> NodeId {
    let (list, row) = (page.only("#list"), page.create("p", class, "new"));
    assert!(page.doc.append_child(list, row));
    row
}

#[test]
fn anchors_that_place_nothing_change_nothing() {
    for change in ["a new row", "a restyled row"] {
        let rows = "<p class='row a'>row</p>".repeat(64);
        let mut page = Page::new(CSS, &format!("<div id='list'>{rows}</div>"));
        let row = page.select(".row")[30];
        if change == "a new row" {
            append_row(&mut page, "row a");
        } else {
            page.set_attr(row, "style", "padding-top:3px");
        }
        page.layout();
        assert_eq!(page.reused().1, 0, "{change}");
        page.assert_fresh(change);
    }
}

#[test]
fn a_box_with_an_anchor_leaves_the_layouts_of_the_others_alone() {
    let tips = [
        "<div class='cb'><b class='a'>anchor</b><i>tip</i></div>",
        "<p><b class='a'>anchor</b></p><p>text<i>tip</i></p>",
        "<div class='cb'><p class='a'>anchor</p></div><div><p>text</p><i>tip</i></div>",
    ];
    for tip in tips {
        let [small, large] = [64, 256].map(|count| {
            let body = format!(
                "<div id='list'>{}</div>{tip}",
                "<p class='row'>row</p>".repeat(count)
            );
            let mut page = Page::new(CSS, &body);
            append_row(&mut page, "row");
            let (_, laid_out) = page.work_of_layout();
            assert_eq!(page.reused().1, 0, "{tip}");
            page.assert_same_as_fresh(tip);
            laid_out
        });
        assert_eq!(small, large, "{tip}: 4x the rows add no layouts");
        assert!(small <= 8, "{tip}: {small} boxes are laid out");
    }
}

/// A copy of text without lines lacks what is in its inline blocks, and one of those is the anchor
/// here. The page is longer than what keeps its lines.
#[test]
fn an_anchor_in_text_out_of_sight_still_places_its_box() {
    let css = format!("{CSS} p{{line-height:20px}} .ib{{display:inline-block}}");
    let rows = "<p>row</p>".repeat(200);
    let body = format!(
        "<div id='list'>{rows}</div><div><div>text <span class='ib'><span>x</span>\
         <div class='a'>anchor</div></span></div></div><p>end<i>tip</i></p>"
    );
    let mut page = Page::new(&css, &body);
    let tip = page.only("i");
    let before = page.engine.bounding_client_rect(tip).expect("tip");
    for step in 1..4 {
        append_row(&mut page, "");
        page.layout();
        page.assert_fresh("a row before a far anchor");
        let after = page.engine.bounding_client_rect(tip).expect("tip");
        assert_eq!(after.y - before.y, 20.0 * step as f32, "step {step}");
    }
}

/// Every anchor with a name is found, however many there are, so one at the end leaves a box at
/// the start where it was.
#[test]
fn the_last_of_many_anchors_keeps_the_first_box_where_it_was() {
    let rows = "<p class='row a'></p>".repeat(4096);
    let first = "<div class='cb'><p class='a'>first</p><i>tip</i></div>";
    let mut page = Page::new(CSS, &format!("{first}<div id='list'>{rows}</div>"));
    let tip = page.only("i");
    let placed = page.engine.bounding_client_rect(tip).expect("tip");
    append_row(&mut page, "row a");
    page.layout();
    page.assert_fresh("one anchor more than 4096");
    assert_eq!(page.engine.bounding_client_rect(tip), Some(placed));
}
