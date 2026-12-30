// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Without fonts a letter is 0.6em wide, which is 12px here. Every line is 30px high, so a place
//! tells which letter is there.

use std::collections::BTreeSet;
use std::ops::Range;

use wave_dom::element::ShadowRootMode;
use wave_dom::{Document, NodeId};
use wave_layout::geometry::PhysicalRect;
use wave_layout::LayoutEngine;
use wave_text::TextContext;

use super::{Highlight, VISITS};
use crate::{ClipShape, DisplayListBuilder, PaintGlyphRun, PaintPartKind, PaintSink, Rgba8};

#[derive(Default)]
struct Painted {
    highlights: Vec<PhysicalRect>,
    fills: Vec<Rgba8>,
    letters: Vec<(Rgba8, String)>,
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
        if color == Highlight::DEFAULT.background {
            self.highlights.push(rect);
        }
        self.fills.push(color);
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
        let letters = run.glyphs.iter().filter_map(|g| char::from_u32(g.glyph_id));
        self.letters.push((run.color, letters.collect()));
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

const WHITE: Rgba8 = Rgba8::WHITE;
const BLACK: Rgba8 = Rgba8::BLACK;
const RED: Rgba8 = Rgba8::new(255, 0, 0, 255);
const LIME: Rgba8 = Rgba8::new(0, 255, 0, 255);
const YELLOW: Rgba8 = Rgba8::new(255, 255, 0, 255);

/// What a selection of the whole text paints: the colours of the highlights, and the letters in
/// each colour.
fn colors(css: &str, body: &str) -> (BTreeSet<[u8; 4]>, Vec<(Rgba8, String)>) {
    let mut page = Page::new(css, body);
    let before: BTreeSet<_> = page.paint(false).fills.iter().map(|fill| fill.0).collect();
    let texts = page.texts();
    let last = *texts.last().expect("text");
    assert!(page.doc.set_dom_selection(texts[0], 0, last, usize::MAX));
    let painted = page.paint(false);
    let fills = painted.fills.iter().map(|fill| fill.0);
    let letters = painted.letters.into_iter();
    let letters = letters.filter(|(_, letters)| !letters.trim().is_empty());
    let trimmed = letters.map(|(color, letters)| (color, letters.trim().to_owned()));
    let fills = fills.filter(|fill| !before.contains(fill)).collect();
    (fills, trimmed.collect())
}

#[test]
fn the_page_chooses_the_colours_of_its_highlight() {
    let blue = Highlight::DEFAULT.background;
    let half_red = Rgba8::new(255, 0, 0, 128);
    let cases: &[(&str, Option<Rgba8>, Rgba8)] = &[
        ("", Some(blue), WHITE),
        ("p::selection{color:red}", None, RED),
        ("p::selection{background:transparent}", None, BLACK),
        ("p::selection{background:#ff0}", Some(YELLOW), BLACK),
        ("p::selection{background:#ff0;color:red}", Some(YELLOW), RED),
        (
            "p::selection{background:rgba(255,0,0,.5)}",
            Some(half_red),
            BLACK,
        ),
        ("::selection{background:#ff0}", Some(YELLOW), BLACK),
        ("div::selection{color:lime}", None, LIME),
        ("p::selection{cursor:help}", Some(blue), WHITE),
        ("a::selection{color:red}", Some(blue), WHITE),
    ];
    for &(css, background, color) in cases {
        let (fills, letters) = colors(css, "<div><p id=x>one <b>two</b></p></div>");
        let background: BTreeSet<_> = background.iter().map(|fill| fill.0).collect();
        assert_eq!(fills, background, "{css}");
        let wanted = ["one", "two"].map(|text| (color, text.to_owned()));
        assert_eq!(letters, wanted, "{css}");
    }
}

#[test]
fn a_highlight_inherits_from_the_one_of_the_parent() {
    let css = "p::selection{background:#ff0}b::selection{color:lime}b{color:red}i{color:blue}";
    let body = "<p id=x>one <b>two <i>six</i></b> end</p>";
    let (fills, letters) = colors(css, body);
    assert_eq!(fills, BTreeSet::from([YELLOW.0]), "that of the paragraph");
    let wanted = [(BLACK, "one"), (LIME, "two"), (LIME, "six"), (BLACK, "end")];
    let wanted = wanted.map(|(color, text)| (color, text.to_owned()));
    assert_eq!(letters, wanted);
}

#[test]
fn only_selected_letters_change_their_colour() {
    let mut page = Page::new("", "<p id=x>\n   abcdef</p>");
    let text = page.texts()[0];
    assert!(page.doc.set_dom_selection(text, 6, text, 8));
    let painted = page.paint(true);
    let wanted = [(BLACK, "ab"), (WHITE, "cd"), (BLACK, "ef")];
    let wanted = wanted.map(|(color, text)| (color, text.to_owned()));
    assert_eq!(painted.letters, wanted);
    assert_eq!(glyph_texts(&painted), ["a", "b", "c", "d", "e", "f"]);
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
    ("kept white space", "", "<pre id=x>a\n  b   c\n\n d </pre>"),
    (
        "kept newlines",
        "#x{white-space:pre-line}",
        "<p id=x>a   b  \n   c</p>",
    ),
    (
        "no-break spaces",
        "",
        "<p id=x>  a&nbsp;&nbsp; b  &nbsp;c</p>",
    ),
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

#[test]
fn a_selection_between_elements_ends_at_the_right_nodes() {
    let body = "<div id=x><p>one</p><p>two <b>six</b></p><p>ten</p></div><p>after</p>";
    let mut page = Page::new("", body);
    let [x, root] = ["#x", "html"].map(|selector| {
        let found = page.doc.query_selector(page.doc.root(), selector);
        found.expect("valid selector").expect("element")
    });
    let second = page.doc.children(x)[1];
    let texts = page.texts();
    let letters = |page: &mut Page, ends: [(NodeId, usize); 2]| {
        let [forward, backward] = [ends, [ends[1], ends[0]]].map(|[from, to]| {
            assert!(page.doc.set_dom_selection(from.0, from.1, to.0, to.1));
            let painted = page.paint(false).letters.into_iter();
            let selected = painted.filter(|(color, _)| *color == WHITE);
            selected.map(|(_, letters)| letters).collect::<String>()
        });
        assert_eq!(forward, backward);
        forward
    };
    assert_eq!(letters(&mut page, [(x, 1), (x, 2)]), "two six");
    assert_eq!(letters(&mut page, [(second, 1), (texts[3], 2)]), "sixte");
    assert_eq!(letters(&mut page, [(texts[1], 2), (second, 2)]), "o six");
    assert_eq!(letters(&mut page, [(x, 3), (texts[3], 1)]), "en");
    assert_eq!(letters(&mut page, [(root, 2), (texts[3], 0)]), "tenafter");
    assert_eq!(letters(&mut page, [(x, 1), (x, 1)]), "");
}

/// The text of a shadow tree comes before the children of its host, and only counts if the ends
/// are around it.
#[test]
fn a_selection_goes_through_the_shadow_trees_in_it() {
    let mut doc = Document::from_html("<p>one</p><div>two</div><p>six</p>");
    let nodes = |doc: &Document, selector| {
        let found = doc.query_selector_all(doc.root(), selector);
        found.expect("valid selector")
    };
    let host = nodes(&doc, "div")[0];
    let shadow = doc.attach_shadow(host, ShadowRootMode::Open);
    let inner = doc.create_text("inner");
    doc.append_child(shadow.expect("a shadow root"), inner);
    let texts = [nodes(&doc, "p")[0], host, nodes(&doc, "p")[1]];
    let [one, two, six] = texts.map(|parent| doc.children(parent)[0]);
    for (from, to, wanted) in [
        ((one, 1), (six, 1), [true, true]),
        ((one, 1), (two, 1), [true, true]),
        ((inner, 2), (six, 1), [true, true]),
        ((two, 0), (six, 1), [false, true]),
        ((one, 0), (one, 2), [false, false]),
    ] {
        for (from, to) in [(from, to), (to, from)] {
            assert!(doc.set_dom_selection(from.0, from.1, to.0, to.1));
            let selection = super::SelectedTexts::of(&doc).expect("a selection");
            let found = [inner, two].map(|node| selection.offsets_in(node).is_some());
            assert_eq!(found, wanted, "{from:?} to {to:?}");
        }
    }
}

#[test]
fn a_frame_looks_at_the_selected_nodes_only() {
    let [short, long] = [2_000, 8_000].map(|count| {
        let body = format!("<div id=x>{}</div>", "<p>one <b>two</b></p>".repeat(count));
        let mut page = Page::new("", &body);
        let texts = page.texts();
        assert!(page.doc.set_dom_selection(texts[12], 1, texts[7], 2));
        let before = VISITS.get();
        let highlights = page.paint(false).highlights;
        assert!(highlights.len() >= 5, "{highlights:?}");
        VISITS.get() - before
    });
    assert!(short > 0);
    assert_eq!(short, long);
}
