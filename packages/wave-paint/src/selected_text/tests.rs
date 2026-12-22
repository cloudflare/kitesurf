// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Without fonts a letter is 0.6em wide, which is 12px here. Every line is 30px high, so a place
//! tells which letter is there.

use std::collections::BTreeSet;
use std::ops::Range;

use wave_dom::{Document, NodeId};
use wave_layout::geometry::PhysicalRect;
use wave_layout::LayoutEngine;
use wave_text::TextContext;

use crate::backgrounds_text::SELECTION_HIGHLIGHT_COLOR;
use crate::{ClipShape, DisplayListBuilder, PaintGlyphRun, PaintPartKind, PaintSink, Rgba8};

#[derive(Default)]
struct Painted {
    highlights: Vec<PhysicalRect>,
    wants_text: bool,
    hint: Option<String>,
    texts: Vec<(String, Vec<Range<u32>>)>,
}

impl PaintSink for Painted {
    fn push_transform(&mut self, _: [f64; 6]) {}
    fn pop_transform(&mut self) {}
    fn push_clip(&mut self, _: ClipShape) {}
    fn pop_clip(&mut self) {}
    fn push_opacity(&mut self, _: f32) {}
    fn pop_opacity(&mut self) {}
    fn fill_rect(&mut self, rect: PhysicalRect, color: Rgba8) {
        if color == SELECTION_HIGHLIGHT_COLOR {
            self.highlights.push(rect);
        }
    }
    fn wants_text_run_hint(&self) -> bool {
        self.wants_text
    }
    fn begin_text_run_hint(&mut self, text: &str) {
        self.hint = Some(text.to_owned());
    }
    fn end_text_run_hint(&mut self) {
        self.hint = None;
    }
    fn draw_glyph_run(&mut self, run: PaintGlyphRun<'_>) {
        let ranges = run.glyphs.iter().map(|g| g.source_start..g.source_end);
        let hint = self.hint.clone().unwrap_or_default();
        self.texts.push((hint, ranges.collect()));
    }
    fn begin_part(&mut self, _: NodeId, _: PaintPartKind) {}
    fn end_part(&mut self) {}
}

struct Page {
    doc: Document,
    text: TextContext,
    engine: LayoutEngine,
}

impl Page {
    fn new(css: &str, body: &str) -> Self {
        let mut doc = Document::from_html(&format!(
            "<!doctype html><style>body,p,pre{{margin:0;font:20px/30px monospace}}\
             #x{{width:240px}}{css}</style>{body}"
        ));
        doc.resolve_styles();
        let (mut text, mut engine) = (TextContext::new(), LayoutEngine::new());
        engine.layout_document(&doc, &mut text);
        Self { doc, text, engine }
    }

    fn texts(&self) -> Vec<NodeId> {
        let root = self.doc.query_selector(self.doc.root(), "#x");
        let mut stack = vec![root.expect("valid selector").expect("node")];
        let mut texts = Vec::new();
        while let Some(node) = stack.pop() {
            texts.extend(self.doc.text(node).map(|_| node));
            stack.extend(self.doc.children(node).into_iter().rev());
        }
        texts
    }

    fn paint(&self, wants_text: bool) -> Painted {
        let viewport = PhysicalRect {
            width: 800.0,
            height: 600.0,
            ..PhysicalRect::default()
        };
        let mut sink = Painted {
            wants_text,
            ..Painted::default()
        };
        let (tree, scroll) = (self.engine.fragments(), self.engine.scroll());
        DisplayListBuilder::new().paint_document(&self.doc, tree, scroll, viewport, &mut sink);
        sink
    }

    fn highlights(&mut self, start: (NodeId, usize), end: (NodeId, usize)) -> Vec<PhysicalRect> {
        let is_set = self.doc.set_dom_selection(start.0, start.1, end.0, end.1);
        assert!(is_set);
        self.paint(false).highlights
    }

    fn highlight(&mut self, offsets: Range<usize>) -> Vec<(f32, f32)> {
        let text = self.texts()[0];
        let rects = self.highlights((text, offsets.start), (text, offsets.end));
        rects.iter().map(|rect| (rect.x, rect.width)).collect()
    }
}

/// The pixels that rects cover, on which line. A highlight is as high as its line and the rect of
/// a range only as its font, and one of them can be cut where the other is not.
fn covered(rects: &[PhysicalRect]) -> BTreeSet<(i32, i32)> {
    let pixels = |rect: &PhysicalRect| {
        let line = ((rect.y + rect.height / 2.0) / 30.0).floor() as i32;
        let (from, to) = (rect.x.round() as i32, (rect.x + rect.width).round() as i32);
        (from..to).map(move |x| (line, x))
    };
    rects.iter().flat_map(pixels).collect()
}

