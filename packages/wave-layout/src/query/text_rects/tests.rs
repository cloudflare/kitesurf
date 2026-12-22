// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Without fonts a letter is 0.6em wide and its box is 1em high. At 20px that is 12 by 20, in the
//! middle of a line of 30px.

use super::*;
use crate::geometry::PhysicalPoint;
use crate::lookup_steps;

const HEAD: &str = "<!doctype html><style>body,p{margin:0;font:20px/30px monospace}\
    #x{width:400px}</style>";

type Rects = Vec<[f32; 4]>;

struct Page {
    doc: Document,
    text: TextContext,
    engine: LayoutEngine,
}

impl Page {
    fn new(css: &str, body: &str) -> Self {
        let mut doc = Document::from_html(&format!("{HEAD}<style>{css}</style>{body}"));
        doc.resolve_styles();
        let (mut text, mut engine) = (TextContext::new(), LayoutEngine::new());
        engine.layout_document(&doc, &mut text);
        Self { doc, text, engine }
    }

    fn node(&self, selector: &str) -> NodeId {
        let node = self.doc.query_selector(self.doc.root(), selector);
        node.expect("valid selector").expect("node")
    }

    fn texts(&self) -> Vec<NodeId> {
        let mut texts = Vec::new();
        let mut stack = vec![self.node("#x")];
        while let Some(node) = stack.pop() {
            texts.extend(self.doc.text(node).map(|_| node));
            stack.extend(self.doc.children(node).into_iter().rev());
        }
        texts
    }

    fn rects(&self, node: NodeId, offsets: Range<usize>) -> Rects {
        let round = |value: f32| (value * 50.0).round() / 50.0;
        let engine = &self.engine;
        let rects = engine.text_rects(&self.doc, &self.text, node, offsets);
        let rects = rects.iter().map(|r| [r.x, r.y, r.width, r.height]);
        rects.map(|rect| rect.map(round)).collect()
    }

    fn caret(&self, x: f32, y: f32) -> Option<(NodeId, usize)> {
        self.engine
            .caret_from_point(&self.doc, PhysicalPoint { x, y })
    }
}

fn rects(style: &str, content: &str, offsets: Range<usize>) -> Rects {
    let page = Page::new("", &format!("<p id=x style='{style}'>{content}</p>"));
    page.rects(page.texts()[0], offsets)
}

#[test]
fn a_range_is_as_wide_as_the_letters_in_it() {
    let read = |offsets| rects("", "hello world", offsets);
    assert_eq!(read(0..5), [[0.0, 5.0, 60.0, 20.0]]);
    assert_eq!(read(6..11), [[72.0, 5.0, 60.0, 20.0]]);
    assert_eq!(read(3..3), [[36.0, 5.0, 0.0, 20.0]]);
    assert_eq!(read(11..11), [[132.0, 5.0, 0.0, 20.0]]);
    assert_eq!(read(0..usize::MAX), [[0.0, 5.0, 132.0, 20.0]]);
}

#[test]
fn collapsed_white_space_has_no_width() {
    let read = |offsets| rects("", "  a   b  ", offsets);
    assert_eq!(read(0..9), [[0.0, 5.0, 36.0, 20.0]]);
    assert_eq!(read(0..2), [[0.0, 5.0, 0.0, 20.0]]);
    assert_eq!(read(3..6), [[12.0, 5.0, 12.0, 20.0]]);
    assert_eq!(read(7..9), [[36.0, 5.0, 0.0, 20.0]]);
}

#[test]
fn a_space_lost_to_the_text_before_still_counts() {
    let page = Page::new("", "<p id=x><b>a </b> bc</p>");
    let text = page.texts()[1];
    assert_eq!(page.rects(text, 0..1), [[24.0, 5.0, 0.0, 20.0]]);
    assert_eq!(page.rects(text, 1..2), [[24.0, 5.0, 12.0, 20.0]]);
    assert_eq!(page.caret(25.0, 15.0), Some((text, 1)));
    assert_eq!(page.caret(47.0, 15.0), Some((text, 3)));
}

#[test]
fn a_caret_counts_in_the_text_of_the_node() {
    let page = Page::new("", "<p id=x>  a   b<br>c</p>");
    let texts = page.texts();
    assert_eq!(page.caret(1.0, 15.0), Some((texts[0], 2)));
    assert_eq!(page.caret(25.0, 15.0), Some((texts[0], 6)));
    assert_eq!(page.caret(300.0, 15.0), Some((texts[0], 7)));
    assert_eq!(page.caret(1.0, 45.0), Some((texts[1], 0)));
}

