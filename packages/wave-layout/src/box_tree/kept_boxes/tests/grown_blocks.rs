// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Blocks that come and go, and texts that take another line. Only the lists around them may be
//! laid out again, and nothing may be able to tell that the rest of the page was not.

use super::in_place::visits_of_layout;
use super::text_edits::{Edit, Random};
use super::*;
use crate::box_builder::TREE_BUILDS;
use crate::fc::LAID_OUT;
use crate::fragment_visits::Visits;
use crate::geometry::PhysicalPoint;
use crate::sibling_visits;

pub(super) const MESSAGE: &str = "<div class='msg'><b>name</b><p class='t'>text</p></div>";

/// Logs that are as high whatever is in them, so nothing around one can tell what it holds. Every
/// one has its messages in `#log`.
const CHATS: &[(&str, &str, &str)] = &[
    (
        "a fixed height",
        "#log{height:200px;overflow:auto;padding:3px}",
        "<header>head</header><div id='log'>#</div><footer>foot</footer>",
    ),
    (
        "a height from a column",
        "body{height:300px;display:flex;flex-direction:column} main{flex:1;overflow:auto}\
         header{padding:4px}",
        "<header>head</header><main id='log'>#</main><footer>foot</footer>",
    ),
    (
        "a list in a log",
        "main{height:200px;overflow:auto} #log{padding:1px 0 5px} .msg{margin:7px 3px}",
        "<header>head</header><main><section><div id='log'>#</div></section></main>",
    ),
];

/// The container asks how wide the log would like to be, which its messages decide. It has to ask
/// again after every change.
const MEASURED_CHATS: &[(&str, &str, &str)] = &[
    (
        "a log beside a side bar",
        "body{display:flex;height:300px} nav{width:90px}\
         main{flex:1;display:flex;flex-direction:column} #log{flex:1;overflow:auto}",
        "<nav>side</nav><main><header>head</header><div id='log'>#</div></main>",
    ),
    (
        "a log in a grid",
        "main{display:grid;grid-template-columns:90px 1fr;grid-template-rows:150px}\
         #log{overflow:auto}",
        "<main><nav>side</nav><div id='log'>#</div></main>",
    ),
];

pub(super) const PASS: &str = "<p id='pass'>pass</p>";

fn chat((_, css, body): (&str, &str, &str), count: usize) -> Page {
    let body = body.replace('#', &MESSAGE.repeat(count));
    Page::new(css, &format!("{body}{PASS}"))
}

/// How much one layout did. `siblings` counts the steps through lists of children, where a look at
/// the whole log would show up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Work {
    pub(super) visits: Visits,
    pub(super) laid_out: u32,
    siblings: usize,
}

pub(super) fn work_in_place(page: &mut Page, label: &str) -> Work {
    TREE_BUILDS.set(0);
    LAID_OUT.set(0);
    let mut visits = Visits::default();
    let siblings = sibling_visits::during(|| visits = visits_of_layout(page));
    assert_eq!(TREE_BUILDS.get(), 0, "{label}: the boxes are built again");
    assert_eq!(visits.copied, 0, "{label}: {visits:?}");
    Work {
        visits,
        laid_out: LAID_OUT.get(),
        siblings,
    }
}

fn work_at_the_end(page: &mut Page, label: &str) -> Vec<Work> {
    work_of_appends(page, label, ("div", "<b>name</b><p class='t'>new</p>"))
}

/// Append three elements and take the last one out again. All of them have to cost the same, also
/// after the first one.
pub(super) fn work_of_appends(
    page: &mut Page,
    label: &str,
    (tag, html): (&str, &str),
) -> Vec<Work> {
    let log = page.only("#log");
    let mut work = Vec::new();
    for _ in 0..3 {
        let new = page.create(tag, "msg", html);
        assert!(page.doc.append_child(log, new));
        work.push(work_in_place(page, label));
    }
    let last = page.doc.children(log).last().copied();
    page.doc.remove_node(last.expect("message"));
    work.push(work_in_place(page, label));
    work
}

