// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Place out-of-flow boxes when their containing block has its final size. Positioned block
//! records stand at the back of the containing block's range, behind its flow children, and
//! carry RECORD_POSITIONED: flow reads, children() and the flow's reach skip them; only the
//! containing block and readers of the whole tree (the probe, geometry) see them.

use wave_dom::{Document, NodeId};

use super::flow::{resolve, Used};
use super::island::Reason;
use super::positioned::{place, Input, Refusal, Sizes};
use super::record::{
    BlockCold, BlockRecord, Origin, PositionedRecord, NO_BASELINE, NO_RECORD, RECORD_CUT,
    RECORD_ISLAND, RECORD_POSITIONED,
};
use super::replaced;
use super::styles::Role;
use super::walk::nested::Mark;
use super::walk::Sweep;
use crate::box_tree::BoxKind;
use crate::context::{ConstraintSpace, OofStaticPosition};
use crate::fc::replaced_oof::child_constraint_space;
use crate::fc::LayoutCtx;
use crate::fragment::{FragmentTree, LayoutCache};
use crate::geometry::{Direction, LogicalPoint, PhysicalRect, PhysicalSize, WritingMode};
use crate::style_extract::{BoxStyle, DisplayMode, PositionKind, TextAlign};
use crate::BoxId;

fn same_bits(inline: f32, block: Option<f32>, other: f32, other_block: Option<f32>) -> bool {
    inline.to_bits() == other.to_bits() && block.map(f32::to_bits) == other_block.map(f32::to_bits)
}

fn dom_parent(doc: &Document, node: NodeId) -> Option<NodeId> {
    doc.links(node).and_then(|links| links.parent)
}

fn is_cb_style(style: &BoxStyle, is_fixed: bool) -> bool {
    if is_fixed {
        style.is_fixed_cb()
    } else {
        style.is_abs_cb()
    }
}

fn refusal_key(reason: Refusal) -> &'static str {
    match reason {
        Refusal::Vertical => "vertical",
        Refusal::Anchor => "anchor",
        Refusal::Alignment => "alignment",
        Refusal::InlineCb => "inlineCb",
        Refusal::Multicol => "multicol",
    }
}

fn used_for(style: &BoxStyle, cb: PhysicalRect, inline: f32, block: Option<f32>) -> Used {
    let mut used = resolve(style, cb.width.max(0.0), Some(cb.height.max(0.0)));
    used.width = inline;
    used.height = block;
    used.pct_height = block.or(Some(cb.height.max(0.0)));
    used.fill = None;
    if block.is_some() {
        used.min_height = 0.0;
        used.max_height = f32::INFINITY;
    }
    used
}

fn positioned_space(
    cb: PhysicalRect,
    style: &BoxStyle,
    inline: f32,
    block: Option<f32>,
) -> ConstraintSpace {
    let mut space = child_constraint_space(cb, style, Some(inline), block, block.is_some());
    let cb_block = if style.writing_mode.is_vertical() {
        cb.width
    } else {
        cb.height
    };
    space.pct_block = space.pct_block.or(Some(cb_block));
    space.keep_inline_band = (f32::MIN, f32::INFINITY);
    space
}

#[derive(Clone, Copy)]
struct OldProbe {
    size: PhysicalSize,
    first: Option<f32>,
    last: Option<f32>,
}

fn probe_old(sweep: &mut Sweep<'_, '_>, id: BoxId, space: &ConstraintSpace) -> Option<OldProbe> {
    sweep.tally_old("positioned", id, || "probe".to_string());
    let mut fragments = FragmentTree::new();
    let mut cache = LayoutCache::new();
    let mut ctx = LayoutCtx::new(
        Some(sweep.doc),
        sweep.islands.layout.boxes,
        sweep.finder.text,
        &mut fragments,
        &mut cache,
    );
    ctx.suppress_cache = true;
    let probed = ctx.probe(id, space);
    Some(OldProbe {
        size: probed.size,
        first: probed.first_baseline,
        last: probed.last_baseline,
    })
}

#[derive(Clone, Copy)]
struct Kept {
    start: Mark,
    record: u32,
    inline: f32,
    block: Option<f32>,
    out_of_flow: usize,
}

struct Answers<'s, 'a, 'r> {
    sweep: &'s mut Sweep<'a, 'r>,
    node: NodeId,
    style_id: u32,
    style: &'s BoxStyle,
    cb: PhysicalRect,
    parent: u32,
    kept: Option<Kept>,
    probe: Option<(f32, Option<f32>, Option<OldProbe>)>,
}

