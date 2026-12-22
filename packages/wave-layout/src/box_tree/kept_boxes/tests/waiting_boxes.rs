// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pages that are as long as their feed, with a header, a footer or a menu that wait for the page
//! or stick to it. Those have to end up where a fresh page puts them.

use super::grown_blocks::{
    check_random_lists, work_in_place, work_of_appends, ITEMS, MESSAGE, PASS, PLAIN_ITEMS,
};
use super::text_edits::Edit;
use super::*;

/// Every page has its messages in `#log`, and the boxes around that depend on the height of the
/// page in different ways, or not at all.
const FEEDS: &[(&str, &str, &str)] = &[
    (
        "a fixed header",
        "header{position:fixed;top:0;left:0;right:0} main{padding-top:20px}",
        "<header>head</header><main id='log'>#</main>",
    ),
    (
        "a sticky header",
        "header{position:sticky;top:0}",
        "<header>head</header><main><div id='log'>#</div></main>",
    ),
    (
        "a sticky title in the part that grows",
        "h2{position:sticky;top:0;margin:0;font-size:10px}",
        "<main><h2>title</h2><div id='log'>#</div></main>",
    ),
    (
        "a footer at the end of the page",
        "body{position:relative} footer{position:absolute;bottom:0;right:3px}",
        "<main id='log'>#</main><footer>foot</footer>",
    ),
    (
        "a menu below the feed",
        "nav{position:absolute;width:50px}",
        "<main id='log'>#</main><nav>menu</nav>",
    ),
    (
        "a box with a size from the page",
        "body{position:relative} aside{position:absolute;top:50%;height:10%;width:20px}",
        "<aside>side</aside><main id='log'>#</main>",
    ),
];

#[test]
fn a_new_message_costs_the_same_on_a_page_of_any_length() {
    let row = ("div", "<b>name</b><p class='t'>new</p>");
    for &(name, css, body) in FEEDS {
        let work = [500, 10_000].map(|count| {
            let body = body.replace('#', &MESSAGE.repeat(count));
            let mut page = Page::new(css, &format!("{body}{PASS}"));
            let work = work_of_appends(&mut page, name, row);
            if count == 500 {
                page.assert_same_as_fresh(name);
            }
            work
        });
        assert_eq!(work[0], work[1], "{name}: 20x the messages");
        for work in &work[0] {
            assert!(work.laid_out <= 12, "{name}: {work:?}");
            assert!(work.visits.visited <= 80, "{name}: {work:?}");
        }
    }
}

/// A longer text in a menu moves the menu and nothing else on the page. So the page itself is laid
/// out around its old content.
#[test]
fn a_waiting_box_can_grow_at_the_same_cost_on_any_page() {
    let work = [500, 10_000].map(|count| {
        let rows = MESSAGE.repeat(count);
        let body = format!("<nav><p id='x'>menu</p></nav><main>{rows}</main>");
        let mut page = Page::new("nav{position:fixed;bottom:0;width:60px}", &body);
        let text = page.only("#x");
        page.edit(text, Edit::Set, "a text of several lines");
        work_in_place(&mut page, "a longer menu")
    });
    assert_eq!(work[0], work[1], "20x the messages");
}

