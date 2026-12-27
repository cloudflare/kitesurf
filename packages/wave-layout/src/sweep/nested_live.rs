// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Box metadata and live questions shared by the container adapters and probes.

use style::selector_parser::PseudoElement;
use wave_dom::NodeId;

use super::{Answer, ItemSize, Items, Mark, PositionedRecord, Sweep, NO_RECORD};
use crate::box_tree::{BoxKind, BoxNode, BoxTree};
use crate::context::{ConstraintSpace, ExclusionSpace, OofStaticPosition, OuterHeights};
use crate::fc::flex::helpers::is_oof;
use crate::fc::LayoutCtx;
use crate::geometry::{Direction, WritingMode};
use crate::style_extract::{BoxStyle, ClearSide, DisplayMode};
use crate::sweep::flow::{
    resolve_in, Strut, Used, FRAME_BFC, FRAME_HAS_BLOCKS, FRAME_MARKER, FRAME_PLACED, FRAME_SOLID,
    FRAME_TOP_OPEN,
};
use crate::sweep::intrinsic;
use crate::sweep::island::{apply_order, stable_order, Island, Reason};
use crate::sweep::record::{
    BlockCold, BlockRecord, ParagraphRecord, NO_BASELINE, RECORD_AFTER, RECORD_ANONYMOUS,
    RECORD_BEFORE, RECORD_ISLAND,
};
use crate::sweep::walk::Top;
use crate::BoxId;

struct BandInput {
    clear: ClearSide,
    margin_top: f32,
    margins: (f32, f32),
    start: Option<f32>,
    end: Option<f32>,
    parent_width: f32,
    top_open: bool,
}

struct BandFit {
    available: f32,
    search: f32,
    margins: (f32, f32),
    start: Option<f32>,
    end: Option<f32>,
}

/// The old layout of a live box depends only on the box and the constraints its layout reads.
fn live_key(id: BoxId, space: &ConstraintSpace) -> (BoxId, u64) {
    let heights = if space.quirks_mode || space.writing_mode.is_vertical() {
        OuterHeights::All
    } else {
        OuterHeights::Percentages
    };
    (id, space.layout_cache_hash(heights))
}

pub(super) struct Open {
    start: Mark,
    next_run: Option<BoxId>,
}

impl Sweep<'_, '_> {
    pub(in crate::sweep) fn enter_leaf_scope(&mut self) {
        self.work.open.push(Open {
            start: self.records.mark(),
            next_run: None,
        });
    }

    pub(in crate::sweep) fn exit_leaf_scope(&mut self) {
        self.work.open.pop();
    }

    // The box tree gives identity and sibling order only, never geometry from the final page.
    fn run_box(
        &mut self,
        parent: BoxId,
        first: Option<NodeId>,
        stop: Option<BoxId>,
    ) -> Option<BoxId> {
        let boxes = self.islands.layout.boxes;
        let open = self.work.open.last_mut()?;
        let mut next = open.next_run.or(boxes.get(parent)?.first_child);
        while let Some(id) = next {
            if Some(id) == stop {
                break;
            }
            let node = boxes.get(id)?;
            next = node.next_sibling;
            if node.kind != BoxKind::AnonymousBlock {
                continue;
            }
            let start = node.first_child.and_then(|child| boxes.get(child));
            if start.is_some_and(|start| start.node_id == first) {
                open.next_run = next;
                return Some(id);
            }
        }
        None
    }

    fn flow_space(&self, index: usize, id: BoxId, band: Option<f32>) -> Option<ConstraintSpace> {
        self.flow_space_in(self.islands.layout.boxes, index, id, band)
    }

