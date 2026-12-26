// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Complete a formatting context without moving the outer walk's cursor.

#[path = "nested_atomic.rs"]
mod atomic;
#[path = "nested_flex.rs"]
mod flex;
#[path = "nested_grid.rs"]
pub(in crate::sweep) mod grid;
#[path = "nested_live.rs"]
mod live;
#[path = "nested_tally.rs"]
pub(in crate::sweep) mod tally;
#[path = "nested_stats.rs"]
mod stats;
#[path = "skip.rs"]
pub(in crate::sweep) mod skip;
#[path = "nested_table.rs"]
mod table;

use rustc_hash::FxHashMap;
use wave_dom::NodeId;

use self::live::probe;
pub(in crate::sweep) use self::live::{children, Child};
pub(in crate::sweep) use self::stats::Stats;
use crate::sweep::update::FlowParent;
use super::{PositionedRecord, Records, Sweep, Top, NO_BASELINE, NO_RECORD};
use crate::sweep::lines::{copy_ranges, AtomicRange, ExclusionRange};
use crate::fc::inline::AtomicSpec;
use crate::context::FloatExclusion;
use crate::sweep::replaced;
use crate::box_tree::{BoxKind, BoxTree};
use crate::context::ConstraintSpace;
use crate::fragment::{FragmentTree, LayoutCache};
use crate::geometry::{Direction, LogicalSize, PhysicalEdges, PhysicalRect, WritingMode};
use crate::style_extract::{BoxStyle, DisplayMode, GridTrackList, LengthPct, TrackSize};
use crate::sweep::flex::{ItemSize, Scratch};
use crate::sweep::flow::{resolve, resolve_in, Ending, Used, FRAME_PLACED};
use crate::sweep::island::{apply_order, stable_order, Island, Reason};
use crate::sweep::record::{
    BlockCold, BlockRecord, ParagraphOverflow, ParagraphRecord, RecordList, RECORD_ANONYMOUS,
    RECORD_DEAD,
};
use crate::sweep::styles::{inline_key, is_special, nested_key, STYLE_CLEARS};
use crate::BoxId;

/// Read or write at an index without a panic path in hot loops.
pub(in crate::sweep) fn copy_at<T: Copy>(slice: &[T], index: usize, default: T) -> T {
    slice.get(index).copied().unwrap_or(default)
}

pub(in crate::sweep) fn set_at<T>(slice: &mut [T], index: usize, value: T) {
    if let Some(slot) = slice.get_mut(index) {
        *slot = value;
    }
}

/// The size, baselines and style hash of a replaced element.
struct Replaced {
    size: crate::geometry::PhysicalSize,
    first: Option<f32>,
    last: Option<f32>,
    hash: u64,
}

impl Replaced {
    fn key(&self) -> [u32; 2] {
        let key =
            self.hash ^ u64::from(self.size.width.to_bits()).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        [key as u32, (key >> 32) as u32]
    }

    fn record(
        &self,
        node: NodeId,
        parent: u32,
        x: f32,
        end: u32,
        used: Used,
    ) -> (BlockRecord, BlockCold) {
        let hot = BlockRecord {
            node,
            parent,
            end,
            flags: 0,
            x,
            y: 0.0,
            width: self.size.width,
            height: self.size.height,
        };
        let cold = BlockCold {
            first_baseline: self.first.unwrap_or(NO_BASELINE),
            last_baseline: self.last.unwrap_or(NO_BASELINE),
            margin_top: used.margin_top,
            margin_bottom: used.margin_bottom,
            reach_top: 0.0,
            reach_bottom: self.size.height,
            key: self.key(),
        };
        (hot, cold)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::sweep) struct Mark {
    pub(in crate::sweep) block: u32,
    pub(in crate::sweep) paragraph: u32,
    pub(in crate::sweep) paragraph_overflows: usize,
    pub(in crate::sweep) atomics: usize,
    pub(in crate::sweep) atomic_ranges: usize,
    pub(in crate::sweep) exclusions: usize,
    pub(in crate::sweep) exclusion_ranges: usize,
    pub(in crate::sweep) positioned: usize,
}

/// Link a positioned record to the next one waiting for the same block.
fn link_positioned(waiting: &mut FxHashMap<u32, u32>, position: &mut PositionedRecord, index: u32) {
    position.next = if position.done {
        NO_RECORD
    } else {
        waiting.insert(position.block, index).unwrap_or(NO_RECORD)
    };
}

impl Records {
    pub(in crate::sweep) fn push_positioned(&mut self, mut position: PositionedRecord) {
        let index = self.positioned.len() as u32;
        link_positioned(&mut self.positioned_waiting, &mut position, index);
        self.positioned.push(position);
    }

    pub(in crate::sweep) fn take_positioned(&mut self, block: u32) -> u32 {
        self.positioned_waiting.remove(&block).unwrap_or(NO_RECORD)
    }

    pub(in crate::sweep) fn waiting_positioned(&self, block: u32) -> bool {
        self.positioned_waiting.contains_key(&block)
    }

    pub(in crate::sweep) fn recount_positioned(&mut self) {
        self.positioned_waiting.clear();
        let Records {
            positioned,
            positioned_waiting,
            ..
        } = self;
        for (index, position) in positioned.iter_mut().enumerate() {
            link_positioned(positioned_waiting, position, index as u32);
        }
    }

    pub(in crate::sweep) fn mark(&self) -> Mark {
        Mark {
            block: self.blocks.len(),
            paragraph: self.paragraphs.len(),
            paragraph_overflows: self.paragraph_overflows.len(),
            atomics: self.atomics.len(),
            atomic_ranges: self.atomic_ranges.len(),
            exclusions: self.exclusions.len(),
            exclusion_ranges: self.exclusion_ranges.len(),
            positioned: self.positioned.len(),
        }
    }

    pub(in crate::sweep) fn note_leaf_space(
        &mut self,
        record: u32,
        id: BoxId,
        space: &ConstraintSpace,
    ) {
        self.leaf_spaces.intern(record, id, space);
    }

    /// Store a space that the pool already holds, as for a kept leaf that is laid out again.
    pub(in crate::sweep) fn note_leaf_space_id(
        &mut self,
        record: u32,
        id: BoxId,
        handle: super::LeafSpaceId,
    ) {
        self.leaf_spaces.intern_id(record, id, handle);
    }

    pub(in crate::sweep) fn rollback(&mut self, mark: Mark) {
        if self.blocks.len() == mark.block
            && self.paragraphs.len() == mark.paragraph
            && self.paragraph_overflows.len() == mark.paragraph_overflows
            && self.atomics.len() == mark.atomics
            && self.atomic_ranges.len() == mark.atomic_ranges
            && self.exclusions.len() == mark.exclusions
            && self.exclusion_ranges.len() == mark.exclusion_ranges
            && self.positioned.len() == mark.positioned
        {
            return;
        }
        self.leaf_spaces.truncate_before(mark.block);
        self.discard_ranges(mark.block);
        if self.tally.is_some() {
            self.rollback_tally(mark.block);
        }
        if self.blocks.len() != mark.block {
            self.blocks.truncate(mark.block);
        }
        if self.paragraphs.len() != mark.paragraph {
            self.paragraphs.truncate(mark.paragraph);
        }
        self.paragraph_overflows.truncate(mark.paragraph_overflows);
        self.atomics.truncate(mark.atomics);
        self.atomic_ranges.truncate(mark.atomic_ranges);
        self.exclusions.truncate(mark.exclusions);
        self.exclusion_ranges.truncate(mark.exclusion_ranges);
        if self.positioned.len() != mark.positioned {
            self.rollback_positioned(mark);
        }
        self.margins.truncate_from(mark.block);
        self.captions.truncate_from(mark.block);
        self.borders.truncate_from(mark.block);
    }

