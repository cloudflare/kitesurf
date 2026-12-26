// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Completed flow ranges. A miss uses the normal walk, including for shifted indices.

use smallvec::SmallVec;

use super::{Mark, Records, Sweep, Used};
use crate::context::ConstraintSpace;
use crate::sweep::record::{BlockCold, BlockRecord};
use crate::BoxId;
use wave_dom::NodeId;
use crate::sweep::dirty::Marks;
use crate::sweep::flow::{Ending, Strut, FRAME_BFC, FRAME_MARKER};
use crate::sweep::record::{RecordList, RECORD_FLOATS_IN};

/// Bits of `Inputs::flags`: a bool and an `Option` fit in the padding byte.
const INPUT_QUIRKS: u8 = 1 << 0;
const INPUT_OPEN_END: u8 = 1 << 1;
const INPUT_HAS_HEIGHT: u8 = 1 << 2;
/// A finite f32 never has every bit set, so it marks a missing viewport width.
const NO_VIEWPORT: u32 = u32::MAX;

/// Changes since the records were produced, before layout cleared the damage lists.
#[derive(Clone, Copy)]
pub enum Since<'a> {
    Unknown,
    Unchanged,
    Marked(&'a Marks),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::sweep) struct Inputs {
    pub(in crate::sweep) start: Mark,
    address: usize,
    basis: u32,
    height: u32,
    open: [u32; 3],
    islands: usize,
    depth: u16,
    flags: u8,
}

