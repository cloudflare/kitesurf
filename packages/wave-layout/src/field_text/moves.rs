// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Where a key or a click puts the caret of a text field. Both read the lines that are painted, so
//! a key goes to the letter that the user sees above, below or beside the caret.

use std::ops::Range;

use wave_dom::element::CaretHint;
use wave_text::bidi_segment::{edge_grapheme, word_segments};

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

/// The caret nearest to a click, and the letter under the pointer. They differ on the second half
/// of a letter, where the caret is already at the next one.
#[derive(Default)]
struct Hit {
    caret: Caret,
    letter: usize,
}

impl FieldText {
    /// The caret after a key, for a selection that is an anchor and a caret. Every key that moves,
    /// selects or deletes asks here. The page keys go `page` pixels up or down.
    pub(super) fn moved(&self, (anchor, caret): (usize, Caret), step: Step, page: f32) -> Caret {
        let is_forward = self.is_forward(caret, step.way);
        let end = |range: Range<usize>| if is_forward { range.end } else { range.start };
        let offset = caret.offset;
        match step.unit {
            Unit::Letter if anchor != offset && !step.extends => {
                end(anchor.min(offset)..anchor.max(offset)).into()
            }
            Unit::Letter => self.next_letter(offset, is_forward).into(),
            Unit::Word => self.next_word(offset, is_forward).into(),
            Unit::Paragraph => {
                let next = self.next_letter(offset, is_forward);
                end(self.paragraph_at(next)).into()
            }
            Unit::All => end(self.all()).into(),
            Unit::LineEnd => {
                let line = self.line_of(caret);
                self.caret_on(line, end(self.line_range(line)))
            }
            Unit::Page if !self.is_multiline() => caret,
            Unit::Line | Unit::Page => {
                let page = (step.unit == Unit::Page).then_some(page);
                let line = self.next_line(self.line_of(caret), is_forward, page);
                let goal_x = caret.hint.goal_x;
                let goal_x = goal_x.unwrap_or_else(|| self.caret_rect(caret).x);
                let mut moved = line.map_or_else(
                    || Caret::from(end(self.all())),
                    |line| self.hit(line, goal_x).caret,
                );
                moved.hint.goal_x = Some(goal_x);
                moved
            }
        }
    }

    /// What a click selects: the word or the paragraph under the pointer, or nothing at the caret
    /// that is nearest. Above and below the text, only the distance along the line counts.
    pub(super) fn range_at(&self, point: PhysicalPoint, unit: Unit) -> (Range<usize>, CaretHint) {
        let lines = self.value.all();
        let line = lines.partition_point(|line| line.rect.y + line.rect.height <= point.y);
        let Hit { caret, letter } = self.hit(line.min(lines.len().saturating_sub(1)), point.x);
        match unit {
            Unit::Word => (self.word_at(letter), CaretHint::default()),
            Unit::Paragraph => {
                let Range { start, end } = self.paragraph_at(caret.offset);
                let with_break = (end + 1).min(self.key.text.len());
                (start..with_break, CaretHint::default())
            }
            _ => (caret.offset..caret.offset, caret.hint),
        }
    }

    fn all(&self) -> Range<usize> {
        0..self.key.text.len()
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
        let line = self.value.all().get(self.line_of(caret));
        let runs = line.into_iter().flat_map(|line| self.value.runs(line));
        let mut directions = runs.filter_map(|run| run.is_rtl());
        let is_rtl = match directions.next() {
            Some(first) if directions.all(|next| next == first) => first,
            _ => self.is_rtl,
        };
        is_left == is_rtl
    }

    fn next_letter(&self, offset: usize, is_forward: bool) -> usize {
        let (before, after) = self.key.text.split_at(offset);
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
        let (before, after) = self.key.text.split_at(offset);
        if is_forward {
            let next = word_segments(after).find(is_word);
            next.map_or(self.key.text.len(), |(at, word)| offset + at + word.len())
        } else {
            let last = word_segments(before).rev().find(is_word);
            last.map_or(0, |(at, _)| at)
        }
    }

    fn word_at(&self, letter: usize) -> Range<usize> {
        let paragraph = self.paragraph_at(letter);
        if self.key.is_password {
            return paragraph;
        }
        let words = word_segments(&self.key.text[paragraph.clone()]);
        let mut words = words.map(|(at, word)| {
            let start = paragraph.start + at;
            start..start + word.len()
        });
        let word = words.find(|word| word.end > letter);
        word.unwrap_or(letter..letter)
    }

    /// The text between two line breaks that the user typed.
    /// A line that only wraps does not end a paragraph.
    fn paragraph_at(&self, offset: usize) -> Range<usize> {
        let (before, after) = self.key.text.split_at(offset);
        let start = before.rfind('\n').map_or(0, |at| at + 1);
        let end = after.find('\n').unwrap_or(after.len());
        start..offset + end
    }

    fn line_range(&self, index: usize) -> Range<usize> {
        let (text, lines) = (&self.key.text, self.value.all());
        let start = lines.get(index).map_or(0, |line| self.value.start(line));
        let next = lines.get(index + 1).map(|line| self.value.start(line));
        let end = next.map_or(text.len(), |next| {
            next - usize::from(text[..next].ends_with('\n'))
        });
        start..end
    }

    fn caret_on(&self, index: usize, offset: usize) -> Caret {
        let next = self.value.all().get(index + 1);
        let ends_line = next.is_some_and(|line| self.value.start(line) == offset);
        let hint = CaretHint {
            ends_line,
            goal_x: None,
        };
        Caret { offset, hint }
    }

    /// The line that a key goes to, or none beyond the first and the last one. A page key takes
    /// the last line within `page`, and at least the next.
    fn next_line(&self, from: usize, is_forward: bool, page: Option<f32>) -> Option<usize> {
        let lines = self.value.all();
        let next = if is_forward {
            from + 1
        } else {
            from.checked_sub(1)?
        };
        let Some(page) = page else {
            return (next < lines.len()).then_some(next);
        };
        let top = lines.get(from)?.rect.y;
        if is_forward {
            let seen = lines.partition_point(|line| line.rect.y <= top + page);
            (seen < lines.len()).then(|| next.max(seen - 1))
        } else {
            let first = lines.partition_point(|line| line.rect.y < top - page);
            (first > 0).then(|| next.min(first))
        }
    }

    fn hit(&self, index: usize, x: f32) -> Hit {
        let Some(line) = self.value.all().get(index) else {
            return Hit::default();
        };
        // Where the direction of the text changes, the ends of two runs meet at one place but have
        // different offsets. The one in the clicked run counts.
        let distance = |run: &Run<'_>| (run.x - x).max(x - run.x - run.width).max(0.0);
        let runs = self.value.runs(line);
        let Some(run) = runs.min_by(|a, b| distance(a).total_cmp(&distance(b))) else {
            return Hit::default();
        };
        let carets = run.carets(&self.key.text);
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
        let Range { start, end } = self.line_range(index);
        let letter = if is_after && offset < end {
            offset
        } else {
            offset - edge_grapheme(&self.key.text[start..offset], false).len()
        };
        Hit {
            caret: self.caret_on(index, offset),
            letter,
        }
    }
}