/// Several offsets share a place where white space collapsed or directions meet, so a click there
/// has to find one of them and not always the same.
#[test]
fn a_click_on_a_caret_finds_its_place_again() {
    let cases = [
        ("", "\n    one\n    two <b>\n  three</b>\n  four\n"),
        ("white-space:pre", "a\n  b   c\n\n d "),
        ("", "  a&nbsp;&nbsp; b  &nbsp;c"),
        ("width:84px", "  aa&shy;bb&shy;cccc   dd"),
        ("text-transform:uppercase", "   stra\u{df}e   \u{df}a"),
        ("", "  ab   \u{5d0}\u{5d1}   \u{5d2} cd"),
        ("direction:rtl", "  \u{5d0}\u{5d1}   ab \u{5d2}"),
        ("", "  \u{e9}   \u{6f22}\u{5b57} \u{1f600}a\u{301}b"),
        ("width:100px", "   one   two   three   four"),
        (
            "writing-mode:vertical-rl;width:auto;height:60px",
            "  ab   cd ef  gh",
        ),
        ("width:auto;display:inline-block", "   one   two"),
    ];
    let letter = "#x::first-letter{font-size:40px}";
    let mut pages: Vec<Page> = cases
        .iter()
        .map(|(style, body)| Page::new("", &format!("<p id=x style='{style}'>{body}</p>")))
        .collect();
    pages.push(Page::new(letter, "<p id=x>\n   abc   def</p>"));
    for (index, page) in pages.iter().enumerate() {
        for node in page.texts() {
            let length = page.doc.text(node).expect("text").encode_utf16().count();
            for offset in 0..=length {
                let label = format!("page {index}, {node:?} at {offset}");
                let Some(&[x, y, width, height]) = page.rects(node, offset..offset).first() else {
                    continue;
                };
                let caret = page.caret(x + width / 2.0, y + height / 2.0);
                let (found, at) = caret.unwrap_or_else(|| panic!("no caret for {label}"));
                let again = page.rects(found, at..at);
                let again = again.first().expect("the caret has a rect");
                let moved = [again[0] - x, again[1] - y].map(|by| by.abs().round());
                let is_letter = again[3] != height;
                assert!(moved == [0.0; 2] || is_letter, "{label}: {again:?}");
            }
        }
    }
}

#[test]
fn a_caret_goes_to_the_box_that_the_point_is_in() {
    let css = "#x{display:flex}#x>*{width:100px}b{display:inline-block}";
    let page = Page::new(css, "<div id=x><p>one</p><p>two <b>in</b> end</p></div>");
    let texts = page.texts();
    let offset = |x, y| page.caret(x, y).expect("caret");
    assert_eq!(offset(13.0, 15.0), (texts[0], 1));
    assert_eq!(offset(90.0, 15.0), (texts[0], 3));
    assert_eq!(offset(113.0, 15.0), (texts[1], 1));
    assert_eq!(offset(161.0, 15.0), (texts[2], 1));
    assert_eq!(offset(113.0, 45.0), (texts[3], 2));
    assert_eq!(offset(13.0, 45.0), (texts[0], 1), "below its only line");
}

#[test]
fn each_line_has_a_rect_and_a_caret_only_one() {
    let read = |offsets| rects("width:120px", "aaaa bbbb cccc", offsets);
    let lines = [[0.0, 5.0, 108.0, 20.0], [0.0, 35.0, 48.0, 20.0]];
    assert_eq!(read(0..14), lines);
    assert_eq!(read(3..7), [[36.0, 5.0, 48.0, 20.0]]);
    assert_eq!(read(4..5), [[48.0, 5.0, 12.0, 20.0]]);
    assert_eq!(read(4..4), [[48.0, 5.0, 0.0, 20.0]]);
    assert_eq!(read(5..5), [[60.0, 5.0, 0.0, 20.0]]);
    assert_eq!(read(10..10), [[0.0, 35.0, 0.0, 20.0]]);
}

#[test]
fn a_kept_newline_has_an_empty_rect_where_its_line_ends() {
    let read = |content, offsets| rects("white-space:pre", content, offsets);
    let end = [24.0, 5.0, 0.0, 20.0];
    let around = [[12.0, 5.0, 12.0, 20.0], end, [0.0, 35.0, 12.0, 20.0]];
    assert_eq!(read("ab\ncd", 1..4), around);
    assert_eq!(read("ab\ncd", 2..3), [end]);
    assert_eq!(read("ab\ncd", 2..2), [end]);
    assert_eq!(read("a\n\nb", 2..3), [[0.0, 35.0, 0.0, 20.0]]);
    let rtl = rects("white-space:pre;direction:rtl", "ab\ncd", 2..3);
    assert_eq!(rtl, [[376.0, 5.0, 0.0, 20.0]]);
}

