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
    pass: u32,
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

/// By box id: the last pass in which something was the case.
/// It counts for as long as the box is clean, like the answers in the measure cache.
#[derive(Clone, Debug, Default)]
pub(super) struct Marks(FxHashMap<BoxId, u32>);

impl Marks {
    pub(super) fn set(&mut self, id: BoxId, pass: u32) {
        self.0.insert(id, pass.max(1));
    }

    pub(super) fn clear(&mut self, id: BoxId) {
        if let Some(pass) = self.0.get_mut(id.index() as usize) {
            *pass = 0;
        }
    }

    pub(super) fn is_set(&self, id: BoxId, valid_from: u32) -> bool {
        self.0
            .get(&id)
            .is_some_and(|&pass| pass != 0 && pass >= valid_from)
    }

    pub(super) fn keep_boxes(
        &mut self,
        new_id: impl Fn(BoxId) -> Option<BoxId>,
        valid_from: impl Fn(BoxId) -> u32,
    ) {
        let old = std::mem::take(&mut self.0);
        self.0 = old
            .into_iter()
            .filter_map(|(id, pass)| {
                let pass = pass.max(1);
                if pass < valid_from(id) {
                    return None;
                }
                Some((new_id(id)?, pass))
            })
            .collect();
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
    pub(super) fn is_empty(&self) -> bool {
        self.by_box.is_empty() && self.lost.0.is_empty()
    }

    pub(super) fn note(
        &mut self,
        id: BoxId,
        question: Question,
        space: ConstraintSpace,
        pass: u32,
        valid_from: u32,
    ) {
        if self.by_box.len() >= MAX_BOXES && !self.by_box.contains_key(&id) {
            self.lose(id, pass);
            return;
        }
        let space = self.spaces.share(space);
        let asked = self.by_box.entry(id).or_default();
        asked.retain(|old| old.pass >= valid_from && !old.is_repeated_by(&question, &space));
        if asked.len() >= MAX_QUESTIONS {
            asked.clear();
            self.lose(id, pass);
            return;
        }
        asked.push(Request {
            question,
            space,
            pass,
        });
    }

    pub(super) fn lose(&mut self, id: BoxId, pass: u32) {
        self.lost.set(id, pass);
    }

    pub(super) fn forget_lost(&mut self, id: BoxId) {
        self.lost.clear(id);
    }

    pub(super) fn has_lost(&self, id: BoxId, valid_from: u32) -> bool {
        self.lost.is_set(id, valid_from)
    }

    pub(super) fn of(&self, id: BoxId, valid_from: u32) -> Vec<Request> {
        let asked = self.by_box.get(&id).into_iter().flatten();
        let asked = asked.filter(|request| request.pass >= valid_from);
        asked.cloned().collect()
    }

    /// Make room for the questions of the next pass. Those of boxes that are not on the page any
    /// more, or have other content by now, would leave none.
    pub(super) fn prune(&mut self, valid_from: impl Fn(BoxId) -> u32) {
        if self.by_box.len() < MAX_BOXES {
            return;
        }
        self.by_box.retain(|&id, asked| {
            asked.retain(|request| request.pass >= valid_from(id));
            !asked.is_empty()
        });
    }

    /// Drop questions that a dirty box has made stale, give back SmallVec slack, and shrink the
    /// map when it holds too much room for its entries.
    pub(super) fn finish_pass(&mut self, valid_from: impl Fn(BoxId) -> u32) {
        self.by_box.retain(|&id, asked| {
            asked.retain(|request| request.pass >= valid_from(id));
            !asked.is_empty()
        });
        for asked in self.by_box.values_mut() {
            if asked.capacity() > 1 && asked.capacity() > asked.len() {
                asked.shrink_to_fit();
            }
        }
        super::shrink_map(&mut self.by_box);
    }

    /// Move the questions of boxes to their new ids. A box without one is laid out again, and so
    /// are those around it.
    pub(super) fn keep_boxes(
        &mut self,
        new_id: impl Fn(BoxId) -> Option<BoxId>,
        valid_from: impl Fn(BoxId) -> u32,
    ) {
        for (id, mut asked) in std::mem::take(&mut self.by_box) {
            asked.retain(|request| request.pass >= valid_from(id));
            let new = new_id(id).filter(|_| !asked.is_empty());
            self.by_box.extend(new.map(|new| (new, asked)));
        }
        self.lost.keep_boxes(&new_id, &valid_from);
    }
}
