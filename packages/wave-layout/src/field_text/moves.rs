// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Where a key or a click puts the caret of a text field. Both read the lines that are painted, so
//! a key goes to the letter that the user sees above, below or beside the caret.

use std::ops::Range;

use wave_dom::element::CaretHint;
use wave_text::bidi_segment::{edge_grapheme, word_segments};

use super::paragraphs::Place;
use super::FieldText;
use crate::geometry::PhysicalPoint;
use crate::query::Run;
use crate::round_grid::LAYOUT_UNIT;

/// A caret in the text that shows, by its byte offset.
/// A plain offset has no hint, and is at the start of a line rather than behind the one before.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Caret {
    pub offset: usize,
    pub hint: CaretHint,
}

impl From<usize> for Caret {
    fn from(offset: usize) -> Self {
        let hint = CaretHint::default();
        Self { offset, hint }
    }
}

/// How far a key moves the caret, or how much a click selects.
/// The names are those of `Selection.modify`, which has no pages.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Unit {
    Letter,
    Word,
    LineEnd,
    Line,
    Page,
    Paragraph,
    All,
}

impl Unit {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "character" => Self::Letter,
            "word" => Self::Word,
            "lineboundary" => Self::LineEnd,
            "line" => Self::Line,
            "page" => Self::Page,
            "paragraph" => Self::Paragraph,
            "documentboundary" => Self::All,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Way {
    Back,
    Forward,
    Left,
    Right,
}

impl Way {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "backward" => Self::Back,
            "forward" => Self::Forward,
            "left" => Self::Left,
            "right" => Self::Right,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Step {
    pub unit: Unit,
    pub way: Way,
    pub extends: bool,
}

impl FieldText {
    /// The caret after a key, for a selection that is an anchor and a caret. Every key that moves,
    /// selects or deletes asks here. The page keys go `page` pixels up or down, or nowhere.
    pub(super) fn moved(
        &self,
        (anchor, caret): (usize, Caret),
        step: Step,
        page: Option<f32>,
    ) -> Caret {
        let is_forward = self.is_forward(caret, step.way);
        let end = |range: Range<usize>| if is_forward { range.end } else { range.start };
        let offset = caret.offset;
        match step.unit {
            Unit::Letter if anchor != offset && !step.extends => {
                end(anchor.min(offset)..anchor.max(offset)).into()
            }
            Unit::Letter => self.next_letter(offset, is_forward).into(),
            Unit::Word => self.next_word(offset, is_forward).into(),
            Unit::Paragraph => end(self.value.range_at(offset)).into(),
            Unit::All => end(self.all()).into(),
            Unit::LineEnd => {
                let line = self.place_of(caret);
                self.caret_on(line, end(self.value.bytes_on(line)))
            }
            Unit::Page if page.is_none() => caret,
            Unit::Line | Unit::Page => {
                let page = page.filter(|_| step.unit == Unit::Page);
                let line = self.next_line(self.place_of(caret), is_forward, page);
                let goal_x = caret.hint.goal_x;
                let goal_x = goal_x.unwrap_or_else(|| self.caret_rect(caret).x);
                let mut moved = line.map_or_else(
                    || Caret::from(end(self.all())),
                    |line| self.nearest_caret(line, goal_x),
                );
                moved.hint.goal_x = Some(goal_x);
                moved
            }
        }
    }

    /// What a click selects: the word or the paragraph at the nearest caret, or nothing there.
    /// Above and below the text, only the distance along the line counts.
    pub(super) fn range_at(&self, point: PhysicalPoint, unit: Unit) -> (Range<usize>, CaretHint) {
        let caret = self.nearest_caret(self.value.place_at(point.y), point.x);
        match unit {
            Unit::Word => (self.word_at(caret.offset), CaretHint::default()),
            Unit::Paragraph => {
                let Range { start, end } = self.value.range_at(caret.offset);
                let with_break = (end + 1).min(self.value.text().len());
                (start..with_break, CaretHint::default())
            }
            _ => (caret.offset..caret.offset, caret.hint),
        }
    }

    pub(super) fn place_of(&self, caret: Caret) -> Place {
        self.value.place_of(caret.offset, caret.hint.ends_line)
    }

    fn all(&self) -> Range<usize> {
        0..self.value.text().len()
    }

    /// Left and right follow the letters on the line. In a line with both directions that of the
    /// field counts, or a key could go back and forth between two runs.
    fn is_forward(&self, caret: Caret, way: Way) -> bool {
        let is_left = match way {
            Way::Back => return false,
            Way::Forward => return true,
            Way::Left => true,
            Way::Right => false,
        };
        let line = self.line_of(caret);
        let runs = line.iter().flat_map(|line| line.runs());
        let mut directions = runs.filter_map(|run| run.is_rtl());
        let is_rtl = match directions.next() {
            Some(first) if directions.all(|next| next == first) => first,
            _ => self.is_rtl,
        };
        is_left == is_rtl
    }

