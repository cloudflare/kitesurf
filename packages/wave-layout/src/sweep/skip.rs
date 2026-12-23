// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Completed flow ranges. A miss uses the normal walk, including for shifted indices.

use super::{Mark, Records, Sweep};
use crate::sweep::dirty::Marks;
use crate::sweep::flow::Ending;
use crate::sweep::record::{RecordList, RECORD_FLOATS_IN};

/// Changes since the records were produced, before layout cleared the damage lists.
#[derive(Clone, Copy)]
pub enum Since<'a> {
    Unknown,
    Unchanged,
    Marked(&'a Marks),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Inputs {
    start: Mark,
    address: usize,
    basis: u32,
    height: Option<u32>,
    quirks: bool,
    islands: usize,
}

#[derive(Clone, Copy, Debug)]
struct Saved {
    inputs: Inputs,
    end: Mark,
    islands: usize,
    viewport: Option<u32>,
}

#[derive(Debug, Default)]
pub(in crate::sweep) struct Ranges {
    saved: RecordList<Saved>,
    open: Vec<(Inputs, usize, u32)>,
}

impl Sweep<'_, '_> {
    pub(in crate::sweep) fn try_range(
        &mut self,
        index: usize,
        basis: f32,
        height: Option<f32>,
    ) -> bool {
        let frame = &self.state.frames[index];
        let style = self.styles.get(frame.style);
        let inputs = Inputs {
            start: self.records.mark(),
            address: style.address,
            basis: basis.to_bits(),
            height: height.map(f32::to_bits),
            quirks: self.doc.is_quirks_mode(),
            islands: self.islands.used,
        };
        let reads = self.state.viewport_reads.get();
        let counters = self.records.counter_pieces.len();
        self.records.reuse.open.push((inputs, counters, reads));
        let id = frame.record;
        let Some(old) = self.kept.as_ref().map(|kept| &kept.records) else {
            return false;
        };
        let Some(saved) = old.reuse.saved.get(id) else {
            return false;
        };
        let Some(block) = old.blocks.get(id) else {
            return false;
        };
        // A change outside the range can still change a list ordinal or a counter.
        if inputs != saved.inputs
            || block.node != frame.node
            || self.marks.is_some_and(|m| {
                m.bytes.get(id as usize) != Some(&0) || m.counters || !m.roots.is_empty()
            })
            || saved
                .viewport
                .is_some_and(|width| width != self.viewport_width().to_bits())
        {
            return false;
        }
        let Some(root) = self.records.blocks.get_mut(id) else {
            return false;
        };
        if root.key != block.key || root.width.to_bits() != block.width.to_bits() {
            return false;
        }
        root.flags = block.flags;
        self.records.copy_range(old, saved);
        self.islands.used = saved.islands;
        let frame = &mut self.state.frames[index];
        frame.first_baseline = block.first_baseline;
        frame.last_baseline = block.last_baseline;
        frame.reach = (block.reach_top, block.reach_bottom);
        let ending = Ending {
            height: block.height,
            margin_bottom: block.margin_bottom,
            through: None,
        };
        self.finish(
            index,
            ending,
            style.style.hides_baselines(),
            block.flags & RECORD_FLOATS_IN != 0,
        );
        true
    }

    pub(in crate::sweep) fn save_range(&mut self, id: u32) {
        let Some((inputs, counters, reads)) = self.records.reuse.open.pop() else {
            return;
        };
        let end = self.records.mark();
        if end.positioned != inputs.start.positioned
            || self.records.counter_pieces.len() != counters
        {
            return;
        }
        let viewport =
            (reads != self.state.viewport_reads.get()).then(|| self.viewport_width().to_bits());
        self.records.reuse.saved.insert(
            id,
            Saved {
                inputs,
                end,
                islands: self.islands.used,
                viewport,
            },
        );
    }
}

impl Records {
    fn copy_range(&mut self, old: &Self, saved: &Saved) {
        let start = saved.inputs.start;
        let end = saved.end;
        self.blocks.append_until(&old.blocks, end.block);
        self.paragraphs.append_until(&old.paragraphs, end.paragraph);
        self.atomics
            .extend_from_slice(&old.atomics[start.atomics..end.atomics]);
        self.atomic_ranges
            .extend_from_slice(&old.atomic_ranges[start.atomic_ranges..end.atomic_ranges]);
        self.exclusions
            .extend_from_slice(&old.exclusions[start.exclusions..end.exclusions]);
        self.exclusion_ranges
            .extend_from_slice(&old.exclusion_ranges[start.exclusion_ranges..end.exclusion_ranges]);
        self.margins
            .copy_range(&old.margins, start.block, end.block);
        self.captions
            .copy_range(&old.captions, start.block, end.block);
        self.borders
            .copy_range(&old.borders, start.block, end.block);
        self.reuse
            .saved
            .copy_range(&old.reuse.saved, start.block, end.block);
        self.skipped += end.block - start.block + 1;
    }
}