impl Sizes for Answers<'_, '_, '_> {
    fn intrinsic(&mut self) -> (f32, f32) {
        let mode = self.style.writing_mode;
        let (cb_w, cb_h) = (self.cb.width.max(0.0), self.cb.height.max(0.0));
        let mut space =
            ConstraintSpace::for_viewport(cb_w, cb_h, mode, self.style.direction, false);
        let inline_cb = if mode.is_vertical() { cb_h } else { cb_w };
        space.pct_inline = Some(inline_cb);
        space.fixed_inline = Some(inline_cb);
        let sizes = self.sweep.intrinsic_widths(self.node, &space);
        (sizes.min_content, sizes.max_content)
    }

    fn at(&mut self, inline: f32, block: Option<f32>) -> PhysicalSize {
        if let Some(kept) = self.kept.take() {
            self.sweep.records.rollback(kept.start);
        }
        let used = used_for(self.style, self.cb, inline, block);
        let start = self.sweep.records.mark();
        let out_of_flow = self.sweep.records.positioned.len();
        let paragraphs = self.sweep.records.paragraphs.len();
        let space = positioned_space(self.cb, self.style, inline, block);
        // Asked once per box, and the answer is nearly always its layout on the page. A trial would
        // leave items without records, and the box would be laid out again.
        let incomplete = std::mem::take(&mut self.sweep.work.incomplete);
        let result = if self.sweep.depth >= 63 {
            Err("depth".to_string())
        } else {
            self.sweep
                .nested_space(self.node, self.style_id, self.parent, used, &space)
        };
        let complete = !std::mem::replace(&mut self.sweep.work.incomplete, incomplete);
        if let Ok(record) = result {
            let size = self
                .sweep
                .records
                .blocks
                .get(record)
                .map(|root| PhysicalSize {
                    width: root.width,
                    height: root.height,
                })
                .unwrap_or_default();
            if complete {
                self.kept = Some(Kept {
                    start,
                    record,
                    inline,
                    block,
                    out_of_flow,
                });
                return size;
            }
            let has_lines = self.sweep.records.paragraphs.len() > paragraphs;
            self.sweep.records.rollback(start);
            if !has_lines {
                return size;
            }
        } else {
            self.sweep.records.rollback(start);
        }
        self.old_probe(inline, block)
            .map(|probed| probed.size)
            .unwrap_or_default()
    }
}

impl Answers<'_, '_, '_> {
    fn old_probe(&mut self, inline: f32, block: Option<f32>) -> Option<OldProbe> {
        if let Some((i, b, probed)) = self.probe {
            if same_bits(i, b, inline, block) {
                return probed;
            }
        }
        let space = positioned_space(self.cb, self.style, inline, block);
        let probed = self
            .sweep
            .islands
            .layout
            .box_id(self.node)
            .and_then(|id| probe_old(self.sweep, id, &space));
        self.probe = Some((inline, block, probed));
        probed
    }
}

impl Sweep<'_, '_> {
    /// The containing block record of an out-of-flow box, found through the DOM ancestors and
    /// the record chain from `start`.
    #[cold]
    #[inline(never)]
    pub(in crate::sweep) fn resolve_cb_for(
        &mut self,
        node: NodeId,
        is_fixed: bool,
        start: u32,
    ) -> u32 {
        let root = self.cb_chain_root(start);
        let mut ancestor = dom_parent(self.doc, node);
        while let Some(ancestor_node) = ancestor {
            if self.cb_establishes(ancestor_node, is_fixed) {
                return self.cb_chain_record(start, ancestor_node).unwrap_or(root);
            }
            ancestor = dom_parent(self.doc, ancestor_node);
        }
        root
    }

    /// The outermost record of the chain that a record belongs to. Walking the chain costs
    /// nothing to keep, where a list of it would be one allocation per positioned box.
    fn cb_chain_root(&self, start: u32) -> u32 {
        let (mut root, mut current) = (start, start);
        while current != NO_RECORD {
            root = current;
            let Some(block) = self.records.blocks.get(current) else {
                break;
            };
            current = block.parent;
        }
        root
    }

    /// The record of a node in the chain that a record belongs to, nearest to it first.
    fn cb_chain_record(&self, start: u32, node: NodeId) -> Option<u32> {
        let mut current = start;
        while current != NO_RECORD {
            let block = self.records.blocks.get(current)?;
            if block.node == node {
                return Some(current);
            }
            current = block.parent;
        }
        None
    }