#[test]
fn a_new_message_costs_the_same_in_a_log_of_any_length() {
    for &case in CHATS {
        let work = [1_000, 50_000].map(|count| {
            let mut page = chat(case, count);
            work_at_the_end(&mut page, case.0)
        });
        assert_eq!(work[0], work[1], "{}: 50x the messages", case.0);
        for work in &work[0] {
            assert!(work.laid_out <= 8, "{}: {work:?}", case.0);
            assert!(work.visits.visited <= 40, "{}: {work:?}", case.0);
        }
    }
}

/// The container asks again how wide the log would like to be, which takes a look at the size of
/// each message. That is all that a longer log adds.
#[test]
fn a_new_message_in_a_measured_log_lays_out_only_itself() {
    for &case in MEASURED_CHATS {
        let work = [500, 5_000].map(|count| {
            let mut page = chat(case, count);
            work_at_the_end(&mut page, case.0)
        });
        for (small, large) in work[0].iter().zip(&work[1]) {
            assert_eq!(small.visits, large.visits, "{}", case.0);
            assert_eq!(small.laid_out, large.laid_out, "{}", case.0);
            assert!(small.laid_out <= 8, "{}: {small:?}", case.0);
        }
    }
}

#[test]
fn the_last_message_can_grow_at_the_same_cost_in_any_log() {
    let work = [1_000, 50_000].map(|count| {
        let mut page = chat(CHATS[0], count);
        let text = *page.select("#log .t").last().expect("text");
        ["a text ", "of words "].map(|part| {
            page.edit(text, Edit::Append, &part.repeat(60));
            work_in_place(&mut page, "a growing message")
        })
    });
    assert_eq!(work[0], work[1], "50x the messages");
}

/// The rows after it move, and each of them is placed again. A row that is only there costs a look,
/// and one that moves costs another one to round it.
#[test]
fn a_new_line_in_the_middle_places_the_rows_again_and_copies_none() {
    for count in [1_000, 50_000] {
        let rows = "<p class='row'>row</p>".repeat(count);
        let body = format!("<div id='list'>{rows}</div>");
        let mut page = Page::new("#list{width:60px}", &body);
        let row = page.select(".row")[count / 2];
        page.edit(row, Edit::Set, "a text of several lines");
        let wrapped = work_in_place(&mut page, "a new line");
        let new = page.create("p", "row", "new");
        assert!(page.doc.insert_before(row, new));
        let inserted = work_in_place(&mut page, "a new row");
        page.doc.remove_node(row);
        let removed = work_in_place(&mut page, "one row less");
        for work in [wrapped, inserted, removed] {
            assert!(work.visits.visited <= count + count / 2 + 50, "{work:?}");
            assert!(work.laid_out <= 6, "{work:?}");
        }
    }
}

