// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Keys and clicks that move the caret. "Will iii mmm" in 100px wraps before "mmm", so its first
//! line ends at offset 9, where the second one starts.

use super::*;

const WRAPPED: &str = "Will iii mmm";
const FORWARD: Way = Way::Forward;
const BACK: Way = Way::Back;

impl Page {
    fn wrapped() -> Self {
        Self::textarea("#x{width:100px}", WRAPPED)
    }

    pub(super) fn select(&mut self, anchor: usize, caret: usize) {
        let field = self.node("#x");
        assert!(self.doc.set_text_input_selection(field, anchor, caret));
        self.layout();
    }

    /// Where a key goes, without going there.
    /// The offset counts in UTF-16 units, like `selectionStart`.
    fn ask(&mut self, unit: Unit, way: Way, extends: bool) -> (usize, CaretHint) {
        let step = Step { unit, way, extends };
        let field = self.node("#x");
        let (doc, text) = (&self.doc, &mut self.text);
        let moved = self.engine.moved_field_caret(doc, text, field, step);
        moved.expect("a text field")
    }

    /// Press a key in ASCII text and return where the caret is.
    /// The page script also sets the selection after it asked where to.
    pub(super) fn press(&mut self, unit: Unit, way: Way) -> usize {
        let (caret, hint) = self.ask(unit, way, false);
        let field = self.node("#x");
        self.doc.keep_caret_hint(field, caret, hint);
        self.select(caret, caret);
        caret
    }

    fn presses(&mut self, keys: &[(Unit, Way)]) -> Vec<usize> {
        let keys = keys.iter();
        keys.map(|&(unit, way)| self.press(unit, way)).collect()
    }

    fn click_for(&mut self, unit: Unit, x: f32, y: f32) -> Range<usize> {
        let field = self.node("#x");
        let point = PhysicalPoint {
            x: LEFT + x,
            y: TOP + y,
        };
        let (doc, text) = (&self.doc, &mut self.text);
        let clicked = self.engine.field_range_at(doc, text, field, point, unit);
        let (range, hint) = clicked.expect("a click in the field");
        self.doc.keep_caret_hint(field, range.end, hint);
        self.select(range.start, range.end);
        range
    }

    fn caret_top(&self) -> f32 {
        let (_, text) = self.field();
        let (_, caret) = text.selection(&self.doc, self.node("#x"));
        text.caret_rect(caret).y
    }
}

#[test]
fn keys_follow_the_lines_that_show() {
    let mut page = Page::wrapped();
    page.select(2, 2);
    let keys = [
        (Unit::Line, FORWARD),
        (Unit::LineEnd, FORWARD),
        (Unit::LineEnd, BACK),
        (Unit::Line, BACK),
        (Unit::Letter, Way::Right),
    ];
    assert_eq!(page.presses(&keys), [10, 12, 9, 0, 1]);
}

#[test]
fn the_caret_stays_on_the_line_that_it_was_put_on() {
    let mut page = Page::wrapped();
    assert_eq!(page.click_for(Unit::Letter, 2.0, 45.0), 9..9);
    assert_eq!(page.caret_top(), LINE);
    assert_eq!(page.click_for(Unit::Letter, 97.0, 15.0), 9..9);
    assert_eq!(page.caret_top(), 0.0);
    assert_eq!(page.press(Unit::LineEnd, BACK), 0);
    assert_eq!(page.press(Unit::LineEnd, FORWARD), 9);
    assert_eq!(page.caret_top(), 0.0);
    assert_eq!(page.press(Unit::Letter, Way::Right), 10);
    page.select(9, 9);
    assert_eq!(page.caret_top(), LINE, "a script says nothing of a line");
}

#[test]
fn up_and_down_keep_their_column() {
    let mut page = Page::textarea("", "Willim\ni\nWillim");
    page.select(5, 5);
    let (up, down) = ((Unit::Line, BACK), (Unit::Line, FORWARD));
    assert_eq!(page.presses(&[down, down, up]), [8, 14, 8]);
    assert_eq!(page.press(Unit::Letter, Way::Left), 7);
    assert_eq!(page.presses(&[down, down, up]), [9, 15, 7]);
    assert_eq!(page.presses(&[up, up]), [0, 0]);
}

#[test]
fn up_and_down_go_to_the_ends_of_a_single_line() {
    let mut page = Page::input("", "Will");
    page.select(2, 2);
    let keys = [
        (Unit::Page, FORWARD),
        (Unit::Line, FORWARD),
        (Unit::Line, BACK),
    ];
    assert_eq!(page.presses(&keys), [2, 4, 0]);
}

#[test]
fn page_keys_go_by_the_height_of_the_field() {
    let text: Vec<_> = (0..10).map(|line| line.to_string()).collect();
    let text = text.join("\n");
    let mut page = Page::textarea("", &text);
    let (up, down) = ((Unit::Page, BACK), (Unit::Page, FORWARD));
    assert_eq!(page.presses(&[down, down, down]), [8, 16, 19]);
    assert_eq!(page.presses(&[up, up, up]), [10, 2, 0]);
    let mut page = Page::textarea("textarea#x{height:10px;padding:0}", &text);
    assert_eq!(page.presses(&[down, down, up]), [2, 4, 2]);
    let mut page = Page::textarea("textarea#x{overflow:hidden}", &text);
    assert_eq!(
        page.presses(&[down, down]),
        [0, 0],
        "the user cannot scroll it"
    );
}

