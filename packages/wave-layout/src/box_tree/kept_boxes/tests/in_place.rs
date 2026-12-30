// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Edits of text that leave its box as large as it was. They must not touch the rest of the page,
//! and nothing may be able to tell that they did not.

use super::text_edits::{Edit, EDITS};
use super::*;
use crate::far_text::TEXT_BUDGET;
use crate::fragment_visits::{during, Visits};
use crate::geometry::PhysicalPoint;

fn growing_rows(count: usize) -> Page {
    let rows = "<p class='row'>row</p>".repeat(count);
    Page::new("#list{width:60px}", &format!("<div id='list'>{rows}</div>"))
}

pub(super) fn visits_of_layout(page: &mut Page) -> Visits {
    page.doc.resolve_styles();
    let Page { doc, text, engine } = page;
    during(|| {
        let _ = engine.layout_document_incremental(doc, text);
    })
}

#[test]
fn an_edit_that_changes_no_size_touches_the_same_few_fragments_on_any_page() {
    let [small, large] = [1_000, 100_000].map(|count| {
        let mut page = growing_rows(count);
        let rows = page.select(".row");
        [2, count / 2].map(|index| {
            EDITS.map(|edit| {
                page.edit(rows[index], edit, "s");
                let visits = visits_of_layout(&mut page);
                let rects = page.engine.client_rects(rows[index]);
                assert_eq!((rects.len(), rects[0].height), (1, 12.0), "{edit:?}");
                visits
            })
        })
    });
    assert_eq!(small, large, "100x the rows add no work");
    for visits in small.into_iter().flatten() {
        assert_eq!(visits.copied, 0);
        assert!(visits.visited <= 4, "{visits:?}");
    }
}

/// What a pass does for each row that did not change, which an edit beside a float still needs. All
/// steps that it no longer takes for the whole page bring this down.
#[test]
fn a_pass_looks_at_every_row_ten_times() {
    for count in [1_000, 100_000] {
        let rows = "<p class='row'>row</p>".repeat(count);
        let css = "#list{width:60px} i{float:left;width:5px;height:5px}";
        let mut page = Page::new(css, &format!("<div id='list'><i></i>{rows}</div>"));
        let row = page.select(".row")[count / 2];
        page.edit(row, Edit::Set, "a text of several lines");
        let visits = visits_of_layout(&mut page);
        assert!(visits.copied >= count - 10, "{count}: {visits:?}");
        assert!(visits.visited <= 10 * count + 60, "{count}: {visits:?}");
    }
}

/// A later layout copies what an edit left in place, so a cached layout that still has the old text
/// shows up after the next change.
#[test]
fn edited_rows_match_a_fresh_page_before_and_after_the_next_pass() {
    for case in CASES {
        let mut page = page_with_rows(case, "<!doctype html>");
        let values = ["row x", "a", "row y", "some more words", "row z"];
        for (step, value) in values.into_iter().enumerate() {
            for edit in EDITS {
                let rows = page.select("#list .row, #other .row");
                let row = rows[(2 * step + 1) % rows.len()];
                let text = first_text(&page.doc, row).expect("text");
                let element = page.parent(text);
                page.edit(element, edit, value);
                page.layout();
                page.assert_fresh(&format!("{}: {edit:?} {value:?}", case.name));
            }
            change_rows(&mut page, case, "append", 40 + step);
            page.layout();
            page.assert_fresh(&format!("{}: a row after {value:?}", case.name));
        }
    }
}

/// Rows in the container that a page has around everything, which measures all of them. One is much
/// longer than the others, so it alone decides how wide the content is.
#[test]
fn an_edit_below_a_flex_or_grid_container_copies_nothing_either() {
    let long = "<p>a paragraph that is a good deal longer than any of the others</p>";
    for css in [
        "body{display:flex} main{flex:1}",
        "body{display:flex;flex-direction:column} main{flex:1}",
        "body{display:grid;grid-template-columns:200px 1fr}",
        "body{display:grid;grid-template-columns:auto auto;align-items:start}",
    ] {
        let [small, large] = [1_000, 10_000].map(|count| {
            let rows = "<p class='row'>row</p>".repeat(count);
            let body = format!("<nav>side</nav><main>{long}{rows}</main>");
            let mut page = Page::new(css, &body);
            let rows = page.select(".row");
            [2, count / 2].map(|index| {
                EDITS.map(|edit| {
                    page.edit(rows[index], edit, "s");
                    visits_of_layout(&mut page)
                })
            })
        });
        assert_eq!(small, large, "{css}: 10x the rows add no copies");
        for visits in small.into_iter().flatten() {
            assert_eq!(visits.copied, 0, "{css}");
        }
    }
}