    fn flow_space_in(
        &self,
        boxes: &BoxTree,
        index: usize,
        id: BoxId,
        band: Option<f32>,
    ) -> Option<ConstraintSpace> {
        let parent = &self.state.frames[index];
        let width = parent.used.width;
        let height = parent.used.pct_height;
        let style = boxes.style(id)?;
        let parent_style = &self.styles.get(parent.style).style;
        let align = parent_style.rare.as_ref().and_then(|rare| rare.block_align);
        let used = resolve_in(style, width, height, parent_style.direction, align);
        let top = parent
            .open
            .with(parent.pending)
            .with(Strut::of(used.margin_top));
        let mut space = ConstraintSpace::for_viewport(
            width,
            height.unwrap_or(self.doc.viewport().height),
            WritingMode::HorizontalTb,
            parent_style.direction,
            self.doc.is_quirks_mode(),
        );
        space.is_new_bfc = false;
        space.pct_block = height;
        space.fixed_block = None;
        space.top_strut = top.into();
        let y = parent.cursor + top.sum() - parent.open.sum();
        space.set_fragmentainer_offset(parent.bfc_top + y);
        let margin_start = match parent_style.direction {
            Direction::Ltr => used.margin_left,
            Direction::Rtl => width - used.margin_left - (used.width + used.edges_x),
        };
        space.bfc_inline_offset = parent.bfc_inline + margin_start;
        if let Some(available) = band {
            space.available.inline = available;
            space.fixed_inline = Some(available);
            if style.width.is_auto() {
                space.pct_inline = Some(available);
            }
        }
        Some(space)
    }

    pub(in crate::sweep) fn live_flow(
        &mut self,
        index: usize,
        id: BoxId,
        why: Reason,
        record: Option<u32>,
    ) -> Option<Island> {
        let space = self.flow_space(index, id, None)?;
        self.live_at(id, &space, why, record)
    }

    pub(in crate::sweep) fn live_at(
        &mut self,
        id: BoxId,
        space: &ConstraintSpace,
        why: Reason,
        record: Option<u32>,
    ) -> Option<Island> {
        let key = live_key(id, space);
        let prior = self.kept.as_ref().filter(|_| self.marks.is_none());
        let result = if let Some(island) = self.records.live_memo.get(&key).copied() {
            Some(island)
        } else if let Some(&island) = prior.and_then(|last| last.records.live_memo.get(&key)) {
            self.records.live_memo.insert(key, island);
            Some(island)
        } else {
            self.tally_old("box", id, || why.key());
            let mut ctx = self.context();
            let mark = ctx.mark();
            ctx.suppress_cache = true;
            let fragment = ctx.layout_child(id, space, &mut ExclusionSpace::new());
            let result = Island::from_fragment(ctx.fragments, fragment);
            ctx.take_back(mark);
            drop(ctx);
            self.work.release_scratch();
            if let Some(island) = result {
                self.records.live_memo.insert(key, island);
            }
            result
        };
        let stats = &mut self.records.stats;
        stats.live += 1;
        *stats.leaves.entry(why.key()).or_default() += 1;
        if let (Some(record), Some(_)) = (record, result.as_ref()) {
            self.records.note_leaf_space(record, id, space);
        }
        result
    }

    // A float may affect later siblings up to, but not outside, this formatting context.
    pub(in crate::sweep) fn cut_float_context(&mut self, index: usize, why: Reason) {
        let context = self.state.frames[index].context as usize;
        self.state.frames.truncate(context + 1);
        self.state.floats.truncate(context + 1);
        self.work
            .open
            .truncate(self.work.open.len() - (index - context));
        self.cut_for(context, why);
    }

