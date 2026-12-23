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
/// Old paragraphs to try from the cursor.
const AHEAD: u32 = 8;
/// Miss reasons, in the order of `MISS_NAMES`.
pub(super) const MISS_NAMES: [&str; 10] = [
    "atomics",
    "pieces",
    "positioned",
    "float",
    "width",
    "dirty",
    "hash",
    "notFound",
    "dead",
    "other",
];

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

/// The paragraphs of the last layout, with a cursor over them.
#[derive(Debug, Default)]
pub(super) struct Kept {
    records: Records,
    generation: u32,
    cursor: u32,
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
        self.records = records;
        self.generation = generation;
        self.cursor = 0;
        self.asked = 0;
        self.hits = 0;
        self.miss = [0; 10];
    }

    /// The old paragraph that the new one at `ask` reproduces, if it is still the same.
    pub(super) fn paragraph(&mut self, ask: &Ask<'_>) -> Option<ParagraphRecord> {
        self.asked += 1;
        if ask.reason != 0 {
            self.miss[ask.reason as usize] += 1;
            return None;
        }
        if ask.generation != self.generation {
            self.miss[6] += 1;
            return None;
        }
        let total = self.records.paragraphs.len();
        let mut failure = 0;
        let mut record = None;
        for step in 0..AHEAD {
            let at = self.cursor.saturating_add(step);
            if at >= total {
                break;
            }
            let Some(old) = self.records.paragraphs.get(at) else {
                continue;
            };
            if old.first != ask.first {
                continue;
            }
            let reason = self.check(old, ask);
            if reason == 0 {
                self.cursor = at + 1;
                self.hits += 1;
                record = Some(*old);
                break;
            }
            if failure == 0 {
                failure = reason;
            }
        }
        if record.is_none() {
            let from = self.cursor.saturating_add(AHEAD);
            for at in from..total {
                let Some(old) = self.records.paragraphs.get(at) else {
                    continue;
                };
                if old.first != ask.first {
                    continue;
                }
                if self.check(old, ask) == 0 {
                    self.cursor = at + 1;
                    self.hits += 1;
                    record = Some(*old);
                    break;
                }
            }
        }
        if record.is_none() {
            self.miss[if failure == 0 { 7 } else { failure as usize }] += 1;
        }
        self.records.paragraphs.release_before(self.cursor);
        record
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
        if ask.marks.is_some_and(|marks| marks.any(old.block)) {
            return 5;
        }
        let want = block_hash(ask.block, ask.hash, true);
        if old.y.to_bits() != want {
            return 6;
        }
        0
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