#[test]
fn a_batch_of_rows_in_a_list_stays_in_place() {
    let html = |count: usize| format!("<div id='list'>{}</div>", MESSAGE.repeat(count));
    let row = "<b>name</b><p class='t'>text</p>";

    let mut page = Page::new("", &html(1_000));
    let list = page.only("#list");
    for _ in 0..1_000 {
        let new = page.create("div", "msg", row);
        assert!(page.doc.append_child(list, new));
    }
    let (builds, _) = page.work_of_layout();
    assert_eq!(builds, 0, "appending 1000 rows");
    page.assert_same_as_fresh("appending 1000 rows");

    let mut page = Page::new("", &html(1_000));
    let list = page.only("#list");
    let middle = page.doc.children(list)[500];
    for _ in 0..100 {
        let new = page.create("div", "msg", row);
        assert!(page.doc.insert_before(middle, new));
    }
    let (builds, _) = page.work_of_layout();
    assert_eq!(builds, 0, "inserting 100 rows in the middle");
    page.assert_same_as_fresh("inserting 100 rows in the middle");

    let mut page = Page::new("", &html(1_000));
    let list = page.only("#list");
    let children = page.doc.children(list);
    for &item in children[900..].iter().rev() {
        page.doc.remove_node(item);
    }
    let (builds, _) = page.work_of_layout();
    assert_eq!(builds, 0, "removing 100 neighbours");
    page.assert_same_as_fresh("removing 100 neighbours");

    let mut page = Page::new("", &html(1_000));
    let list = page.only("#list");
    let mut appended = Vec::new();
    for _ in 0..1_000 {
        let new = page.create("div", "msg", row);
        assert!(page.doc.append_child(list, new));
        appended.push(new);
    }
    for &item in &appended[250..750] {
        page.doc.remove_node(item);
    }
    let after_gap = appended[750];
    for _ in 0..10 {
        let new = page.create("div", "msg", row);
        assert!(page.doc.insert_before(after_gap, new));
    }
    let (builds, _) = page.work_of_layout();
    assert_eq!(builds, 0, "removing and inserting in a batch");
    page.assert_same_as_fresh("removing and inserting in a batch");
}

#[test]
fn a_log_that_drops_its_first_line_does_not_grow_forever() {
    let mut page = chat(CHATS[0], 200);
    let log = page.only("#log");
    let first_styles = page.engine.boxes().style_count();
    for _ in 0..3_000 {
        let new = page.create("div", "msg", "<b>name</b><p class='t'>new</p>");
        assert!(page.doc.append_child(log, new));
        let first = page.doc.children(log)[0];
        page.doc.remove_node(first);
        page.layout();
    }
    let boxes = page.engine.boxes().len();
    let fragments = page.engine.fragments().len();
    let styles = page.engine.boxes().style_count();
    assert!(boxes <= 4_000, "{boxes} boxes for 200 messages");
    assert!(fragments <= 6_000, "{fragments} fragments for 200 messages");
    assert!(
        styles <= first_styles,
        "{styles} styles after {first_styles}"
    );
    page.assert_same_as_fresh("after many lines");
}

#[test]
fn a_new_message_keeps_where_the_log_is_scrolled_to() {
    let mut page = chat(CHATS[0], 40);
    let log = page.only("#log");
    let id = page.engine.fragments().fragments_for_node(log)[0];
    let offset = PhysicalPoint { x: 0.0, y: 120.0 };
    page.engine.scroll_mut().set(id, offset);
    work_at_the_end(&mut page, "a scrolled log");
    let id = page.engine.fragments().fragments_for_node(log)[0];
    assert_eq!(page.engine.scroll().get(id), offset);
    page.force_pass(0);
    let id = page.engine.fragments().fragments_for_node(log)[0];
    assert_eq!(page.engine.scroll().get(id), offset);
}

impl Page {
    /// Restyle an element after everything else, which no layout in place can do. What a layout in
    /// place got wrong in the caches shows up in the pass after it.
    fn force_pass(&mut self, step: usize) {
        let marker = self.only("#pass");
        self.set_attr(marker, "style", &format!("width:{}px", 20 + step % 7));
        self.layout();
    }
}