    pub(in crate::sweep) fn generated_block(
        &mut self,
        index: usize,
        pseudo: PseudoElement,
    ) -> Option<()> {
        let parent = self.state.frames[index];
        let layout = self.islands.layout;
        let owner = layout.boxes.get(layout.box_id(parent.node)?)?;
        let mut id = match pseudo {
            PseudoElement::Before => owner.first_child?,
            PseudoElement::After => owner.last_child?,
            _ => return None,
        };
        // A table pseudo sits in an anonymous wrapper that carries no source of its own.
        if layout.boxes.pseudo_box(id).is_none() {
            let box_node = layout.boxes.get(id)?;
            if box_node.kind == BoxKind::AnonymousTableWrapper {
                id = box_node.first_child?;
            }
        }
        let source = layout.boxes.pseudo_box(id)?;
        if source.origin != parent.node || source.pseudo != pseudo {
            return None;
        }
        let style = layout.boxes.style(id)?;
        let parent_style = &self.styles.get(parent.style).style;
        let align = parent_style.rare.as_ref().and_then(|rare| rare.block_align);
        let used = resolve_in(
            style,
            parent.used.width,
            parent.used.pct_height,
            parent_style.direction,
            align,
        );
        let record = self.records.blocks.len() as u32;
        let mut old = self.live_flow(index, id, Reason::Generated, Some(record))?;
        // An empty self-collapsing generated block has no collapsed margin to show that.
        let self_collapsing = !crate::fc::block::establishes_bfc(style, style.is_multicol())
            && old.rect.height <= 0.0
            && !used.has_top_edge
            && !used.has_bottom_edge
            && matches!(style.display, DisplayMode::Block | DisplayMode::ListItem);
        if self_collapsing && old.through.is_none() {
            let before_end = Strut::of(old.margin_top);
            old.through = Some((before_end.with(Strut::of(old.margin_bottom)), before_end));
        }
        old.rect.x = parent.used.edge_left + used.margin_left + used.shift.0;
        let record = self.push_island_at(parent.record, parent.node, &old);
        let pseudo_flag = match pseudo {
            PseudoElement::Before => RECORD_BEFORE,
            PseudoElement::After => RECORD_AFTER,
            _ => 0,
        };
        self.records.blocks.get_mut(record)?.flags |= RECORD_ANONYMOUS | pseudo_flag;
        self.state.frames[index].flags |= FRAME_HAS_BLOCKS;
        let top = Top {
            node: None,
            margin: old.margin_top,
            margin_strut: None,
            is_bfc: crate::fc::block::establishes_bfc(style, style.is_multicol()),
            clears: style.clear != ClearSide::None,
            clear: style.clear,
            line: None,
            width: old.rect.width,
            height: old.rect.height,
            margins: (0.0, 0.0),
            child: None,
            auto_inline: false,
        };
        let hides_baselines = style.hides_baselines();
        self.place_island(index, record, old, top, used.shift.1, hides_baselines);
        Some(())
    }

    /// An anonymous block child of the frame that holds a float, as the box tree has it.
    pub(in crate::sweep) fn float_anonymous(&mut self, index: usize, node: NodeId) -> Option<u32> {
        let layout = self.islands.layout;
        let boxes = layout.boxes;
        let box_id = layout.box_id(node)?;
        let parent = boxes.get(box_id)?.parent?;
        let anon = boxes.get(parent)?;
        if anon.kind != BoxKind::AnonymousBlock {
            return None;
        }
        let frame = &self.state.frames[index];
        let frame_box = layout.box_id(frame.node)?;
        if anon.parent != Some(frame_box) {
            return None;
        }
        let (record, x, y, width) = (
            frame.record,
            frame.used.edge_left,
            frame.used.edge_top,
            frame.used.width,
        );
        let end = self.records.blocks.len() + 1;
        Some(self.records.blocks.push(
            BlockRecord {
                node: frame.node,
                parent: record,
                end,
                flags: RECORD_ANONYMOUS,
                x,
                y,
                width,
                height: 0.0,
            },
            BlockCold {
                first_baseline: NO_BASELINE,
                last_baseline: NO_BASELINE,
                margin_top: 0.0,
                margin_bottom: 0.0,
                reach_top: 0.0,
                reach_bottom: 0.0,
                key: [0; 2],
            },
        ))
    }

    pub(in crate::sweep) fn live_float(
        &mut self,
        index: usize,
        node: NodeId,
        used: &Used,
        why: Reason,
    ) -> Option<Island> {
        let id = self.islands.layout.box_id(node)?;
        let (direction, viewport, quirks, parent_width, parent_height, block_y) = {
            let parent = &self.state.frames[index];
            let direction = self.styles.get(parent.style).style.direction;
            (
                direction,
                self.doc.viewport(),
                self.doc.is_quirks_mode(),
                parent.used.width,
                parent.used.height,
                parent.bfc_top + parent.cursor + parent.pending.sum(),
            )
        };
        let border_width = used.width + used.edges_x;
        let mut space = ConstraintSpace::for_viewport(
            viewport.width,
            viewport.height,
            WritingMode::HorizontalTb,
            direction,
            quirks,
        );
        space.is_new_bfc = false;
        space.available.inline = border_width;
        space.pct_inline = Some(parent_width);
        space.fixed_inline = Some(border_width);
        space.used_inline = Some(used.width);
        space.pct_block = parent_height;
        space.fixed_block = None;
        space.abs_block_y = block_y;
        let record = self.records.blocks.len() as u32;
        self.live_at(id, &space, why, Some(record))
    }