    #[cold]
    #[inline(never)]
    fn rollback_tally(&mut self, start: u32) {
        self.tally_drop(start);
    }

    #[inline(never)]
    fn rollback_positioned(&mut self, mark: Mark) {
        let positioned = self.positioned.len();
        for index in mark.positioned..positioned {
            let Some(block) = self.positioned.get(index).map(|position| position.block) else {
                continue;
            };
            let Some(mut head) = self.positioned_waiting.get(&block).copied() else {
                continue;
            };
            while head != NO_RECORD && (head as usize) >= mark.positioned {
                head = self
                    .positioned
                    .get(head as usize)
                    .map_or(NO_RECORD, |position| position.next);
            }
            if head == NO_RECORD {
                self.positioned_waiting.remove(&block);
            } else {
                self.positioned_waiting.insert(block, head);
            }
        }
        self.positioned.truncate(mark.positioned);
    }
}

type SavedState = (
    Vec<crate::sweep::flow::Frame>,
    Vec<Option<crate::sweep::floats::Floats>>,
);

impl Sweep<'_, '_> {
    fn swap_state(&mut self) -> SavedState {
        let frames = std::mem::replace(&mut self.state.frames, self.pool.pop().unwrap_or_default());
        let floats = std::mem::replace(
            &mut self.state.floats,
            self.float_pool.pop().unwrap_or_default(),
        );
        (frames, floats)
    }

    fn restore_state(&mut self, saved: SavedState) {
        self.state.frames.clear();
        self.pool
            .push(std::mem::replace(&mut self.state.frames, saved.0));
        self.state.floats.clear();
        self.float_pool
            .push(std::mem::replace(&mut self.state.floats, saved.1));
    }

    pub(in crate::sweep) fn inline_block(&mut self, node: NodeId, style: Option<u32>) {
        if self.depth != 0
            || !style
                .is_some_and(|id| self.styles.get(id).style.display == DisplayMode::InlineBlock)
        {
            return;
        }
        let Some(parent) = self.state.frames.last() else {
            return;
        };
        let parent = parent.record;
        let display = style.map(|id| self.styles.get(id).style.display);
        let key = inline_key(self.doc.element(node), display);
        let Some(style_id) = style else {
            return;
        };
        let index = self.state.frames.len().saturating_sub(1);
        let Some(old) = self.live_block(index, node, style_id, key) else {
            self.refusal = Some(Reason::Atomic(key));
            return;
        };
        self.outer(parent, node, &old);
    }

    pub(in crate::sweep) fn outer(&mut self, parent: u32, node: NodeId, old: &Island) {
        let Some(style) = self.doc.element(node).and_then(|el| self.styles.of(el)) else {
            self.push_island_at(parent, node, old);
            return;
        };
        let own = &self.styles.get(style).style;
        let mut used = resolve(own, old.rect.width, None);
        used.width = (old.rect.width - used.edges_x).max(0.0);
        let positioned = self.styles.get(style).role == crate::sweep::styles::Role::OutOfFlow;
        let stretched = positioned && !own.inset()[0].is_auto() && !own.inset()[2].is_auto();
        used.height = (!own.height.is_auto() || stretched)
            .then_some((old.rect.height - used.edges_y).max(0.0));
        let next = self.records.blocks.len();
        let kept_space = self.records.leaf_spaces.get(next);
        match self.nested(node, style, parent, used) {
            Ok(record) => {
                if let Some(root) = self.records.blocks.get_mut(record) {
                    root.x = old.rect.x;
                    root.y = old.rect.y;
                    root.width = old.rect.width;
                }
            }
            Err(reason) => {
                *self.records.stats.leaves.entry(reason).or_default() += 1;
                let record = self.push_island_at(parent, node, old);
                if let Some((box_id, handle)) = kept_space {
                    self.records.note_leaf_space_id(record, box_id, handle);
                }
            }
        }
    }

    pub(in crate::sweep) fn nested(
        &mut self,
        node: NodeId,
        style: u32,
        parent: u32,
        used: Used,
    ) -> Result<u32, String> {
        let is_refused = |el| is_special(el) && !(el.ns.is_html() && &*el.local_name == "button");
        if self.doc.element(node).is_none_or(is_refused)
            || super::flat::is_details_island(self.doc, node)
            || super::flat::is_closed(self.doc, node)
        {
            return Err("special".to_string());
        }
        if let Some(key) = nested_key(&self.styles.get(style).style) {
            return Err(format!("style:{key}"));
        }
        self.nested_children(node, style, parent, used, None)
    }

    /// Lay out the children of `node` in a frame of its own. An anonymous box has some of them:
    /// `range` is its first child and the sibling after its last one.
    fn nested_children(
        &mut self,
        node: NodeId,
        style: u32,
        parent: u32,
        used: Used,
        range: Option<(NodeId, Option<NodeId>)>,
    ) -> Result<u32, String> {
        let mark = self.records.mark();
        let open = self.work.open.len();
        let saved = self.swap_state();
        // A refusal of the sweep that asked for this block stays: it decides the whole page.
        let outer = self.refusal.take();
        self.depth += 1;
        let index = self.build_frame(node, style, used, parent, true);
        self.state.frames[index].flags |= FRAME_PLACED;
        let stop = range.and_then(|(_, stop)| stop);
        match range {
            Some((first, _)) => {
                self.state.frames[index].next = Some(first);
                if let Some(root) = self.records.blocks.get_mut(mark.block) {
                    root.flags |= RECORD_ANONYMOUS;
                }
            }
            None => self.start_generated(index),
        }
        while self.refusal.is_none() {
            let Some(frame) = self.state.frames.last() else {
                break;
            };
            let is_root = self.state.frames.len() == 1;
            match frame.next.filter(|next| !is_root || stop != Some(*next)) {
                Some(next) => self.visit(next),
                None => self.close(),
            }
        }
        self.depth -= 1;
        self.work.open.truncate(open);
        self.restore_state(saved);
        let refused = self.refusal.take();
        self.refusal = outer;
        if let Some(reason) = refused {
            self.records.rollback(mark);
            return Err(reason.key());
        }
        self.records.stats.handled += 1;
        Ok(mark.block)
    }
    pub(in crate::sweep) fn float_box(
        &mut self,
        parent: u32,
        node: NodeId,
        style: u32,
        used: Used,
    ) -> Result<u32, String> {
        let own = &self.styles.get(style).style;
        if !matches!(own.display, DisplayMode::Table | DisplayMode::InlineTable)
            || own.direction != Direction::Ltr
        {
            return self.nested(node, style, parent, used);
        }
        let id = self.islands.layout.box_id(node).ok_or("noBox")?;
        let (parent_width, parent_height) = self
            .state
            .frames
            .last()
            .map_or((self.doc.viewport().width, None), |frame| {
                (frame.used.width, frame.used.pct_height)
            });
        let mut space = ConstraintSpace::for_viewport(
            self.doc.viewport().width,
            self.doc.viewport().height,
            WritingMode::HorizontalTb,
            own.direction,
            self.doc.is_quirks_mode(),
        );
        space.pct_inline = Some(parent_width);
        space.pct_block = parent_height;
        space.fixed_block = None;
        space.available.inline = parent_width;
        space.available.block = parent_height.unwrap_or(0.0);
        space.fixed_inline = Some(parent_width);
        self.container(id, parent, used, &space)
    }

