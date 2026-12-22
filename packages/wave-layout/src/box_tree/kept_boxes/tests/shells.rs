// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pages with a flex or grid container around everything. It gives its items a trial layout and
//! stretches them to the height of the page, which most boxes in them must not notice.

use super::left_behind::{doc_page, show_all, DOC_CSS};
use super::*;

const SHELLS: [(&str, &str); 5] = [
    ("a row", "body{display:flex} main{flex:1;min-width:0}"),
    (
        "a column",
        "body{display:flex;flex-direction:column;min-height:100vh} main{flex:1 0 auto}",
    ),
    (
        "a grid",
        "body{display:grid;grid-template-columns:50px 1fr}",
    ),
    (
        "a grid in a row",
        "body{display:flex} main{flex:1;display:grid}",
    ),
    (
        "a positioned sidebar",
        "body{position:relative} nav{position:absolute;top:0;width:50px} main{margin-left:50px}",
    ),
];

#[derive(Clone, Copy, Debug)]
enum Change {
    Append,
    Pad,
}

/// Change something in `main` that makes the page higher. The change is in the last paragraph or
/// after it, so nothing else moves.
fn grow(page: &mut Page, change: Change) {
    let last = *page.select("main p").last().expect("a paragraph");
    match change {
        Change::Append => {
            let row = page.create("p", "", "new");
            let parent = page.parent(last);
            assert!(page.doc.append_child(parent, row));
        }
        Change::Pad => page.set_attr(last, "style", "padding-top:7px"),
    }
}

fn boxes_of_growth(css: &str, body: &str, change: Change) -> u32 {
    let mut page = Page::new(css, body);
    grow(&mut page, change);
    let (_, laid_out) = page.work_of_layout();
    page.assert_fresh(&format!("{change:?} in {css}"));
    laid_out
}

#[test]
fn a_growing_page_lays_out_the_same_boxes_however_long_it_is() {
    let wrapped = |rows: &str| format!("<nav>menu</nav><main>{rows}</main>");
    let direct = |rows: &str| {
        let rows = rows.replace("<div id='list'>", "").replace("</div>", "");
        format!("<nav>menu</nav><main>{rows}</main>")
    };
    let beside = |rows: &str| {
        let content = "<div style='height:600px'></div><p>text</p>";
        format!("<nav>{rows}</nav><main>{content}</main>")
    };
    type Body<'a> = &'a dyn Fn(&str) -> String;
    let pages: [(&str, Body<'_>); 3] = [
        ("rows in a box", &wrapped),
        ("rows in the item", &direct),
        ("rows beside it", &beside),
    ];
    for (shell, css) in SHELLS {
        for (place, body) in pages {
            for change in [Change::Append, Change::Pad] {
                let [small, large] =
                    [64, 256].map(|count| boxes_of_growth(css, &body(&thin_rows(count)), change));
                let label = format!("{change:?} in {shell}, {place}");
                assert_eq!(small, large, "{label}: 4x the rows add no layouts");
                assert!(small <= 16, "{label}: {small} boxes are laid out");
            }
        }
    }
}

/// The sections have headings that stick to the viewport, floats, and positioned boxes that wait
/// for the page, whose height is another one after every change.
#[test]
fn a_growing_documentation_page_lays_out_the_same_boxes_in_any_container() {
    for (shell, css) in SHELLS {
        for change in [Change::Append, Change::Pad] {
            let [small, large] = [16, 64].map(|count| {
                let mut page = Page::new(&format!("{DOC_CSS}{css}"), &doc_page(count));
                show_all(&mut page);
                grow(&mut page, change);
                let (_, laid_out) = page.work_of_layout();
                page.assert_fresh(&format!("{change:?} in {shell}, {count} sections"));
                laid_out
            });
            assert_eq!(small, large, "{change:?} in {shell}: 4x the sections");
            assert!(small <= 30, "{change:?} in {shell}: {small} boxes");
        }
    }
}

/// Content that does read the height of the page, on its own or for something in it. It has to
/// change along with the page.
const READERS: [(&str, &str, &str); 5] = [
    (
        "a percentage",
        ".x{height:50%}",
        "<div class='x'>half</div>",
    ),
    (
        "a limit",
        ".x{max-height:10%;overflow:hidden}",
        "<div class='x'>a<br>b<br>c</div>",
    ),
    (
        "a percentage in a line",
        ".x{display:inline-block;width:5px;height:20%}",
        "<b class='x'></b> text",
    ),
    (
        "a percentage of a percentage",
        ".x,.y{height:50%}",
        "<div class='x'><div class='y'>quarter</div></div>",
    ),
    (
        "vertical text",
        ".x{writing-mode:vertical-rl}",
        "<div><div class='x'>some words that wrap in a low page</div></div>",
    ),
];

#[test]
fn content_that_reads_the_height_of_the_page_follows_it() {
    for (shell, shell_css) in SHELLS {
        for (name, css, content) in READERS {
            for doctype in ["<!doctype html>", ""] {
                let mut page = Page::from_html(&format!(
                    "{doctype}<style>{BASE_CSS}{shell_css}{css}</style><body><nav>menu</nav>\
                     <main>{content}<div><p>row</p></div></main></body>"
                ));
                for change in [Change::Append, Change::Append, Change::Pad] {
                    grow(&mut page, change);
                    page.layout();
                    page.assert_fresh(&format!("{name} in {shell} {doctype:?}: {change:?}"));
                }
            }
        }
    }
}

/// Layouts of a page without vertical text do not have the room below a box in their key, so none
/// of them may be used once there is such text.
#[test]
fn vertical_text_that_comes_later_has_the_room_of_the_page() {
    for (shell, css) in SHELLS {
        let css = format!("{css} .v{{writing-mode:vertical-rl}}");
        let words = "some words that wrap in a low page";
        let body = format!("<nav>menu</nav><main><div id='x'>{words}</div><p>row</p></main>");
        let mut page = Page::new(&css, &body);
        let words = page.select("#x")[0];
        for class in ["v", "", "v", ""] {
            page.set_attr(words, "class", class);
            page.layout();
            page.assert_fresh(&format!("class {class:?} in {shell}"));
            let has_vertical_text = page.engine.boxes().has_vertical_text();
            assert_eq!(has_vertical_text, class == "v", "{class:?} in {shell}");
            grow(&mut page, Change::Append);
            page.layout();
            page.assert_fresh(&format!("a row after class {class:?} in {shell}"));
        }
    }
}
