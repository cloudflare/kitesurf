// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Items that a flex or grid container lays out to see how high they are. If that is the height
//! they get, the first layout has to stay, and be the one that a second one would have been.

use super::in_place::visits_of_layout;
use super::left_behind::{change_page, show_all, Moving, MOVING};
use super::text_edits::Random;
use super::*;
use crate::fc::given_height::ALWAYS_NOTICED;
use crate::fc::LAID_OUT;

/// Only their content makes these as high as they are, so that no item grows. An item that does is
/// laid out again at its new height.
const CONTAINERS: [(&str, &str); 10] = [
    ("a row", "body{display:flex} main{flex:1;min-width:0}"),
    ("a column", "body{display:flex;flex-direction:column}"),
    (
        "a column in a row",
        "body,main{display:flex} main{flex:1;min-width:0;flex-direction:column}",
    ),
    (
        "a row in a row",
        "body,main{display:flex} main,article{flex:1;min-width:0}",
    ),
    (
        "a row in a column in a row",
        "body,main,section{display:flex} main{flex:1;min-width:0;flex-direction:column}\
         article{flex:1;min-width:0}",
    ),
    (
        "a column with gaps off the grid",
        "body{display:flex;flex-direction:column;gap:3.3px;line-height:11.3px}",
    ),
    (
        "a column with a limit",
        "body{display:flex;flex-direction:column;min-height:50px} main{flex:1 0 auto}",
    ),
    (
        "a grid",
        "body{display:grid;grid-template-columns:50px 1fr}",
    ),
    (
        "a grid with rows",
        "body{display:grid;gap:3px;align-items:start;padding:5px}",
    ),
    (
        "a column in a grid",
        "body{display:grid;grid-template-columns:50px 1fr}\
         main{display:flex;flex-direction:column;min-width:0}",
    ),
];

fn article_page(rows: &str) -> String {
    format!(
        "<nav>menu</nav><main><header>head</header><section><article>{rows}</article></section>\
         <footer>foot</footer></main>"
    )
}

#[test]
fn the_first_load_lays_every_row_out_once() {
    for (name, css) in CONTAINERS {
        let [small, large] = [64, 256].map(|count| {
            LAID_OUT.set(0);
            Page::new(css, &article_page(&thin_rows(count)));
            LAID_OUT.get()
        });
        assert_eq!(large - small, 192, "{name}: one layout for each row");
        assert!(small - 64 <= 24, "{name}: {small} boxes for 64 rows");
    }
}

/// A trial has to guess where its item will be. Next to nothing may be missing from the guess, or
/// the item is laid out again there.
#[test]
fn a_grid_knows_where_the_rows_above_a_trial_end() {
    let css = "body{display:grid;gap:3px} nav{height:2500px;margin:5px 0} main{margin:7px 0}";
    let [small, large] = [64, 256].map(|count| {
        LAID_OUT.set(0);
        Page::new(css, &article_page(&thin_rows(count)));
        LAID_OUT.get()
    });
    assert_eq!(large - small, 192, "one layout for each row");
}

#[test]
fn a_change_copies_every_other_row_once() {
    for (name, css) in CONTAINERS {
        let [small, large] = [64, 256].map(|count| {
            let mut page = Page::new(css, &article_page(&thin_rows(count)));
            let row = page.select(".row")[count / 2];
            page.set_attr(row, "style", "padding-top:7px");
            let visits = visits_of_layout(&mut page);
            page.assert_fresh(name);
            visits.copied
        });
        assert_eq!(large - small, 192, "{name}: one copy of each row");
    }
}

/// Two pages that get the same changes. One of them has a second layout for every item, which is
/// what no trial may differ from.
struct Twins([Page; 2]);

impl Twins {
    fn new(html: &str) -> Self {
        Self([false, true].map(|is_twice| {
            ALWAYS_NOTICED.set(is_twice);
            let page = Page::from_html(html);
            ALWAYS_NOTICED.set(false);
            page
        }))
    }

    fn check(&mut self, label: &str, change: impl Fn(&mut Page)) {
        let looks = [0, 1].map(|index| {
            let page = &mut self.0[index];
            change(page);
            ALWAYS_NOTICED.set(index == 1);
            page.layout();
            ALWAYS_NOTICED.set(false);
            describe(&page.engine)
        });
        let different = looks[0].iter().zip(&looks[1]).find(|(a, b)| a != b);
        assert!(different.is_none(), "{label}: {different:#?}");
        assert_eq!(looks[0].len(), looks[1].len(), "{label}");
    }
}