    /// The size, baselines and style hash of a replaced element from its DOM node and style.
    fn replaced_parts(
        &mut self,
        node: NodeId,
        style: u32,
        space: &ConstraintSpace,
    ) -> Result<Replaced, String> {
        let doc = self.doc;
        let entry = self.styles.get(style);
        let own = &entry.style;
        let meta =
            replaced::meta(doc, node, own, self.finder.text).map_err(|_| "replaced".to_string())?;
        let size = replaced::size(own, &meta, space);
        let (first, last) =
            replaced::baselines(Some(doc), Some(node), own, &meta, space, self.finder.text);
        Ok(Replaced {
            size,
            first,
            last,
            hash: entry.hash,
        })
    }

    /// A replaced item of a flex or grid container.
    fn replaced_item(
        &mut self,
        node: NodeId,
        style: u32,
        parent: u32,
        used: Used,
        space: &ConstraintSpace,
    ) -> Result<u32, String> {
        let parts = self.replaced_parts(node, style, space)?;
        let end = self.records.blocks.len() + 1;
        let x = used.margin_left + used.shift.0;
        let (hot, cold) = parts.record(node, parent, x, end, used);
        Ok(self.records.blocks.push(hot, cold))
    }

    /// A replaced block in the block flow. False when the old layout has to take it.
    pub(in crate::sweep) fn replaced_block(
        &mut self,
        index: usize,
        node: NodeId,
        style: u32,
    ) -> bool {
        let is_replaced = replaced::is_replaced(self.doc, node, &self.styles.get(style).style);
        if !is_replaced {
            return false;
        }
        if self.has_floats() || self.has_pseudos(style, node) {
            return false;
        }
        let parent = &self.state.frames[index];
        let (basis, height) = (parent.used.width, parent.used.height);
        let used = resolve(&self.styles.get(style).style, basis, height);
        let viewport = self.doc.viewport();
        let direction = self.styles.get(style).style.direction;
        let mut space = ConstraintSpace::for_viewport(
            self.viewport_width(),
            viewport.height,
            WritingMode::HorizontalTb,
            direction,
            self.doc.is_quirks_mode(),
        );
        space.pct_inline = Some(basis);
        space.fixed_inline = Some(basis);
        space.available = LogicalSize {
            inline: basis,
            block: height.unwrap_or(viewport.height),
        };
        space.pct_block = height;
        space.fixed_block = None;
        space.used_inline = None;
        space.used_block = None;
        space.is_new_bfc = false;
        let Ok(parts) = self.replaced_parts(node, style, &space) else {
            return false;
        };
        let entry = self.styles.get(style);
        let hides_baselines = entry.style.hides_baselines();
        let is_flow = matches!(
            entry.style.display,
            DisplayMode::Block | DisplayMode::ListItem
        );
        let is_bfc = !is_flow || self.is_bfc(node, entry.flags);
        let clears = entry.flags & STYLE_CLEARS != 0;
        let clear = entry.style.clear;
        let frame = &self.state.frames[index];
        let parent_width = frame.used.width;
        let shift = used.shift.1;
        let edges = crate::fc::block::resolve_edges(
            &entry.style,
            parent_width,
            WritingMode::HorizontalTb,
            Direction::Ltr,
        );
        let margins = (
            edges.logical.margin.inline_start.unwrap_or(0.0),
            edges.logical.margin.inline_end.unwrap_or(0.0),
        );
        let (edge_top, edge_left) = (frame.used.edge_top, frame.used.edge_left);
        let parent_record = frame.record;
        let end = self.records.blocks.len() + 1;
        let x = edge_left + used.margin_left + used.shift.0;
        let (hot, cold) = parts.record(node, parent_record, x, end, used);
        let record = self.records.blocks.push(hot, cold);
        let height = parts.size.height;
        let ending = Ending {
            height,
            margin_bottom: used.margin_bottom,
            through: None,
        };
        let top = Top {
            node: Some(node),
            margin: used.margin_top,
            margin_strut: None,
            is_bfc,
            clears,
            clear,
            line: None,
            width: parts.size.width,
            height,
            margins,
            child: None,
            auto_inline: false,
        };
        let placed = self.place_top(index, top);
        let y = (edge_top + placed) + shift;
        if let Some(record) = self.records.blocks.get_mut(record) {
            record.y = y;
        }
        let frame = &mut self.state.frames[index];
        if !hides_baselines {
            frame.note_baselines(
                y + parts.first.unwrap_or(NO_BASELINE),
                y + parts.last.unwrap_or(NO_BASELINE),
            );
        }
        frame.note_reach(y, y + height);
        self.advance(index, placed, ending);
        true
    }
}

/// Whether a cell in quirks mode has a first or last in-flow child with a default margin, which
/// the old engine ignores there.
fn quirky_cell(doc: &wave_dom::Document, boxes: &crate::box_tree::BoxTree, cell: BoxId) -> bool {
    if !doc.is_quirks_mode() {
        return false;
    }
    let in_flow = |id: &BoxId| {
        boxes.get(*id).is_some_and(|node| {
            let style = boxes.style_by_id(node.style_id);
            matches!(node.kind, BoxKind::Block | BoxKind::AnonymousBlock)
                && !crate::fc::flex::helpers::is_oof(style)
                && style.float == crate::style_extract::FloatSide::None
        })
    };
    let default = |id: &BoxId, end: bool| {
        boxes
            .get(*id)
            .and_then(|node| node.node_id)
            .is_some_and(|node| doc.has_default_margin(node, end))
    };
    let mut kids = boxes.children(cell).filter(in_flow);
    let first = kids.next();
    let last = boxes.children(cell).filter(in_flow).last();
    // The old engine walks the first and the last in-flow child chains down through open blocks.
    for (start, end) in [(first, false), (last, true)] {
        let mut current = start;
        for _ in 0..32 {
            let Some(id) = current else { break };
            if default(&id, end) {
                return true;
            }
            current = boxes.children(id).filter(in_flow).next();
        }
    }
    false
}

#[derive(Default)]
pub(in crate::sweep) struct Work<'a> {
    levels: Vec<Level<'a>>,
    open: Vec<live::Open>,
    roots: Vec<ConstraintSpace>,
    fragments: FragmentTree,
    scratch_boxes: BoxTree,
    cache: LayoutCache,
    memo: FxHashMap<(BoxId, Given), Answer>,
    reads: Vec<u8>,
    pub(in crate::sweep) cell_lines: FxHashMap<BoxId, CellLine>,
    intrinsic: FxHashMap<grid::IntrinsicKey, (f32, f32)>,
    pub(in crate::sweep) table_columns: FxHashMap<BoxId, crate::fc::table::Columns>,
    pub(in crate::sweep) containers: grid::Containers,
    depth: usize,
    pub(in crate::sweep) trial: bool,
    pub(in crate::sweep) incomplete: bool,
    sorted: Sorted,
}

