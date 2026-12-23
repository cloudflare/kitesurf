// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The same text in a paragraph says where each letter of a field is. The font is proportional, so
//! a caret that assumes one width for all letters fails at the first `i`.

use super::*;
use markup5ever::LocalName;
use wave_dom::element::NamespaceId;
use wave_text::bidi_segment::grapheme_boundaries;
use wave_text::TextContext;

mod edits;
mod keys;

const CSS: &str = "body{margin:0} #x,#ref{position:absolute;left:50px;width:200px;margin:0;\
    font:20px/30px Arimo,Hebrew;white-space:pre} #ref{left:58px;top:300px}\
    #x{top:0;height:30px;border:3px solid;padding:5px}\
    textarea#x{height:150px} #x,#ref.wraps{overflow-wrap:break-word;white-space:pre-wrap}";
const LEFT: f32 = 58.0;
const TOP: f32 = 8.0;
const REFERENCE_TOP: f32 = 300.0;
const WIDTH: f32 = 200.0;
const LINE: f32 = 30.0;

struct Page {
    doc: Document,
    text: TextContext,
    engine: LayoutEngine,
}

fn font_bytes(name: &str) -> Vec<u8> {
    let path = format!("packages/engine/public/fonts/{name}");
    let from_crate = format!("{}/../../{path}", env!("CARGO_MANIFEST_DIR"));
    let bytes = std::fs::read(from_crate).or_else(|_| std::fs::read(path));
    bytes.expect("font file")
}

impl Page {
    fn new(css: &str, field: &str, reference: &str) -> Self {
        let html = format!("<!doctype html><style>{CSS} {css}</style>{field}{reference}");
        let mut text = TextContext::new();
        for (file, family) in [("Arimo.ttf", "Arimo"), ("NotoSansHebrew.ttf", "Hebrew")] {
            let fonts = &mut text.fonts;
            let font = fonts.register_font_bytes(font_bytes(file), Some(family), Vec::new());
            font.expect("font registers");
        }
        let mut page = Self {
            doc: Document::from_html(&html),
            text,
            engine: LayoutEngine::new(),
        };
        page.layout();
        page
    }

    fn input(css: &str, text: &str) -> Self {
        let field = format!("<input id=x value='{text}'>");
        Self::new(css, &field, &format!("<p id=ref>{text}</p>"))
    }

    fn textarea(css: &str, text: &str) -> Self {
        let field = format!("<textarea id=x>{text}</textarea>");
        Self::new(css, &field, &format!("<p id=ref class=wraps>{text}</p>"))
    }

    fn layout(&mut self) {
        self.doc.resolve_styles();
        let (doc, text) = (&mut self.doc, &mut self.text);
        let _ = self.engine.layout_document_incremental(doc, text);
        let _ = self.engine.lay_out_changed_fields(doc, text);
    }

    fn node(&self, selector: &str) -> NodeId {
        let node = self.doc.query_selector(self.doc.root(), selector);
        node.expect("valid selector").expect("node")
    }

    fn field(&self) -> (FragmentId, Rc<FieldText>) {
        let field = self.engine.fragments().field_of(self.node("#x"));
        let (id, text) = field.expect("a text field");
        (id, Rc::clone(text))
    }

    fn scroll(&self) -> PhysicalPoint {
        self.engine.scroll().get(self.field().0)
    }

    fn set_value(&mut self, value: &str) {
        let field = self.node("#x");
        assert!(self.doc.set_text_input_value(field, value));
        self.layout();
    }

    /// Put the caret after `end` bytes of the value and scroll to it.
    /// This is what an edit by the user does.
    fn type_at(&mut self, end: usize) {
        let field = self.node("#x");
        assert!(self.doc.set_text_input_selection(field, end, end));
        self.layout();
        self.engine.reveal_caret(&self.doc, &mut self.text, field);
    }

    /// Click at a point in the content box of the field.
    /// The offset counts in UTF-16 units, like `selectionStart`.
    fn click(&self, x: f32, y: f32) -> usize {
        let point = PhysicalPoint {
            x: LEFT + x,
            y: TOP + y,
        };
        let offset = self
            .engine
            .field_offset_at(&self.doc, self.node("#x"), point);
        offset.expect("a click in the field")
    }

