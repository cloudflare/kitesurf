// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Answers to questions that pages repeat with the same function or the same string. They name
//! strings and objects without keeping them alive, so every collection clears them before the ids
//! can go to something else.

use core::ops::Range;

use smallvec::SmallVec;

use super::CompiledHandle;
use crate::value::{ObjectId, StringId, Value};

const TEXTS: usize = 16;
const MATCHES: usize = 64;

/// Spreads ids over `len` places, a power of two. The ids of objects are multiples of their size,
/// so their low bits are often the same.
#[inline]
fn spread(id: u32, len: usize) -> usize {
    (id.wrapping_mul(0x9E37_79B1) >> (32 - len.trailing_zeros())) as usize
}

/// What `exec` found from index zero on: the strings of the result array and where they are.
/// Both are empty if there was no match.
#[derive(Debug)]
pub(crate) struct Found {
    pub(crate) pattern: CompiledHandle,
    pub(crate) input: StringId,
    pub(crate) values: SmallVec<[Value; 4]>,
    pub(crate) spans: SmallVec<[Option<Range<u32>>; 4]>,
}

#[derive(Debug, Default)]
pub(crate) struct Memo {
    texts: [Option<(ObjectId, StringId)>; TEXTS],
    matches: Vec<Option<Found>>,
}

/// A copy of a heap starts without answers.
impl Clone for Memo {
    fn clone(&self) -> Self {
        Self::default()
    }
}

fn place(pattern: CompiledHandle, input: StringId) -> usize {
    spread(input.0.wrapping_add(pattern.slot << 16), MATCHES)
}

impl Memo {
    pub(crate) fn clear(&mut self) {
        self.texts = Default::default();
        self.matches.clear();
    }

    pub(crate) fn text_of(&self, function: ObjectId) -> Option<StringId> {
        let (known, text) = self.texts[spread(function.raw(), TEXTS)]?;
        (known == function).then_some(text)
    }

    pub(crate) fn keep_text(&mut self, function: ObjectId, text: StringId) {
        self.texts[spread(function.raw(), TEXTS)] = Some((function, text));
    }

    /// Takes the answer out. The caller puts it back with `keep_match`.
    #[inline]
    pub(crate) fn take_match(&mut self, pattern: CompiledHandle, input: StringId) -> Option<Found> {
        let slot = self.matches.get_mut(place(pattern, input))?;
        slot.take_if(|found| found.pattern == pattern && found.input == input)
    }

    pub(crate) fn keep_match(&mut self, found: Found) {
        if self.matches.is_empty() {
            self.matches.resize_with(MATCHES, || None);
        }
        let place = place(found.pattern, found.input);
        self.matches[place] = Some(found);
    }
}