impl Work<'_> {
    /// Give back the scratch tree that one live island layout grew, once nothing is left in it.
    pub(in crate::sweep) fn release_scratch(&mut self) {
        if self.fragments.is_empty() {
            self.fragments.clear();
        }
    }
}

#[derive(Default)]
struct Sorted {
    blocks: Vec<BlockRecord>,
    block_cold: Vec<BlockCold>,
    paragraphs: Vec<ParagraphRecord>,
    paragraph_overflows: Vec<ParagraphOverflow>,
    atomics: Vec<AtomicSpec>,
    atomic_ranges: Vec<AtomicRange>,
    exclusions: Vec<FloatExclusion>,
    exclusion_ranges: Vec<ExclusionRange>,
    positioned: Vec<PositionedRecord>,
    margins: RecordList<PhysicalEdges>,
    captions: RecordList<f32>,
    borders: RecordList<PhysicalEdges>,
}

impl Sorted {
    fn clear(&mut self) {
        self.blocks.clear();
        self.block_cold.clear();
        self.paragraphs.clear();
        self.paragraph_overflows.clear();
        self.atomics.clear();
        self.atomic_ranges.clear();
        self.exclusions.clear();
        self.exclusion_ranges.clear();
        self.positioned.clear();
        self.margins.clear();
        self.captions.clear();
        self.borders.clear();
    }

    fn commit(&mut self, records: &mut Records) {
        for (block, cold) in self.blocks.drain(..).zip(self.block_cold.drain(..)) {
            records.blocks.push(block, cold);
        }
        for text in self.paragraphs.drain(..) {
            records.paragraphs.push(text);
        }
        records
            .paragraph_overflows
            .append(&mut self.paragraph_overflows);
        records.atomics.append(&mut self.atomics);
        records.atomic_ranges.append(&mut self.atomic_ranges);
        records.exclusions.append(&mut self.exclusions);
        records.exclusion_ranges.append(&mut self.exclusion_ranges);
        records.positioned.append(&mut self.positioned);
        records.recount_positioned();
        records.margins.append(&mut self.margins);
        records.captions.append(&mut self.captions);
        records.borders.append(&mut self.borders);
    }
}

impl Records {
    fn note_dead(&mut self, at: u32) {
        self.first_dead = Some(self.first_dead.map_or(at, |first| first.min(at)));
    }

    fn discard(&mut self, last: Nested) {
        if last.end.block == self.blocks.len() {
            self.rollback(last.start);
        } else if let Some(root) = self.blocks.get_mut(last.start.block) {
            root.flags |= RECORD_DEAD;
            self.note_dead(last.start.block);
        }
    }

    // Only when trials left holes or order differs, gather the live ranges in tree order.
    fn copy(
        &mut self,
        item: &Nested,
        base: u32,
        paragraph_base: u32,
        atomic_base: u32,
        exclusion_base: u32,
        sorted: &mut Sorted,
    ) -> Option<()> {
        self.tally_copy(item.start, item.end);
        let shift = |id| base + (id - item.start.block);
        for index in item.start.block..item.end.block {
            let mut block = *self.blocks.get(index)?;
            let cold = *self.blocks.cold(index)?;
            if index != item.start.block {
                block.parent = shift(block.parent);
            }
            block.end = shift(block.end);
            sorted.blocks.push(block);
            sorted.block_cold.push(cold);
        }
        for (id, margins) in self.margins.range(item.start.block, item.end.block) {
            sorted.margins.insert(shift(id), *margins);
        }
        for (id, top) in self.captions.range(item.start.block, item.end.block) {
            sorted.captions.insert(shift(id), *top);
        }
        for (id, border) in self.borders.range(item.start.block, item.end.block) {
            sorted.borders.insert(shift(id), *border);
        }
        for index in item.start.paragraph..item.end.paragraph {
            let mut text = *self.paragraphs.get(index)?;
            text.block = shift(text.block);
            sorted.paragraphs.push(text);
            let paragraph = paragraph_base + (index - item.start.paragraph);
            let at = self
                .paragraph_overflows
                .partition_point(|overflow| overflow.paragraph < index);
            for overflow in self.paragraph_overflows.get(at..).unwrap_or_default() {
                if overflow.paragraph != index {
                    break;
                }
                let mut copy = *overflow;
                copy.paragraph = paragraph;
                sorted.paragraph_overflows.push(copy);
            }
            copy_ranges(
                &self.atomic_ranges,
                &self.atomics,
                &mut sorted.atomics,
                &mut sorted.atomic_ranges,
                index,
                paragraph,
                atomic_base,
            )?;
            copy_ranges(
                &self.exclusion_ranges,
                &self.exclusions,
                &mut sorted.exclusions,
                &mut sorted.exclusion_ranges,
                index,
                paragraph,
                exclusion_base,
            )?;
        }
        let range = item.start.positioned..item.end.positioned;
        let blocks = item.start.block..item.end.block;
        let paragraphs = item.start.paragraph..item.end.paragraph;
        for &pos in self.positioned.get(range)? {
            let mut pos = pos;
            if blocks.contains(&pos.block) {
                pos.block = shift(pos.block);
            }
            if pos.paragraph != NO_RECORD && paragraphs.contains(&pos.paragraph) {
                pos.paragraph = paragraph_base + (pos.paragraph - item.start.paragraph);
            }
            if pos.origin != NO_RECORD && blocks.contains(&pos.origin) {
                pos.origin = shift(pos.origin);
            }
            sorted.positioned.push(pos);
        }
        Some(())
    }

    fn order(
        &mut self,
        start: Mark,
        live: &mut [Option<Nested>],
        sorted: &mut Sorted,
    ) -> Option<()> {
        let key = |item: &Option<Nested>| item.as_ref().map(|item| item.order);
        let order = stable_order(live, &mut |a, b| key(a).cmp(&key(b)));
        apply_order(live, order);
        let mut next = start.block;
        let ordered = live.iter().flatten().all(|item| {
            let ok = item.start.block == next;
            next = item.end.block;
            ok
        });
        if ordered && next == self.blocks.len() {
            return Some(());
        }
        sorted.clear();
        for item in live.iter().flatten() {
            let base = start.block + sorted.blocks.len() as u32;
            let paragraph = start.paragraph + sorted.paragraphs.len() as u32;
            self.copy(
                item,
                base,
                paragraph,
                start.atomics as u32,
                start.exclusions as u32,
                sorted,
            )?;
        }
        self.rollback(start);
        sorted.commit(self);
        Some(())
    }
}

#[derive(Default)]
struct Level<'a> {
    children: Vec<Child<'a>>,
    flex: Scratch,
    grid: grid::Scratch,
    table: table::Scratch,
    live: Vec<Option<Nested>>,
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
struct Given {
    inline: u32,
    block: Height,
    pct_inline: Option<u32>,
    pct_block: Option<u32>,
    fixed_block: Option<u32>,
    /// The edges a collapsed border hands a cell, and whether its height came from the cell.
    border: Option<[u32; 4]>,
    from_cell: bool,
    grown: bool,
    definite: bool,
    content_sized: bool,
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Height {
    Auto,
    Assigned(u32),
    Any,
}

impl Given {
    fn any_height(self) -> Self {
        Self {
            block: Height::Any,
            pct_block: None,
            fixed_block: None,
            grown: false,
            definite: false,
            ..self
        }
    }