/// `.list` elements get new children, and `.t` elements other texts. The classes `k1` and `k2` make
/// some of the new boxes wait, stick or paint in a layer.
const PAGES: &[(&str, &str, &str)] = &[
    (
        "a fixed header and a fixed footer",
        "header{position:fixed;top:0;left:0;right:0;height:14px} footer{position:fixed;bottom:0}\
         .k1{position:relative}",
        "<header>head</header><main class='list'><p class='item t'>one</p>\
         <p class='item t'>two</p></main><footer class='t'>foot</footer>",
    ),
    (
        "a sticky header",
        "header{position:sticky;top:0} h3{position:sticky;top:14px;margin:0} .k1{opacity:.5}\
         .k2{position:sticky;top:12px} section{padding:2px}",
        "<header class='t'>head</header><section><h3>part</h3><div class='list'>\
         <p class='item t'>one</p></div></section><section><h3 class='t'>part</h3>\
         <div class='list'><p class='item t'>two</p></div></section>",
    ),
    (
        "a footer at the bottom of the page",
        "body{position:relative;padding:1px 0} footer{position:absolute;bottom:0;left:0;right:0}\
         .k1{position:relative;top:3px} .k2{height:0;margin:9px 0}",
        "<div class='list'><p class='item t'>one</p><p class='item t'>two</p></div>\
         <footer class='t'>foot</footer>",
    ),
    (
        "boxes at their static place",
        "nav,i{position:absolute} .k1{position:relative} .k2{margin:-4px 0 30px}\
         .low{position:relative}",
        "<div class='list'><p class='item t'>one</p></div><div><p class='t'>two <i>x</i></p>\
         <nav>menu</nav></div><section class='list low'><p class='item'>three <i>y</i></p>\
         </section>",
    ),
    (
        "boxes with sizes from the page",
        "body{position:relative} aside{position:absolute;top:10%;bottom:20%;right:0}\
         nav{position:absolute;top:0;left:50%;height:30%} .k1{margin:0.7px 0 11.3px}",
        "<aside>side</aside><nav class='t'>menu</nav><div class='list'>\
         <p class='item t'>one</p><p class='item t'>two</p></div>",
    ),
    (
        "waiting boxes in each other",
        "main{position:relative;margin-top:7px} aside{position:absolute;bottom:0;width:90px}\
         aside i{position:fixed} aside b{position:absolute;top:100%} .k2{margin:9px 0}",
        "<main><div class='list'><p class='item t'>one</p></div><aside><div class='list'>\
         <p class='item t'>in</p></div><i>fixed</i><b>below</b></aside></main><p>after</p>",
    ),
    (
        "rows that wait",
        "body{position:relative} .k1{position:absolute;right:0} .k2{position:fixed;top:0}\
         .k3{position:absolute;bottom:0;left:9px}",
        "<div class='list'><p class='item t'>one</p><p class='item t'>two</p></div>\
         <p class='t'>after</p><section class='list'><p class='item t'>three</p></section>",
    ),
    (
        "rows with layers and boxes behind them",
        "i{position:absolute;left:3px} .k1{position:relative} .k2{transform:scale(1)}",
        "<p>a<i>1</i></p><div class='list'><p class='item'>b<i>2</i></p></div>\
         <div><div class='list'><p class='item'>c<i>3</i></p></div><p>d<i>4</i></p></div>",
    ),
    (
        "boxes that wait outside of a flex container",
        "body{display:flex;flex-direction:column;position:relative} main{position:relative}\
         nav{position:absolute;bottom:1px} footer{position:absolute;bottom:0;right:0}",
        "<main><div class='list'><p class='item t'>one</p></div><nav class='t'>menu</nav></main>\
         <footer>foot</footer>",
    ),
    (
        "sticky boxes with other insets",
        "header{position:sticky;top:10%} footer{position:sticky;bottom:0}\
         .k1{position:sticky;top:0;bottom:0} .k2{position:sticky;top:20%}",
        "<header>head</header><div class='list'><p class='item t'>one</p></div>\
         <footer class='t'>foot</footer>",
    ),
    (
        "bullets beside waiting boxes",
        "ul{padding-left:20px;position:relative} nav{position:absolute;bottom:0;right:0}",
        "<ul class='list'><li class='item t'>one</li><li class='item t'>two</li></ul>\
         <ul><li class='list'><p class='item t'>three</p></li><nav>menu</nav></ul>",
    ),
];

/// How many of the first pages are about new blocks that mostly need no pass. All others are only
/// about the result.
const PLAIN_PAGES: usize = 5;

#[test]
fn random_changes_below_a_header_match_a_fresh_page() {
    for (name, css, body) in PAGES {
        let mut page = Page::new(css, &format!("{body}{PASS}"));
        check_random_lists(name, &mut page, ITEMS);
    }
}

#[test]
fn random_changes_below_a_header_mostly_stay_in_place() {
    for (name, css, body) in &PAGES[..PLAIN_PAGES] {
        let mut page = Page::new(css, &format!("{body}{PASS}"));
        let in_place = check_random_lists(name, &mut page, &ITEMS[..PLAIN_ITEMS]);
        assert!(in_place >= 20, "{name}: {in_place} of 120 steps");
    }
}