/// Pages with something in or around the changed lists that a block can depend on. `.list` elements
/// get new children, and `.t` elements other texts.
const LISTS: &[(&str, &str, &str)] = &[
    (
        "plain blocks",
        ".item{padding:2px;border-bottom:1px solid} .list{border:1px solid;margin:5px}",
        "<div class='list'><p class='item t'>one</p><p class='item t'>two</p></div>\
         <p>between</p><div class='list'><p class='item t'>three</p></div>",
    ),
    (
        "long blocks",
        ".list{height:80px;overflow:auto} .item{margin:3px 0}",
        "<div class='list'><p class='item t'>1</p><p class='item t'>2</p><p class='item t'>3</p>\
         <p class='item t'>4</p><p class='item t'>5</p><p class='item t'>6</p>\
         <p class='item t'>7</p><p class='item t'>8</p><p class='item t'>9</p>\
         <p class='item t'>10</p><p class='item t'>11</p></div><p class='t'>after</p>",
    ),
    (
        "margins that collapse",
        ".list{margin:6px 0} .item{margin:10px 0 20px} .k1{height:0;margin:15px 0}\
         .k2{margin:-4px 0 40px}",
        "<div class='list'><div class='list'><p class='item t'>one</p></div>\
         <div class='item k1'></div><p class='item t'>two</p></div><p>after</p>",
    ),
    (
        "sizes off the grid",
        ".item{padding:0.3px;line-height:11.37px;margin:1.21px 0.7px} .list{padding:2.13px}",
        "<div class='list'><p class='item t'>one</p><div class='item list'>\
         <p class='item t'>two</p><p class='item t'>three</p></div></div><p>after</p>",
    ),
    (
        "nested comments",
        ".list{margin-left:9px;border-left:1px solid} .item{margin:4px 0}",
        "<div class='list'><p class='item t'>one</p><div class='list'><p class='item t'>two</p>\
         <div class='list'><p class='item t'>three</p></div></div></div>",
    ),
    (
        "rules for the first and the last",
        ".item:first-child{margin-top:4px} .item:last-child{padding-bottom:9px}\
         .item:nth-child(odd){margin-left:7px} .item:nth-last-child(2){height:30px}",
        "<div class='list'><p class='item t'>one</p><p class='item t'>two</p>\
         <p class='item t'>three</p></div><p>after</p>",
    ),
    (
        "heights in percent",
        ".list{height:50%} .item{height:40%} .t{min-height:20%} html,body{height:100%}",
        "<div class='list'><div class='item list'><p class='t'>one</p></div></div>\
         <div style='min-height:40px'><div class='list'><p class='t'>two</p></div></div>",
    ),
    (
        "limits",
        ".list{min-height:40px;max-height:70px} main{min-height:100px}",
        "<main><div class='list'><p class='t'>one</p></div><p>after</p></main>",
    ),
    (
        "text between blocks",
        "",
        "<div class='list'>loose <b>text</b><p class='item t'>one</p> <p class='item t'>two</p>\
         more</div><p>after</p>",
    ),
    (
        "generated boxes",
        ".list::before{content:'start';display:block} .list::after{content:'end';display:block}\
         .item::before{content:'> '}",
        "<div class='list'><p class='item t'>one</p></div><p>after</p>",
    ),
    (
        "generated text",
        ".list::before{content:'start'} .list::after{content:'end'}",
        "<div class='list'><p class='item t'>one</p><p class='item t'>two</p></div>",
    ),
    (
        "bullets",
        "ul{padding-left:20px} .plain{list-style:none}",
        "<ul class='list'><li class='item t'>one</li><li class='item t'>two</li></ul>\
         <ul class='list plain'><li class='item t'>three</li></ul>",
    ),
    (
        "numbers",
        "",
        "<ol class='list'><li class='item t'>one</li><li class='item t'>two</li></ol>\
         <ol reversed class='list'><li class='item t'>three</li><li>four</li></ol>",
    ),
    (
        "counters",
        ".item{counter-increment:n} #count::before{content:counter(n)}",
        "<div class='list'><p class='item t'>one</p></div><p id='count'></p>",
    ),
    (
        "floats",
        ".k1{float:left;width:30px;height:20px} .k2{clear:both}",
        "<div class='list'><p class='item t'>one</p><p class='item t'>two</p></div>\
         <div class='list' style='overflow:hidden'><p class='item t'>three</p></div>",
    ),
    (
        "positioned boxes",
        ".list{position:relative} .k1{position:absolute;bottom:2px;right:1px} i{position:absolute}",
        "<div class='list'><p class='item t'>one</p><p>two<i>x</i></p></div><p>after</p>",
    ),
    (
        "sticky boxes",
        ".k1{position:sticky;top:3px} .list{height:60px;overflow:auto}",
        "<div class='list'><p class='item t'>one</p><p class='item t'>two</p></div>\
         <section><h3 style='position:sticky;top:0'>head</h3><div class='list'>\
         <p class='item t'>three</p></div></section>",
    ),
    (
        "columns",
        "main{columns:2;width:200px}",
        "<main><div class='list'><p class='item t'>one</p><p class='item t'>two</p></div></main>",
    ),
    (
        "rows that align baselines",
        "main{display:flex;align-items:baseline} section{display:inline-block}\
         nav{display:grid;align-items:last baseline;grid-template-columns:auto auto}",
        "<main><div class='list'><p class='item t'>one</p></div><p>two</p></main>\
         <p>text <section><div class='list'><p class='item t'>three</p></div></section> end</p>\
         <nav><div class='list'><p class='item t'>four</p></div><b>five</b></nav>",
    ),
    (
        "a list in a table",
        "td{padding:1px;vertical-align:middle}",
        "<table><tr><td><div class='list'><p class='item t'>one</p></div></td><td>two</td></tr>\
         </table><p>after</p>",
    ),
    (
        "containers that measure",
        "main{display:flex} nav{width:60px} section{flex:1} .list{overflow:auto;max-height:50px}\
         aside{width:max-content}",
        "<main><nav>side</nav><section><div class='list'><p class='item t'>one</p></div>\
         </section></main><aside><div class='list'><p class='item t'>two</p></div></aside>",
    ),
    (
        "a column that shares its height",
        "main{display:flex;flex-direction:column;height:150px} .list{overflow:auto}\
         .a{flex:1 1 auto} .b{flex:1 1 0}",
        "<main><p>head</p><div class='list a'><p class='item t'>one</p></div>\
         <div class='list b'><p class='item t'>two</p></div></main>",
    ),
    (
        "right to left",
        ".list{direction:rtl;padding:1px 2px 3px 4px} .item{margin:1px 2px 3px 4px;width:90px}",
        "<div class='list'><p class='item t'>one</p><p class='item t'>two</p></div>",
    ),
    (
        "hidden and unboxed lists",
        ".hidden{display:none} .contents{display:contents}",
        "<div class='list hidden'><p class='item t'>one</p></div>\
         <div class='list contents'><p class='item t'>two</p></div><div class='list'></div>",
    ),
];

