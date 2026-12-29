// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Without fonts a letter is 0.6em wide. At 20px that is 12px, and every line is 30px high, so the
//! place of a caret says how many letters are before it.

use super::*;
use crate::lookup_steps;
use crate::query_ext::hit_test::walk_fragments;

struct Page {
    doc: Document,
    text: TextContext,
    engine: LayoutEngine,
}

impl Page {
    fn new(css: &str, body: &str) -> Self {
        let mut doc = Document::from_html(&format!(
            "<!doctype html><style>body,p{{margin:0;font:20px/30px monospace}}{css}</style>{body}"
        ));
        doc.resolve_styles();
        let (mut text, mut engine) = (TextContext::new(), LayoutEngine::new());
        engine.layout_document(&doc, &mut text);
        Self { doc, text, engine }
    }

    fn text(&self, selector: &str) -> NodeId {
        let found = self.doc.query_selector(self.doc.root(), selector);
        let mut node = found.expect("valid selector").expect("element");
        while self.doc.text(node).is_none() {
            node = self.doc.children(node)[0];
        }
        node
    }

    /// The stop that is next if all stops of the page are looked at.
    fn next_of_all(&self, walk: &Walk, from: &Stop, goal: f32) -> Option<Stop> {
        let mut all = Vec::new();
        walk_fragments(self.engine.fragments(), &mut |id, _| {
            all.extend(self.engine.stops_of(&self.doc, walk, from, id));
        });
        Some(next_stop(&all, from, goal)?.0)
    }

    fn step(&mut self, caret: Caret, step: LineStep, goal: Option<f32>) -> Option<(Caret, f32)> {
        let Self { doc, text, engine } = self;
        engine.caret_on_line_of(doc, text, caret, step, goal)
    }

    /// Follow a caret down to the last line and then up again to the first. All steps keep to the
    /// place along the line that it started at.
    fn follow(&mut self, start: Caret, wanted: &[Caret]) {
        let (mut caret, mut goal) = (start, None);
        for &next in wanted {
            let (found, at) = self.step(caret, LineStep::Next, goal).expect("a next line");
            assert_eq!(found, next, "down from {caret:?}");
            (caret, goal) = (found, Some(at));
        }
        assert_eq!(self.step(caret, LineStep::Next, goal), None);
        let back = wanted.iter().rev().skip(1).chain([&start]);
        for &previous in back {
            let (found, _) = self.step(caret, LineStep::Previous, goal).expect("a line");
            assert_eq!(found, previous, "up from {caret:?}");
            caret = found;
        }
        assert_eq!(self.step(caret, LineStep::Previous, goal), None);
    }
}

#[test]
fn a_caret_keeps_its_place_over_short_lines() {
    let body = "<p id=a>\n   aaaa bbbb cccc</p><p id=b>x</p><p id=c>\n  end</p>";
    let mut page = Page::new("#a{width:120px}", body);
    let (a, b, c) = (page.text("#a"), page.text("#b"), page.text("#c"));
    page.follow((a, 6), &[(a, 16), (b, 1), (c, 5)]);
}

#[test]
fn a_caret_stays_in_its_column() {
    let css = "#row{display:flex}#row>div{width:120px}#right{padding-top:4px}";
    let body = "<div id=row><div><p id=a>one</p><p id=b>two</p></div>\
        <div id=right><p id=c>six</p><p id=d>ten</p></div></div><p id=e>after it all</p>";
    let mut page = Page::new(css, body);
    let [a, b, c, d, e] = ["#a", "#b", "#c", "#d", "#e"].map(|id| page.text(id));
    let down = |page: &mut Page, caret| page.step(caret, LineStep::Next, None).map(|(to, _)| to);
    assert_eq!(down(&mut page, (a, 1)), Some((b, 1)));
    assert_eq!(down(&mut page, (c, 1)), Some((d, 1)));
    assert_eq!(down(&mut page, (d, 1)), Some((e, 11)));
    let (up, _) = page.step((e, 1), LineStep::Previous, None).expect("a line");
    assert_eq!(up, (b, 1));
}

#[test]
fn a_caret_goes_from_line_to_line_in_vertical_text() {
    for mode in ["vertical-rl", "vertical-lr"] {
        let css = format!("#x{{writing-mode:{mode};height:60px}}");
        let mut page = Page::new(&css, "<div id=x><p id=a>aaaa bbbb</p><p id=b>cc</p></div>");
        let (a, b) = (page.text("#a"), page.text("#b"));
        page.follow((a, 2), &[(a, 7), (b, 2)]);
    }
}

