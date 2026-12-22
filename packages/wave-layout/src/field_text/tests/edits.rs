// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Edits of a long text. They shape the paragraph that they are in, and nothing may be able to
//! tell that the others were kept.

use super::super::paragraphs::SHAPED;
use super::*;
use crate::fragment_visits::during;
use crate::lookup_steps;

const LINES: usize = 5_000;

fn long_text() -> String {
    let lines: Vec<String> = (0..LINES).map(|line| format!("Will {line} mill")).collect();
    lines.join("\n")
}

fn shaped_by(run: impl FnOnce()) -> usize {
    let before = SHAPED.get();
    run();
    SHAPED.get() - before
}

/// The offset at which a line of the long text starts.
/// Its caret is on that line, and not behind the one before.
fn start_of(text: &str, line: usize) -> usize {
    let lines = text.split('\n').take(line);
    lines.map(|line| line.len() + 1).sum()
}

impl Page {
    /// Compare every place in the field with a page that got this value at once.
    /// The field must be short enough to have all of its lines.
    fn assert_fresh(&self, css: &str, value: &str) {
        let (_, text) = self.field();
        let mut fresh = Page::textarea(css, "");
        fresh.set_value(value);
        let (_, fresh) = fresh.field();
        let all = 0..value.len();
        let rows = 0.0..fresh.value.height();
        assert_eq!(text.value.text(), value);
        assert_eq!(text.value.height(), fresh.value.height(), "{value:?}");
        assert_eq!((text.left, text.right), (fresh.left, fresh.right));
        let [own, other] = [&text, &fresh].map(|text| text.letter_rects(&all, rows.clone()));
        assert_eq!(own, other, "{value:?}");
        for offset in (0..=value.len()).filter(|&offset| value.is_char_boundary(offset)) {
            let [own, other] = [&text, &fresh].map(|text| text.caret_rect(offset.into()));
            assert_eq!(own, other, "the caret at {offset} of {value:?}");
        }
    }
}

#[test]
fn a_letter_in_a_long_text_shapes_one_paragraph() {
    let mut text = long_text();
    let mut page = Page::textarea("", "");
    assert_eq!(shaped_by(|| page.set_value(&text)), LINES);
    for (line, typed, count) in [(2, "X", 1), (3, "\n", 2), (LINES - 1, "Y", 1)] {
        let at = start_of(&text, line) + 3;
        text.insert_str(at, typed);
        let shaped = shaped_by(|| page.set_value(&text));
        assert_eq!(shaped, count, "{typed:?} in line {line}");
    }
    text.remove(start_of(&text, 5) - 1);
    assert_eq!(shaped_by(|| page.set_value(&text)), 1, "two lines are one");
    assert_eq!(shaped_by(|| page.set_value(&text)), 0);
}

#[test]
fn edits_leave_what_a_fresh_layout_has() {
    let styles = [
        "",
        "#x{text-indent:30px}",
        "#x{text-align:right}",
        "#x{white-space:pre;direction:rtl}",
    ];
    let values = [
        "Will the milliner limit it?\nno\nyes",
        "no\nWill the milliner limit it?\nno\nyes",
        "no\nWill the milliner limit it?\nno",
        "Will the milliner limit it?\nno",
        "Will the milliner\n limit it?\nno",
        "Will the milliner\n\nno\nno\n",
        "",
        "\n\n",
        "caf\u{e9} \u{1f600}\n\u{5e9}\u{5dc} abc",
    ];
    for style in styles {
        let mut page = Page::textarea(style, "");
        for value in values {
            page.set_value(value);
            page.assert_fresh(style, value);
        }
    }
}

#[test]
fn a_long_text_has_lines_only_around_what_is_on_screen() {
    let text = long_text();
    let mut page = Page::textarea("", "");
    page.set_value(&text);
    // The field is 150px high, and keeps twice as much below it.
    // That is 15 lines of 30px.
    let first: Vec<usize> = (0..15).collect();
    assert_eq!(page.field().1.value.shaped(), first);
    let mut most = 0;
    for step in 0..100 {
        let id = page.field().0;
        let y = step as f32 * 1_400.0;
        page.engine.scroll.set(id, PhysicalPoint { x: 0.0, y });
        let Page { doc, text, engine } = &mut page;
        engine.shape_visible_fields(doc, text);
        let (_, field) = page.field();
        most = most.max(field.value.shaped().len());
        let rows = y..y + 150.0;
        assert!(field.value.are_shaped_in(&rows), "scrolled to {y}");
    }
    assert!(most <= 27, "{most} of {LINES} paragraphs have lines");
    let again = shaped_by(|| {
        let Page { doc, text, engine } = &mut page;
        engine.shape_visible_fields(doc, text);
    });
    assert_eq!(again, 0, "a frame without a scroll shapes nothing");
}