const TEXTS: &[&str] = &[
    "x",
    "two words",
    "a longer text that needs a second line in a list that is not very wide at all",
    "a text that goes on and on ",
    "12",
];

/// The first ones are blocks that do nothing to those around them. A list with one of the others
/// mostly needs a pass from then on.
pub(super) const ITEMS: &[(&str, &str)] = &[
    ("p", "new"),
    ("p", ""),
    ("div", "<b>name</b> text"),
    ("div", "<p>one</p><p>two</p>"),
    ("div", "\n  <p>one</p>\n  text\n"),
    ("div", "<ul><li>one</li><li>two</li></ul>"),
    (
        "div",
        "<div style='display:flex'><p>one</p><p>two</p></div>",
    ),
    ("div", "<span style='float:left'>one</span> two"),
    ("section", "<table><tr><td>one</td></tr></table>"),
    ("li", "item"),
    ("span", "in a line"),
];

pub(super) const PLAIN_ITEMS: usize = 7;

fn change_a_list(page: &mut Page, random: &mut Random, items: &[(&str, &str)]) -> String {
    let lists = page.select(".list");
    let list = random.pick(&lists);
    let children = page.doc.children(list);
    let child = (!children.is_empty()).then(|| random.pick(&children));
    let (tag, html) = random.pick(items);
    let class = format!("item k{}", random.below(4));
    match (random.below(8), child) {
        (0..=2, _) | (_, None) => {
            let new = page.create(tag, &class, html);
            assert!(page.doc.append_child(list, new));
            format!("append <{tag} class='{class}'>{html}")
        }
        (3, Some(child)) => {
            let new = page.create(tag, &class, html);
            assert!(page.doc.insert_before(child, new));
            format!("insert <{tag} class='{class}'>{html}")
        }
        (4, Some(child)) => {
            let is_moved = page.doc.append_child(list, child);
            format!("move to the end: {is_moved}")
        }
        (5, Some(_)) => {
            let last = *children.last().expect("child");
            page.doc.remove_node(last);
            "remove the last".to_owned()
        }
        (_, Some(child)) => {
            page.doc.remove_node(child);
            "remove one".to_owned()
        }
    }
}