#[test]
fn a_kept_newline_ends_the_line_of_a_word_that_does_not_fit() {
    let read = |content| {
        let style = "white-space:pre-wrap;overflow-wrap:break-word;width:60px";
        rects(style, content, 0..usize::MAX)
    };
    let word = [[0.0, 5.0, 60.0, 20.0], [0.0, 35.0, 24.0, 20.0]];
    let next = [0.0, 65.0, 24.0, 20.0];
    let newline = [24.0, 35.0, 0.0, 20.0];
    assert_eq!(read("aaaaaaa\nbb"), [word[0], word[1], newline, next]);
    assert_eq!(read("aaaaaaa\n"), [word[0], word[1], newline]);
    // Spaces hang, so they do not split a word that fits.
    // Nor do they get a line of their own after one that does not.
    let heights = |content| {
        let tops = read(content).into_iter().map(|rect| rect[1]);
        tops.fold(0.0, f32::max)
    };
    assert_eq!(heights("aaaaa  \nb"), 35.0);
    assert_eq!(heights("aaaaaaaaaa  \nb"), 65.0);
}

#[test]
fn a_kept_newline_does_not_widen_what_can_break_anywhere() {
    let css = "#x{width:min-content;overflow-wrap:anywhere;white-space:pre-wrap}";
    let page = Page::new(css, "<p id=x>aaa\nbb</p>");
    let rects = page.engine.client_rects(page.node("#x"));
    assert_eq!((rects[0].width, rects[0].height), (12.0, 150.0));
}

#[test]
fn a_line_break_has_an_empty_rect_where_its_line_ends() {
    let read = |style: &str, body: &str| {
        let page = Page::new("", &format!("<p id=x style='{style}'>{body}</p>"));
        page.rects(page.node("br"), 0..0)
    };
    assert_eq!(read("", "a<br>b"), [[12.0, 5.0, 0.0, 20.0]]);
    assert_eq!(read("", "<br>b"), [[0.0, 5.0, 0.0, 20.0]]);
    let rtl = read("direction:rtl", "a<br>b");
    assert_eq!(rtl, [[388.0, 5.0, 0.0, 20.0]]);
    let inside = read("", "a<b style='display:inline-block'>b</b><i>c<br></i>d");
    assert_eq!(inside, [[36.0, 5.0, 0.0, 20.0]]);
}

#[test]
fn each_direction_on_a_line_has_a_rect() {
    let read = |offsets| rects("direction:rtl", "abc", offsets);
    assert_eq!(read(0..1), [[364.0, 5.0, 12.0, 20.0]]);
    let read = |offsets| rects("direction:rtl", "\u{5d0}\u{5d1}\u{5d2}", offsets);
    assert_eq!(read(0..1), [[388.0, 5.0, 12.0, 20.0]]);
    assert_eq!(read(1..3), [[364.0, 5.0, 24.0, 20.0]]);
    assert_eq!(read(0..0), [[400.0, 5.0, 0.0, 20.0]]);
    let read = |offsets| rects("", "ab \u{5d0}\u{5d1} cd", offsets);
    let parts = [[0.0, 36.0], [36.0, 24.0], [60.0, 36.0]];
    assert_eq!(read(0..8), parts.map(|[x, width]| [x, 5.0, width, 20.0]));
    assert_eq!(read(3..4), [[48.0, 5.0, 12.0, 20.0]]);
}

#[test]
fn half_a_character_is_as_wide_as_all_of_it() {
    let read = |offsets| rects("", "a\u{1f600}b", offsets);
    let whole = [[12.0, 5.0, 20.0, 20.0]];
    assert_eq!(read(1..3), whole);
    assert_eq!(read(1..2), whole);
    assert_eq!(read(2..3), whole);
    assert_eq!(read(2..2), [[12.0, 5.0, 0.0, 20.0]]);
}

#[test]
fn letters_that_share_a_glyph_share_its_width() {
    let glyph = |cluster, advance| FragmentGlyph {
        cluster,
        advance,
        ..Default::default()
    };
    let ltr = [glyph(0, 10.0), glyph(1, 30.0)];
    let rtl = [glyph(1, 30.0), glyph(0, 10.0)];
    let run = |glyphs, is_rtl| Run {
        glyphs,
        source: 0..4,
        font: None,
        font_size: 20.0,
        styled_by: None,
        x: 0.0,
        y: 0.0,
        width: 40.0,
        is_rtl,
    };
    let places = [0, 1, 2, 3, 4].map(|at| run(&ltr, false).position("offi", at, false));
    assert_eq!(places, [0.0, 10.0, 20.0, 30.0, 40.0]);
    let places = [0, 1, 2, 3, 4].map(|at| run(&rtl, true).position("offi", at, true));
    assert_eq!(places, [40.0, 30.0, 20.0, 10.0, 0.0]);
    // The accent takes two bytes, and is no place to stop at.
    // So a range that ends before it goes on to its end.
    let accent = "oe\u{301}";
    assert_eq!(run(&ltr, false).position(accent, 2, false), 10.0);
    assert_eq!(run(&ltr, false).position(accent, 2, true), 40.0);
}

