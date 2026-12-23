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
/// Old paragraphs to try from the cursor before the table.
const AHEAD: u32 = 8;
/// Paragraphs in a chunk, as `Chunks` builds them.
const PER_CHUNK: usize = 64 * 1024 / std::mem::size_of::<ParagraphRecord>();
/// Marks a paragraph whose old record was already taken.
const TAKEN: u32 = 1 << 31;
/// Pages with at most this many paragraph chunks keep every record for repeat hits.
const FREE_CHUNKS: usize = 4;

/// A 32-bit hash of the block node, its style hash and whether the block is live.
fn block_hash(node: NodeId, hash: u64, live: bool) -> u32 {
    let mut out = 0x811c_9dc5u32;
    for value in [
        node.raw(),
        hash as u32,
        (hash >> 32) as u32,
        u32::from(live),
    ] {
        out = (out ^ value).wrapping_mul(0x0100_0193);
    }
    out
}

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
    records: Records,
    generation: u32,
    cursor: u32,
    index: Vec<u32>,
    mask: usize,
    taken: Vec<u16>,
    taken_total: u32,
    done: bool,
    pub(super) asked: u32,
    pub(super) hits: u32,
    pub(super) miss: [u32; 10],
}

impl Kept {
    /// Take the records of the last layout for the next sweep, keeping only the paragraphs.
    pub(super) fn start(&mut self, mut records: Records, generation: u32) {
        let total = records.paragraphs.len();
        for at in 0..total {
            let Some(old) = records.paragraphs.get(at).copied() else {
                continue;
            };
            let Some(block) = records.blocks.get(old.block) else {
                continue;
            };
            let key = u64::from(block.key[0]) | (u64::from(block.key[1]) << 32);
            let style = key ^ u64::from(block.width.to_bits()).wrapping_mul(KEY_WIDTH);
            let live = live(&records, old.block);
            let hash = block_hash(block.node, style, live);
            if let Some(slot) = records.paragraphs.get_mut(at) {
                slot.y = f32::from_bits(hash);
            }
        }
        records.blocks = Default::default();
        records.atomics.clear();
        records.atomic_ranges.clear();
        records.exclusions.clear();
        records.exclusion_ranges.clear();
        records.positioned.clear();
        records.margins.clear();
        records.captions.clear();
        records.borders.clear();
        records.counter_pieces.clear();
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
        if ask.marks.is_some_and(|marks| !marks.roots.is_empty()) {
            self.miss[5] += 1;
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
        let chunk = at as usize / PER_CHUNK;
        let Some(slot) = self.records.paragraphs.get_mut(at) else {
            return;
        };
        if slot.block & TAKEN != 0 {
            return;
        }
        slot.block |= TAKEN;
        let Some(count) = self.taken.get_mut(chunk) else {
            return;
        };
        *count += 1;
        self.taken_total += 1;
        let len = PER_CHUNK.min((total as usize).saturating_sub(chunk * PER_CHUNK));
        if *count as usize >= len {
            self.records.paragraphs.free_chunk(chunk);
        }
    }

    /// Free the chunks that are left when every old paragraph has been taken or the cursor ends.
    fn finish_at_end(&mut self, total: u32) {
        if self.done || (self.taken_total < total && self.cursor < total) {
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
        let want = block_hash(ask.block, ask.hash, true);
        if old.y.to_bits() != want {
            return 6;
        }
        0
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
            if reason == 4 && self.records.paragraphs.chunks_len() > FREE_CHUNKS {
                return None;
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

/// A dead range leaves its descendants in the chunks, so walk up to a live root.
fn live(records: &Records, mut at: u32) -> bool {
    loop {
        let Some(block) = records.blocks.get(at) else {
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