#[test]
fn the_text_of_a_line_is_in_the_order_of_the_screen() {
    let body = "<p id=a style='width:168px'>\n  one <b>\u{5d0}\u{5d1}</b>\n  two   and more</p>";
    let page = Page::new("", body);
    let (first, bold) = (page.text("#a"), page.text("b"));
    let line = page.engine.text_on_line(&page.doc, (first, 4));
    let nodes: Vec<_> = line.iter().map(|part| (part.node, part.is_rtl)).collect();
    assert_eq!(nodes[..2], [(first, false), (bold, true)]);
    assert_eq!((line[0].start, line[0].end), (3, 7));
    assert_eq!((line[1].start, line[1].end), (0, 2));
    let last = line.last().expect("text");
    assert!(last.node != first && last.end > last.start);
    let next = page.engine.text_on_line(&page.doc, (last.node, last.end));
    assert_eq!(next[0].start, last.end, "the next line goes on there");
}

#[test]
fn the_next_line_is_the_one_that_a_walk_through_the_page_finds() {
    let css = "#row{display:flex}#row>div{width:120px}#right{padding-top:4px}.far{height:900px}\
        #float{float:left;width:90px}#over{position:absolute;left:200px;top:47px}\
        .big{line-height:70px}";
    let body = "<p>one two</p><div id=row><div><p>one</p><p>two</p></div><div id=right>\
        <p>six</p><p>ten</p><p>end</p></div></div><div id=over>over</div><div id=float>\
        beside it all</div><p>a</p><p class=big>b</p><div class=far></div><p>far away</p>\
        <div class=far></div><div class=far></div><p>farther</p>";
    let page = Page::new(css, body);
    let engine = &page.engine;
    let mut cases = Vec::new();
    walk_fragments(engine.fragments(), &mut |holder, fragment| {
        let count = engine.fragments().lines_for(fragment).len();
        for index in 0..count {
            let line = LineRef { holder, index };
            cases.extend([0.0, 130.0, 230.0].map(|goal| (line, goal)));
        }
    });
    // The last paragraph is so far down that it has no lines.
    assert!(cases.len() >= 36, "only {} cases", cases.len());
    let mut ends = 0;
    for is_forward in [true, false] {
        let mode = WritingMode::HorizontalTb;
        let walk = Walk { mode, is_forward };
        for &(line, goal) in &cases {
            let from = engine.stop(&walk, line).expect("a stop");
            let next = engine.next_from(&page.doc, &walk, &from, goal);
            let wanted = page.next_of_all(&walk, &from, goal);
            let place = |stop: Stop| (stop.holder, stop.line);
            let is_same = next.map(place) == wanted.map(place);
            assert!(is_same, "from {} to {goal}", from.near);
            ends += usize::from(next.is_none());
        }
    }
    assert!(ends >= 3, "there is a line before the first one");
}

#[test]
fn a_step_does_not_depend_on_the_length_of_the_page() {
    let [short, long] = [2_000, 8_000].map(|count| {
        let mut page = Page::new("", &"<p>one two</p>".repeat(count));
        let caret = (page.text("p:nth-child(20)"), 2);
        // The first step after a layout finds out where the lines are.
        page.step(caret, LineStep::Next, None);
        [LineStep::Same, LineStep::Next, LineStep::Previous].map(|step| {
            lookup_steps::during(|| {
                assert!(page.step(caret, step, None).is_some());
            })
        })
    });
    assert!(short[1] > 0 && short[2] > 0);
    assert_eq!(short, long);
}

/// The box is lower than its text. The lines that it hides are beside those after it.
#[test]
fn a_caret_does_not_go_to_a_line_that_its_box_hides() {
    let css = "#box{height:20px;overflow:hidden}";
    let body = "<p id=a>one</p><div id=box><p id=b>two</p><p>six</p><p>ten</p></div>\
        <p id=c>end</p><p id=d>after</p>";
    let mut page = Page::new(css, body);
    let [a, b, c, d] = ["#a", "#b", "#c", "#d"].map(|id| page.text(id));
    let mut go = |from, step| page.step((from, 1), step, None).map(|(to, _)| to);
    assert_eq!(go(a, LineStep::Next), Some((b, 1)));
    assert_eq!(go(d, LineStep::Previous), Some((c, 1)));
    assert_eq!(go(c, LineStep::Previous), Some((b, 1)));
}