impl Inputs {
    #[allow(clippy::too_many_arguments)]
    fn new(
        start: Mark,
        address: usize,
        depth: usize,
        basis: f32,
        height: Option<f32>,
        quirks: bool,
        open: ([u32; 3], bool),
        islands: usize,
    ) -> Self {
        let mut flags = 0;
        if quirks {
            flags |= INPUT_QUIRKS;
        }
        if open.1 {
            flags |= INPUT_OPEN_END;
        }
        let height = height.map_or(0, |height| {
            flags |= INPUT_HAS_HEIGHT;
            height.to_bits()
        });
        Self {
            start,
            address,
            basis: basis.to_bits(),
            height,
            open: open.0,
            islands,
            depth: u16::try_from(depth).unwrap_or(u16::MAX),
            flags,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(in crate::sweep) struct Saved {
    pub(in crate::sweep) inputs: Inputs,
    pub(in crate::sweep) end: Mark,
    islands: usize,
    viewport: u32,
}

impl Saved {
    fn viewport(&self) -> Option<u32> {
        (self.viewport != NO_VIEWPORT).then_some(self.viewport)
    }
}

#[derive(Debug, Default)]
pub(in crate::sweep) struct Ranges {
    pub(in crate::sweep) saved: RecordList<Saved>,
    pub(in crate::sweep) hits: RecordList<u32>,
    open: SmallVec<[(Inputs, usize, u32); 4]>,
}

impl Sweep<'_, '_> {
    pub(in crate::sweep) fn try_range(
        &mut self,
        index: usize,
        basis: f32,
        height: Option<f32>,
    ) -> Option<()> {
        let frame = &self.state.frames[index];
        if !frame.has(FRAME_BFC) {
            let parent = &self.state.frames[index - 1];
            if parent.has(FRAME_MARKER) || self.has_floats() {
                return None;
            }
        }
        let style = self.styles.get(frame.style);
        let inputs = Inputs::new(
            self.records.mark(),
            style.address,
            self.depth,
            basis,
            height,
            self.doc.is_quirks_mode(),
            frame.open.bits(),
            self.islands.used,
        );
        let node = frame.node;
        let hides = style.style.hides_baselines();
        let parent = self.state.frames[index - 1].record;
        self.state.frames[index].flags |= crate::sweep::flow::FRAME_SAVING;
        let (block, cold) = self.replay(inputs, node, parent)?;
        let frame = &mut self.state.frames[index];
        frame.first_baseline = cold.first_baseline;
        frame.last_baseline = cold.last_baseline;
        frame.reach = (cold.reach_top, cold.reach_bottom);
        let ending = Ending {
            height: block.height,
            margin_bottom: cold.margin_bottom,
            through: None,
        };
        frame.collapsed_top = Strut::of(cold.margin_top);
        let cleared_through = self.settle_ending(index, ending);
        self.finish(
            index,
            ending,
            hides,
            block.flags & RECORD_FLOATS_IN != 0,
            cleared_through,
        );
        Some(())
    }

    // Unlike a nested item, a flow container derives its entire constraint space
    // from its parent's percentage bases, its style and the document. Grid builds
    // its own space, table replaces the room and flex sizes each child explicitly.
    pub(super) fn flow_layout(
        &mut self,
        id: BoxId,
        node: NodeId,
        style: u32,
        parent: u32,
        used: Used,
        space: &ConstraintSpace,
    ) -> Result<u32, String> {
        let mut start = self.records.mark();
        let record = start.block;
        start.block += 1;
        let inputs = Inputs::new(
            start,
            self.styles.get(style).address,
            self.depth,
            space.pct_inline.unwrap_or_default(),
            space.pct_block,
            space.quirks_mode,
            Strut::default().bits(),
            self.islands.used,
        );
        let result = if self.replay(inputs, node, parent).is_some() {
            Ok(record)
        } else {
            self.container(id, parent, used, space)
        };
        self.save_range(record, result.is_err() || self.work.incomplete);
        result
    }

    fn replay(
        &mut self,
        inputs: Inputs,
        node: NodeId,
        parent: u32,
    ) -> Option<(BlockRecord, BlockCold)> {
        let id = inputs.start.block - 1;
        let reads = self.state.viewport_reads.get();
        let counters = self.records.counter_pieces.len();
        self.records.reuse.open.push((inputs, counters, reads));
        let kept = self.kept.as_ref()?;
        let old = &kept.records;
        let saved = old.reuse.saved.get(id)?;
        let block = *old.blocks.get(id)?;
        let cold = *old.blocks.cold(id)?;
        // A change outside the range can still change a list ordinal or a counter.
        if inputs != saved.inputs
            || !kept.live(id)
            || !kept.available(inputs.start.paragraph, saved.end.paragraph)
            || block.node != node
            || self
                .marks
                .is_some_and(|m| m.bytes.get(id as usize) != Some(&0) || m.counters)
            || saved
                .viewport()
                .is_some_and(|width| width != self.viewport_width().to_bits())
        {
            return None;
        }
        if saved.end.positioned != inputs.start.positioned
            && (self.work.trial
                || block.parent != parent
                || !self.records.same_ancestors(old, parent))
        {
            return None;
        }
        if let Some(root_cold) = self.records.blocks.cold(id) {
            if root_cold.key != cold.key {
                return None;
            }
        }
        if let Some(root) = self.records.blocks.get_mut(id) {
            if root.width.to_bits() != block.width.to_bits() {
                return None;
            }
            root.flags = block.flags;
        } else if parent != block.parent {
            return None;
        }
        self.records.copy_range(old, saved);
        self.islands.used = saved.islands;
        Some((block, cold))
    }

    pub(in crate::sweep) fn save_range(&mut self, id: u32, blocked: bool) {
        let Some((inputs, counters, reads)) = self.records.reuse.open.pop() else {
            return;
        };
        let end = self.records.mark();
        if blocked || self.records.counter_pieces.len() != counters {
            return;
        }
        // A range of one block skips too little to keep; paragraphs replay from the kept records.
        if end.block <= inputs.start.block {
            return;
        }
        let viewport = (reads != self.state.viewport_reads.get())
            .then(|| self.viewport_width().to_bits())
            .unwrap_or(NO_VIEWPORT);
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
    pub(super) fn discard_ranges(&mut self, start: u32) {
        if self.first_dead.is_some_and(|first| first >= start) {
            self.first_dead = None;
        }
        self.reuse.saved.truncate_from(start);
        if self.skipped == 0 {
            return;
        }
        for (_, count) in self.reuse.hits.range(start, self.blocks.len()) {
            self.skipped -= count;
        }
        self.reuse.hits.truncate_from(start);
    }

    /// Compare completed candidates outside the timed walk. Count the outermost
    /// equal-input ranges, including ones we refused because indices shifted.
    pub(in crate::sweep) fn equal_inputs(&self, old: &Self) -> u32 {
        if self.skipped == self.blocks.len() {
            return self.skipped;
        }
        let mut previous = rustc_hash::FxHashMap::default();
        for (id, saved) in old.reuse.saved.range(0, old.blocks.len()) {
            if let Some(block) = old.blocks.get(id) {
                previous.insert(block.node, saved);
            }
        }
        let mut equal = 0;
        let mut next = 0;
        for (id, saved) in self.reuse.saved.range(0, self.blocks.len()) {
            if id < next {
                continue;
            }
            let Some(block) = self.blocks.get(id) else {
                continue;
            };
            let Some(last) = previous.get(&block.node) else {
                continue;
            };
            let inputs = Inputs {
                start: last.inputs.start,
                ..saved.inputs
            };
            if inputs == last.inputs && saved.viewport() == last.viewport() {
                equal += saved.end.block - id;
                next = saved.end.block;
            }
        }
        equal
    }

    // Out-of-range containing blocks are ancestors. Their indices can move when a
    // preceding sibling creates a different number of records at the new width.
    fn same_ancestors(&self, old: &Self, mut id: u32) -> bool {
        while id != crate::sweep::record::NO_RECORD {
            let (Some(a), Some(b)) = (self.blocks.get(id), old.blocks.get(id)) else {
                return false;
            };
            if a.node != b.node || a.parent != b.parent {
                return false;
            }
            id = a.parent;
        }
        true
    }

    fn copy_range(&mut self, old: &Self, saved: &Saved) {
        self.has_floats |= old.has_floats;
        let start = saved.inputs.start;
        let end = saved.end;
        if let Some(first) = old.first_dead.filter(|first| *first < end.block) {
            self.note_dead(first.max(start.block - 1));
        }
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
        // Only an outer containing block must place its positioned children again.
        for mut position in old.positioned[start.positioned..end.positioned]
            .iter()
            .copied()
        {
            if position.block < start.block - 1 {
                position.done = false;
            }
            self.push_positioned(position);
        }
        self.margins
            .copy_range(&old.margins, start.block - 1, end.block);
        self.captions
            .copy_range(&old.captions, start.block - 1, end.block);
        self.borders
            .copy_range(&old.borders, start.block - 1, end.block);
        self.reuse
            .saved
            .copy_range(&old.reuse.saved, start.block, end.block);
        let count = end.block - start.block + 1;
        self.reuse.hits.insert(start.block - 1, count);
        self.skipped += count;
    }
}
