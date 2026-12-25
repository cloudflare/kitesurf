// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Paragraphs of the last layout, kept for a sweep of the same page at another width.

use wave_dom::NodeId;

use super::dirty::Marks;
use super::record::{Chunks, ParagraphRecord, NO_RECORD, RECORD_ANONYMOUS, RECORD_DEAD};
use super::walk::Records;

/// Multiplicative hash for the paragraph's first node.
const NODE_HASH: u64 = 0x9E37_79B9_7F4A_7C15;
/// Old paragraphs to try from the cursor before the table.
const AHEAD: u32 = 8;
/// Pages with at most this many paragraph chunks keep every record for repeat hits.
const FREE_CHUNKS: usize = 4;

/// What a sweep knows of the paragraph it is about to lay out.
pub(super) struct Ask<'a> {
    pub(super) first: NodeId,
    pub(super) block: NodeId,
    pub(super) width: f32,
    pub(super) hash: u64,
    pub(super) generation: u32,
    /// Why the run is not clean, or zero.
    pub(super) reason: u8,
    /// A float reaches into the lines, so only the measured width can be kept.
    pub(super) float: bool,
    pub(super) marks: Option<&'a Marks>,
}

/// The paragraphs of the last layout, with a cursor and a lazy index over their first nodes.
#[derive(Debug, Default)]
pub(super) struct Kept {
    pub(super) records: Records,
    generation: u32,
    cursor: u32,
    index: Vec<u32>,
    mask: usize,
    taken: Vec<u16>,
    consumed: Vec<u64>,
    taken_total: u32,
    done: bool,
    pub(super) asked: u32,
    pub(super) hits: u32,
    pub(super) miss: [u32; 10],
}

/// A block in a split inline finishes inside `try_range` before `visit` applies its wrapper, so
/// replaying its range would leave a parent cycle.
fn drop_split_wrapper_ranges(records: &mut Records) {
    let blocks = &records.blocks;
    records.reuse.saved.entries_mut().retain(|&(id, _)| {
        let Some(block) = blocks.get(id) else {
            return true;
        };
        let Some(parent) = blocks.get(block.parent) else {
            return true;
        };
        parent.flags & RECORD_ANONYMOUS == 0 || parent.node != block.node
    });
}

impl Kept {
    /// Keep the original block links and geometry for clean subtree copies.
    pub(super) fn start(&mut self, mut records: Records, generation: u32) {
        drop_split_wrapper_ranges(&mut records);
        self.consumed.clear();
        if records.paragraphs.chunks_len() > FREE_CHUNKS {
            self.consumed
                .resize((records.paragraphs.len() as usize).div_ceil(64), 0);
        }
        self.taken.clear();
        self.taken.resize(records.paragraphs.chunks_len(), 0);
        self.records = records;
        self.generation = generation;
        self.cursor = 0;
        self.index.clear();
        self.mask = 0;
        self.taken_total = 0;
        self.done = false;
        self.asked = 0;
        self.hits = 0;
        self.miss = [0; 10];
    }

    /// A previous trial may have consumed and freed a paragraph chunk already.
    pub(super) fn available(&self, start: u32, end: u32) -> bool {
        if start == end || self.consumed.is_empty() {
            return true;
        }
        let first = Chunks::<ParagraphRecord>::chunk_index(start);
        let last = Chunks::<ParagraphRecord>::chunk_index(end - 1) + 1;
        (first..last).all(|i| {
            let at = Chunks::<ParagraphRecord>::chunk_start(i) as u32;
            self.records.paragraphs.get(at).is_some()
        })
    }