/// Containers that read more of `#x` than its height. All digits are as wide as each other, so
/// another number changes nothing of what they read.
const READ_BY_CONTAINER: &[(&str, &str, &str)] = &[
    (
        "a flex row",
        "main{display:flex}",
        "<main><p id='x'>12</p><p>two<br>lines</p></main>",
    ),
    (
        "baselines in a flex row",
        "main{display:flex;align-items:baseline} b{font-size:20px;line-height:30px}",
        "<main><p id='x'>12</p><p><b>two</b></p></main>",
    ),
    (
        "a flex column",
        "main{display:flex;flex-direction:column;align-items:center}",
        "<main><p id='x'>12</p><p>two</p></main>",
    ),
    (
        "a wrapping flex row",
        "main{display:flex;flex-wrap:wrap;width:70px} p{flex:1 0 auto}",
        "<main><p id='x'>12</p><p>a word</p><p>three</p></main>",
    ),
    (
        "a grid",
        "main{display:grid;grid-template-columns:auto 1fr;align-items:baseline}",
        "<main><p id='x'>12</p><p>two</p><p>three</p><p>four<br>lines</p></main>",
    ),
    (
        "a grid that centers",
        "main{display:grid;grid-template-columns:repeat(2,min-content);place-items:center}",
        "<main><p id='x'>12</p><p>two words</p><p>three</p></main>",
    ),
    (
        "a table cell in the middle of its row",
        "td{padding:1px}",
        "<table><tr><td id='x'>12</td><td>two<br>lines</td></tr><tr><td>wide</td></tr></table>",
    ),
    (
        "a block in a table cell",
        "td{padding:1px;vertical-align:bottom}",
        "<table><tr><td><p id='x'>12</p></td><td>two<br>lines</td></tr></table>",
    ),
    (
        "a float",
        "main{float:left}",
        "<main id='x'>12</main><p>two</p>",
    ),
    (
        "a block in a float",
        "main{float:right;padding:3px}",
        "<main><p id='x'>12</p></main><p>two</p>",
    ),
    (
        "a positioned box",
        "main{position:absolute;right:9px}",
        "<main><p id='x'>12</p></main><p>two</p>",
    ),
    (
        "an inline block",
        "b{display:inline-block;padding:2px}",
        "<p>text <b id='x'>12</b> after it</p>",
    ),
    (
        "a width from the content",
        "#x{width:fit-content}",
        "<p id='x'>12</p><p>two</p>",
    ),
    (
        "a list item",
        "",
        "<ol><li><p id='x'>12</p></li><li>two</li></ol>",
    ),
    (
        "a legend",
        "",
        "<fieldset><legend id='x'>12</legend><p>two</p></fieldset>",
    ),
    (
        "a sticky box",
        "main{position:sticky;top:0}",
        "<main><p id='x'>12</p></main><p>two</p>",
    ),
    (
        "a block beside a float",
        "i{float:left;width:9px;height:30px} main{overflow:hidden}",
        "<div><i></i><main><p id='x'>12</p></main></div>",
    ),
    (
        "containers in each other",
        "body{display:grid} main{display:flex} section{display:grid} td{padding:0}",
        "<main><section><table><tr><td><p id='x'>12</p></td></tr></table></section></main>",
    ),
];

#[test]
fn an_edit_stays_in_place_in_a_container_that_reads_the_same_of_it() {
    for (name, css, body) in READ_BY_CONTAINER {
        let mut page = Page::new(css, &format!("<div id='around'>{body}</div>"));
        let (element, around) = (page.only("#x"), page.only("#around"));
        for width in ["", "width:300px", "width:200px"] {
            if !width.is_empty() {
                page.set_attr(around, "style", width);
                page.layout();
                page.assert_fresh(&format!("{name}: {width}"));
                // The container has other notes by now, and some can be missing. This edit is the
                // one that may need a pass for that.
                page.edit(element, Edit::Set, "90");
                page.layout();
                page.assert_fresh(&format!("{name}: an edit after {width}"));
            }
            for (edit, value) in [(Edit::Set, "34"), (Edit::Replace, "56"), (Edit::Set, "78")] {
                page.edit(element, edit, value);
                let visits = visits_of_layout(&mut page);
                assert_eq!(visits.copied, 0, "{name}: {value} {width}");
                page.assert_fresh(&format!("{name}: {value} {width}"));
            }
        }
    }
}