    pub(in crate::sweep) fn live_block(
        &mut self,
        index: usize,
        node: NodeId,
        style_id: u32,
        key: &'static str,
    ) -> Option<Island> {
        let id = self.islands.layout.box_id(node)?;
        let style = self.islands.layout.boxes.style(id)?;
        let (parent_width, parent_height, parent_dir, align, top_open) = {
            let parent = &self.state.frames[index];
            let parent_style = &self.styles.get(parent.style).style;
            (
                parent.used.width,
                parent.used.pct_height,
                parent_style.direction,
                parent_style.rare.as_ref().and_then(|rare| rare.block_align),
                parent.has(FRAME_TOP_OPEN),
            )
        };
        let used = resolve_in(style, parent_width, parent_height, parent_dir, align);
        let auto_inline = style.width.is_auto();
        let clear = style.clear;
        let edges = crate::fc::block::resolve_edges(
            style,
            parent_width,
            WritingMode::HorizontalTb,
            parent_dir,
        );
        let margins = (
            edges.logical.margin.inline_start.unwrap_or(0.0),
            edges.logical.margin.inline_end.unwrap_or(0.0),
        );
        let (start, end) = (
            edges.logical.margin.inline_start,
            edges.logical.margin.inline_end,
        );
        let bfc = self.is_bfc(node, self.styles.get(style_id).flags);
        let has_floats = self
            .floats_of(index)
            .is_some_and(|floats| !floats.is_empty() && !floats.has_old());
        let fit = if bfc && auto_inline && has_floats {
            self.block_band(
                index,
                node,
                id,
                BandInput {
                    clear,
                    margin_top: used.margin_top,
                    margins,
                    start,
                    end,
                    parent_width,
                    top_open,
                },
            )
        } else {
            None
        };
        let mut old = match &fit {
            Some(fit) => {
                let space = self.flow_space(index, id, Some(fit.available))?;
                let record = self.records.blocks.len() as u32;
                self.live_at(id, &space, Reason::Block(key), Some(record))?
            }
            None => {
                let record = self.records.blocks.len() as u32;
                self.live_flow(index, id, Reason::Block(key), Some(record))?
            }
        };
        let parent = &self.state.frames[index];
        let inline = match &fit {
            Some(fit) => {
                let at = parent.bfc_top + fit.search;
                let floats = self.floats_of(index)?;
                let (_, ls, le) =
                    floats.band_for_block(at, old.rect.width, old.rect.height, fit.margins);
                match fit.start {
                    Some(_) => ls,
                    None => {
                        let free = (le - ls - old.rect.width).max(0.0);
                        ls + if fit.end.is_none() { free * 0.5 } else { free }
                    }
                }
            }
            None => match parent_dir {
                Direction::Ltr => used.margin_left,
                Direction::Rtl => parent_width - used.margin_left - (used.width + used.edges_x),
            },
        };
        let phys = crate::sweep::flow::physical_x(parent_dir, parent_width, inline, old.rect.width);
        old.rect.x = parent.used.edge_left + phys + used.shift.0;
        Some(old)
    }

    /// The free inline width beside the floats for a block that establishes a context.
    fn block_band(
        &mut self,
        index: usize,
        node: NodeId,
        id: BoxId,
        input: BandInput,
    ) -> Option<BandFit> {
        let BandInput {
            clear,
            margin_top,
            margins,
            start,
            end,
            parent_width,
            top_open,
        } = input;
        self.set_band(index);
        let (bfc_top, cursor, pending, open) = {
            let parent = &self.state.frames[index];
            (parent.bfc_top, parent.cursor, parent.pending, parent.open)
        };
        let mut top_pending = pending;
        top_pending.append_start(self.doc, Some(node), margin_top);
        let closed = open.with(top_pending);
        let top_shift = closed.sum() - open.sum();
        let (clears_open, pre, placed) = {
            let floats = self.floats_of(index)?;
            let clears_open = clear != ClearSide::None && floats.clears_open_of(clear);
            let pre = if clears_open {
                open.with(pending).sum() - open.sum()
            } else {
                cursor + top_pending.sum()
            };
            let mut placed = pre;
            if clear != ClearSide::None && floats.clears_below(clear, bfc_top + pre) {
                placed = floats.clearance_of(clear, bfc_top + pre) - bfc_top;
            }
            (clears_open, pre, placed)
        };
        let has_clearance = clears_open || placed > pre;
        let search = if top_open && !has_clearance {
            top_shift
        } else {
            placed
        };
        let top_margin = if clears_open {
            open.with(pending).sum()
        } else {
            closed.sum()
        };
        if top_open {
            self.floats_of_mut(index)?.move_open_floats(top_margin);
        }
        let full = (parent_width - margins.0 - margins.1).max(0.0);
        let probe = self.flow_space(index, id, Some(full))?;
        self.tally_old("band", id, || "height".to_string());
        let height = {
            let mut ctx = self.context();
            ctx.probe(id, &probe)
                .block_size(WritingMode::HorizontalTb)
                .max(1.0)
        };
        let floats = self.floats_of(index)?;
        let (_, ls, le) = floats.band_for_block(bfc_top + search, 0.0, height, margins);
        let available = le - ls + margins.0 + margins.1;
        Some(BandFit {
            available,
            search,
            margins,
            start,
            end,
        })
    }