    /// Record an out-of-flow box that waits for its containing block.
    #[cold]
    #[inline(never)]
    pub(in crate::sweep) fn note_positioned(
        &mut self,
        node: NodeId,
        style: u32,
        paragraph: u32,
        line: Option<(u32, f32, OofStaticPosition)>,
    ) {
        let Some(frame) = self.state.frames.last().copied() else {
            return;
        };
        let origin = frame.record;
        let is_fixed = self.styles.get(style).style.position == PositionKind::Fixed;
        let block = self.resolve_cb_for(node, is_fixed, origin);
        let mut position = None;
        let (mut index, mut offset, mut logical) = (0, 0.0, true);
        if paragraph == NO_RECORD {
            let own = &self.styles.get(style).style;
            let point = self.flow_static_position(&frame, own);
            position = Some(OofStaticPosition {
                x: point.0,
                y: point.1,
                ..OofStaticPosition::default()
            });
        } else if let Some((at, along, pos)) = line {
            index = at;
            offset = along;
            position = Some(pos);
            logical = false;
        }
        self.records.push_positioned(PositionedRecord {
            node,
            block,
            paragraph,
            line: index,
            offset,
            position,
            origin,
            logical,
            done: false,
            next: NO_RECORD,
        });
    }

    /// The logical static position in the border box of the block that holds the flow position.
    #[cold]
    #[inline(never)]
    fn flow_static_position(&self, frame: &super::flow::Frame, own: &BoxStyle) -> (f32, f32) {
        let index = self.state.frames.len().saturating_sub(1);
        let dir = self.styles.get(frame.style).style.direction;
        let used = frame.used;
        let inline_start = if dir == Direction::Ltr {
            used.edge_left
        } else {
            used.edges_x - used.edge_left
        };
        let mut inline = inline_start;
        if own.original_inline_level() {
            let (local_start, local_end) = match self.floats_of(index) {
                Some(floats) if !floats.is_empty() && !floats.has_old() => {
                    let bfc_block = frame.bfc_top + frame.cursor + frame.pending.sum();
                    floats.band(bfc_block, 1.0)
                }
                _ => (0.0, used.width),
            };
            let local_start = local_start.clamp(0.0, used.width);
            let local_end = local_end.clamp(local_start, used.width);
            let indent = if frame.cursor == 0.0 {
                own.text_indent().resolve_or_zero(Some(used.width))
            } else {
                0.0
            };
            let free = (local_end - local_start - indent).max(0.0);
            let align = match own.text_align {
                TextAlign::Center => free * 0.5,
                TextAlign::End => free,
                TextAlign::Left if dir == Direction::Rtl => free,
                TextAlign::Right if dir == Direction::Ltr => free,
                _ => 0.0,
            };
            inline = inline_start + local_start + indent + align;
        }
        let block = used.edge_top
            + frame.cursor
            + if frame.has(super::flow::FRAME_TOP_OPEN) {
                0.0
            } else {
                frame.pending.sum()
            };
        (inline, block)
    }

    /// Place the boxes that wait for the containing block `record`, in the order they were found.
    pub(in crate::sweep) fn place_in_cb(&mut self, record: u32, establishes: bool) {
        if self.records.positioned_waiting.is_empty() || !self.records.waiting_positioned(record) {
            return;
        }
        self.place_waiting_in_cb(record, establishes);
    }