/// Pages where something else than `#x` changes with its text, although its height does not. The
/// text of `#x` gets longer or shorter by a few letters.
const FELT_OUTSIDE: &[(&str, &str, &str)] = &[
    (
        "a width from the content",
        "#a{width:max-content} #b{max-width:fit-content}",
        "<div id='a'><p id='x'>one</p><p>two</p></div><div id='b'><p>three</p></div>",
    ),
    (
        "boxes that shrink to fit",
        "#a{float:left} #b{display:inline-block} #c{position:absolute}",
        "<div id='c'><div id='a'><div id='b'><p id='x'>one</p></div></div></div>",
    ),
    (
        "a justified block",
        "main{justify-items:center}",
        "<main><p id='x'>one</p><p>two</p></main>",
    ),
    (
        "items",
        "main{display:flex} section{display:grid;grid-template-columns:auto auto}",
        "<main><section><p id='x'>one</p><p>two</p></section><p>three</p></main>",
    ),
    (
        "a table",
        "td{padding:0}",
        "<table><tr><td><p id='x'>one</p></td><td>two</td></tr></table>",
    ),
    (
        "a block that is as wide as fits beside a float",
        "i{float:left;width:760px;height:14px} main{overflow:hidden}",
        "<div><i></i><main><p id='x'>one</p></main></div>",
    ),
    (
        "text that a float narrows",
        "i{float:right;width:770px;height:8px}",
        "<div><i></i><p id='x'>one</p><p>two</p></div>",
    ),
    (
        "columns",
        "main{columns:2;width:100px}",
        "<main><p id='x'>one</p><p>two</p><p>three</p></main>",
    ),
    (
        "a marker beside centered text",
        "li{text-align:center}",
        "<ul><li><p id='x'>one</p></li></ul>",
    ),
    (
        "a legend",
        "",
        "<fieldset><legend><p id='x'>one</p></legend><p>two</p></fieldset>",
    ),
    (
        "text that runs out of its box",
        "main{overflow:auto;width:20px} #x{white-space:nowrap}",
        "<main><p id='x'>one</p></main>",
    ),
    (
        "a box that waits for an ancestor",
        "main{position:relative} b{position:absolute}",
        "<main><p id='x'>one<b>box</b></p></main>",
    ),
    (
        "a ratio",
        "main{aspect-ratio:1;height:12px}",
        "<main><p id='x'>one</p></main>",
    ),
    (
        "the tallest item of a stretched row",
        "main{display:flex;width:90px} #x{flex:0 0 30px}",
        "<main><p id='x'>one more</p><p>two</p></main><p>after</p>",
    ),
    (
        "the tallest item of a grid row",
        "main{display:grid;grid-template-columns:30px 30px}",
        "<main><p id='x'>one more</p><p>two</p></main><p>after</p>",
    ),
    (
        "the tallest cell of a row",
        "table{table-layout:fixed;width:60px} td{padding:0}",
        "<table><tr><td id='x'>one more</td><td>two</td></tr></table><p>after</p>",
    ),
    (
        "a cell that is lower than its row",
        "table{table-layout:fixed;width:60px} td{padding:0}",
        "<table><tr><td id='x'>one more</td><td>a<br>b<br>c</td></tr></table>",
    ),
    (
        "vertical text",
        "main{writing-mode:vertical-rl;height:90px}",
        "<main><p id='x'>one</p><p>two</p></main>",
    ),
];

#[test]
fn a_change_that_is_felt_outside_of_the_box_lays_out_the_page() {
    for (name, css, body) in FELT_OUTSIDE {
        for edit in [Edit::Set, Edit::Append] {
            let mut page = Page::new(css, body);
            let element = page.only("#x");
            for value in ["one more", "a", "ones"] {
                page.edit(element, edit, value);
                page.layout();
                page.assert_fresh(&format!("{name}: {edit:?} {value:?}"));
            }
        }
    }
}

