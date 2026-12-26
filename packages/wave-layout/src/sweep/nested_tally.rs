// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Counts of the work of one sweep that a perfect one would not do. Only a counted run of the
//! bench keeps them, so a timed run pays one branch for each.

use std::collections::BTreeMap;
use std::mem::size_of;

use rustc_hash::FxHashMap;
use wave_dom::NodeId;

use super::Mark;
use crate::box_tree::BoxTree;
use crate::context::FloatExclusion;
use crate::fc::inline::AtomicSpec;
use crate::sweep::island::{preorder, OldLayout};
use crate::sweep::record::{
    BlockCold, BlockRecord, ParagraphRecord, PositionedRecord, RECORD_AFTER, RECORD_ANONYMOUS,
    RECORD_BEFORE, RECORD_ISLAND,
};
use crate::sweep::walk::{Records, Sweep};
use crate::BoxId;

/// Becomes `cfg!(feature = "...")` when the probes get a feature. Nothing else has to change.
const COUNTED: bool = true;

/// A box is a node and which of its generated or anonymous boxes the record is for.
type Key = (NodeId, u32);

fn key(block: &BlockRecord) -> Key {
    let part = RECORD_ANONYMOUS | RECORD_BEFORE | RECORD_AFTER;
    (block.node, block.flags & part)
}

#[derive(Debug, Default)]
pub(in crate::sweep) struct Tally {
    /// Records of a box that were thrown away. Below zero while a copy waits for its rollback.
    dropped: FxHashMap<Key, i32>,
    copied_records: u32,
    copied_bytes: u32,
    /// Calls into the old engine and the boxes they were for, by caller and reason.
    old: BTreeMap<String, [u32; 2]>,
}

fn push_u64(out: &mut String, mut value: u64) {
    if value == 0 {
        out.push('0');
        return;
    }
    let mut buf = [0u8; 20];
    let mut at = buf.len();
    while value > 0 {
        at -= 1;
        buf[at] = b'0' + (value % 10) as u8;
        value /= 10;
    }
    out.push_str(std::str::from_utf8(&buf[at..]).unwrap_or(""));
}

fn push_field(out: &mut String, name: &str, value: u64) {
    out.push_str(name);
    push_u64(out, value);
}

fn push_numbers(out: &mut String, values: &[u32]) {
    out.push('[');
    for (index, value) in values.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        push_u64(out, u64::from(*value));
    }
    out.push(']');
}

fn boxes_below(boxes: &BoxTree, root: BoxId) -> u32 {
    preorder(boxes, root).count() as u32
}

impl Records {
    pub(in crate::sweep) fn count_work(&mut self) {
        self.tally = COUNTED.then(Box::default);
    }

    fn tally(&mut self) -> Option<&mut Tally> {
        self.tally.as_deref_mut().filter(|_| COUNTED)
    }

    /// Count the records from `start` on, which the caller is about to drop.
    pub(super) fn tally_drop(&mut self, start: u32) {
        let Some(tally) = self.tally.as_deref_mut().filter(|_| COUNTED) else {
            return;
        };
        for index in start..self.blocks.len() {
            if let Some(block) = self.blocks.get(index) {
                *tally.dropped.entry(key(block)).or_default() += 1;
            }
        }
    }

    /// Count a copy of the records in a range. The originals are dropped later, but not lost.
    pub(super) fn tally_copy(&mut self, start: Mark, end: Mark) {
        let Some(tally) = self.tally.as_deref_mut().filter(|_| COUNTED) else {
            return;
        };
        for index in start.block..end.block {
            if let Some(block) = self.blocks.get(index) {
                *tally.dropped.entry(key(block)).or_default() -= 1;
            }
        }
        let block_bytes = size_of::<BlockRecord>() + size_of::<BlockCold>();
        let bytes = (end.block - start.block) as usize * block_bytes
            + (end.paragraph - start.paragraph) as usize * size_of::<ParagraphRecord>()
            + (end.atomics - start.atomics) * size_of::<AtomicSpec>()
            + (end.exclusions - start.exclusions) * size_of::<FloatExclusion>()
            + (end.positioned - start.positioned) * size_of::<PositionedRecord>();
        tally.copied_records += end.block - start.block;
        tally.copied_bytes += bytes as u32;
    }

