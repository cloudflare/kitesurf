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
use crate::sweep::island::OldLayout;
use crate::sweep::record::{
    BlockRecord, ParagraphRecord, PositionedRecord, RECORD_AFTER, RECORD_ANONYMOUS, RECORD_BEFORE,
    RECORD_ISLAND,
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

/// How often the boxes of one kind were laid out.
#[derive(Debug, Default)]
struct Repeats {
    boxes: u32,
    again: u32,
    /// Boxes laid out twice, three times and more often.
    times: [u32; 3],
}

fn boxes_below(boxes: &BoxTree, root: BoxId) -> u32 {
    let (mut count, mut stack) = (0, vec![root]);
    while let Some(id) = stack.pop() {
        count += 1;
        stack.extend(boxes.children(id));
    }
    count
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
        for index in start..self.blocks.len() {
            let block = self.blocks.get(index).map(key);
            let (Some(tally), Some(block)) = (self.tally(), block) else {
                return;
            };
            *tally.dropped.entry(block).or_default() += 1;
        }
    }

    /// Count a copy of the records in a range. The originals are dropped later, but not lost.
    pub(super) fn tally_copy(&mut self, start: Mark, end: Mark) {
        for index in start.block..end.block {
            let block = self.blocks.get(index).map(key);
            let (Some(tally), Some(block)) = (self.tally(), block) else {
                return;
            };
            *tally.dropped.entry(block).or_default() -= 1;
        }
        if let Some(tally) = self.tally() {
            let bytes = (end.block - start.block) as usize * size_of::<BlockRecord>()
                + (end.paragraph - start.paragraph) as usize * size_of::<ParagraphRecord>()
                + (end.atomics - start.atomics) * size_of::<AtomicSpec>()
                + (end.exclusions - start.exclusions) * size_of::<FloatExclusion>()
                + (end.positioned - start.positioned) * size_of::<PositionedRecord>();
            tally.copied_records += end.block - start.block;
            tally.copied_bytes += bytes as u32;
        }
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
        let mut kinds: BTreeMap<String, Repeats> = BTreeMap::new();
        for (&(node, part), &count) in &again {
            let kind = old.box_id(node).and_then(|id| old.boxes.get(id));
            let name = match kind {
                Some(kind) if part == 0 => format!("{:?}", kind.kind),
                _ => "Generated".to_string(),
            };
            let kept = live.get(&(node, part)).copied().unwrap_or(0);
            let count = count.max(0) as u32;
            let entry = kinds.entry(name).or_default();
            entry.boxes += kept;
            entry.again += count;
            if let Some(more) = (count + kept.min(1)).checked_sub(2) {
                entry.times[more.min(2) as usize] += 1;
            }
        }
        let kept: u32 = live.values().sum();
        let again: u32 = kinds.values().map(|kind| kind.again).sum();
        let kinds: BTreeMap<_, _> = kinds
            .iter()
            .map(|(name, kind)| {
                let [two, three, more] = kind.times;
                (name, [kind.boxes, kind.again, two, three, more])
            })
            .collect();
        format!(
            ",\"kept\":{kept},\"again\":{again},\"written\":{},\"hidden\":{hidden},\
             \"copiedRecords\":{},\"copiedBytes\":{},\"kinds\":{kinds:?},\"old\":{:?}",
            kept + again + tally.copied_records,
            tally.copied_records,
            tally.copied_bytes,
            tally.old,
        )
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