#[test]
fn styles_that_change_the_text_keep_its_offsets() {
    let spaced = rects("letter-spacing:4px", "abc", 1..2);
    assert_eq!(spaced, [[16.0, 5.0, 16.0, 20.0]]);
    let read = |offsets| rects("text-transform:uppercase", "stra\u{df}e", offsets);
    assert_eq!(read(4..5), [[48.0, 5.0, 24.0, 20.0]]);
    assert_eq!(read(5..6), [[72.0, 5.0, 12.0, 20.0]]);
    let hyphen = |offsets| rects("", "a\u{ad}b", offsets);
    assert_eq!(hyphen(0..3), [[0.0, 5.0, 24.0, 20.0]]);
    assert_eq!(hyphen(0..1), [[0.0, 5.0, 12.0, 20.0]]);
    assert_eq!(hyphen(1..2), [[12.0, 5.0, 0.0, 20.0]]);
}

#[test]
fn text_after_the_first_letter_or_line_keeps_its_offsets() {
    let css = "#x::first-letter{font-size:40px}";
    let page = Page::new(css, "<p id=x> abc</p>");
    let sizes = |rects: Rects| -> Vec<[f32; 3]> {
        let size = |&[x, _, width, height]: &[f32; 4]| [x, width, height];
        rects.iter().map(size).collect()
    };
    let text = page.texts()[0];
    let letter = [0.0, 24.0, 40.0];
    let both = [letter, [24.0, 24.0, 20.0]];
    assert_eq!(sizes(page.rects(text, 0..4)), both);
    assert_eq!(sizes(page.rects(text, 1..2)), [letter]);
    assert_eq!(sizes(page.rects(text, 2..3)), [[24.0, 12.0, 20.0]]);

    let css = "#x{width:120px}#x::first-line{color:red}";
    let page = Page::new(css, "<p id=x> aaaa bbbb cccc</p>");
    let text = page.texts()[0];
    assert_eq!(page.rects(text, 1..5), [[0.0, 5.0, 48.0, 20.0]]);
    assert_eq!(page.rects(text, 12..14), [[12.0, 35.0, 24.0, 20.0]]);
}

#[test]
fn a_small_text_in_a_styled_first_line_keeps_its_own_size() {
    let css = "#x::first-line{color:red}small{font-size:10px}";
    let page = Page::new(css, "<p id=x>ab <small>cd</small></p>");
    let small = page.rects(page.texts()[1], 0..1)[0];
    assert_eq!((small[2], small[3]), (6.0, 10.0));
}

#[test]
fn rects_follow_transforms_and_relative_offsets() {
    let scaled = rects("transform:scale(2);transform-origin:0 0", "abc", 1..2);
    assert_eq!(scaled, [[24.0, 10.0, 24.0, 40.0]]);
    let css = "b{position:relative;top:5px;left:4px}";
    let page = Page::new(css, "<p id=x>a<b>bc</b></p>");
    let text = page.texts()[1];
    assert_eq!(page.rects(text, 1..2), [[28.0, 10.0, 12.0, 20.0]]);
}

#[test]
fn vertical_text_runs_down_from_the_right() {
    let style = "writing-mode:vertical-rl;width:auto;height:50px";
    let read = |offsets| rects(style, "aa bb cc", offsets);
    let [letter] = read(0..1)[..] else {
        panic!("one letter has one rect");
    };
    let lines = read(0..5);
    assert_eq!(lines.len(), 2);
    assert_eq!((letter[1], letter[2]), (0.0, 20.0));
    assert_eq!(lines[0], [letter[0], 0.0, 20.0, 2.0 * letter[3]]);
    assert_eq!(lines[1], [letter[0] - 30.0, 0.0, 20.0, 2.0 * letter[3]]);
    assert_eq!(read(1..1), [[letter[0], letter[3], 20.0, 0.0]]);
}

#[test]
fn text_without_a_layout_has_no_rects() {
    assert!(rects("display:none", "abc", 0..3).is_empty());
    let page = Page::new("", "<p id=x> <br> </p>");
    let spaces = page.texts();
    assert!(page.rects(spaces[0], 0..1).is_empty());
}

#[test]
fn a_range_in_one_text_does_not_visit_the_page() {
    let page = Page::new("", &format!("<p id=x>abc</p>{}", "<p>text</p>".repeat(300)));
    let text = page.texts()[0];
    let steps = lookup_steps::during(|| {
        assert_eq!(page.rects(text, 1..2).len(), 1);
        assert_eq!(page.rects(text, 1..1).len(), 1);
    });
    assert_eq!(steps, 0);
}