    #[cold]
    #[inline(never)]
    fn place_waiting_in_cb(&mut self, record: u32, establishes: bool) {
        if self.work.trial {
            self.work.incomplete = true;
            return;
        }
        let Some(block) = self.records.blocks.get(record).copied() else {
            return;
        };
        let is_root = block.parent == NO_RECORD;
        if !is_root && !establishes {
            return;
        }
        if block.flags & (RECORD_CUT | RECORD_ISLAND) != 0 {
            return;
        }
        loop {
            let mut head = self.records.take_positioned(record);
            if head == NO_RECORD {
                break;
            }
            let mut previous = NO_RECORD;
            while head != NO_RECORD {
                let next = self
                    .records
                    .positioned
                    .get_mut(head as usize)
                    .map(|position| {
                        let next = position.next;
                        position.next = previous;
                        next
                    })
                    .unwrap_or(NO_RECORD);
                previous = head;
                head = next;
            }
            while previous != NO_RECORD {
                let Some(entry) = self.records.positioned.get_mut(previous as usize) else {
                    break;
                };
                entry.done = true;
                let position = *entry;
                previous = position.next;
                self.place_one(record, position);
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn cb_geometry(
        &mut self,
        cb_record: u32,
        is_fixed: bool,
    ) -> Option<(PhysicalRect, WritingMode, Direction, wave_dom::NodeId)> {
        let block = *self.records.blocks.get(cb_record)?;
        let el = self.doc.element(block.node)?;
        let style_id = self.styles.of(el)?;
        let entry = self.styles.get(style_id);
        let style = &entry.style;
        let establishes = is_cb_style(style, is_fixed);
        let (mode, dir) = (style.writing_mode, style.direction);
        let rect = if establishes {
            let border = style.border.map(|v| v.max(0.0));
            PhysicalRect {
                x: border[3],
                y: border[0],
                width: (block.width - border[3] - border[1]).max(0.0),
                height: (block.height - border[0] - border[2]).max(0.0),
            }
        } else {
            let mut root = cb_record;
            loop {
                let current = self.records.blocks.get(root)?;
                if current.parent == NO_RECORD {
                    break;
                }
                root = current.parent;
            }
            let root_block = *self.records.blocks.get(root)?;
            let rounded = root_block.rounded(Origin::default()).0;
            let viewport = self.doc.viewport();
            PhysicalRect {
                x: -rounded.x,
                y: -rounded.y,
                width: self.viewport_width(),
                height: viewport.height,
            }
        };
        Some((rect, mode, dir, block.node))
    }

    #[cold]
    #[inline(never)]
    fn cb_establishes(&mut self, node: NodeId, is_fixed: bool) -> bool {
        let Some(el) = self.doc.element(node) else {
            return false;
        };
        let Some(id) = self.styles.of(el) else {
            return false;
        };
        let style = &self.styles.get(id).style;
        !matches!(style.display, DisplayMode::None | DisplayMode::Contents)
            && is_cb_style(style, is_fixed)
    }

    /// Whether an inline containing block or a multicol ancestor sits between `node` and the root.
    #[cold]
    #[inline(never)]
    fn ancestor_flags(&mut self, node: NodeId, cb_node: NodeId, is_fixed: bool) -> (bool, bool) {
        let (mut inline_cb, mut multicol) = (false, false);
        let mut past_cb = false;
        let mut first = true;
        let mut current = Some(node);
        while let Some(ancestor) = current {
            if let Some(el) = self.doc.element(ancestor) {
                if let Some(id) = self.styles.of(el) {
                    let entry = self.styles.get(id);
                    if !matches!(entry.role, Role::Contents | Role::None)
                        && entry.style.is_multicol()
                    {
                        multicol = true;
                    }
                    if !first
                        && !past_cb
                        && ancestor != cb_node
                        && !matches!(
                            entry.style.display,
                            DisplayMode::None | DisplayMode::Contents
                        )
                        && is_cb_style(&entry.style, is_fixed)
                    {
                        inline_cb = true;
                    }
                }
            }
            if !first && ancestor == cb_node {
                past_cb = true;
            }
            first = false;
            current = dom_parent(self.doc, ancestor);
        }
        (inline_cb, multicol)
    }

    #[cold]
    #[inline(never)]
    fn static_position(
        &mut self,
        cb_record: u32,
        position: &PositionedRecord,
        style: &BoxStyle,
    ) -> Option<OofStaticPosition> {
        let stored = position.position.unwrap_or_default();
        let mut offset = (0.0, 0.0);
        if position.origin != NO_RECORD && position.origin != cb_record {
            let mut current = position.origin;
            while current != cb_record {
                let block = self.records.blocks.get(current)?;
                offset.0 += block.x;
                offset.1 += block.y;
                if block.parent == NO_RECORD {
                    return None;
                }
                current = block.parent;
            }
        }
        if !position.logical {
            return Some(OofStaticPosition {
                x: stored.x + offset.0,
                y: stored.y + offset.1,
                x_center: stored.x_center.map(|x| x + offset.0),
                y_center: stored.y_center.map(|y| y + offset.1),
                ..stored
            });
        }
        let origin_block = *self.records.blocks.get(position.origin)?;
        let origin_style = self
            .doc
            .element(origin_block.node)
            .and_then(|el| self.styles.of(el))
            .map(|id| {
                let entry = self.styles.get(id);
                (entry.style.writing_mode, entry.style.direction)
            });
        let (mode, dir) = origin_style.unwrap_or((WritingMode::HorizontalTb, Direction::Ltr));
        let point = LogicalPoint {
            inline: stored.x,
            block: stored.y,
        };
        let container = PhysicalSize {
            width: origin_block.width,
            height: origin_block.height,
        };
        let mut local = OofStaticPosition::at_start(point, container, mode, dir);
        crate::fc::replaced_oof::align_static(&mut local, style, mode);
        Some(OofStaticPosition {
            x: local.x + offset.0,
            y: local.y + offset.1,
            x_center: local.x_center.map(|x| x + offset.0),
            y_center: local.y_center.map(|y| y + offset.1),
            ..local
        })
    }

    #[cold]
    #[inline(never)]
    fn place_one(&mut self, cb_record: u32, position: PositionedRecord) {
        let node = position.node;
        let Some(style_id) = self.doc.element(node).and_then(|el| self.styles.of(el)) else {
            self.refuse(cb_record, node, "missing", None);
            return;
        };
        let style = self.styles.get(style_id).style.clone();
        if position.paragraph != NO_RECORD && position.position.is_none() {
            self.refuse(cb_record, node, "line", Some(&style));
            return;
        }

        let is_fixed = style.position == PositionKind::Fixed;
        let Some((cb, cb_mode, cb_direction, cb_node)) = self.cb_geometry(cb_record, is_fixed)
        else {
            self.refuse(cb_record, node, "missing", Some(&style));
            return;
        };
        let (mut inline_cb, multicol) = self.ancestor_flags(node, cb_node, is_fixed);
        if let Some(cb_box) = self.islands.layout.box_id(cb_node) {
            let boxes = self.islands.layout.boxes;
            if boxes.get(cb_box).is_some_and(|b| b.kind == BoxKind::Inline)
                || boxes.split_block_node(cb_box).is_some()
                || boxes.is_split_inline(cb_node)
            {
                inline_cb = true;
            }
        }
        let Some(static_pos) = self.static_position(cb_record, &position, &style) else {
            self.refuse(cb_record, node, "missing", Some(&style));
            return;
        };
        let layout = self.islands.layout;
        let Some(old_box) = layout.box_id(node).and_then(|id| layout.boxes.get(id)) else {
            self.refuse(cb_record, node, "missing", Some(&style));
            return;
        };
        let (kind, old_meta) = (old_box.kind, *layout.boxes.meta_of(old_box));
        let is_replaced = replaced::is_replaced(self.doc, node, &style);
        let meta = if is_replaced {
            let Ok(meta) = replaced::meta(self.doc, node, &style, self.finder.text) else {
                self.refuse(cb_record, node, "replaced", Some(&style));
                return;
            };
            meta
        } else {
            old_meta
        };
        let input = Input {
            style: &style,
            kind,
            meta: &meta,
            cb,
            cb_mode,
            cb_direction,
            static_pos,
            cb_inline_or_split: inline_cb,
            multicol,
        };
        let (result, kept, probe) = {
            let mut answers = Answers {
                sweep: self,
                node,
                style_id,
                style: &style,
                cb,
                parent: cb_record,
                kept: None,
                probe: None,
            };
            let result = place(&input, &mut answers);
            (result, answers.kept, answers.probe)
        };
        match result {
            Err(reason) => {
                if let Some(kept) = kept {
                    self.records.rollback(kept.start);
                }
                self.refuse(cb_record, node, refusal_key(reason), Some(&style));
            }
            Ok(output) => {
                let x = cb.x + output.rect.x;
                let y = cb.y + output.rect.y;
                if is_replaced {
                    self.push_replaced_positioned(cb_record, node, style_id, &style, cb, output);
                    return;
                }
                let probed = probe
                    .and_then(|(i, b, p)| same_bits(i, b, output.inline, output.block).then_some(p))
                    .flatten();
                if let Some(k) = kept {
                    let matches = same_bits(k.inline, k.block, output.inline, output.block);
                    if matches && self.records.positioned.len() == k.out_of_flow {
                        self.set_positioned_root(k.record, x, y, &output);
                        return;
                    }
                    self.records.rollback(k.start);
                }
                let used = used_for(&style, cb, output.inline, output.block);
                let space = positioned_space(cb, &style, output.inline, output.block);
                let result = if self.depth >= 63 {
                    Err("depth".to_string())
                } else {
                    self.nested_space(node, style_id, cb_record, used, &space)
                };
                match result {
                    Ok(record) => self.set_positioned_root(record, x, y, &output),
                    Err(reason) => {
                        self.records
                            .stats
                            .leaf(format!("positioned:innards:{reason}"));
                        self.push_leaf_positioned(cb_record, node, &style, cb, output, probed);
                    }
                }
            }
        }
    }

    fn push_positioned_block(
        &mut self,
        cb_record: u32,
        node: NodeId,
        cb: PhysicalRect,
        (first, last): (Option<f32>, Option<f32>),
        output: &super::positioned::Output,
        flags: u32,
        key: [u32; 2],
    ) -> u32 {
        let (x, y) = (cb.x + output.rect.x, cb.y + output.rect.y);
        let (width, height) = (output.rect.width, output.rect.height);
        let end = self.records.blocks.len() + 1;
        self.records.blocks.push(
            BlockRecord {
                node,
                parent: cb_record,
                end,
                flags,
                x,
                y,
                width,
                height,
            },
            BlockCold {
                first_baseline: first.unwrap_or(NO_BASELINE),
                last_baseline: last.unwrap_or(NO_BASELINE),
                margin_top: output.margin_top,
                margin_bottom: output.margin_bottom,
                reach_top: 0.0,
                reach_bottom: height,
                key,
            },
        )
    }

    fn push_replaced_positioned(
        &mut self,
        cb_record: u32,
        node: NodeId,
        style_id: u32,
        style: &BoxStyle,
        cb: PhysicalRect,
        output: super::positioned::Output,
    ) {
        let size = PhysicalSize {
            width: output.rect.width,
            height: output.rect.height,
        };
        let (first, last) = crate::fc::replaced_oof::replaced_baselines_at(
            Some(self.doc),
            Some(node),
            style,
            Some(cb.width.max(0.0)),
            size,
            self.finder.text,
        );
        let hash = self.styles.get(style_id).hash
            ^ u64::from(size.width.to_bits()).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let key = [hash as u32, (hash >> 32) as u32];
        self.push_positioned_block(
            cb_record,
            node,
            cb,
            (first, last),
            &output,
            RECORD_POSITIONED,
            key,
        );
    }

    fn set_positioned_root(
        &mut self,
        record: u32,
        x: f32,
        y: f32,
        output: &super::positioned::Output,
    ) {
        if let Some(root) = self.records.blocks.get_mut(record) {
            root.x = x;
            root.y = y;
            root.flags |= RECORD_POSITIONED;
        }
        if let Some(cold) = self.records.blocks.cold_mut(record) {
            cold.margin_top = output.margin_top;
            cold.margin_bottom = output.margin_bottom;
        }
    }

    fn push_leaf_positioned(
        &mut self,
        cb_record: u32,
        node: NodeId,
        style: &BoxStyle,
        cb: PhysicalRect,
        output: super::positioned::Output,
        probed: Option<OldProbe>,
    ) {
        let space = positioned_space(cb, style, output.inline, output.block);
        let probed = probed.or_else(|| {
            self.islands
                .layout
                .box_id(node)
                .and_then(|id| probe_old(self, id, &space))
        });
        let (first, last) = probed.map_or((None, None), |p| (p.first, p.last));
        let record = self.push_positioned_block(
            cb_record,
            node,
            cb,
            (first, last),
            &output,
            RECORD_POSITIONED | RECORD_ISLAND,
            [0; 2],
        );
        if let Some(id) = self.islands.layout.box_id(node) {
            self.records.note_leaf_space(record, id, &space);
        }
    }

    #[cold]
    #[inline(never)]
    fn refuse(&mut self, cb_record: u32, node: NodeId, reason: &str, style: Option<&BoxStyle>) {
        self.records.stats.leaf(format!("positioned:{reason}"));
        let is_fixed = style.is_some_and(|s| s.position == PositionKind::Fixed);
        let mut leaf = None;
        let old = style
            .and_then(|style| {
                let (cb, _, _, _) = self.cb_geometry(cb_record, is_fixed)?;
                let id = self.islands.layout.box_id(node)?;
                let space = positioned_space(cb, style, cb.width.max(0.0), Some(cb.height));
                let mut island = self.live_at(id, &space, Reason::Positioned, None)?;
                island.rect.x += cb.x;
                island.rect.y += cb.y;
                leaf = Some((id, space));
                Some(island)
            })
            .unwrap_or_default();
        let record = self.push_island_at(cb_record, node, &old);
        if let Some((id, space)) = leaf {
            self.records.note_leaf_space(record, id, &space);
        }
        if let Some(block) = self.records.blocks.get_mut(record) {
            block.flags |= RECORD_POSITIONED;
        }
    }
}