fn change_a_text(page: &mut Page, random: &mut Random) -> String {
    let texts = page.select(".t");
    let value = random.pick(TEXTS);
    if texts.is_empty() {
        return String::new();
    }
    let (element, edit) = (random.pick(&texts), random.pick(&super::text_edits::EDITS));
    page.edit(element, edit, value);
    format!("{edit:?} {value:?}")
}

/// Returns how many of the changes were laid out in place, so that a test can tell whether it is
/// about those at all.
pub(super) fn check_random_lists(name: &str, page: &mut Page, items: &[(&str, &str)]) -> usize {
    let mut random = Random(0x2545_f491_4f6c_dd1d);
    let mut in_place = 0;
    for step in 0..120 {
        let mut done = Vec::new();
        for _ in 0..=random.below(2) {
            done.push(if random.below(3) == 0 {
                change_a_text(page, &mut random)
            } else {
                change_a_list(page, &mut random, items)
            });
        }
        let (builds, _) = page.work_of_layout();
        in_place += usize::from(builds == 0 && page.reused() == (0, 0));
        let label = format!("{name}, step {step}: {done:?}");
        page.assert_same_as_fresh(&label);
        if step % 3 == 0 {
            page.force_pass(step);
            page.assert_same_as_fresh(&format!("{label}, and a pass"));
        }
    }
    in_place
}

/// Generated text alone makes a line, and goes into anonymous blocks once there is a block. The
/// text in the new block has one too, which a change of styles alone keeps.
#[test]
fn a_first_block_next_to_generated_text_wraps_it() {
    let css = ".list::before{content:'start'} .list::after{content:'end'}";
    let mut page = Page::new(css, &format!("<div class='list'></div>{PASS}"));
    let list = page.select(".list")[0];
    let new = page.create("div", "item", "<p>one</p>text");
    assert!(page.doc.append_child(list, new));
    page.work_of_layout();
    page.assert_same_as_fresh("a first block");
}

#[test]
fn random_changes_of_lists_match_a_fresh_page() {
    for (name, css, body) in LISTS {
        let mut page = Page::new(css, &format!("{body}{PASS}"));
        check_random_lists(name, &mut page, ITEMS);
    }
}

#[test]
fn random_changes_of_plain_lists_mostly_stay_in_place() {
    for (name, css, body) in &LISTS[..5] {
        let mut page = Page::new(css, &format!("{body}{PASS}"));
        let in_place = check_random_lists(name, &mut page, &ITEMS[..PLAIN_ITEMS]);
        assert!(in_place >= 30, "{name}: {in_place} of 120 steps");
    }
}