    pub(in crate::sweep) fn live_lines(
        &mut self,
        index: usize,
        first: Option<NodeId>,
        all: bool,
        why: Reason,
        stop: Option<BoxId>,
        propagate: bool,
    ) -> Option<Island> {
        if matches!(why, Reason::Float | Reason::Floated) {
            return None;
        }
        let node = self.state.frames[index].node;
        if propagate {
            return self.live_lines_floats(index, node, first, all, why, stop);
        }
        let id = self.islands.layout.box_id(node)?;
        let record = Some(self.state.frames[index].record);
        if all && index == 0 {
            let space = self
                .work
                .roots
                .last()
                .cloned()
                .or_else(|| self.page_space())?;
            self.live_at(id, &space, why, record)
        } else if all {
            self.live_flow(index - 1, id, why, record)
        } else {
            let run = self.run_box(id, first, stop)?;
            self.live_flow(index, run, why, record)
        }
    }

    /// Lay out one block's lines in the old engine and keep the floats it places in the context.
    fn live_lines_floats(
        &mut self,
        index: usize,
        node: NodeId,
        first: Option<NodeId>,
        all: bool,
        why: Reason,
        stop: Option<BoxId>,
    ) -> Option<Island> {
        let context = self.state.frames[index].context as usize;
        if self.floats_of(index).is_none() {
            return None;
        }
        let parent_index = if all { index.checked_sub(1)? } else { index };
        let main = self.islands.layout.box_id(node);
        let using_scratch = main.is_none();
        let mut scratch_root = None;
        if using_scratch {
            let doc = self.doc;
            let boxes = &mut self.work.scratch_boxes;
            *boxes = BoxTree::new();
            boxes.set_auto_skipped(self.islands.layout.boxes.auto_skipped().clone());
            scratch_root = boxes.build_subtree(doc, node, &mut *self.finder.text);
            if scratch_root.is_none() {
                return None;
            }
        }
        let boxes: &BoxTree = if using_scratch {
            &self.work.scratch_boxes
        } else {
            self.islands.layout.boxes
        };
        let root = main.or(scratch_root)?;
        let id = if all {
            root
        } else {
            if using_scratch && stop.is_some() {
                return None;
            }
            find_run_box(boxes, root, first, stop)?
        };
        let space = self.flow_space_in(boxes, parent_index, id, None)?;
        self.tally_old("box", id, || why.key());
        // The layout adds floats to the context, so it takes the space and puts it back.
        let Some(floats) = self.floats_of_mut(index) else {
            return None;
        };
        let mut exclusions = floats.take_exclusions();
        let result = {
            let Sweep {
                doc,
                finder,
                islands,
                work,
                ..
            } = self;
            let boxes = if using_scratch {
                &work.scratch_boxes
            } else {
                islands.layout.boxes
            };
            let mut ctx = LayoutCtx::new(
                Some(*doc),
                boxes,
                &mut *finder.text,
                &mut work.fragments,
                &mut work.cache,
            );
            let mark = ctx.mark();
            ctx.suppress_cache = true;
            let fragment = ctx.layout_child(id, &space, &mut exclusions);
            let result = Island::from_fragment(ctx.fragments, fragment);
            ctx.take_back(mark);
            result
        };
        if using_scratch {
            self.work.scratch_boxes = BoxTree::new();
        }
        self.work.release_scratch();
        if let Some(floats) = self.state.floats.get_mut(context).and_then(|f| f.as_mut()) {
            floats.replace_exclusions(exclusions);
        }
        let result = result?;
        let stats = &mut self.records.stats;
        stats.live += 1;
        *stats.leaves.entry(why.key()).or_default() += 1;
        Some(result)
    }