    fn next_letter(&self, offset: usize, is_forward: bool) -> usize {
        let (before, after) = self.value.text().split_at(offset);
        if is_forward {
            offset + edge_grapheme(after, true).len()
        } else {
            offset - edge_grapheme(before, false).len()
        }
    }

    /// The end of the next word or the start of the last one. The marks of a password have no
    /// letters, so it counts as one word and does not tell where its spaces are.
    fn next_word(&self, offset: usize, is_forward: bool) -> usize {
        let is_word = |(_, word): &(usize, &str)| {
            let mut letters = word.chars();
            letters.any(|letter| letter.is_alphanumeric() || letter == '_')
        };
        let text = self.value.text();
        let (before, after) = text.split_at(offset);
        if is_forward {
            let next = word_segments(after).find(is_word);
            next.map_or(text.len(), |(at, word)| offset + at + word.len())
        } else {
            let last = word_segments(before).rev().find(is_word);
            last.map_or(0, |(at, _)| at)
        }
    }

    /// The word that starts or goes on at `offset`, where a line break is one too. At the end of
    /// the text it is the last word.
    fn word_at(&self, offset: usize) -> Range<usize> {
        let paragraph = self.value.range_at(offset);
        let length = self.value.text().len();
        if self.look.is_password {
            return paragraph;
        }
        if offset == paragraph.end && offset < length {
            return offset..offset + 1;
        }
        let words = word_segments(&self.value.text()[paragraph.clone()]);
        let mut words = words.map(|(at, word)| {
            let start = paragraph.start + at;
            start..start + word.len()
        });
        let word = words.find(|word| word.end > offset || word.end == length);
        word.unwrap_or(offset..offset)
    }

    fn caret_on(&self, line: Place, offset: usize) -> Caret {
        let ends_line = self.value.wraps(line) && self.value.bytes_on(line).end == offset;
        let hint = CaretHint {
            ends_line,
            goal_x: None,
        };
        Caret { offset, hint }
    }

    /// The line that a key goes to, or none beyond the first and the last one. A page key takes
    /// the last line within `page`, and at least the next.
    fn next_line(&self, from: Place, is_forward: bool, page: Option<f32>) -> Option<Place> {
        let step = |line: Place| {
            if is_forward {
                self.value.after(line)
            } else {
                self.value.before(line)
            }
        };
        let next = step(from)?;
        let Some(page) = page else {
            return Some(next);
        };
        let top = |line: Place| self.value.line(line).map(|line| line.top);
        if is_forward {
            let last = self.value.place_at(top(from)? + page);
            self.value.after(last).map(|_| last.max(next))
        } else {
            let goal = top(from)? - page;
            let first = self.value.place_at(goal);
            let first = if top(first)? < goal {
                self.value.after(first)?
            } else {
                first
            };
            (goal > 0.0).then(|| first.min(next))
        }
    }

    fn nearest_caret(&self, place: Place, x: f32) -> Caret {
        let Some(line) = self.value.line(place) else {
            return self.value.bytes_on(place).start.into();
        };
        // Where the direction of the text changes, the ends of two runs meet at one place but have
        // different offsets. The one in the clicked run counts.
        let distance = |run: &Run<'_>| (run.x - x).max(x - run.x - run.width).max(0.0);
        let run = line
            .runs()
            .min_by(|a, b| distance(a).total_cmp(&distance(b)));
        let Some(run) = run else {
            return line.base.into();
        };
        let carets = run.carets(line.text);
        let distance = |at: f32| (run.x + at - x).abs();
        let nearest = carets.iter().map(|&(_, at)| at);
        let nearest = nearest.min_by(|&a, &b| distance(a).total_cmp(&distance(b)));
        let nearest = nearest.unwrap_or(0.0);
        let is_after = (x >= run.x + nearest) != (run.is_rtl() == Some(true));
        // The spaces at which a line wraps have no width. A click beside them goes behind them all,
        // and one on the letter before goes in front.
        let mut here = carets
            .iter()
            .filter(|&&(_, at)| (at - nearest).abs() < LAYOUT_UNIT.0);
        let here = if is_after {
            here.next_back()
        } else {
            here.next()
        };
        let offset = here.map_or(run.source.start, |&(offset, _)| offset);
        self.caret_on(place, line.base + offset)
    }
}