/// What the items of a container can hold that has to do with a height: its own, the one of the
/// item, or the one that is left in the item.
const CONTENTS: &[(&str, &str, &str)] = &[
    ("a percentage", ".x{height:50%}", "<p class='x'>half</p>"),
    (
        "a percentage in a line",
        ".x{display:inline-block;width:5px;height:20%}",
        "text <b class='x'></b>",
    ),
    (
        "a percentage in an inline element",
        ".x{display:inline-block;width:5px;height:20%}",
        "<b>text <b class='x'></b></b>",
    ),
    (
        "an offset in percent",
        ".x{position:relative;top:10%}",
        "<p class='x'>moved</p>",
    ),
    (
        "a line that is moved in percent",
        ".x{position:relative;top:10%}",
        "text <b class='x'>moved</b>",
    ),
    (
        "a table with a percentage",
        ".x{height:50%}",
        "<table><tr><td><p class='x'>cell</p></td></tr></table>",
    ),
    (
        "a grid with rows in percent",
        ".x{display:grid;grid-template-rows:50% auto}",
        "<div class='x'><p>a</p><p>b</p></div>",
    ),
    (
        "a flex box with an image of its height",
        ".x{display:flex} canvas{height:50%}",
        "<div class='x'><canvas width='20' height='10'></canvas><p>text</p></div>",
    ),
    (
        "a flex box with a gap in percent",
        ".x{display:flex;flex-direction:column;row-gap:10%}",
        "<div class='x'><p>a</p><p>b</p></div>",
    ),
    (
        "a flex box that grows",
        ".x{display:flex;flex-direction:column} .x p{flex:1 1 40%}",
        "<div class='x'><p>a</p><p>b</p></div>",
    ),
    (
        "a box at the bottom",
        "main,article{position:relative} .x{position:absolute;bottom:0;height:25%}",
        "<p>text</p><p class='x'>low</p>",
    ),
    (
        "content in the middle",
        "article{align-content:center;min-height:90px}",
        "<p>text</p>",
    ),
    (
        "columns",
        "article{columns:2}",
        "<p>a<br>b<br>c</p><p>d<br>e</p>",
    ),
    (
        "vertical text",
        ".x{writing-mode:vertical-rl}",
        "<div><p class='x'>words that wrap in a low page</p></div>",
    ),
    (
        "margins and a float",
        ".x{float:right;width:9px;height:40px} p{margin:7px 0}",
        "<i class='x'></i><p>beside</p>",
    ),
];

#[test]
fn a_kept_trial_is_what_a_second_layout_would_have_been() {
    for (container, css) in CONTAINERS {
        for (name, content_css, content) in CONTENTS {
            for doctype in ["<!doctype html>", ""] {
                let body = format!(
                    "<nav>menu</nav><main>{content}<section>{content}<article>{content}\
                     <div><p class='last'>row</p></div></article></section></main>"
                );
                let mut twins = Twins::new(&format!(
                    "{doctype}<style>{BASE_CSS}{css} {content_css}</style><body>{body}</body>"
                ));
                let label = format!("{name} in {container} {doctype:?}");
                twins.check(&label, |_| {});
                for value in ["padding-top:30px", "padding-top:900px", ""] {
                    twins.check(&format!("{label}, {value:?}"), |page| {
                        let last = page.only(".last");
                        page.set_attr(last, "style", value);
                    });
                    twins.0[0].assert_fresh(&label);
                }
            }
        }
    }
}

#[test]
fn kept_trials_do_the_same_to_the_boxes_around_them() {
    for &Moving { name, css, body } in MOVING {
        for (container, container_css) in CONTAINERS {
            let mut twins = Twins::new(&format!(
                "<!doctype html><style>{BASE_CSS}{container_css} {css}</style><body>\
                 <nav>menu</nav><main><header>head</header>\
                 <section><article>{body}</article></section></main></body>"
            ));
            for step in 0..12u64 {
                let label = format!("{name} in {container}, step {step}");
                let seed = 0x2545_f491_4f6c_dd1d_u64.wrapping_mul(2 * step + 1);
                twins.check(&label, |page| {
                    change_page(page, &mut Random(seed));
                });
            }
        }
    }
}

/// Text keeps its lines down to three screens. A trial of an item has to know where the item is, or
/// the text in it would come out without lines on the screen.
#[test]
fn a_kept_trial_has_the_lines_of_the_place_where_its_item_ends_up() {
    for (container, css) in CONTAINERS {
        let rows = "<p>row</p>".repeat(300);
        let css = format!("{css} header{{height:900px;margin:5px 0}}");
        let mut twins = Twins::new(&format!(
            "<!doctype html><style>{BASE_CSS}{css}</style><body>{}</body>",
            article_page(&rows)
        ));
        // A grid keeps a trial wherever it guessed its item. Only which lines are kept differs.
        if container.contains("grid") {
            twins.check(container, show_all);
        }
        twins.check(container, |_| {});
        for height in ["100px", "2500px", "700px"] {
            twins.check(&format!("{container}, {height}"), |page| {
                let header = page.only("header");
                page.set_attr(header, "style", &format!("height:{height}"));
            });
        }
        show_all(&mut twins.0[0]);
        twins.0[0].assert_fresh(container);
    }
}