#[test]
fn a_caret_far_from_the_screen_gets_its_lines_back() {
    let text = long_text();
    let mut page = Page::textarea("", "");
    page.set_value(&text);
    let start = start_of(&text, 4_000);
    page.select(start + 2, start + 2);
    let down = page.press(Unit::Line, Way::Forward);
    assert_eq!(down, start_of(&text, 4_001) + 2);
    assert_eq!(page.press(Unit::LineEnd, Way::Back), down - 2);
    page.type_at(start);
    let top = 4_000.0 * LINE;
    assert_eq!(page.scroll().y, top + LINE - 150.0, "it is the last line");
}

#[test]
fn a_new_text_leaves_the_page_around_the_field_as_it_is() {
    let mut page = Page::textarea("", "Will");
    let field = page.node("#x");
    assert!(page
        .doc
        .set_text_input_value(field, "Willi\n\n\n\n\n\nWill"));
    assert!(page.doc.set_text_input_selection(field, 1, 1));
    assert!(page.doc.layout_dirty_nodes().is_empty());
    assert!(!page.doc.has_unstyled_change());
    let id = page.field().0;
    let (doc, text) = (&mut page.doc, &mut page.text);
    assert_eq!(page.engine.lay_out_changed_fields(doc, text), [field]);
    let fragment = page.engine.fragments().get(id).expect("the same fragment");
    let height = fragment.scroll_overflow(page.engine.fragments()).height;
    assert_eq!(height, TOP + 7.0 * LINE + 5.0, "without the bottom border");
    assert!(fragment.clips_overflow());
    let (doc, text) = (&mut page.doc, &mut page.text);
    assert!(page.engine.lay_out_changed_fields(doc, text).is_empty());
}

/// A page that shows somewhere else what the user types. A pass would copy all the rows that
/// nothing happened to.
#[test]
fn a_letter_and_an_edited_text_are_both_laid_out_in_place() {
    let field = "<textarea id=x>Will</textarea>";
    let rows = "<p>row</p>".repeat(100);
    let page_with = |shown: &str| Page::new("", field, &format!("<p id=shown>{shown}</p>{rows}"));
    let rects = |page: &Page| {
        let text = page.doc.children(page.node("#shown"))[0];
        page.engine.text_rects(&page.doc, &page.text, text, 0..5)
    };
    let mut page = page_with("Will");
    let (field, shown) = (page.node("#x"), page.node("#shown"));
    let text = page.doc.children(shown)[0];
    assert!(page.doc.set_text_input_value(field, "Willi"));
    assert!(page.doc.set_text(text, "Willi"));
    assert_eq!(during(|| page.layout()).copied, 0);
    page.assert_fresh("", "Willi");
    assert_eq!(rects(&page), rects(&page_with("Willi")));
}

/// In a full `<input>` each letter scrolls it. A frame looks for text without lines once per view,
/// and that view is still the same.
#[test]
fn a_field_that_follows_its_caret_makes_no_frame_look_at_the_page() {
    let mut page = Page::new("", "<input id=x>", &"<p>row</p>".repeat(2_000));
    page.set_value("Will the milliner limit immense illumination?");
    let field = page.node("#x");
    let Page { doc, text, engine } = &mut page;
    let steps_of_frame = |engine: &mut LayoutEngine, text: &mut TextContext| {
        lookup_steps::during(|| {
            engine.ensure_visible_inline_shaped(doc, text);
        })
    };
    assert!(steps_of_frame(engine, text) > 2_000, "the first one looks");
    steps_of_frame(engine, text);
    assert!(engine.reveal_caret(doc, text, field));
    assert_eq!(steps_of_frame(engine, text), 0, "to the caret");
    assert!(engine.rewind_field(field));
    assert_eq!(steps_of_frame(engine, text), 0, "and back");
}

#[test]
fn a_later_layout_of_the_page_keeps_a_text_that_was_edited_in_place() {
    let mut page = Page::textarea("", "Will");
    page.set_value("Will\niii");
    let other = page.node("#ref");
    let name = LocalName::from("style");
    page.doc
        .set_attr(other, name, NamespaceId::None, None, "width:90px");
    page.layout();
    page.assert_fresh("", "Will\niii");
}