    fn new(id: BoxId, space: &ConstraintSpace, inline: f32, block: Option<f32>) -> Self {
        Self {
            inline: inline.to_bits(),
            block: block.map_or(Height::Auto, |h| Height::Assigned(h.to_bits())),
            pct_inline: space.pct_inline.map(f32::to_bits),
            pct_block: space.pct_block.map(f32::to_bits),
            fixed_block: space.fixed_block.map(f32::to_bits),
            border: space.border_override.map(|b| b.map(f32::to_bits)),
            from_cell: space.pct_block_from_cell,
            grown: space.grown_box == Some(id),
            definite: space.definite_block,
            content_sized: space.content_sized == Some(id),
        }
    }
}

/// Whether no row of a grid reads the block size of the grid, apart from stretching into it.
fn keeps_natural_rows(style: &BoxStyle) -> bool {
    let plain = |track: &TrackSize| {
        matches!(
            track,
            TrackSize::Px(_) | TrackSize::Auto | TrackSize::MinContent | TrackSize::MaxContent
        )
    };
    matches!(style.row_gap(), LengthPct::Px(_))
        && plain(style.grid_auto_rows())
        && matches!(style.grid_template_rows(), GridTrackList::Tracks(rows) if rows.iter().all(plain))
}

/// One line of a table cell that the quick path measured, kept for the trial layout.
#[derive(Clone, Copy)]
pub(in crate::sweep) struct CellLine {
    pub(in crate::sweep) first: NodeId,
    pub(in crate::sweep) start: u32,
    pub(in crate::sweep) len: u32,
}

/// Which heights the content of an item looks at.
#[derive(Clone, Copy)]
struct Reads {
    /// The item changes when it is given the height that it has anyway.
    own: bool,
    /// The item or its content takes percentages of the height around it.
    outer: bool,
}

#[derive(Clone, Copy)]
struct Answer {
    inline: f32,
    size: ItemSize,
    reads_height: bool,
}

struct Nested {
    start: Mark,
    end: Mark,
    given: Given,
    answer: Answer,
    complete: bool,
    order: usize,
}

trait Adapter {
    /// Fill `out` with the items of the container and return how many there are.
    fn prepare<'a>(
        &mut self,
        boxes: &'a crate::box_tree::BoxTree,
        _doc: Option<&wave_dom::Document>,
        id: BoxId,
        out: &mut Vec<Child<'a>>,
    ) -> Option<usize> {
        children(boxes, id, out)
    }
    fn layout(&mut self, items: &mut Items<'_, '_, '_>) -> Option<ItemSize>;
    fn positioned(&self, _items: &mut Items<'_, '_, '_>) {}
    /// Whether the shared order step sorts the live ranges. A table writes its own records.
    fn orders(&self) -> bool {
        true
    }
    /// The border-box inline size that the container chose, when it is not `used.width`.
    fn inline(&self) -> Option<f32> {
        None
    }
    /// Why the kernel gave up, for the leaf reasons.
    fn refused(&self) -> Option<&'static str> {
        None
    }
}

struct Items<'s, 'a, 'r> {
    sweep: &'s mut Sweep<'a, 'r>,
    children: &'s [Child<'a>],
    style: &'a BoxStyle,
    used: Used,
    space: &'s ConstraintSpace,
    parent: u32,
    start: Mark,
    live: &'s mut [Option<Nested>],
}

impl Items<'_, '_, '_> {
    fn cached(&self, i: usize, key: Given, final_place: bool) -> Option<(Answer, bool, bool)> {
        if let Some(r) = self
            .live
            .get(i)
            .and_then(|live| live.as_ref())
            .filter(|r| r.complete || !final_place)
        {
            if r.given == key || (!r.answer.reads_height && r.given.any_height() == key) {
                return Some((r.answer, r.complete, true));
            }
        }
        if final_place {
            return None;
        }
        let child = self.children.get(i)?;
        let answer = self.sweep.work.memo.get(&(child.id, key))?;
        Some((*answer, false, false))
    }

    fn answer(
        &mut self,
        i: usize,
        inline: f32,
        block: Option<f32>,
        space: &ConstraintSpace,
        place: bool,
    ) -> Answer {
        let child = self.children[i];
        let mut given = Given::new(child.id, space, inline, block);
        let flows = matches!(
            child.node.kind,
            BoxKind::Block | BoxKind::Flex | BoxKind::Grid
        );
        let has_outer = given.pct_block.is_some() || given.fixed_block.is_some();
        if flows && has_outer && !self.sweep.reads(child.id, space).outer {
            given.pct_block = None;
            given.fixed_block = None;
        }
        let final_place = place && !self.sweep.work.trial;
        if let Some((answer, complete, live)) = self.cached(i, given, final_place) {
            self.sweep.records.stats.hits += usize::from(!place || !live);
            self.sweep.work.incomplete |= place && !complete;
            return answer;
        }
        let basis = space.pct_inline.unwrap_or(self.used.width);
        if let Some(height) = block {
            if let Some((mut answer, complete, _)) = self.cached(i, given.any_height(), final_place)
            {
                self.sweep.work.incomplete |= place && !complete;
                answer.size.block = height + resolve(child.style, basis, None).edges_y;
                self.sweep.records.stats.reused += 1;
                return answer;
            }
        }
        if let Some((answer, complete)) = self.natural(i, given, space, basis, final_place) {
            self.sweep.work.incomplete |= place && !complete;
            self.sweep.records.stats.reused += 1;
            return answer;
        }
        let sweep = &mut self.sweep;
        if let Some(last) = self.live.get_mut(i).and_then(Option::take) {
            sweep.records.discard(last);
        }
        let start = sweep.records.mark();
        sweep.records.stats.layout(child.id);
        let mut used = resolve(child.style, basis, space.pct_block);
        used.width = inline;
        used.set_block(block);
        if block.is_some() {
            used.pct_height = block;
        }
        let trial = std::mem::replace(&mut sweep.work.trial, !final_place);
        let pending = std::mem::take(&mut sweep.work.incomplete);
        let answer = sweep.item(child, self.parent, used, space);
        let complete = !std::mem::replace(&mut sweep.work.incomplete, pending);
        sweep.work.trial = trial;
        sweep.work.incomplete |= place && !complete;
        set_at(
            self.live,
            i,
            Some(Nested {
                start,
                end: sweep.records.mark(),
                given,
                answer,
                complete,
                order: child.order,
            }),
        );
        let memo = &mut sweep.work.memo;
        if !answer.reads_height {
            memo.insert((child.id, given.any_height()), answer);
        }
        if answer.reads_height || block.is_none() {
            memo.insert((child.id, given), answer);
        }
        answer
    }

    /// The last layout of container `i`, when the block size it is given is the one it had by
    /// itself. Such a size leaves its rows and lines nothing to stretch into.
    #[inline(never)]
    fn natural(
        &mut self,
        i: usize,
        given: Given,
        space: &ConstraintSpace,
        basis: f32,
        final_place: bool,
    ) -> Option<(Answer, bool)> {
        let child = *self.children.get(i)?;
        let Height::Assigned(block) = given.block else {
            return None;
        };
        let live = self.live.get_mut(i)?.as_mut()?;
        if !(live.complete || !final_place)
            || live.given.block != Height::Auto
            || live.given.any_height() != given.any_height()
        {
            return None;
        }
        let used = resolve(child.style, basis, None);
        if f32::from_bits(block) + used.edges_y != live.answer.size.block {
            return None;
        }
        let keeps = match child.node.kind {
            BoxKind::Grid => keeps_natural_rows(child.style) && used.min_height <= 0.0,
            BoxKind::Flex => !self.sweep.reads(child.id, space).own,
            _ => false,
        };
        if !keeps {
            return None;
        }
        live.given = given;
        let found = (live.answer, live.complete);
        self.sweep.work.memo.insert((child.id, given), found.0);
        Some(found)
    }

    fn place(
        &mut self,
        i: usize,
        inline: f32,
        block: Option<f32>,
        space: &ConstraintSpace,
        rect: PhysicalRect,
        margins: Option<PhysicalEdges>,
    ) -> Option<bool> {
        self.answer(i, inline, block, space, true);
        if self.sweep.work.incomplete {
            return Some(false);
        }
        let child = *self.children.get(i)?;
        let baselines = (child.node.kind == BoxKind::Replaced)
            .then(|| self.sweep.replaced_baselines_at(child, rect, space));
        let range = self.live.get(i)?.as_ref()?;
        if let Some(margins) = margins {
            self.sweep
                .records
                .margins
                .insert(range.start.block, margins);
        }
        let root = self.sweep.records.blocks.get_mut(range.start.block)?;
        root.x = rect.x;
        root.y = rect.y;
        root.width = rect.width;
        root.height = rect.height;
        let cold = self.sweep.records.blocks.cold_mut(range.start.block)?;
        cold.reach_bottom = cold.reach_bottom.max(rect.height);
        if let Some((first, last)) = baselines {
            cold.first_baseline = first.unwrap_or(NO_BASELINE);
            cold.last_baseline = last.unwrap_or(NO_BASELINE);
        }
        Some(true)
    }
}

