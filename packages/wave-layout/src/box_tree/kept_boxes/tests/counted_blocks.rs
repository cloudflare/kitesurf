// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lists with numbers, and pages with counters and quotes. New boxes only need all others if one of
//! those shows something that the new ones count.

use super::grown_blocks::{check_random_lists, work_of_appends, ITEMS, PASS};
use super::*;

struct Counted {
    name: &'static str,
    css: &'static str,
    body: &'static str,
    row: (&'static str, &'static str),
}

/// Pages that show counters, while no box outside of `#log` shows one that a new row changes. The
/// same row is in there `#` times.
const COUNTED: &[Counted] = &[
    Counted {
        name: "a list with numbers",
        css: "",
        body: "<ol id='log'>#</ol>",
        row: ("li", "text"),
    },
    Counted {
        name: "bullets beside a list with numbers",
        css: "",
        body: "<ol><li>one</li><li>two</li></ol><ul id='log'>#</ul>",
        row: ("li", "text"),
    },
    Counted {
        name: "code with numbered lines",
        css: "pre{counter-reset:line;margin:0} code{display:block;counter-increment:line}\
              code::before{content:counter(line) ' '}",
        body: "<main id='log'>#</main>",
        row: ("div", "<pre><code>a</code><code>b</code></pre>"),
    },
    Counted {
        name: "headings with numbers",
        css: "h2{counter-increment:part} h2::before{content:counter(part) ' '}",
        body: "<h2>one</h2><h2>two</h2><main id='log'>#</main>",
        row: ("div", "<p>text</p>"),
    },
    Counted {
        name: "quotes elsewhere",
        css: "",
        body: "<p><q>one <q>two</q></q></p><main id='log'>#</main>",
        row: ("div", "<p>text</p>"),
    },
];

#[test]
fn a_new_row_costs_the_same_among_counters() {
    for case in COUNTED {
        let (tag, html) = case.row;
        let row = format!("<{tag} class='msg'>{html}</{tag}>");
        let work = [500, 10_000].map(|count| {
            let body = case.body.replace('#', &row.repeat(count));
            let mut page = Page::new(case.css, &format!("{body}{PASS}"));
            let work = work_of_appends(&mut page, case.name, case.row);
            if count == 500 {
                page.assert_same_as_fresh(case.name);
            }
            work
        });
        assert_eq!(work[0], work[1], "{}: 20x the rows", case.name);
        for work in &work[0] {
            assert!(work.laid_out <= 12, "{}: {work:?}", case.name);
        }
    }
}

/// `.list` elements get new children, which count for others in all ways that there are. The new
/// ones have one of the classes `k0` to `k3`.
const PAGES: &[(&str, &str, &str)] = &[
    (
        "numbers that start elsewhere",
        "",
        "<ol class='list' start='7'><li class='item t'>one</li><li class='item t'>two</li></ol>\
         <ol class='list'><li class='item t' value='3'>three</li></ol>\
         <ol><div class='list'><li class='item t'>four</li></div><li>last</li></ol>\
         <ul class='list'><li class='item t'>five</li></ul>",
    ),
    (
        "numbers in numbers",
        ".k1{list-style:none} .k2{list-style-type:lower-roman} ul{list-style:none}",
        "<ol class='list'><li class='item t'>one</li><li>two<ol class='list'>\
         <li class='item t'>three</li></ol></li></ol><ul class='list'><li>four</li></ul>",
    ),
    (
        "numbers of items without a list",
        "p{display:list-item;list-style:decimal inside} .k1{display:block}",
        "<div class='list'><p class='item t'>one</p></div><div><section class='list'></section>\
         <p>two</p></div>",
    ),
    (
        "generated items with numbers",
        ".list::before{content:'x';display:list-item;list-style:decimal}\
         .k1::after{content:'y';display:list-item;list-style:decimal}",
        "<ol class='list'><li class='item t'>one</li></ol>\
         <ul class='list'><li class='item t'>two</li></ul>",
    ),
    (
        "items that a counter shows",
        "li::marker{content:counter(list-item) ') '} #pass::after{content:counter(list-item)}",
        "<ol class='list'><li class='item t'>one</li></ol>\
         <ul class='list'><li class='item t'>two</li></ul>",
    ),
    (
        "a counter in the list",
        ".list{counter-reset:n} .item{counter-increment:n} .item::before{content:counter(n) ' '}",
        "<div class='list'><p class='item t'>one</p><p class='item t'>two</p></div>\
         <div><div class='list'><p class='item t'>three</p></div></div>",
    ),
    (
        "a counter in each item",
        ".item{counter-reset:n} .item p{counter-increment:n} .item p::before{content:counter(n)}",
        "<div class='list'><div class='item'><p>one</p><p>two</p></div></div>\
         <div class='list'></div>",
    ),
    (
        "counters on all levels",
        ".k1{counter-reset:n 3} .k2{counter-set:n 5} .item p{counter-increment:n 2}\
         .k3 p{counter-reset:n} #all::before{content:counters(n,'.')}\
         #one::after{content:counter(n)}",
        "<div class='list'><p class='item t'>one</p></div><p id='one'>x</p>\
         <section><div class='list'></div><p id='all'>y</p></section>",
    ),
    (
        "a counter that only new items show",
        ".k1{counter-increment:n} .k2::before{content:counter(n)} .k3{counter-reset:n}",
        "<div class='list'><p class='item t'>one</p></div><div class='list'></div>",
    ),
    (
        "quotes",
        ".k1::before{content:open-quote} .k2::after{content:close-quote}\
         .k3::before{content:no-open-quote} #pass::before{content:open-quote}",
        "<p><q>zero</q></p><div class='list'><p class='item t'>one</p></div>",
    ),
    (
        "elements without boxes",
        ".k1{display:contents;counter-increment:n} .k2{display:none;counter-increment:n}\
         #pass::before{content:counter(n)}",
        "<div class='list'><p class='item t'>one</p></div>",
    ),
    (
        "elements without boxes that nothing shows",
        ".k1{display:contents;counter-increment:n} .k2{display:none;counter-increment:n}",
        "<div class='list'><p class='item t'>one</p></div>",
    ),
];

#[test]
fn random_changes_among_counters_match_a_fresh_page() {
    for (name, css, body) in PAGES {
        let mut page = Page::new(css, &format!("{body}{PASS}"));
        check_random_lists(name, &mut page, ITEMS);
    }
}

/// Few of the elements in the other test are items of a list, but only those change a number. An
/// end of a list with numbers must not need a pass.
#[test]
fn random_items_of_lists_match_a_fresh_page() {
    let items = [("li", "new"), ("li", "<p>one</p><p>two</p>"), ("p", "new")];
    for (name, css, body) in &PAGES[..5] {
        let mut page = Page::new(css, &format!("{body}{PASS}"));
        let in_place = check_random_lists(name, &mut page, &items);
        assert!(*name != PAGES[0].0 || in_place >= 10, "{in_place} of 120");
    }
}