    /// Each letter of the reference with its UTF-16 offsets and its place in the content box. The
    /// space at which a line wraps has no width there, and so nothing to click on.
    fn letters(&self) -> Vec<(char, Range<usize>, PhysicalRect)> {
        let node = self.doc.children(self.node("#ref"))[0];
        let text = self.doc.text(node).expect("text");
        let mut letters = Vec::new();
        for ends in grapheme_boundaries(text).windows(2) {
            let [start, end] = [ends[0], ends[1]].map(|end| end as usize);
            let offsets = utf8_to_utf16_offset(text, start)..utf8_to_utf16_offset(text, end);
            let (engine, doc) = (&self.engine, &self.doc);
            let rects = engine.text_rects(doc, &self.text, node, offsets.clone());
            let shown = rects.iter().find(|rect| rect.width > 0.1);
            letters.extend(shown.map(|shown| {
                let letter = text[start..].chars().next().expect("letter");
                let (x, y) = (shown.x - LEFT, shown.y - REFERENCE_TOP);
                (letter, offsets, rect(x, y, shown.width, shown.height))
            }));
        }
        assert!(!letters.is_empty(), "the reference shows its text");
        letters
    }

    /// Click on both halves of every letter, from a scroll offset.
    /// The first half is the right one if the letter is read from there.
    fn assert_clicks(&self, scroll: PhysicalPoint, is_rtl: impl Fn(char) -> bool) {
        for (letter, offsets, place) in self.letters() {
            let quarter = place.width * 0.25;
            let (left, right) = (place.x + quarter, place.x + place.width - quarter);
            let (first, second) = if is_rtl(letter) {
                (right, left)
            } else {
                (left, right)
            };
            let y = place.y + place.height * 0.5 - scroll.y;
            let is_in_view = |x: &f32| (0.0..WIDTH).contains(&(x - scroll.x));
            if y > 0.0 && [left, right].iter().all(is_in_view) {
                let case = format!("{letter:?} at {offsets:?}");
                let clicks = [first, second].map(|x| self.click(x - scroll.x, y));
                assert_eq!(clicks, [offsets.start, offsets.end], "{case}");
            }
        }
    }
}

const NO_SCROLL: PhysicalPoint = PhysicalPoint { x: 0.0, y: 0.0 };
const MIXED: &str = "Wifflill MMi, AVAT";

#[test]
fn a_click_lands_on_the_nearer_side_of_a_letter() {
    Page::input("", MIXED).assert_clicks(NO_SCROLL, |_| false);
    Page::input("", "caf\u{e9} \u{1f600}ie\u{301}i").assert_clicks(NO_SCROLL, |_| false);
}

#[test]
fn a_click_follows_the_style_of_the_text() {
    let styles = [
        "#x,#ref{text-align:center}",
        "#x,#ref{text-align:right}",
        "#x,#ref{letter-spacing:4px}",
        "#x,#ref{word-spacing:9px;text-indent:12px}",
        "#x,#ref{font-weight:700;font-size:13px}",
        "#x,#ref{text-transform:uppercase;font-size:11px}",
    ];
    for style in styles {
        let page = Page::input(style, "Will iii mm");
        page.assert_clicks(NO_SCROLL, |_| false);
    }
}

#[test]
fn a_click_beside_the_text_goes_to_an_end_of_the_line() {
    let page = Page::input("", "Will iii");
    assert_eq!([page.click(-4.0, 15.0), page.click(199.0, 15.0)], [0, 8]);
    assert_eq!([page.click(0.0, -6.0), page.click(199.0, 34.0)], [0, 8]);
    let empty = Page::input("", "");
    assert_eq!(empty.click(100.0, 15.0), 0);
}

#[test]
fn a_click_in_a_textarea_finds_the_wrapped_line() {
    let page = Page::textarea("", "Will the milliner limit immense illumination? No.");
    page.assert_clicks(NO_SCROLL, |_| false);
    let wraps = page.letters().iter().any(|(.., place)| place.y > LINE);
    assert!(wraps, "the text is longer than a line");
    let page = Page::textarea("", "WWWWWWWWWWWWWWWWWWWWWWWWiiii");
    page.assert_clicks(NO_SCROLL, |_| false);
    let (_, text) = page.field();
    assert!(text.right - text.left <= WIDTH, "a long word breaks");
}

#[test]
fn a_line_that_is_higher_than_its_field_is_in_the_middle() {
    for (height, top) in [(20.0, -10.0), (60.0, 10.0)] {
        let css = format!("#x{{height:{height}px;padding:0;font:16px/40px Arimo}}");
        let page = Page::input(&css, "Will");
        let (id, text) = page.field();
        let tree = page.engine.fragments();
        let origin = text.origin(tree, tree.get(id).expect("field"), NO_SCROLL);
        assert_eq!(origin.y - 3.0, top, "{height}px, inside the border");
    }
}