const LINKS: &str = "<p class='row'>a <a>link</a> and <b><i>other</i> words</b></p>";

#[test]
fn text_without_lines_stays_without_them_and_text_with_lines_keeps_them() {
    let mut page = Page::new("", &LINKS.repeat(400));
    let rows = page.select(".row");
    let has_lines = |page: &Page, index: usize| {
        let tree = page.engine.fragments();
        let row = tree.get(tree.fragments_for_node(rows[index])[0]);
        !tree.lines_for(row.expect("row")).is_empty()
    };
    for (index, is_near) in [(1, true), (350, false)] {
        for edit in EDITS {
            for link in page.select("a") {
                if page.parent(link) == rows[index] {
                    page.edit(link, edit, "text");
                }
            }
            assert_eq!(visits_of_layout(&mut page).copied, 0, "row {index}");
            assert_eq!(has_lines(&page, index), is_near, "row {index}");
            page.assert_same_as_fresh(&format!("{edit:?} in row {index}"));
        }
    }
    let Page { doc, text, engine } = &mut page;
    engine.set_page_scroll(0.0, 350.0 * 12.0);
    assert!(engine.ensure_visible_inline_shaped(doc, text) > 0);
    assert!(has_lines(&page, 350));
    let link = page.select("a")[350];
    page.edit(link, Edit::Set, "next");
    assert_eq!(visits_of_layout(&mut page).copied, 0);
    assert!(has_lines(&page, 350), "it is on screen");
}

#[test]
fn a_scrolled_box_in_the_text_keeps_its_offset() {
    let mut page = Page::new(
        "b{display:inline-block;height:12px;overflow:auto} i{display:block;height:90px}",
        "<p id='x'><u>one</u> <b><i>tall</i></b></p>",
    );
    let (element, scroller) = (page.only("u"), page.only("b"));
    let fragment = |page: &Page| page.engine.fragments().fragments_for_node(scroller)[0];
    let offset = PhysicalPoint { x: 0.0, y: 30.0 };
    let id = fragment(&page);
    page.engine.scroll_mut().set(id, offset);
    page.edit(element, Edit::Set, "two");
    page.layout();
    assert_eq!(page.engine.scroll().get(fragment(&page)), offset);
}

#[test]
fn text_that_comes_or_goes_matches_a_fresh_page() {
    let cases = [
        ("empty style", "#x:empty{height:20px}", "<p id='x'>one</p>"),
        (
            "counters",
            "body{counter-reset:n} #x{counter-increment:n} #x::before{content:counter(n)}",
            "<p id='x'>one</p>",
        ),
        (
            "auto direction",
            "#x{width:80px}",
            "<p id='x' dir='auto'>one</p>",
        ),
        (
            "first letter",
            "#x::first-letter{font-size:30px;color:red}",
            "<p id='x'>one</p>",
        ),
    ];
    for (name, css, html) in cases {
        for edit in [Edit::Set, Edit::Replace] {
            let mut page = Page::new(css, &format!("{html}<p>after</p>"));
            let element = page.only("#x");
            for value in ["", "two", " ", "שלום"] {
                page.edit(element, edit, value);
                page.layout();
                page.assert_same_as_fresh(&format!("{name}: {edit:?} {value:?}"));
            }
        }
    }
}

#[test]
fn the_lines_of_older_texts_do_not_pile_up() {
    let mut page = Page::new("", "<p id='x'>text</p><p>after</p>");
    let element = page.only("#x");
    let texts = ["ab ", "ba "].map(|word| word.repeat(1_000));
    page.edit(element, Edit::Set, &texts[1]);
    page.layout();
    let one = page.engine.fragments().text_bytes();
    for step in 0..(3 * TEXT_BUDGET / one) {
        page.edit(element, EDITS[2 * (step % 2)], &texts[step % 2]);
        assert_eq!(visits_of_layout(&mut page).copied, 0, "step {step}");
        let bytes = page.engine.fragments().text_bytes();
        assert!(bytes <= TEXT_BUDGET + 2 * one, "{bytes} bytes at {step}");
    }
    page.assert_same_as_fresh("many edits");
}