    /// The space the old engine lays the root box out with, from its style and the viewport.
    fn page_space(&self) -> Option<ConstraintSpace> {
        let frame = self.state.frames.first()?;
        let style = &self.styles.get(frame.style).style;
        let viewport = self.doc.viewport();
        let mut space = ConstraintSpace::for_viewport(
            viewport.width,
            viewport.height,
            WritingMode::HorizontalTb,
            style.direction,
            self.doc.is_quirks_mode(),
        );
        let vh = viewport.height.max(1.0);
        space.keep_inline_band = (-2.0 * vh, 3.0 * vh);
        Some(space)
    }

    pub(in crate::sweep) fn live_cut(&mut self, index: usize, why: Reason) -> Option<Island> {
        let frame = &self.state.frames[index];
        let id = self.islands.layout.box_id(frame.node)?;
        let record = frame.record;
        let old = self.live_flow(index.checked_sub(1)?, id, why, Some(record))?;
        let start = self.work.open.last()?.start;
        self.records.rollback(start);
        self.records.blocks.get_mut(record)?.flags |= RECORD_ISLAND;
        let frame = &mut self.state.frames[index];
        frame.first_baseline = old.first_baseline;
        frame.last_baseline = old.last_baseline;
        frame.reach = (0.0, old.rect.height);
        Some(old)
    }

    /// Leave a block whose lines hold floats to the old engine as an island, and keep the
    /// exclusions those floats add to the context. False when the block cannot be cut that way.
    pub(in crate::sweep) fn cut_float_run(&mut self, index: usize) -> bool {
        if index == 0 {
            return false;
        }
        let (node, record, is_bfc, float_start, bfc_top) = {
            let frame = &self.state.frames[index];
            (
                frame.node,
                frame.record,
                frame.has(FRAME_BFC),
                frame.float_start,
                frame.bfc_top,
            )
        };
        if !is_bfc {
            let Some(floats) = self.floats_of(index) else {
                return false;
            };
            let prefix = float_start.min(floats.len());
            if !floats.ends_above_before(prefix, bfc_top) {
                return false;
            }
        }
        let Some(id) = self.islands.layout.box_id(node) else {
            return false;
        };
        let Some(space) = self.flow_space(index - 1, id, None) else {
            return false;
        };
        let mut exclusions = ExclusionSpace::new();
        if !is_bfc {
            if let Some(floats) = self.floats_of(index) {
                let prefix = float_start.min(floats.len());
                if let Some(kept) = floats.exclusions().get(..prefix) {
                    for exclusion in kept {
                        exclusions.add_float(*exclusion);
                    }
                }
            }
        }
        self.tally_old("box", id, || Reason::FloatInText.key());
        let old = {
            let mut ctx = self.context();
            let mark = ctx.mark();
            ctx.suppress_cache = true;
            let fragment = ctx.layout_child(id, &space, &mut exclusions);
            let result = Island::from_fragment(ctx.fragments, fragment);
            ctx.take_back(mark);
            result
        };
        self.work.release_scratch();
        let Some(old) = old else {
            return false;
        };
        if !is_bfc && !exclusions.is_settled() {
            return false;
        }
        let Some(start) = self.work.open.last().map(|open| open.start) else {
            return false;
        };
        self.records.rollback(start);
        self.records.note_leaf_space(record, id, &space);
        if let Some(block) = self.records.blocks.get_mut(record) {
            block.flags |= RECORD_ISLAND;
        }
        let frame = &mut self.state.frames[index];
        frame.next = None;
        frame.old_height = Some(old.rect.height);
        frame.flags |= FRAME_SOLID;
        frame.flags &= !(FRAME_TOP_OPEN | FRAME_MARKER);
        frame.pending = Strut::of(old.margin_bottom);
        frame.used.margin_bottom = old.margin_bottom;
        frame.first_baseline = old.first_baseline;
        frame.last_baseline = old.last_baseline;
        frame.reach = (0.0, old.rect.height);
        if !frame.has(FRAME_PLACED) {
            frame.collapsed_top = Strut::of(old.margin_top);
        }
        let exclusions = if is_bfc {
            ExclusionSpace::new()
        } else {
            exclusions
        };
        if let Some(floats) = self.floats_of_mut(index) {
            floats.adopt(exclusions);
        }
        self.settle(index, None);
        true
    }
}