    /// The old paragraph that the new one at `ask` reproduces, if it is still the same.
    pub(super) fn paragraph(&mut self, ask: &Ask<'_>) -> Option<ParagraphRecord> {
        self.asked += 1;
        let total = self.records.paragraphs.len();
        if self.done {
            self.miss[7] += 1;
            return None;
        }
        if ask.reason != 0 {
            self.miss[ask.reason as usize] += 1;
            self.skip_cursor(total);
            return None;
        }
        if ask.generation != self.generation {
            self.miss[6] += 1;
            self.skip_cursor(total);
            return None;
        }
        let mut failure = 0;
        let mut failed_at = None;
        let mut at = None;
        for step in 0..AHEAD {
            let index = self.cursor.saturating_add(step);
            if index >= total {
                break;
            }
            let Some(old) = self.records.paragraphs.get(index) else {
                continue;
            };
            if old.first != ask.first {
                continue;
            }
            let reason = self.check(old, ask);
            if reason == 0 {
                at = Some(index);
                break;
            }
            if failure == 0 {
                failure = reason;
                failed_at = Some(index);
            }
        }
        let at = match at {
            Some(at) => at,
            None if failure != 0 && self.records.paragraphs.chunks_len() > FREE_CHUNKS => {
                if let Some(index) = failed_at {
                    self.take(index, total);
                }
                self.miss[failure as usize] += 1;
                self.finish_at_end(total);
                return None;
            }
            None => match self.find(ask, total) {
                Some(at) => at,
                None => {
                    self.miss[7] += 1;
                    self.finish_at_end(total);
                    return None;
                }
            },
        };
        let record = self.records.paragraphs.get(at).copied();
        self.cursor = at + 1;
        self.hits += 1;
        self.take(at, total);
        self.finish_at_end(total);
        record
    }

    /// Consume the old paragraph at the cursor for a miss that needs no lookup.
    fn skip_cursor(&mut self, total: u32) {
        if self.cursor < total {
            let at = self.cursor;
            self.cursor = at + 1;
            self.take(at, total);
            self.finish_at_end(total);
        }
    }

    /// Mark one old paragraph as taken and free its chunk once every paragraph in it was taken.
    fn take(&mut self, at: u32, total: u32) {
        if self.records.paragraphs.chunks_len() <= FREE_CHUNKS {
            return;
        }
        let chunk = Chunks::<ParagraphRecord>::chunk_index(at);
        let word = &mut self.consumed[at as usize / 64];
        let bit = 1 << (at % 64);
        if *word & bit != 0 {
            return;
        }
        *word |= bit;
        let Some(count) = self.taken.get_mut(chunk) else {
            return;
        };
        *count += 1;
        self.taken_total += 1;
        let start = Chunks::<ParagraphRecord>::chunk_start(chunk);
        let capacity = Chunks::<ParagraphRecord>::chunk_capacity(chunk);
        let len = capacity.min((total as usize).saturating_sub(start));
        if *count as usize >= len {
            self.records.paragraphs.free_chunk(chunk);
        }
    }

    /// Free the chunks that are left when every old paragraph has been taken or the cursor ends.
    fn finish_at_end(&mut self, total: u32) {
        if self.records.paragraphs.chunks_len() <= FREE_CHUNKS
            || self.done
            || (self.taken_total < total && self.cursor < total)
        {
            return;
        }
        self.done = true;
        for chunk in 0..self.records.paragraphs.chunks_len() {
            self.records.paragraphs.free_chunk(chunk);
        }
        self.index.clear();
    }

    fn check(&self, old: &ParagraphRecord, ask: &Ask<'_>) -> u8 {
        if old.lines == 0 || old.height <= 0.0 {
            return 9;
        }
        let [lo, hi] = old.widths;
        let inside = ask.width >= lo
            && if lo == hi {
                ask.width == lo
            } else {
                ask.width < hi
            };
        if !inside {
            return 4;
        }
        if ask.float && lo != hi {
            return 3;
        }
        let Some(block) = self.records.blocks.get(old.block) else {
            return 6;
        };
        let key = u64::from(block.key[0]) | (u64::from(block.key[1]) << 32);
        if block.node != ask.block || key != ask.hash || !self.live(old.block) {
            return 6;
        }
        if ask
            .marks
            .is_some_and(|marks| marks.bytes.get(old.block as usize) != Some(&0))
        {
            return 5;
        }
        0
    }

    /// A dead range leaves its descendants in the chunks, so walk up to a live root.
    pub(super) fn live(&self, mut at: u32) -> bool {
        if self.records.first_dead.is_none_or(|first| at < first) {
            return true;
        }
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

    /// The old paragraph with the same first node, from a table built on the first out-of-order ask.
    fn find(&mut self, ask: &Ask<'_>, total: u32) -> Option<u32> {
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
            let reason = self
                .records
                .paragraphs
                .get(at)
                .filter(|old| old.first == ask.first)
                .map_or(9, |old| self.check(old, ask));
            if reason == 0 {
                return Some(at);
            }
            if reason != 9 {
                self.take(at, total);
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
        ((key ^ (key >> 32)).wrapping_mul(NODE_HASH) as usize) & mask
    }
}