    /// The counts of a finished sweep as JSON fields, or nothing if it did not count.
    pub(in crate::sweep) fn tally_json(&self, old: OldLayout<'_>) -> String {
        let Some(tally) = &self.tally else {
            return String::new();
        };
        let mut again = tally.dropped.clone();
        let mut live: FxHashMap<Key, u32> = FxHashMap::default();
        for block in self.blocks.iter() {
            *again.entry(key(block)).or_default() += 1;
        }
        let mut hidden = 0;
        for (_, block) in self.blocks.live() {
            *again.entry(key(block)).or_default() -= 1;
            *live.entry(key(block)).or_default() += 1;
            if block.flags & RECORD_ISLAND != 0 {
                let root = old.box_id(block.node);
                // The live box itself has the record.
                hidden += root.map_or(0, |id| boxes_below(old.boxes, id) - 1);
            }
        }
        let mut kinds: Vec<(String, [u32; 5])> = Vec::new();
        for (&(node, part), &count) in &again {
            let kind = old.box_id(node).and_then(|id| old.boxes.get(id));
            let name = match kind {
                Some(kind) if part == 0 => format!("{:?}", kind.kind),
                _ => "Generated".to_string(),
            };
            let kept = live.get(&(node, part)).copied().unwrap_or(0);
            let count = count.max(0) as u32;
            let index = match kinds.iter().position(|(known, _)| known == &name) {
                Some(index) => index,
                None => {
                    kinds.push((name, [0; 5]));
                    kinds.len() - 1
                }
            };
            let entry = &mut kinds[index].1;
            entry[0] += kept;
            entry[1] += count;
            if let Some(more) = (count + kept.min(1)).checked_sub(2) {
                entry[2 + more.min(2) as usize] += 1;
            }
        }
        for i in 1..kinds.len() {
            let mut j = i;
            while j > 0 && kinds[j - 1].0 > kinds[j].0 {
                kinds.swap(j - 1, j);
                j -= 1;
            }
        }
        let kept: u32 = live.values().sum();
        let again: u32 = kinds.iter().map(|(_, kind)| kind[1]).sum();
        let mut out = String::new();
        push_field(&mut out, ",\"kept\":", u64::from(kept));
        push_field(&mut out, ",\"again\":", u64::from(again));
        push_field(
            &mut out,
            ",\"written\":",
            u64::from(kept + again + tally.copied_records),
        );
        push_field(&mut out, ",\"hidden\":", u64::from(hidden));
        push_field(
            &mut out,
            ",\"copiedRecords\":",
            u64::from(tally.copied_records),
        );
        push_field(&mut out, ",\"copiedBytes\":", u64::from(tally.copied_bytes));
        out.push_str(",\"kinds\":{");
        for (i, (name, values)) in kinds.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push('"');
            out.push_str(name);
            out.push_str("\":");
            push_numbers(&mut out, values);
        }
        out.push_str("},\"old\":{");
        for (i, (name, values)) in tally.old.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push('"');
            out.push_str(name);
            out.push_str("\":");
            push_numbers(&mut out, values);
        }
        out.push('}');
        out
    }
}

impl Sweep<'_, '_> {
    /// Count a question to the old engine about the box `id` and everything in it.
    pub(in crate::sweep) fn tally_old(
        &mut self,
        caller: &str,
        id: BoxId,
        reason: impl FnOnce() -> String,
    ) {
        let boxes = self.islands.layout.boxes;
        if let Some(tally) = self.records.tally() {
            let entry = tally.old.entry(format!("{caller}/{}", reason()));
            let [calls, below] = entry.or_default();
            *calls += 1;
            *below += boxes_below(boxes, id);
        }
    }
}
