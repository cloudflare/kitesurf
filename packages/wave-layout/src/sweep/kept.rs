// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Paragraphs of the last layout, kept for a sweep of the same page at another width.

use wave_dom::NodeId;

use super::dirty::Marks;
use super::record::{ParagraphRecord, NO_RECORD, RECORD_DEAD};
use super::walk::Records;

/// The width part of a block record key, as `walk.rs` and `nested.rs` build it.
const KEY_WIDTH: u64 = 0x9E37_79B9_7F4A_7C15;
/// Turn the width range test off, for the negative control of the probe.
const CHECK_WIDTHS: bool = true;
/// Old paragraphs to try from the cursor before the index.
const AHEAD: u32 = 4;

/// What a sweep knows of the paragraph it is about to lay out.
pub(super) struct Ask<'a> {
    pub(super) first: NodeId,
    pub(super) block: NodeId,
    pub(super) width: f32,
    pub(super) edges_x: f32,
    pub(super) hash: u64,
    pub(super) generation: u32,
    /// No atomics, positioned boxes, floats beside the lines or generated pieces.
    pub(super) clean: bool,
    pub(super) all: bool,
    pub(super) marks: Option<&'a Marks>,
}

/// The records of the last layout, with a cursor and a lazy index for its paragraphs.
#[derive(Debug, Default)]
pub(super) struct Kept {
    records: Records,
    generation: u32,
    cursor: u32,
    index: Vec<u32>,
    mask: usize,
    pub(super) asked: u32,
    pub(super) hits: u32,
}

impl Kept {
    /// Take the records of the last layout for the next sweep.
    pub(super) fn start(&mut self, records: Records, generation: u32) {
        self.records = records;
        self.generation = generation;
        self.cursor = 0;
        self.index.clear();
        self.mask = 0;
        self.asked = 0;
        self.hits = 0;
    }

    /// The old paragraph that the new one at `ask` reproduces, if it is still the same.
    pub(super) fn paragraph(&mut self, ask: &Ask<'_>) -> Option<ParagraphRecord> {
        self.asked += 1;
        if !ask.clean || ask.generation != self.generation {
            return None;
        }
        let total = self.records.paragraphs.len();
        let mut found = None;
        for step in 0..AHEAD {
            let at = self.cursor.saturating_add(step);
            if at >= total {
                break;
            }
            if self.matches(at, ask) {
                found = Some(at);
                break;
            }
        }
        let at = match found {
            Some(at) => at,
            None => self.find(ask)?,
        };
        self.cursor = at + 1;
        self.hits += 1;
        self.records.paragraphs.get(at).copied()
    }

    fn matches(&self, at: u32, ask: &Ask<'_>) -> bool {
        let Some(old) = self.records.paragraphs.get(at) else {
            return false;
        };
        if old.first != ask.first || old.lines == 0 || old.height <= 0.0 {
            return false;
        }
        if ask.all && old.lines > 1 {
            return false;
        }
        if CHECK_WIDTHS {
            let [lo, hi] = old.widths;
            let inside = ask.width >= lo
                && if lo == hi {
                    ask.width == lo
                } else {
                    ask.width < hi
                };
            if !inside {
                return false;
            }
        }
        if ask.marks.is_some_and(|marks| marks.any(old.block)) {
            return false;
        }
        let Some(block) = self.records.blocks.get(old.block) else {
            return false;
        };
        if block.node != ask.block || !self.live(old.block) {
            return false;
        }
        let key = u64::from(block.key[0]) | (u64::from(block.key[1]) << 32);
        let used = block.width - ask.edges_x;
        let hash = key ^ u64::from(used.to_bits()).wrapping_mul(KEY_WIDTH);
        hash == ask.hash
    }

    /// A dead range leaves its descendants in the chunks, so walk up to a live root.
    fn live(&self, mut at: u32) -> bool {
        loop {
            let Some(block) = self.records.blocks.get(at) else {
                return false;
            };
            if block.flags & RECORD_DEAD != 0 {
                return false;
            }
            if block.parent == NO_RECORD {
                return true;
            }
            at = block.parent;
        }
    }

    /// The old paragraph with the same first node, from an index built on the first miss.
    fn find(&mut self, ask: &Ask<'_>) -> Option<u32> {
        if self.index.is_empty() {
            self.build_index();
        }
        let mask = self.mask;
        let mut slot = Self::home(ask.first, mask);
        loop {
            let entry = self.index[slot];
            if entry == 0 {
                return None;
            }
            let at = entry - 1;
            if self.matches(at, ask) {
                return Some(at);
            }
            slot = (slot + 1) & mask;
        }
    }

    fn build_index(&mut self) {
        let total = self.records.paragraphs.len();
        let slots = (total as usize * 2).next_power_of_two().max(16);
        self.mask = slots - 1;
        self.index.clear();
        self.index.resize(slots, 0);
        for at in 0..total {
            let Some(old) = self.records.paragraphs.get(at) else {
                continue;
            };
            let mut slot = Self::home(old.first, self.mask);
            while self.index[slot] != 0 {
                slot = (slot + 1) & self.mask;
            }
            self.index[slot] = at + 1;
        }
    }

    fn home(first: NodeId, mask: usize) -> usize {
        let key = u64::from(first.raw());
        ((key ^ (key >> 32)).wrapping_mul(KEY_WIDTH) as usize) & mask
    }
}