const CASES: &[(&str, &str, &str)] = &[
    (
        "indented markup",
        "",
        "<p id=x>\n      one\n      two <b>\n  three</b>\n   four\n  </p>",
    ),
    (
        "kept white space",
        "",
        "<pre id=x>a\n  b   c\n\n d </pre>",
    ),
    (
        "kept newlines",
        "#x{white-space:pre-line}",
        "<p id=x>a   b  \n   c</p>",
    ),
    ("no-break spaces", "", "<p id=x>  a&nbsp;&nbsp; b  &nbsp;c</p>"),
    (
        "soft hyphens",
        "#x{width:84px}",
        "<p id=x>  aa&shy;bb&shy;cccc   dd</p>",
    ),
    (
        "first letter",
        "#x::first-letter{font-size:40px}",
        "<p id=x>\n     abc   def</p>",
    ),
    (
        "longer text",
        "#x{text-transform:uppercase}",
        "<p id=x>   stra\u{df}e   \u{df}a</p>",
    ),
    (
        "both directions",
        "",
        "<p id=x>  ab   \u{5d0}\u{5d1}   \u{5d2} cd</p>",
    ),
    (
        "right to left",
        "#x{direction:rtl}",
        "<p id=x>  \u{5d0}\u{5d1}   ab \u{5d2}</p>",
    ),
    (
        "characters of several bytes",
        "",
        "<p id=x>  \u{e9}\u{e9}   \u{6f22}\u{5b57} a\u{301}b</p>",
    ),
];

#[test]
fn a_highlight_covers_what_a_range_over_the_same_text_does() {
    for &(name, css, body) in CASES {
        let mut page = Page::new(css, body);
        let texts = page.texts();
        for &node in &texts {
            let length = page.doc.text(node).expect("text").encode_utf16().count();
            for start in 0..length {
                for end in start + 1..=length {
                    let highlights = page.highlights((node, start), (node, end));
                    let (engine, doc, text) = (&page.engine, &page.doc, &page.text);
                    let rects = engine.text_rects(doc, text, node, start..end);
                    let label = format!("{name}, {start}..{end}");
                    assert_eq!(covered(&highlights), covered(&rects), "{label}");
                }
            }
        }
        let last = *texts.last().expect("text");
        let all = page.highlights((texts[0], 0), (last, usize::MAX));
        assert!(!covered(&all).is_empty(), "{name}: nothing is highlighted");
    }
}

#[test]
fn white_space_before_a_letter_does_not_move_its_highlight() {
    let mut page = Page::new("", "<p id=x>\n      one\n      two</p>");
    assert_eq!(page.highlight(7..10), [(0.0, 36.0)]);
    assert_eq!(page.highlight(17..20), [(48.0, 36.0)]);
    assert_eq!(page.highlight(10..17), [(36.0, 12.0)]);
    assert!(page.highlight(11..17).is_empty());
}

#[test]
fn letters_of_several_bytes_do_not_move_a_highlight() {
    let mut page = Page::new("", "<p id=x>\u{e9}\u{e9}\u{e9} abc</p>");
    assert_eq!(page.highlight(4..5), [(48.0, 12.0)]);
    assert_eq!(page.highlight(0..1), [(0.0, 12.0)]);
}

#[test]
fn a_selection_over_several_texts_has_the_right_ends() {
    let body = "<p id=x>\n   one <b>\n   two</b>\n   three</p><p>after</p>";
    let mut page = Page::new("", body);
    let texts = page.texts();
    let ends = [(texts[0], 5), (texts[2], 6)];
    for (from, to) in [(ends[0], ends[1]), (ends[1], ends[0])] {
        let covered = covered(&page.highlights(from, to));
        let wanted: BTreeSet<_> = (12..120).map(|x| (0, x)).collect();
        assert_eq!(covered, wanted);
    }
}

#[test]
fn vertical_text_is_highlighted_along_its_lines() {
    let css = "#x{writing-mode:vertical-rl;width:auto;height:240px}";
    let mut page = Page::new(css, "<p id=x>\n     ab   cd</p>");
    let text = page.texts()[0];
    let letter = page.highlights((text, 6), (text, 7));
    let last = page.highlights((text, 11), (text, 13));
    assert_eq!((letter.len(), last.len()), (1, 1));
    let (size, line) = (letter[0].height, letter[0].width);
    assert!(size > 0.0 && letter[0].y == 0.0);
    assert_eq!((last[0].y, last[0].height), (3.0 * size, 2.0 * size));
    assert_eq!((last[0].x, last[0].width), (letter[0].x, line));
}

fn glyph_texts(painted: &Painted) -> Vec<&str> {
    let texts = painted.texts.iter();
    let glyphs = texts.flat_map(|(text, ranges)| {
        let slice = |range: &Range<u32>| &text[range.start as usize..range.end as usize];
        ranges.iter().map(slice)
    });
    glyphs.collect()
}

#[test]
fn each_glyph_gets_its_own_letters() {
    let page = Page::new("", "<p id=x>\n     ab\n     c</p>");
    assert_eq!(glyph_texts(&page.paint(true)), ["a", "b", " ", "c"]);
    let css = "#x{text-transform:uppercase}";
    let page = Page::new(css, "<p id=x>   a\u{df}b</p>");
    let painted = page.paint(true);
    assert_eq!(glyph_texts(&painted), ["a", "\u{df}", "\u{df}", "b"]);
}

#[test]
fn a_picture_does_not_collapse_text_for_nobody() {
    let page = Page::new("", "<p id=x>   ab</p>");
    let painted = page.paint(false);
    assert!(!painted.texts.is_empty());
    assert!(painted.texts.iter().all(|(text, _)| text.is_empty()));
}