/// The anonymous block child of `parent` whose lines start at `first`.
fn find_run_box(
    boxes: &BoxTree,
    parent: BoxId,
    first: Option<NodeId>,
    stop: Option<BoxId>,
) -> Option<BoxId> {
    let mut next = boxes.get(parent)?.first_child;
    while let Some(id) = next {
        if Some(id) == stop {
            break;
        }
        let node = boxes.get(id)?;
        next = node.next_sibling;
        if node.kind != BoxKind::AnonymousBlock {
            continue;
        }
        let start = node.first_child.and_then(|child| boxes.get(child));
        if start.is_some_and(|start| start.node_id == first) {
            return Some(id);
        }
    }
    None
}

#[derive(Clone, Copy)]
pub(in crate::sweep) struct Child<'a> {
    pub id: BoxId,
    pub node: &'a BoxNode,
    pub style: &'a BoxStyle,
    pub(super) order: usize,
}

pub(in crate::sweep) fn children<'a>(
    boxes: &'a BoxTree,
    parent: BoxId,
    out: &mut Vec<Child<'a>>,
) -> Option<usize> {
    out.clear();
    for (order, id) in boxes.children(parent).enumerate() {
        let node = boxes.get(id)?;
        out.push(Child {
            id,
            node,
            style: boxes.style_by_id(node.style_id),
            order,
        });
    }
    let key = |c: &Child<'_>| {
        if is_oof(c.style) {
            (true, 0)
        } else {
            (false, c.style.order())
        }
    };
    let order = stable_order(out, &mut |a, b| key(a).cmp(&key(b)));
    apply_order(out, order);
    Some(out.partition_point(|c| !is_oof(c.style)))
}

impl Items<'_, '_, '_> {
    pub(super) fn positioned(&mut self, positions: impl Iterator<Item = OofStaticPosition>) {
        let children = &self.children[self.live.len()..];
        for (child, position) in children.iter().zip(positions) {
            if let Some(node) = child.node.node_id {
                let is_fixed = child.style.position == crate::style_extract::PositionKind::Fixed;
                let block = self.sweep.resolve_cb_for(node, is_fixed, self.parent);
                self.sweep.records.push_positioned(PositionedRecord {
                    node,
                    block,
                    paragraph: NO_RECORD,
                    line: 0,
                    offset: 0.0,
                    position: Some(position),
                    origin: self.parent,
                    logical: false,
                    done: false,
                    next: NO_RECORD,
                });
            }
        }
    }

    pub(super) fn widths(&mut self, i: usize, space: &ConstraintSpace) -> Option<(f32, f32)> {
        let child = self.children[i];
        let sweep = &mut self.sweep;
        sweep.records.stats.intrinsic += 1;
        if let Some(size) = child_widths(sweep, child, space) {
            return Some(size);
        }
        sweep.records.stats.live_intrinsic += 1;
        sweep.tally_old("widths", child.id, || format!("{:?}", child.node.kind));
        None
    }
}

impl Sweep<'_, '_> {
    pub(super) fn block_item(
        &mut self,
        node: NodeId,
        style: u32,
        parent: u32,
        used: Used,
        space: &ConstraintSpace,
    ) -> Result<u32, String> {
        self.nested_space(node, style, parent, used, space)
    }

    pub(in crate::sweep) fn nested_space(
        &mut self,
        node: NodeId,
        style: u32,
        parent: u32,
        used: Used,
        space: &ConstraintSpace,
    ) -> Result<u32, String> {
        let depth = self.work.roots.len();
        self.work.roots.push(space.clone());
        let result = self.nested(node, style, parent, used);
        self.work.roots.truncate(depth);
        result
    }