#[test]
fn an_empty_line_has_a_place_for_the_caret() {
    let page = Page::textarea("", "Will\n\nmill\n");
    let click = |line: f32, x: f32| page.click(x, (line + 0.5) * LINE);
    let ends = [0.0, 1.0, 2.0, 3.0].map(|line| click(line, 190.0));
    assert_eq!(ends, [4, 5, 10, 11]);
    assert_eq!(click(4.0, 190.0), 11, "below the last line");
    let (_, text) = page.field();
    let carets = [4, 5, 11].map(|offset| text.caret_rect(offset.into()));
    assert_eq!(carets.map(|caret| caret.y), [0.0, LINE, 3.0 * LINE]);
    assert_eq!(carets.map(|caret| caret.x > 0.0), [true, false, false]);
}

#[test]
fn the_caret_and_the_selection_are_where_the_letters_are() {
    let page = Page::textarea("", "Will the milliner limit it?");
    let (_, text) = page.field();
    let near = |a: f32, b: f32| (a - b).abs() < 0.05;
    for (letter, offsets, place) in page.letters() {
        let caret = text.caret_rect(offsets.start.into());
        let selected = text.letter_rects(&offsets, 0.0..WIDTH);
        assert!(near(caret.x, place.x), "caret before {letter:?}");
        assert_eq!(selected.len(), 1, "{letter:?} is selected");
        let same = near(selected[0].x, place.x) && near(selected[0].width, place.width);
        assert!(same, "{letter:?}: {selected:?} {place:?}");
        assert_eq!(selected[0].y, caret.y, "the line of {letter:?}");
    }
    assert!(text.letter_rects(&(3..3), 0.0..WIDTH).is_empty());
}

#[test]
fn an_edit_scrolls_an_input_to_its_caret_and_clicks_follow() {
    let value = "Will the milliner limit immense illumination in Milwaukee";
    let mut page = Page::input("", value);
    page.assert_clicks(NO_SCROLL, |_| false);
    page.type_at(value.len());
    let end = page.scroll();
    assert!(end.x > WIDTH, "the end is in view: {end:?}");
    page.assert_clicks(end, |_| false);
    assert_eq!(page.click(199.0, 15.0), value.len());
    page.type_at(value.len() - 3);
    assert_eq!(page.scroll(), end, "that caret was in view already");
    page.type_at(0);
    assert_eq!(page.scroll(), NO_SCROLL);
}

#[test]
fn an_edit_scrolls_a_textarea_to_its_caret_and_clicks_follow() {
    let value = "Will\nit\nlimit\nmy\nmilk\nbill\nif\nI\nmill\nit";
    let mut page = Page::textarea("", value);
    page.type_at(value.len());
    let end = PhysicalPoint {
        x: 0.0,
        y: 10.0 * LINE - 150.0,
    };
    assert_eq!(page.scroll(), end);
    page.assert_clicks(end, |_| false);
    let fragment = page.engine.fragments().get(page.field().0).expect("field");
    let height = fragment.scroll_overflow(page.engine.fragments()).height;
    assert_eq!(height, TOP + 10.0 * LINE + 5.0, "without the bottom border");
}

#[test]
fn a_field_shows_its_start_when_a_script_or_a_blur_leaves_the_end() {
    let mut page = Page::input("", "Will the milliner limit immense illumination");
    page.type_at(44);
    page.set_value("Will");
    assert_eq!([page.click(1.0, 15.0), page.click(199.0, 15.0)], [0, 4]);
    let field = page.node("#x");
    page.set_value(&"Will".repeat(20));
    assert!(page.scroll().x > 0.0, "a script does not scroll");
    assert!(page.engine.rewind_field(field));
    assert_eq!(page.scroll(), NO_SCROLL);
    assert!(!page.engine.rewind_field(field), "it is at the start");
}

#[test]
fn a_password_counts_the_letters_behind_its_marks() {
    let mut page = Page::new(
        "",
        "<input id=x type=password>",
        "<p id=ref>\u{2022}\u{2022}\u{2022}</p>",
    );
    page.set_value("W\u{1f600}i");
    let marks = page.letters();
    let clicks = |side: f32| {
        let click = |index: usize| {
            let place: PhysicalRect = marks[index].2;
            page.click(place.x + place.width * side, 15.0)
        };
        [click(0), click(1), click(2)]
    };
    assert_eq!(clicks(0.25), [0, 1, 3]);
    assert_eq!(clicks(0.75), [1, 3, 4]);
    let (_, text) = page.field();
    let field = page.node("#x");
    let shown = 3 * '\u{2022}'.len_utf8();
    let end = (shown, Caret::from(shown));
    assert_eq!(text.selection(&page.doc, field), end, "after three marks");
}