/// A first-letter rule on one block does not stop lists elsewhere from staying in place. A change
/// in the block with the rule still has to build the boxes again.
#[test]
fn a_first_letter_rule_elsewhere_keeps_other_lists_in_place() {
    let css = ".drop::first-letter,#inner::first-letter{font-size:20px}";
    let body = "<div id='list'><p class='item'>one</p><p class='item'>two</p></div>\
                <div class='drop'><div id='inner'>drop text</div></div>";
    let mut page = Page::new(css, body);
    let list = page.only("#list");
    let new = page.create("p", "item", "three");
    assert!(page.doc.append_child(list, new));
    assert_eq!(page.work_of_layout().0, 0, "an append elsewhere");
    page.assert_same_as_fresh("an append elsewhere");

    let inner = page.only("#inner");
    let new = page.create("p", "item", "first");
    assert!(page.doc.insert_before(inner, new));
    page.work_of_layout();
    page.assert_same_as_fresh("an insert in the drop block");

    let first = page.doc.children(inner)[0];
    let new = page.create("p", "item", "first");
    assert!(page.doc.insert_before(first, new));
    page.work_of_layout();
    page.assert_same_as_fresh("an insert in a child block");
}

/// A far away first-letter rule lets a list stay in place, and a refusal beside it comes before
/// the list lays out a block, so the pass that follows does that work only once.
#[test]
fn a_refusal_does_not_lay_out_a_list_first() {
    let css = ".drop::first-letter{font-size:20px}";
    let body = "<div id='list'><p class='row'>one</p><p class='row'>two</p></div>\
                <div class='drop'></div>";
    let mut page = Page::new(css, body);
    let rows = page.select(".row");
    page.doc.remove_node(rows[0]);
    page.edit(rows[1], Edit::Set, "changed");
    let list = page.only("#list");
    let new = page.create("p", "row", "three");
    assert!(page.doc.append_child(list, new));
    let drop = page.only(".drop");
    let new = page.create("p", "row", "four");
    assert!(page.doc.append_child(drop, new));
    let (builds, laid_out) = page.work_of_layout();
    LAID_OUT.with(|count| count.set(0));
    let _fresh = page.fresh_layout();
    let fresh_laid_out = LAID_OUT.with(std::cell::Cell::get);
    assert_eq!(builds, 1, "the refusal needs a pass");
    assert_eq!(
        laid_out, fresh_laid_out,
        "no block is laid out before the refusal"
    );
    page.assert_same_as_fresh("a refusal beside a list");
}

/// A rule on the block whose children change always needs a pass.
#[test]
fn a_change_in_a_first_letter_block_matches_a_fresh_page() {
    let css = ".drop::first-letter{font-size:20px}";
    let body = "<div class='drop'><p class='row'>one</p><p class='row'>two</p></div>";
    let mut page = Page::new(css, body);
    let rows = page.select(".row");
    page.doc.remove_node(rows[0]);
    let new = page.create("p", "row", "three");
    assert!(page.doc.insert_before(rows[1], new));
    let (builds, _) = page.work_of_layout();
    assert_eq!(builds, 1, "a change in the first-letter block needs a pass");
    page.assert_same_as_fresh("a change in a first-letter block");
}

/// Without pseudo rules the same changes stay in place.
#[test]
fn a_change_without_pseudo_rules_stays_in_place() {
    let body = "<div id='list'><p class='row'>one</p><p class='row'>two</p></div>";
    let mut page = Page::new("", body);
    let rows = page.select(".row");
    page.doc.remove_node(rows[0]);
    let list = page.only("#list");
    let new = page.create("p", "row", "three");
    assert!(page.doc.append_child(list, new));
    let (builds, _) = page.work_of_layout();
    assert_eq!(builds, 0, "a plain list stays in place");
    page.assert_same_as_fresh("a plain list");
}

/// The containers that a log mostly has around it ask for more than its height, and each of them in
/// another way.
#[test]
fn random_changes_of_logs_match_a_fresh_page() {
    for &(name, css, body) in CHATS.iter().chain(MEASURED_CHATS) {
        let body = body.replace("id='log'", "id='log' class='list'");
        let body = body.replace('#', &MESSAGE.repeat(12));
        let css = format!("{css} .k1{{margin:9px}} .k2{{padding:0.3px}}");
        let mut page = Page::new(&css, &format!("{body}{PASS}"));
        check_random_lists(name, &mut page, ITEMS);
    }
}
