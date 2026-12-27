// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What was asked about a box while those around it were laid out. After an edit of its text, the
//! same questions tell whether anything outside of the box can be different now.

use std::rc::Rc;

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::context::{ConstraintSpace, SharedSpaces};
use crate::fragment::Look;
use crate::BoxId;

/// Boxes whose questions are kept. Each takes about 50 bytes, and a page where containers measure
/// more boxes than this needs the memory for other things.
const MAX_BOXES: usize = 28_672; // As many as a hash table with 32,768 slots takes.
/// A box that gets more questions than this has a container that keeps changing its size, and then
/// an edit in it would have to answer all of them.
const MAX_QUESTIONS: usize = 16;

/// What was read of a box besides the layout on the page. The answer to a question about sizes is
/// in the measure cache under the hash, and a trial layout has its own.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Question {
    Sizes(u64),
    CellSizes(u64), // Of the content of a table cell, whatever width the cell asks for.
    Layout(Box<Look>),
}

#[derive(Clone, Debug)]
pub(crate) struct Request {
    pub(crate) question: Question,
    pub(crate) space: Rc<ConstraintSpace>,
}

impl Request {
    /// Whether the content of the box alone decides the answers to both. Content that changed makes
    /// all older questions void, so they never contradict each other.
    fn is_repeated_by(&self, question: &Question, space: &ConstraintSpace) -> bool {
        match (&self.question, question) {
            (Question::Layout(old), Question::Layout(new)) => {
                old.keeps_lines == new.keeps_lines && *self.space == *space
            }
            (old, new) => old == new,
        }
    }
}

/// Boxes that were marked. A mark lasts while the box is clean, like the answers in the measure
/// cache: a dirty box, and the boxes around it, lose their marks when their validity moves.
#[derive(Clone, Debug, Default)]
pub(super) struct Marks {
    words: Vec<u64>,
}

impl Marks {
    pub(super) fn set(&mut self, id: BoxId) {
        let index = id.index() as usize;
        let word = index / 64;
        if self.words.len() <= word {
            self.words.resize(word + 1, 0);
        }
        self.words[word] |= 1u64 << (index % 64);
    }

    pub(super) fn clear(&mut self, id: BoxId) {
        let index = id.index() as usize;
        if let Some(word) = self.words.get_mut(index / 64) {
            *word &= !(1u64 << (index % 64));
        }
    }

    pub(super) fn is_set(&self, id: BoxId) -> bool {
        let index = id.index() as usize;
        self.words
            .get(index / 64)
            .is_some_and(|word| word & (1u64 << (index % 64)) != 0)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.words.iter().all(|&word| word == 0)
    }

    pub(super) fn keep_boxes(&mut self, new_id: impl Fn(BoxId) -> Option<BoxId>) {
        let mut kept = Marks::default();
        for (at, &word) in self.words.iter().enumerate() {
            let mut bits = word;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let index = at * 64 + bit;
                let Some(id) = u32::try_from(index).ok().and_then(BoxId::from_index) else {
                    continue;
                };
                if let Some(id) = new_id(id) {
                    kept.set(id);
                }
            }
        }
        *self = kept;
    }
}

/// Questions count from the pass that asked them, like the answers in the measure cache. They hold
/// until something in the box is dirty, because then all boxes around it ask again.
#[derive(Clone, Debug, Default)]
pub(super) struct Requests {
    by_box: FxHashMap<BoxId, SmallVec<[Request; 1]>>,
    lost: Marks, // Boxes with a question that is not here.
    spaces: SharedSpaces,
}

impl Requests {
    pub(super) fn len(&self) -> usize {
        self.by_box.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.by_box.is_empty() && self.lost.is_empty()
    }

    pub(super) fn note(&mut self, id: BoxId, question: Question, space: &ConstraintSpace) {
        if self.by_box.len() >= MAX_BOXES && !self.by_box.contains_key(&id) {
            self.lose(id);
            return;
        }
        let space = self.spaces.share_without_place(space);
        let asked = self.by_box.entry(id).or_default();
        asked.retain(|old| !old.is_repeated_by(&question, &space));
        if asked.len() >= MAX_QUESTIONS {
            asked.clear();
            self.lose(id);
            return;
        }
        asked.push(Request { question, space });
    }

    pub(super) fn lose(&mut self, id: BoxId) {
        self.lost.set(id);
    }

    pub(super) fn forget_lost(&mut self, id: BoxId) {
        self.lost.clear(id);
    }

    pub(super) fn has_lost(&self, id: BoxId) -> bool {
        self.lost.is_set(id)
    }

    pub(super) fn of(&self, id: BoxId) -> Vec<Request> {
        let asked = self.by_box.get(&id).into_iter().flatten();
        asked.cloned().collect()
    }

    /// Drop the questions of a box whose validity has moved.
    pub(super) fn drop_box(&mut self, id: BoxId) {
        self.by_box.remove(&id);
    }

    /// Give back SmallVec slack and shrink the map when it holds too much room for its entries.
    pub(super) fn finish_pass(&mut self) {
        for asked in self.by_box.values_mut() {
            if asked.capacity() > 1 && asked.capacity() > asked.len() {
                asked.shrink_to_fit();
            }
        }
        super::shrink_map(&mut self.by_box);
    }

    /// Move the questions of boxes to their new ids. A box without one is laid out again, and so
    /// are those around it.
    pub(super) fn keep_boxes(&mut self, new_id: impl Fn(BoxId) -> Option<BoxId>) {
        let old = std::mem::take(&mut self.by_box);
        self.by_box = old
            .into_iter()
            .filter_map(|(id, asked)| Some((new_id(id)?, asked)))
            .filter(|(_, asked)| !asked.is_empty())
            .collect();
        self.lost.keep_boxes(&new_id);
    }
}

#[cfg(test)]
mod tests {
    use std::mem::size_of;

    use super::*;

    fn box_id(index: u32) -> BoxId {
        BoxId::from_index(index).expect("box id")
    }

    #[test]
    fn marks_are_bits_and_follow_their_boxes() {
        let mut marks = Marks::default();
        assert!(marks.is_empty());
        marks.set(box_id(1));
        marks.set(box_id(70));
        assert!(marks.is_set(box_id(1)));
        assert!(marks.is_set(box_id(70)));
        assert!(!marks.is_set(box_id(2)));
        marks.clear(box_id(1));
        assert!(!marks.is_set(box_id(1)));
        assert!(marks.is_set(box_id(70)));
        marks.keep_boxes(|id| match id.index() {
            70 => Some(box_id(3)),
            _ => None,
        });
        assert!(!marks.is_set(box_id(70)));
        assert!(marks.is_set(box_id(3)));
        assert!(!marks.is_set(box_id(1)));
    }

    #[test]
    fn a_request_keeps_only_what_it_asks() {
        assert!(size_of::<Request>() <= 24);
    }
}