#[test]
fn a_password_that_becomes_plain_text_counts_its_letters() {
    let value = "Will iii mmm";
    let mut page = Page::new("", "<input id=x type=password>", "<p id=ref></p>");
    page.set_value(value);
    let field = page.node("#x");
    let name = markup5ever::LocalName::from("type");
    let none = wave_dom::element::NamespaceId::None;
    assert!(page.doc.set_attr(field, name, none, None, "text"));
    page.layout();
    let plain = Page::input("", value);
    for x in [10.0, 30.0, 56.0, 75.0] {
        assert_eq!(page.click(x, 15.0), plain.click(x, 15.0), "at {x}");
    }
}

#[test]
fn a_click_counts_from_the_right_in_rtl_text() {
    let text = "\u{5e9}\u{5dc}\u{5d5}\u{5dd} abc \u{5d9}\u{5d5}\u{5dd}";
    let is_rtl = |letter: char| !letter.is_ascii_alphabetic();
    let rtl = "#x,#ref{direction:rtl}";
    Page::input(rtl, text).assert_clicks(NO_SCROLL, is_rtl);
    Page::textarea(rtl, text).assert_clicks(NO_SCROLL, is_rtl);
    let page = Page::input(rtl, "\u{5e9}\u{5dc}\u{5d5}\u{5dd}");
    assert_eq!([page.click(199.0, 15.0), page.click(1.0, 15.0)], [0, 4]);
}

#[test]
fn a_long_rtl_value_scrolls_to_the_left() {
    let word = "\u{5e9}\u{5dc}\u{5d5}\u{5dd}";
    let value = [word; 12].join(" ");
    let mut page = Page::input("#x,#ref{direction:rtl}", &value);
    page.type_at(value.len());
    let end = page.scroll();
    assert!(end.x < 0.0, "the end is on the left: {end:?}");
    let count = value.chars().count();
    assert_eq!([page.click(0.0, 15.0), page.click(-3.0, 15.0)], [count; 2]);
    page.assert_clicks(end, |_| true);
}

#[test]
fn a_new_selection_does_not_shape_the_text_again() {
    let mut page = Page::textarea("", "Will the milliner limit immense illumination?");
    let (_, before) = page.field();
    page.type_at(7);
    assert!(Rc::ptr_eq(&before, &page.field().1), "the text is the same");
    page.set_value("Will");
    assert!(!Rc::ptr_eq(&before, &page.field().1), "the text is another");
    assert_eq!(page.click(199.0, 15.0), 4);
}

#[test]
fn an_attribute_shows_in_an_untouched_field() {
    let mut page = Page::new("", "<input id=x value=Will placeholder=Mill>", "");
    let field = page.node("#x");
    for (name, value, end) in [("value", "Milliner", 8), ("value", "", 0)] {
        let name = LocalName::from(name);
        let doc = &mut page.doc;
        doc.set_attr(field, name, NamespaceId::None, None, value);
        page.layout();
        assert_eq!(page.click(199.0, 15.0), end, "{value:?}");
        assert_eq!(page.field().1.shows_placeholder(), value.is_empty());
    }
}

#[test]
fn the_caret_of_an_empty_field_does_not_follow_the_placeholder() {
    let page = Page::new(
        "#x{text-align:center}",
        "<input id=x placeholder='Milliner'>",
        "",
    );
    let (_, text) = page.field();
    let line = text.shown_lines(0.0..LINE).next().expect("a line");
    let run = line.runs().next();
    assert!(run.is_some_and(|run| run.x < WIDTH * 0.5 && run.width > 0.0));
    assert_eq!(text.caret_rect(0.into()).x, WIDTH * 0.5);
    assert_eq!(page.click(10.0, 15.0), 0);
}

#[test]
fn a_script_finds_a_caret_far_from_the_view() {
    let mut page = Page::textarea("", &"one\n".repeat(200));
    let field = page.node("#x");
    for line in [0, 150] {
        let (doc, text) = (&page.doc, &mut page.text);
        let found = page.engine.field_caret_rect(doc, text, field, 4 * line);
        let wanted = rect(LEFT, TOP + LINE * line as f32, 0.0, LINE);
        assert_eq!(found, Some(wanted), "line {line}");
    }
    let (_, field) = page.field();
    let lines = field.value.lines_in(0.0..2.0 * LINE);
    let ranges: Vec<_> = lines.map(|line| line.own_range(&(1..6))).collect();
    assert_eq!(ranges, [1..6, 0..2], "each paragraph counts from its start");
}