#[test]
fn word_keys_skip_what_is_between_the_words() {
    let mut page = Page::textarea("", "Will it, mill-er_2\nno");
    let right = [(Unit::Word, Way::Right); 6];
    assert_eq!(page.presses(&right), [4, 7, 13, 18, 21, 21]);
    let left = [(Unit::Word, Way::Left); 6];
    assert_eq!(page.presses(&left), [19, 14, 9, 5, 0, 0]);
}

#[test]
fn paragraph_keys_and_the_ends_of_the_text() {
    let mut page = Page::textarea("", "Will the milliner limit it?\nno\n");
    page.select(3, 3);
    let (up, down) = ((Unit::Paragraph, BACK), (Unit::Paragraph, FORWARD));
    assert_eq!(page.presses(&[down, down, up, up]), [27, 27, 0, 0]);
    page.select(29, 29);
    assert_eq!(page.presses(&[down, up]), [30, 28]);
    assert_eq!(page.press(Unit::All, FORWARD), 31);
    assert_eq!(page.press(Unit::All, BACK), 0);
}

#[test]
fn a_selection_collapses_to_an_end_unless_a_key_extends_it() {
    let mut page = Page::wrapped();
    for (anchor, caret) in [(2, 7), (7, 2)] {
        page.select(anchor, caret);
        let mut ask = |way, extends| page.ask(Unit::Letter, way, extends).0;
        assert_eq!([ask(Way::Left, false), ask(Way::Right, false)], [2, 7]);
        let extended = [ask(Way::Left, true), ask(Way::Right, true)];
        assert_eq!(extended, [caret - 1, caret + 1]);
    }
}

#[test]
fn a_letter_key_does_not_stop_inside_a_letter() {
    let family = "\u{1f468}\u{200d}\u{1f469}";
    let mut page = Page::input("", &format!("a{family}b"));
    page.select(1, 1);
    assert_eq!(page.ask(Unit::Letter, Way::Right, false).0, 6);
    let end = 1 + family.len();
    page.select(end, end);
    assert_eq!(page.ask(Unit::Letter, Way::Left, false).0, 1);
}

#[test]
fn left_and_right_follow_the_direction_of_the_letters() {
    let rtl = "#x{direction:rtl}";
    let hebrew = "\u{5e9}\u{5dc}\u{5d5}\u{5dd}";
    let mixed = "\u{5e9}\u{5dc}\u{5d5}\u{5dd} Will";
    for (style, text, offsets) in [
        (rtl, hebrew, [2, 0]),
        ("", hebrew, [2, 0]),
        (rtl, "Will", [1, 3]),
        (rtl, mixed, [2, 0]),
    ] {
        let mut page = Page::input(style, text);
        // Two bytes are one Hebrew letter or two Latin ones.
        // The answers count in UTF-16 units.
        page.select(2, 2);
        let asked = [Way::Left, Way::Right].map(|way| page.ask(Unit::Letter, way, false).0);
        assert_eq!(asked, offsets, "{text:?} with {style:?}");
    }
}

#[test]
fn two_clicks_select_the_word_at_the_nearest_caret() {
    let mut page = Page::wrapped();
    let word = |page: &mut Page, x: f32, y: f32| page.click_for(Unit::Word, x, y);
    assert_eq!(word(&mut page, 15.0, 15.0), 0..4);
    assert_eq!(word(&mut page, 29.0, 15.0), 0..4);
    assert_eq!(word(&mut page, 31.0, 15.0), 4..5, "the space");
    assert_eq!(word(&mut page, 36.0, 15.0), 5..8);
    assert_eq!(word(&mut page, 97.0, 15.0), 9..12, "the next line");
    assert_eq!(word(&mut page, 97.0, 45.0), 9..12, "beside the last word");
    let mut page = Page::textarea("", "aaa\nbbb");
    assert_eq!(word(&mut page, 80.0, 15.0), 3..4, "the line break");
    assert_eq!(word(&mut page, 80.0, 45.0), 4..7);
    let mut empty = Page::input("", "");
    assert_eq!(word(&mut empty, 15.0, 15.0), 0..0);
}

#[test]
fn three_clicks_select_a_paragraph_with_its_line_break() {
    let mut page = Page::wrapped();
    assert_eq!(page.click_for(Unit::Paragraph, 15.0, 15.0), 0..12);
    let mut page = Page::textarea("", "Will\n\nmill");
    let click = |line: f32| page.click_for(Unit::Paragraph, 15.0, (line + 0.5) * LINE);
    assert_eq!([0.0, 1.0, 2.0].map(click), [0..5, 5..6, 6..10]);
    let mut page = Page::textarea("", "aaa\nbbb");
    let clicks = [15.0, 45.0].map(|y| page.click_for(Unit::Paragraph, 5.0, y));
    assert_eq!(clicks, [0..4, 4..7]);
}

#[test]
fn a_password_is_one_word() {
    let mut page = Page::new("", "<input id=x type=password>", "");
    page.set_value("ab cd");
    page.select(2, 2);
    assert_eq!(page.click_for(Unit::Word, 5.0, 15.0), 0..5);
    page.select(2, 2);
    let keys = [(Unit::Word, Way::Left), (Unit::Word, Way::Right)];
    assert_eq!(page.presses(&keys), [0, 5]);
}