    pub(super) fn text_item(
        &mut self,
        child: Child<'_>,
        parent: u32,
        used: Used,
        space: &ConstraintSpace,
    ) -> Answer {
        let block = self.records.blocks.len();
        *self
            .records
            .stats
            .leaves
            .entry("text".to_string())
            .or_default() += 1;
        self.tally_old("item", child.id, || "text".to_string());
        let answer = self.leaf(child, parent, space);
        if let Some(root) = self.records.blocks.get_mut(block) {
            if child.node.node_id.is_some() {
                root.flags &= !RECORD_ISLAND;
            }
        }
        if let (Some(first), Some(cold)) = (child.node.node_id, self.records.blocks.cold(block)) {
            self.records.paragraphs.push(ParagraphRecord {
                block,
                first,
                lines: 0,
                y: used.edge_top,
                height: (answer.size.block - used.edges_y).max(0.0),
                first_baseline: cold.first_baseline,
                last_top: 0.0,
                last_ascent: cold.last_baseline,
                widths: [used.width; 2],
            });
        }
        answer
    }

    pub(super) fn leaf(
        &mut self,
        child: Child<'_>,
        parent: u32,
        space: &ConstraintSpace,
    ) -> Answer {
        self.records.stats.live += 1;
        let answer = probe(&mut self.context(), child, space);
        let island = Island {
            first_baseline: answer.size.first.unwrap_or(NO_BASELINE),
            last_baseline: answer.size.last.unwrap_or(NO_BASELINE),
            ..Island::default()
        };
        if let Some(root) = self.records.blocks.get(parent) {
            let node = child.node.node_id.unwrap_or(root.node);
            let id = self.push_island_at(parent, node, &island);
            if let Some(leaf) = self.records.blocks.get_mut(id) {
                leaf.width = answer.inline;
                if child.node.node_id.is_none() {
                    leaf.flags |= RECORD_ANONYMOUS;
                }
            }
            self.records.note_leaf_space(id, child.id, space);
        }
        answer
    }

    pub(super) fn context(&mut self) -> LayoutCtx<'_> {
        LayoutCtx::new(
            Some(self.doc),
            self.islands.layout.boxes,
            self.finder.text,
            &mut self.work.fragments,
            &mut self.work.cache,
        )
    }

    /// A layout context and the width store, borrowed from different fields.
    pub(in crate::sweep) fn context_and_store(
        &mut self,
    ) -> (LayoutCtx<'_>, &mut crate::sweep::width_store::WidthStore) {
        let doc = self.doc;
        let boxes = self.islands.layout.boxes;
        let text = &mut *self.finder.text;
        let store = &mut *self.store;
        let ctx = LayoutCtx::new(
            Some(doc),
            boxes,
            text,
            &mut self.work.fragments,
            &mut self.work.cache,
        );
        (ctx, store)
    }
}

/// The widths of a child that the sweep can measure itself: a replaced box or a plain block.
pub(super) fn child_widths<'a, 'r>(
    sweep: &mut Sweep<'a, 'r>,
    child: Child<'a>,
    space: &ConstraintSpace,
) -> Option<(f32, f32)> {
    if let (BoxKind::Replaced, Some(node)) = (child.node.kind, child.node.node_id) {
        if let Ok(meta) = super::replaced::meta(sweep.doc, node, child.style, sweep.finder.text) {
            return Some(super::replaced::intrinsic(child.style, &meta, space));
        }
    }
    if let (BoxKind::Block, Some(node)) = (child.node.kind, child.node.node_id) {
        let layout = sweep.islands.layout;
        let store = &mut *sweep.store;
        let containers = &mut sweep.work.containers;
        let table_columns = &mut sweep.work.table_columns;
        if let Ok(size) = intrinsic::widths_with(
            sweep.doc,
            sweep.styles,
            sweep.finder,
            store,
            Some(intrinsic::Host {
                layout,
                containers,
                table_columns: Some(table_columns),
            }),
            node,
            space,
        ) {
            return Some((size.min_content, size.max_content));
        }
    }
    None
}

pub(super) fn probe(ctx: &mut LayoutCtx<'_>, child: Child<'_>, space: &ConstraintSpace) -> Answer {
    let m = ctx.probe(child.id, space);
    let mode = WritingMode::HorizontalTb;
    Answer {
        inline: m.inline_size(mode),
        size: ItemSize {
            block: m.block_size(mode),
            first: m.block_baseline(mode, false),
            last: m.block_baseline(mode, true),
        },
        reads_height: true,
    }
}