fn finish<A: Adapter>(
    adapter: &mut A,
    items: &mut Items<'_, '_, '_>,
) -> (Option<ItemSize>, Option<f32>, Option<&'static str>) {
    let result = adapter.layout(items).and_then(|size| {
        if adapter.orders() {
            let sweep = &mut items.sweep;
            sweep
                .records
                .order(items.start, items.live, &mut sweep.work.sorted)?;
        }
        adapter.positioned(items);
        Some(size)
    });
    (result, adapter.inline(), adapter.refused())
}

impl<'a> Sweep<'a, '_> {
    /// The baselines of a replaced item whose border box is `rect`, as `layout_replaced` writes
    /// them for its final size.
    fn replaced_baselines_at(
        &mut self,
        child: Child<'_>,
        rect: PhysicalRect,
        space: &ConstraintSpace,
    ) -> (Option<f32>, Option<f32>) {
        let size = crate::geometry::PhysicalSize {
            width: rect.width,
            height: rect.height,
        };
        crate::fc::replaced_oof::replaced_baselines_at(
            Some(self.doc),
            child.node.node_id,
            child.style,
            space.pct_inline,
            size,
            self.finder.text,
        )
    }

    fn reads(&mut self, id: BoxId, space: &ConstraintSpace) -> Reads {
        let mut memo = std::mem::take(&mut self.work.reads);
        let ctx = self.context();
        let free = ctx.reads_free_height(space);
        let reads = Reads {
            own: free || ctx.reads_own_height_memo(id, &mut memo),
            outer: free || ctx.reads_outer_height_memo(id, &mut memo),
        };
        self.work.reads = memo;
        reads
    }

    #[inline(never)]
    fn item(
        &mut self,
        child: Child<'a>,
        parent: u32,
        used: Used,
        space: &ConstraintSpace,
    ) -> Answer {
        if child.node.kind == BoxKind::Text {
            return self.text_item(child, parent, used, space);
        }
        let result = (|| {
            let used = self.cell_edges(child, used, space)?;
            let Some(node) = child.node.node_id else {
                return match child.node.kind {
                    BoxKind::Block | BoxKind::AnonymousBlock | BoxKind::TableCell => self
                        .anonymous_item(child.id, child.node.style_id, child.style, parent, used),
                    _ => Err("anonymous".to_string()),
                };
            };
            let el = self.doc.element(node).ok_or("text")?;
            let style = self.styles.of(el).ok_or("unstyled")?;
            match child.node.kind {
                BoxKind::Block | BoxKind::TableCell => {
                    if child.node.kind == BoxKind::TableCell {
                        if let Some(line) = self.work.cell_lines.get(&child.id).copied() {
                            if let Some(record) = self.plain_cell(node, style, parent, used, line) {
                                return Ok(record);
                            }
                        }
                    }
                    self.block_item(node, style, parent, used, space)
                }
                BoxKind::Replaced => self.replaced_item(node, style, parent, used, space),
                BoxKind::Flex | BoxKind::Grid => self.container(child.id, parent, used, space),
                BoxKind::Table | BoxKind::AnonymousTableWrapper => {
                    self.container(child.id, parent, used, space)
                }
                _ => Err("other".to_string()),
            }
        })();
        let reason = match result.and_then(|id| {
            let root = self.records.blocks.get(id).ok_or("missing".to_string())?;
            let cold = self.records.blocks.cold(id).ok_or("missing".to_string())?;
            Ok((root, cold))
        }) {
            Ok((root, cold)) => {
                let hides = child.style.hides_baselines();
                let baseline = |v: f32| (!hides && !v.is_nan()).then_some(v);
                return Answer {
                    inline: root.width,
                    size: ItemSize {
                        block: root.height,
                        first: baseline(cold.first_baseline),
                        last: baseline(cold.last_baseline),
                    },
                    // A replaced item takes the block size its container gives it, so the
                    // answer for one height does not serve another.
                    reads_height: matches!(
                        child.node.kind,
                        BoxKind::Replaced | BoxKind::Flex | BoxKind::Grid
                    ) || self.reads(child.id, space).own,
                };
            }
            Err(reason) => reason,
        };
        self.tally_old("item", child.id, || reason.clone());
        *self.records.stats.leaves.entry(reason).or_default() += 1;
        self.leaf(child, parent, space)
    }

    /// A cell takes the edges of its collapsed borders from the constraint space.
    fn cell_edges(
        &self,
        child: Child<'_>,
        mut used: Used,
        space: &ConstraintSpace,
    ) -> Result<Used, String> {
        if child.node.kind != BoxKind::TableCell {
            return Ok(used);
        }
        // In quirks mode the old engine drops the default margins of the first and last child of a
        // cell; the sweep's strut has no quirky part yet.
        if quirky_cell(self.doc, self.islands.layout.boxes, child.id) {
            return Err("quirky".to_string());
        }
        if let Some(b) = space.border_override {
            let basis = space.pct_inline.unwrap_or(0.0);
            let p = child
                .style
                .padding()
                .map(|v| v.resolve_or_zero(Some(basis)).max(0.0));
            used.set_cell_edges(p, b);
        }
        Ok(used)
    }

    /// An anonymous item that holds block boxes: consecutive children of one element.
    fn anonymous_blocks(
        &mut self,
        id: BoxId,
        first: BoxId,
        style: &BoxStyle,
        parent: u32,
        used: Used,
    ) -> Result<u32, String> {
        let boxes = self.islands.layout.boxes;
        let refused = || "anonymous".to_string();
        let first = boxes
            .get(first)
            .and_then(|b| b.node_id)
            .ok_or_else(refused)?;
        let parent_of = |node| self.doc.links(node).and_then(|links| links.parent);
        let container = parent_of(first).ok_or_else(refused)?;
        let mut last = first;
        for child in boxes.children(id) {
            let node = boxes
                .get(child)
                .and_then(|b| b.node_id)
                .ok_or_else(refused)?;
            if self.doc.element(node).is_none() || parent_of(node) != Some(container) {
                return Err(refused());
            }
            last = node;
        }
        let base = self
            .doc
            .element(container)
            .and_then(|el| self.styles.of(el))
            .ok_or_else(refused)?;
        if self.styles.get(base).flat || super::flat::is_closed(self.doc, container) {
            return Err(refused());
        }
        let key = boxes.get(id).ok_or_else(refused)?.style_id;
        let style = self.styles.anonymous(base, key, style);
        let stop = self.after(container, last, false);
        self.nested_children(container, style, parent, used, Some((first, stop)))
    }

    fn plain_cell(
        &mut self,
        node: NodeId,
        style: u32,
        parent: u32,
        used: Used,
        line: CellLine,
    ) -> Option<u32> {
        let (address, hash) = {
            let entry = self.styles.get(style);
            (entry.address, entry.hash)
        };
        let lines = {
            let entry = self.styles.get(style);
            self.finder
                .saved_lines(&entry.style, address, line.start, line.len, used.width)?
        };
        if lines.height <= 0.0 {
            return None;
        }
        let record = self.records.blocks.len();
        let y = used.edge_top;
        let first_baseline = y + (lines.first.0 + lines.first.1);
        let last_baseline = y + (lines.last.0 + lines.last.1);
        let content = used
            .height
            .unwrap_or(lines.height)
            .max(used.min_height)
            .min(used.max_height)
            .max(0.0);
        let height = content + used.edges_y;
        self.records.blocks.push(
            BlockRecord {
                node,
                parent,
                end: record + 1,
                flags: 0,
                x: used.margin_left + used.shift.0,
                y: 0.0,
                width: used.width + used.edges_x,
                height,
            },
            BlockCold {
                first_baseline,
                last_baseline,
                margin_top: used.margin_top,
                margin_bottom: used.margin_bottom,
                reach_top: 0.0f32.min(y),
                reach_bottom: (y + lines.height).max(0.0).max(height),
                key: [hash as u32, (hash >> 32) as u32],
            },
        );
        self.records.paragraphs.push(ParagraphRecord {
            block: record,
            first: line.first,
            lines: lines.count,
            y,
            height: lines.height,
            first_baseline: lines.first.0 + lines.first.1,
            last_top: lines.last.0,
            last_ascent: lines.last.1,
            widths: lines.widths,
        });
        self.records.stats.handled += 1;
        Some(record)
    }

    /// An anonymous block item: its text, in the sweep's lines, with the container's inherited
    /// style and the record of the item's parent node.
    fn anonymous_item(
        &mut self,
        id: BoxId,
        key: crate::box_tree::StyleId,
        style: &BoxStyle,
        parent: u32,
        used: Used,
    ) -> Result<u32, String> {
        let boxes = self.islands.layout.boxes;
        let block = boxes
            .children(id)
            .next()
            .filter(|&child| boxes.get(child).is_some_and(|b| b.kind != BoxKind::Text));
        if let Some(block) = block {
            return self.anonymous_blocks(id, block, style, parent, used);
        }
        let (mut first, mut last) = (None, None);
        for child in boxes.children(id) {
            let node = boxes.get(child).ok_or("anonymous")?;
            if node.kind != BoxKind::Text {
                return Err("anonymous".to_string());
            }
            let text = node.node_id.ok_or("anonymous")?;
            first.get_or_insert(text);
            last = Some(text);
        }
        let container = self.records.blocks.get(parent).ok_or("anonymous")?.node;
        let base = self
            .doc
            .element(container)
            .and_then(|el| self.styles.of(el))
            .ok_or("anonymous")?;
        if self.styles.get(base).flat {
            return Err("anonymous".to_string());
        }
        let style = self.styles.anonymous(base, key, style);
        let next = last.and_then(|last| self.after(container, last, false));
        let mark = self.records.mark();
        let open = self.work.open.len();
        let saved = self.swap_state();
        self.depth += 1;
        let index = self.build_frame(container, style, used, parent, true);
        let record = self.state.frames[index].record;
        self.state.frames[index].flags |= FRAME_PLACED;
        if let Some(root) = self.records.blocks.get_mut(record) {
            root.flags |= RECORD_ANONYMOUS;
        }
        let ok = match (first, next) {
            (Some(first), next) => self.anonymous_lines(index, first, next),
            (None, _) => true,
        };
        let frame = ok.then(|| self.state.frames.pop()).flatten();
        self.depth -= 1;
        self.work.open.truncate(open);
        self.restore_state(saved);
        let Some(frame) = frame else {
            self.records.rollback(mark);
            return Err("anonymous".to_string());
        };
        let ending = frame.ending(self.doc, 0.0, None);
        let end = self.records.blocks.len();
        let root = self.records.blocks.get_mut(record).ok_or("anonymous")?;
        root.end = end;
        root.height = ending.height;
        let cold = self.records.blocks.cold_mut(record).ok_or("anonymous")?;
        cold.first_baseline = frame.first_baseline;
        cold.last_baseline = frame.last_baseline;
        cold.reach_bottom = frame.reach.1.max(ending.height);
        Ok(record)
    }

    /// Lay out one block's subtree as the root of a fresh record list.
    pub(in crate::sweep) fn subtree(
        &mut self,
        node: NodeId,
        style: u32,
        used: Used,
    ) -> Result<u32, String> {
        let mark = self.records.mark();
        let open = self.work.open.len();
        let saved = self.swap_state();
        let is_bfc = self.is_bfc(node, self.styles.get(style).flags);
        let index = self.build_frame(node, style, used, NO_RECORD, is_bfc);
        if !self.state.frames[index].has(crate::sweep::flow::FRAME_TOP_OPEN) {
            self.settle(index, None);
        }
        self.start_generated(index);
        while self.refusal.is_none() {
            let Some(frame) = self.state.frames.last() else {
                break;
            };
            match frame.next {
                Some(next) => self.visit(next),
                None => self.close(),
            }
        }
        self.work.open.truncate(open);
        self.restore_state(saved);
        if let Some(reason) = self.refusal.take() {
            self.records.rollback(mark);
            return Err(reason.key());
        }
        Ok(mark.block)
    }

    pub(in crate::sweep) fn flow_container(
        &mut self,
        index: usize,
        node: NodeId,
        style: u32,
    ) -> Option<(u32, Island)> {
        let own = &self.styles.get(style).style;
        if !matches!(
            own.display,
            DisplayMode::Flex | DisplayMode::Grid | DisplayMode::Table | DisplayMode::InlineTable
        ) {
            return None;
        }
        let layout = self.islands.layout;
        let id = layout.box_id(node)?;
        let parent = &self.state.frames[index];
        let (parent_width, parent_height) = (parent.used.width, parent.used.pct_height);
        let (edge_left, parent_record, parent_style) =
            (parent.used.edge_left, parent.record, parent.style);
        let parent_style = &self.styles.get(parent_style).style;
        let parent_dir = parent_style.direction;
        let align = parent_style.rare.as_ref().and_then(|rare| rare.block_align);
        let edges = crate::fc::block::resolve_edges(
            own,
            parent_width,
            WritingMode::HorizontalTb,
            parent_dir,
        );
        let (start, end) = (
            edges.logical.margin.inline_start,
            edges.logical.margin.inline_end,
        );
        let used = resolve_in(
            own,
            parent_width,
            parent_height,
            parent_style.direction,
            align,
        );
        let space = self.container_space(own, parent_width, parent_height, used);
        let blocked = {
            let parent = &self.state.frames[index];
            let mut pending = parent.pending;
            pending.append_start(self.doc, Some(node), used.margin_top);
            let closed = parent.open.with(pending);
            let at =
                parent.bfc_top + parent.cursor + closed.sum().min(closed.sum() - parent.open.sum());
            self.floats_of(index)
                .is_some_and(|floats| floats.has_old() || (!floats.is_empty() && floats.end() > at))
        };
        if blocked {
            return None;
        }
        // A trial can leave holes and incomplete positioned entries. Only retain
        // ranges from the final placement, where a later replay can use them.
        let result = if self.work.trial {
            self.container(id, parent_record, used, &space)
        } else {
            self.flow_layout(id, node, style, parent_record, used, &space)
        };
        if self.work.depth == 0 {
            self.records.stats.finish();
            self.work.memo.clear();
            self.work.reads.clear();
            self.work.intrinsic.clear();
        }
        let record = result.ok()?;
        let root = self.records.blocks.get_mut(record)?;
        let content = (root.width - used.edges_x).max(0.0);
        let justify = align.unwrap_or(crate::style_extract::AlignValue::Auto);
        let (ms, me) = crate::fc::block::align_inline_margins(
            parent_width,
            content,
            used.edges_x,
            start,
            end,
            justify,
            false,
            WritingMode::HorizontalTb,
            parent_dir,
        );
        let margin_left = match parent_dir {
            Direction::Ltr => ms,
            Direction::Rtl => me,
        };
        root.x = edge_left + margin_left + used.shift.0;
        let rect = root.rect();
        let cold = *self.records.blocks.cold(record)?;
        let island = Island {
            rect,
            margin_top: used.margin_top,
            margin_bottom: used.margin_bottom,
            first_baseline: cold.first_baseline,
            last_baseline: cold.last_baseline,
            through: None,
        };
        Some((record, island))
    }

    fn container_space(
        &self,
        own: &BoxStyle,
        parent_width: f32,
        parent_height: Option<f32>,
        used: Used,
    ) -> ConstraintSpace {
        // Grid builds its own child spaces from the resolved track area.
        let room = if own.display == DisplayMode::Grid {
            used.width
        } else {
            self.viewport_width()
        };
        let mut space = ConstraintSpace::for_viewport(
            room,
            self.doc.viewport().height,
            WritingMode::HorizontalTb,
            own.direction,
            self.doc.is_quirks_mode(),
        );
        space.pct_inline = Some(parent_width);
        space.pct_block = parent_height;
        space.fixed_block = None;
        if matches!(own.display, DisplayMode::Table | DisplayMode::InlineTable) {
            space.available.inline = parent_width;
            space.available.block = parent_height.unwrap_or(0.0);
            space.fixed_inline = Some(parent_width);
        }
        space
    }

    /// Lay out an edited island container as the root of a fresh record list.
    pub(in crate::sweep) fn island_subtree(
        &mut self,
        node: NodeId,
        style: u32,
        used: Used,
        parent: FlowParent,
    ) -> Result<u32, String> {
        let display = self.styles.get(style).style.display;
        if !matches!(
            display,
            DisplayMode::Flex | DisplayMode::Grid | DisplayMode::Table | DisplayMode::InlineTable
        ) {
            return Err("block".to_string());
        }
        let id = self.islands.layout.box_id(node).ok_or("noBox")?;
        let space = self.container_space(
            &self.styles.get(style).style,
            parent.width,
            parent.height,
            used,
        );
        let result = self.flow_layout(id, node, style, NO_RECORD, used, &space);
        if self.work.depth == 0 {
            self.records.stats.finish();
            self.work.memo.clear();
            self.work.reads.clear();
            self.work.intrinsic.clear();
        }
        result
    }

    fn container(
        &mut self,
        id: BoxId,
        parent: u32,
        used: Used,
        space: &ConstraintSpace,
    ) -> Result<u32, String> {
        if self.work.depth >= 64 {
            return Err("depth".to_string());
        }
        let boxes = self.islands.layout.boxes;
        let own = boxes.get(id).ok_or("missing")?;
        let node = own.node_id.ok_or("anonymous")?;
        let (own_style, own_kind) = (own.style_id, own.kind);
        let container_cb = boxes.style_by_id(own_style).is_abs_cb();
        let mut level = self.work.levels.pop().unwrap_or_default();
        let kind = crate::sweep::table::TableParts::kind_of(id, boxes);
        let count = match kind {
            BoxKind::Grid => level
                .grid
                .prepare(boxes, Some(self.doc), id, &mut level.children),
            BoxKind::Table => level
                .table
                .prepare(boxes, Some(self.doc), id, &mut level.children),
            _ => level
                .flex
                .prepare(boxes, Some(self.doc), id, &mut level.children),
        }
        .ok_or("missing")?;
        level.live.clear();
        level.live.resize_with(count, || None);
        let mark = self.records.mark();
        let record = self.push_island_at(parent, node, &Island::default());
        let start = self.records.mark();
        self.work.depth += 1;
        let mut items = Items {
            sweep: self,
            children: &level.children,
            style: boxes.style_by_id(own_style),
            used,
            space,
            parent: record,
            start,
            live: &mut level.live,
        };
        let (result, chosen, refused) = match kind {
            BoxKind::Grid => finish(&mut level.grid, &mut items),
            BoxKind::Table => finish(&mut level.table, &mut items),
            _ => finish(&mut level.flex, &mut items),
        };
        self.work.depth -= 1;
        self.work.levels.push(level);
        let Some(size) = result else {
            self.records.rollback(mark);
            return Err(refused.unwrap_or("kernel").to_string());
        };
        self.records.stats.container(id, own_kind);
        let root = self.records.blocks.get_mut(record).ok_or("missing")?;
        root.flags = 0;
        root.end = 0;
        root.width = chosen.unwrap_or(used.width + used.edges_x);
        root.height = size.block;
        let cold = self.records.blocks.cold_mut(record).ok_or("missing")?;
        cold.reach_bottom = size.block;
        cold.margin_top = used.margin_top;
        cold.margin_bottom = used.margin_bottom;
        cold.first_baseline = size.first.unwrap_or(NO_BASELINE);
        cold.last_baseline = size.last.unwrap_or(NO_BASELINE);
        self.place_in_cb(record, container_cb);
        let end = self.records.blocks.len();
        if let Some(root) = self.records.blocks.get_mut(record) {
            root.end = end;
        }
        Ok(record)
    }
}
