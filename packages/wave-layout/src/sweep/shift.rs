// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Rule 2 when an edited paragraph changes height: shift its later siblings in place.

use smallvec::SmallVec;
use style::selector_parser::PseudoElement;
use wave_dom::{Document, NodeId};

use super::flat;
use super::flow::{resolve_in, Strut, Used};
use super::record::{
    BlockCold, BlockRecord, ParagraphRecord, NO_BASELINE, NO_RECORD, RECORD_FLOATED, RECORD_THROUGH,
};
use super::styles::{Role, Styles, STYLE_BFC, STYLE_PLACES_ITEMS, STYLE_SCROLLS};
use super::update::{
    chain_ids, check_block, check_island, check_positioned, collect_children, ending,
    positioned_checks, write_patches, ChangedParagraph, Patches, PositionedInfo,
};
use super::walk::Records;
use crate::geometry::Direction;
use crate::style_extract::{AlignValue, DisplayMode, LengthPctAuto};

struct ChainInfo {
    id: u32,
    node: NodeId,
    used: Used,
    dir: Direction,
    align: Option<AlignValue>,
    bfc: bool,
    hides: bool,
    style_flags: u8,
}

#[derive(Clone, Copy)]
enum Change<'a> {
    Paragraph(&'a ChangedParagraph),
    Block(&'a BlockRecord, &'a BlockCold),
    /// A new last child at the block record range start..end.
    List(u32, u32),
    /// A removed last child, kept for the old flow state.
    Removed(&'a BlockRecord, &'a BlockCold),
}

#[derive(Clone, Copy, Default)]
struct FlowState {
    cursor: f32,
    pending: Strut,
    top_open: bool,
}

#[derive(Clone, Copy)]
enum First {
    Exact(f32),
    Old,
}

#[derive(Clone, Copy)]
enum Last {
    Exact(f32),
    Old,
    Unknown,
    Block(u32, f32),
}

/// Shift the paragraph's block and each ancestor, refusing anything not plain flow.
pub(super) fn propagate<'d>(
    records: &Records,
    doc: &'d Document,
    styles: &mut Styles<'d>,
    root: u32,
    changed: ChangedParagraph,
) -> Result<Patches, &'static str> {
    propagate_change(records, doc, styles, root, Change::Paragraph(&changed))
}

/// Shift a block whose subtree was laid out again and whose height changed.
pub(super) fn propagate_block<'d>(
    records: &Records,
    doc: &'d Document,
    styles: &mut Styles<'d>,
    root: u32,
    changed: &BlockRecord,
    cold: &BlockCold,
) -> Result<Patches, &'static str> {
    propagate_change(records, doc, styles, root, Change::Block(changed, cold))
}

/// Replay one block's children in place after appending a last child at `added`.
pub(super) fn replay_children<'d>(
    records: &mut Records,
    doc: &'d Document,
    styles: &mut Styles<'d>,
    style: u32,
    used: Used,
    bfc: bool,
    added: (u32, u32),
) -> Result<(BlockRecord, BlockCold), &'static str> {
    replay_root(
        records,
        doc,
        styles,
        style,
        used,
        bfc,
        Change::List(added.0, added.1),
    )
}

/// Replay one block's children in place after removing its last child.
pub(super) fn replay_removed<'d>(
    records: &mut Records,
    doc: &'d Document,
    styles: &mut Styles<'d>,
    style: u32,
    used: Used,
    bfc: bool,
    removed: &BlockRecord,
    cold: &BlockCold,
) -> Result<(BlockRecord, BlockCold), &'static str> {
    replay_root(
        records,
        doc,
        styles,
        style,
        used,
        bfc,
        Change::Removed(removed, cold),
    )
}

fn replay_root<'d>(
    records: &mut Records,
    doc: &'d Document,
    styles: &mut Styles<'d>,
    style: u32,
    used: Used,
    bfc: bool,
    change: Change<'_>,
) -> Result<(BlockRecord, BlockCold), &'static str> {
    let block = *records.blocks.get(0).ok_or("records")?;
    let entry = styles.get(style);
    let infos = [ChainInfo {
        id: 0,
        node: block.node,
        used,
        dir: entry.style.direction,
        align: entry.style.rare.as_ref().and_then(|rare| rare.block_align),
        bfc,
        hides: entry.style.hides_baselines(),
        style_flags: entry.flags,
    }];
    let paragraphs: SmallVec<[u32; 4]> = (0..records.paragraphs.len())
        .filter(|&at| records.paragraphs.get(at).is_some_and(|p| p.block == 0))
        .collect();
    let mut patches = Patches::default();
    let result = replay(
        records,
        doc,
        styles,
        &infos,
        0,
        change,
        &paragraphs,
        &mut patches,
    )?;
    write_patches(records, patches);
    Ok(result)
}

fn propagate_change<'d>(
    records: &Records,
    doc: &'d Document,
    styles: &mut Styles<'d>,
    root: u32,
    change: Change<'_>,
) -> Result<Patches, &'static str> {
    let chain = chain_ids(records, root)?;
    let infos = chain_infos(records, doc, styles, &chain)?;
    let mut paragraphs: SmallVec<[SmallVec<[u32; 4]>; 8]> =
        smallvec::smallvec![SmallVec::new(); infos.len()];
    for (index, paragraph) in records.paragraphs.iter().enumerate() {
        if let Some(pos) = infos.iter().position(|info| info.id == paragraph.block) {
            if paragraph.first == infos[pos].node {
                return Err("generated");
            }
            paragraphs[pos].push(index as u32);
        }
    }
    let mut patches = Patches::default();
    let mut child: Option<(BlockRecord, BlockCold)> = None;
    let is_block = matches!(change, Change::Block(..));
    let first = if is_block {
        infos.len().checked_sub(2).ok_or("root")?
    } else {
        infos.len().checked_sub(1).ok_or("root")?
    };
    for pos in (0..=first).rev() {
        let is_changed = if is_block {
            pos + 2 == infos.len()
        } else {
            pos + 1 == infos.len()
        };
        let step = if is_changed {
            change
        } else {
            let (hot, cold) = child.as_ref().ok_or("records")?;
            Change::Block(hot, cold)
        };
        child = Some(replay(
            records,
            doc,
            styles,
            &infos,
            pos,
            step,
            &paragraphs[pos],
            &mut patches,
        )?);
    }
    Ok(patches)
}

fn chain_infos<'d>(
    records: &Records,
    doc: &'d Document,
    styles: &mut Styles<'d>,
    chain: &[u32],
) -> Result<Vec<ChainInfo>, &'static str> {
    let viewport = doc.viewport();
    let (mut basis, mut height_basis, mut parent_style) =
        (viewport.width, Some(viewport.height), None);
    let mut infos: Vec<ChainInfo> = Vec::with_capacity(chain.len());
    for (position, &id) in chain.iter().enumerate() {
        let block = *records.blocks.get(id).ok_or("records")?;
        let el = doc.element(block.node).ok_or("block")?;
        let style_id = styles.of(el).ok_or("style")?;
        let (dir, align) = match parent_style {
            None => (styles.get(style_id).style.direction, None),
            Some(pid) => {
                let parent = styles.get(pid);
                (
                    parent.style.direction,
                    parent.style.rare.as_ref().and_then(|rare| rare.block_align),
                )
            }
        };
        if styles
            .pseudo(block.node, style::selector_parser::PseudoElement::Before)
            .is_some()
            || styles
                .pseudo(block.node, style::selector_parser::PseudoElement::After)
                .is_some()
        {
            return Err("generated");
        }
        let (used, bfc, hides, style_flags) = {
            let entry = styles.get(style_id);
            let style = &entry.style;
            let used = resolve_in(style, basis.max(0.0), height_basis, dir, align);
            let root_scrolls = infos
                .first()
                .is_some_and(|root| root.style_flags & STYLE_SCROLLS != 0);
            let is_root = block.parent == NO_RECORD;
            let is_body = el.ns.is_html() && &*el.local_name == "body";
            let gives_away = is_body
                && infos.first().is_some_and(|root| block.parent == root.id)
                && !root_scrolls;
            let bfc = is_root
                || entry.flags & STYLE_BFC != 0
                || (entry.flags & STYLE_SCROLLS != 0 && !gives_away);
            (used, bfc, style.hides_baselines(), entry.flags)
        };
        if position + 1 == chain.len() && styles.get(style_id).role == Role::Island {
            check_island(styles, &block, style_id, &used)?;
        } else {
            check_block(styles, &block, style_id, &used, true)?;
        }
        infos.push(ChainInfo {
            id,
            node: block.node,
            used,
            dir,
            align,
            bfc,
            hides,
            style_flags,
        });
        basis = used.width;
        height_basis = used.pct_height;
        parent_style = Some(style_id);
    }
    Ok(infos)
}

fn replay<'d>(
    records: &Records,
    doc: &'d Document,
    styles: &mut Styles<'d>,
    infos: &[ChainInfo],
    pos: usize,
    change: Change<'_>,
    paragraphs: &[u32],
    patches: &mut Patches,
) -> Result<(BlockRecord, BlockCold), &'static str> {
    let info = &infos[pos];
    let block = *records.blocks.get(info.id).ok_or("records")?;
    let cold = *records.blocks.cold(info.id).ok_or("records")?;
    let blocks = collect_children(records, info.id, block.end)?;
    let positioned = positioned_checks(records, doc, styles, info.id)?;
    let top_open = !info.bfc && !info.used.has_top_edge;
    let mut run = Replay {
        doc,
        styles,
        records,
        info,
        infos,
        pos,
        change,
        patches,
        old: FlowState {
            top_open,
            ..Default::default()
        },
        new: FlowState {
            top_open,
            ..Default::default()
        },
        old_reach: (0.0, 0.0),
        new_reach: (0.0, 0.0),
        first: None,
        last: None,
        old_first: cold.first_baseline,
        old_last: cold.last_baseline,
        positioned,
        origin_seen: Vec::new(),
        changed_hit: false,
        mixed: !blocks.is_empty(),
        block,
        block_cold: cold,
    };
    run.origin_seen = vec![false; run.positioned.origins.len()];
    run.run(&blocks, paragraphs)?;
    run.finish()
}

struct Replay<'a, 'd> {
    doc: &'d Document,
    styles: &'a mut Styles<'d>,
    records: &'a Records,
    info: &'a ChainInfo,
    infos: &'a [ChainInfo],
    pos: usize,
    change: Change<'a>,
    patches: &'a mut Patches,
    old: FlowState,
    new: FlowState,
    old_reach: (f32, f32),
    new_reach: (f32, f32),
    first: Option<First>,
    last: Option<Last>,
    old_first: f32,
    old_last: f32,
    positioned: PositionedInfo,
    origin_seen: Vec<bool>,
    changed_hit: bool,
    mixed: bool,
    block: BlockRecord,
    block_cold: BlockCold,
}

impl Replay<'_, '_> {
    fn run(&mut self, blocks: &[u32], paragraphs: &[u32]) -> Result<(), &'static str> {
        self.run_children(blocks, paragraphs)?;
        if let Change::Removed(record, cold) = self.change {
            self.removed_item(record, cold)?;
        }
        Ok(())
    }

    fn run_children(&mut self, blocks: &[u32], paragraphs: &[u32]) -> Result<(), &'static str> {
        let need_dom =
            !self.positioned.origins.is_empty() || (!blocks.is_empty() && !paragraphs.is_empty());
        if !need_dom {
            if blocks.is_empty() {
                for &p in paragraphs {
                    self.paragraph_item(p)?;
                }
            } else {
                for &b in blocks {
                    self.block_item(b)?;
                }
            }
            return Ok(());
        }
        let (mut ib, mut ip) = (0, 0);
        let mut remaining = self.positioned.origins.len();
        let mut current = flat::first_child(self.doc, self.info.node, false);
        while let Some(node) = current {
            if ib < blocks.len()
                && self
                    .records
                    .blocks
                    .get(blocks[ib])
                    .is_some_and(|b| b.node == node)
            {
                self.block_item(blocks[ib])?;
                ib += 1;
                current = flat::after(self.doc, self.info.node, node, false);
                continue;
            }
            if ip < paragraphs.len()
                && self
                    .records
                    .paragraphs
                    .get(paragraphs[ip])
                    .is_some_and(|p| p.first == node)
            {
                self.paragraph_item(paragraphs[ip])?;
                ip += 1;
                current = flat::after(self.doc, self.info.node, node, false);
                continue;
            }
            if let Some(el) = self.doc.element(node) {
                let style_id = self.styles.of(el).ok_or("style")?;
                let role = self.styles.get(style_id).role;
                if role == Role::Contents {
                    return Err("contents");
                }
                if role == Role::OutOfFlow {
                    self.oof(node)?;
                    let seen = self
                        .positioned
                        .origins
                        .iter()
                        .enumerate()
                        .filter(|&(pos, &index)| {
                            !self.origin_seen[pos]
                                && self
                                    .records
                                    .positioned
                                    .get(index)
                                    .is_some_and(|r| r.node == node)
                        })
                        .count();
                    remaining = remaining.saturating_sub(seen);
                }
            }
            current = flat::after(self.doc, self.info.node, node, false);
            if ib == blocks.len() && ip == paragraphs.len() && remaining == 0 {
                break;
            }
        }
        if ib != blocks.len() || ip != paragraphs.len() || self.origin_seen.iter().any(|&s| !s) {
            return Err("order");
        }
        Ok(())
    }

    fn removed_item(
        &mut self,
        old_rec: &BlockRecord,
        cold: &BlockCold,
    ) -> Result<(), &'static str> {
        if old_rec.flags & RECORD_THROUGH != 0 {
            return Err("through");
        }
        let old_placed = self.place(self.old, cold.margin_top);
        let edge = self.info.used.edge_top;
        let shift = self.block_shift(NO_RECORD, old_rec, edge, old_placed)?;
        let old_y = (edge + old_placed) + shift;
        if old_y.to_bits() != old_rec.y.to_bits() {
            return Err("layout");
        }
        self.changed_hit = true;
        self.old.cursor = old_placed + old_rec.height.max(0.0);
        self.old.pending = Strut::of(cold.margin_bottom);
        self.old.top_open = false;
        self.old_reach = (
            self.old_reach.0.min(old_y + cold.reach_top),
            self.old_reach.1.max(old_y + cold.reach_bottom),
        );
        Ok(())
    }

    fn oof(&mut self, node: NodeId) -> Result<(), &'static str> {
        let (old_block, new_block) = (self.flow_block(self.old), self.flow_block(self.new));
        for pos in 0..self.positioned.origins.len() {
            let index = self.positioned.origins[pos];
            let record = self
                .records
                .positioned
                .get(index)
                .copied()
                .ok_or("positioned")?;
            if record.node != node || self.origin_seen[pos] {
                continue;
            }
            let position = record
                .position
                .filter(|p| p.x_center.is_none() && p.y_center.is_none());
            let simple = record.logical && position.is_some();
            if simple && position.is_some_and(|p| p.y.to_bits() != old_block.to_bits()) {
                return Err("positioned");
            }
            self.origin_seen[pos] = true;
            if new_block.to_bits() != old_block.to_bits() {
                if !simple {
                    return Err("positioned");
                }
                let el = self.doc.element(node).ok_or("positioned")?;
                let style_id = self.styles.of(el).ok_or("style")?;
                if matches!(
                    self.styles.get(style_id).style.inset()[0],
                    LengthPctAuto::Auto
                ) {
                    return Err("positioned");
                }
                self.patches.positioned.push((index, new_block));
            }
        }
        Ok(())
    }

    fn flow_block(&self, state: FlowState) -> f32 {
        self.info.used.edge_top
            + state.cursor
            + if state.top_open {
                0.0
            } else {
                state.pending.sum()
            }
    }

    fn place(&self, state: FlowState, margin_top: f32) -> f32 {
        if state.top_open {
            return 0.0;
        }
        let mut pending = state.pending;
        pending.append(margin_top);
        state.cursor + pending.sum()
    }

    fn block_item(&mut self, index: u32) -> Result<(), &'static str> {
        let old_rec = *self.records.blocks.get(index).ok_or("records")?;
        let old_cold = *self.records.blocks.cold(index).ok_or("records")?;
        // A float before an appended or removed last child keeps its place and the flow.
        if old_rec.flags & RECORD_FLOATED != 0 {
            if matches!(self.change, Change::List(..) | Change::Removed(..)) {
                return Ok(());
            }
            return Err("floats");
        }
        if let Change::List(start, end) = self.change {
            if index >= start && index < end {
                if old_rec.flags & RECORD_THROUGH != 0 {
                    return Err("through");
                }
                let el = self.doc.element(old_rec.node).ok_or("block")?;
                let style_id = self.styles.of(el).ok_or("style")?;
                let style = &self.styles.get(style_id).style;
                let width = self.info.used.width.max(0.0);
                let shift = resolve_in(
                    style,
                    width,
                    self.info.used.pct_height,
                    self.info.dir,
                    self.info.align,
                )
                .shift
                .1;
                let new_placed = self.place(self.new, old_cold.margin_top);
                let new_y = self.info.used.edge_top + new_placed + shift;
                self.changed_hit = true;
                self.patches.blocks.push((
                    index,
                    BlockRecord {
                        y: new_y,
                        ..old_rec
                    },
                    old_cold,
                ));
                self.new.cursor = new_placed + old_rec.height.max(0.0);
                self.new.pending = Strut::of(old_cold.margin_bottom);
                self.new.top_open = false;
                self.new_reach = (
                    self.new_reach.0.min(new_y + old_cold.reach_top),
                    self.new_reach.1.max(new_y + old_cold.reach_bottom),
                );
                return self.note_block_baseline(
                    index,
                    new_y,
                    old_cold.first_baseline,
                    old_cold.last_baseline,
                );
            }
        }
        let child = self
            .infos
            .get(self.pos + 1)
            .map_or(NO_RECORD, |info| info.id);
        let changed = matches!(self.change, Change::Block(..)) && index == child;
        let (new, new_cold) = match self.change {
            Change::Block(hot, cold) if index == child => (*hot, *cold),
            _ => (old_rec, old_cold),
        };
        if old_rec.flags & RECORD_THROUGH != 0 || new.flags & RECORD_THROUGH != 0 {
            return self.through_item(index, old_rec, old_cold, new, new_cold, changed);
        }
        let (new_margin_top, new_margin_bottom) = if changed {
            (new_cold.margin_top, new_cold.margin_bottom)
        } else {
            (old_cold.margin_top, old_cold.margin_bottom)
        };
        let old_placed = self.place(self.old, old_cold.margin_top);
        let new_placed = self.place(self.new, new_margin_top);
        let edge = self.info.used.edge_top;
        let shift = self.block_shift(index, &old_rec, edge, old_placed)?;
        let (old_y, new_y) = ((edge + old_placed) + shift, (edge + new_placed) + shift);
        if old_y.to_bits() != old_rec.y.to_bits() {
            return Err("layout");
        }
        if changed {
            self.changed_hit = true;
            if new_y.to_bits() != old_y.to_bits() {
                return Err("layout");
            }
        } else if new_y.to_bits() != old_y.to_bits() {
            self.patches.blocks.push((
                index,
                BlockRecord {
                    y: new_y,
                    ..old_rec
                },
                old_cold,
            ));
        }
        self.old.cursor = old_placed + old_rec.height.max(0.0);
        self.old.pending = Strut::of(old_cold.margin_bottom);
        self.old.top_open = false;
        self.new.cursor = new_placed + new.height.max(0.0);
        self.new.pending = Strut::of(new_margin_bottom);
        self.new.top_open = false;
        self.note_reach(
            old_y + old_cold.reach_top,
            old_y + old_cold.reach_bottom,
            new_y + new_cold.reach_top,
            new_y + new_cold.reach_bottom,
        );
        self.note_block_baseline(
            index,
            new_y,
            new_cold.first_baseline,
            new_cold.last_baseline,
        )
    }

    /// Place a child whose margins collapse through it, with its collapsed struts.
    fn through_item(
        &mut self,
        index: u32,
        old_rec: BlockRecord,
        old_cold: BlockCold,
        new: BlockRecord,
        new_cold: BlockCold,
        changed: bool,
    ) -> Result<(), &'static str> {
        if changed && old_rec.flags & RECORD_THROUGH != 0 {
            return Err("through");
        }
        let node = old_rec.node;
        let (basis, height_basis, dir, align) = (
            self.info.used.width,
            self.info.used.pct_height,
            self.info.dir,
            self.info.align,
        );
        let edge = self.info.used.edge_top;
        let old_placed = if old_rec.flags & RECORD_THROUGH != 0 {
            let struts =
                through_strut(self.doc, self.styles, node, basis, height_basis, dir, align)
                    .ok_or("through")?;
            if !struts_match(&struts, &old_cold) {
                return Err("through");
            }
            let placed = if self.old.top_open {
                0.0
            } else {
                self.old.cursor + self.old.pending.with(struts.1).sum()
            };
            self.old.pending = self.old.pending.with(struts.0);
            placed
        } else {
            let placed = self.place(self.old, old_cold.margin_top);
            self.old.cursor = placed + old_rec.height.max(0.0);
            self.old.pending = Strut::of(old_cold.margin_bottom);
            self.old.top_open = false;
            placed
        };
        let new_placed = if new.flags & RECORD_THROUGH != 0 {
            let struts =
                through_strut(self.doc, self.styles, node, basis, height_basis, dir, align)
                    .ok_or("through")?;
            if !struts_match(&struts, &new_cold) {
                return Err("through");
            }
            let placed = if self.new.top_open {
                0.0
            } else {
                self.new.cursor + self.new.pending.with(struts.1).sum()
            };
            self.new.pending = self.new.pending.with(struts.0);
            placed
        } else {
            let placed = self.place(self.new, new_cold.margin_top);
            self.new.cursor = placed + new.height.max(0.0);
            self.new.pending = Strut::of(new_cold.margin_bottom);
            self.new.top_open = false;
            placed
        };
        let shift = self.block_shift(index, &old_rec, edge, old_placed)?;
        let (old_y, new_y) = ((edge + old_placed) + shift, (edge + new_placed) + shift);
        if old_y.to_bits() != old_rec.y.to_bits() {
            return Err("layout");
        }
        if changed {
            self.changed_hit = true;
            if new_y.to_bits() != old_y.to_bits() {
                return Err("layout");
            }
        } else if new_y.to_bits() != old_y.to_bits() {
            self.patches.blocks.push((
                index,
                BlockRecord {
                    y: new_y,
                    ..old_rec
                },
                old_cold,
            ));
        }
        self.note_reach(
            old_y + old_cold.reach_top,
            old_y + old_cold.reach_bottom,
            new_y + new_cold.reach_top,
            new_y + new_cold.reach_bottom,
        );
        self.note_block_baseline(
            index,
            new_y,
            new_cold.first_baseline,
            new_cold.last_baseline,
        )
    }

    fn paragraph_item(&mut self, index: u32) -> Result<(), &'static str> {
        let old_rec = *self.records.paragraphs.get(index).ok_or("records")?;
        let changed = matches!(self.change, Change::Paragraph(c) if c.index == index);
        let new_h = match self.change {
            Change::Paragraph(c) if c.index == index => c.new.height,
            _ => old_rec.height,
        };
        let (old_placed, new_placed) = (self.place(self.old, 0.0), self.place(self.new, 0.0));
        let edge = self.info.used.edge_top;
        let (old_y, new_y) = (edge + old_placed, edge + new_placed);
        if old_y.to_bits() != old_rec.y.to_bits() {
            return Err("layout");
        }
        if changed {
            self.changed_hit = true;
            if new_y.to_bits() != old_y.to_bits() {
                return Err("layout");
            }
        } else if new_y.to_bits() != old_y.to_bits() {
            if self
                .records
                .atomic_ranges
                .iter()
                .any(|r| r.paragraph == index && r.len > 0)
            {
                return Err("atomics");
            }
            self.patches.paragraphs.push((index, new_y));
        }
        self.old.cursor = old_placed + old_rec.height;
        self.old.pending = Strut::default();
        self.old.top_open = false;
        self.new.cursor = new_placed + new_h;
        self.new.pending = Strut::default();
        self.new.top_open = false;
        self.note_reach(old_y, old_y + old_rec.height, new_y, new_y + new_h);
        self.note_paragraph_baseline(&old_rec, new_y, changed);
        Ok(())
    }

    fn note_reach(&mut self, old_top: f32, old_bottom: f32, new_top: f32, new_bottom: f32) {
        self.old_reach = (
            self.old_reach.0.min(old_top),
            self.old_reach.1.max(old_bottom),
        );
        self.new_reach = (
            self.new_reach.0.min(new_top),
            self.new_reach.1.max(new_bottom),
        );
    }

    fn block_shift(
        &mut self,
        index: u32,
        old_rec: &BlockRecord,
        edge: f32,
        old_placed: f32,
    ) -> Result<f32, &'static str> {
        let base = edge + old_placed;
        if base.to_bits() == old_rec.y.to_bits() {
            return Ok(0.0);
        }
        let next = self.infos.get(self.pos + 1);
        let shift = if next.is_some_and(|info| info.id == index) {
            next.map_or(0.0, |info| info.used.shift.1)
        } else {
            let el = self.doc.element(old_rec.node).ok_or("block")?;
            let style_id = self.styles.of(el).ok_or("style")?;
            resolve_in(
                &self.styles.get(style_id).style,
                self.info.used.width.max(0.0),
                self.info.used.pct_height,
                self.info.dir,
                self.info.align,
            )
            .shift
            .1
        };
        if (base + shift).to_bits() != old_rec.y.to_bits() {
            return Err("layout");
        }
        Ok(shift)
    }

    fn block_hidden(&mut self, index: u32) -> Result<bool, &'static str> {
        if let Some(info) = self.infos.get(self.pos + 1).filter(|info| info.id == index) {
            return Ok(info.hides);
        }
        let block = self.records.blocks.get(index).ok_or("records")?;
        let el = self.doc.element(block.node).ok_or("block")?;
        let style_id = self.styles.of(el).ok_or("style")?;
        Ok(self.styles.get(style_id).style.hides_baselines())
    }

    fn note_block_baseline(
        &mut self,
        index: u32,
        new_y: f32,
        first: f32,
        last: f32,
    ) -> Result<(), &'static str> {
        if self.first.is_none() && !first.is_nan() && !self.block_hidden(index)? {
            self.first = Some(First::Exact(new_y + first));
        }
        if !last.is_nan() {
            self.last = Some(Last::Block(index, new_y + last));
        }
        Ok(())
    }

    fn note_paragraph_baseline(&mut self, old_rec: &ParagraphRecord, new_y: f32, changed: bool) {
        let (first, last) = if changed {
            let Change::Paragraph(c) = self.change else {
                return;
            };
            let first = if c.is_all {
                (new_y + c.first.0) + c.first.1
            } else {
                new_y + c.new.first_baseline
            };
            let last = if c.is_all {
                (new_y + c.last.0) + c.last.1
            } else {
                new_y + (c.new.last_top + c.new.last_ascent)
            };
            let first = (!first.is_nan()).then_some(First::Exact(first));
            let last = (!last.is_nan()).then_some(Last::Exact(last));
            (first, last)
        } else if new_y.to_bits() == old_rec.y.to_bits() {
            let first = (!old_rec.first_baseline.is_nan()).then_some(First::Old);
            let last = (!old_rec.last_ascent.is_nan()).then_some(Last::Old);
            (first, last)
        } else {
            let first = (!old_rec.first_baseline.is_nan())
                .then_some(First::Exact(new_y + old_rec.first_baseline));
            let last = if old_rec.last_ascent.is_nan() {
                None
            } else if self.mixed {
                Some(Last::Exact(
                    new_y + (old_rec.last_top + old_rec.last_ascent),
                ))
            } else {
                Some(Last::Unknown)
            };
            (first, last)
        };
        if self.first.is_none() {
            if let Some(value) = first {
                if !matches!(value, First::Exact(v) if v.is_nan()) {
                    self.first = Some(value);
                }
            }
        }
        if let Some(value) = last {
            if !matches!(value, Last::Exact(v) if v.is_nan()) {
                self.last = Some(value);
            }
        }
    }

    fn finish(mut self) -> Result<(BlockRecord, BlockCold), &'static str> {
        if !self.changed_hit {
            return Err("order");
        }
        let first = match self.first {
            None => NO_BASELINE,
            Some(First::Exact(value)) => value,
            Some(First::Old) => self.old_first,
        };
        let last = match self.last {
            None => NO_BASELINE,
            Some(Last::Exact(value)) => value,
            Some(Last::Old) => self.old_last,
            Some(Last::Unknown) => return Err("baseline"),
            Some(Last::Block(index, value)) => {
                if self.block_hidden(index)? {
                    return Err("baseline");
                }
                value
            }
        };
        let (used, bfc) = (&self.info.used, self.info.bfc);
        let auto_height = used.height.is_none();
        let old = ending(used, bfc, self.old.cursor, self.old.pending);
        if old.height.to_bits() != self.block.height.to_bits()
            || old.margin_bottom.to_bits() != self.block_cold.margin_bottom.to_bits()
            || (auto_height && old.content.to_bits() != old.auto_content.to_bits())
        {
            return Err("layout");
        }
        let old_rb = self.old_reach.1.max(old.height);
        if self.old_reach.0.to_bits() != self.block_cold.reach_top.to_bits()
            || old_rb.to_bits() != self.block_cold.reach_bottom.to_bits()
        {
            return Err("layout");
        }
        let new = ending(used, bfc, self.new.cursor, self.new.pending);
        if auto_height && new.content.to_bits() != new.auto_content.to_bits() {
            return Err("heightLimit");
        }
        let new_rb = self.new_reach.1.max(new.height);
        check_positioned(
            self.records,
            self.patches,
            &self.positioned,
            self.info.id,
            self.block.height,
            new.height,
        )?;
        let result = BlockRecord {
            height: new.height,
            ..self.block
        };
        let result_cold = BlockCold {
            margin_bottom: new.margin_bottom,
            first_baseline: first,
            last_baseline: last,
            reach_top: self.new_reach.0,
            reach_bottom: new_rb,
            ..self.block_cold
        };
        self.patches
            .blocks
            .push((self.info.id, result, result_cold));
        Ok((result, result_cold))
    }
}

/// Whether the collapsed struts of a through block match the scalar margins it recorded.
fn struts_match(struts: &(Strut, Strut), block: &BlockCold) -> bool {
    let sum = struts.0.sum();
    sum.to_bits() == block.margin_top.to_bits() && sum.to_bits() == block.margin_bottom.to_bits()
}

/// The collapsed margin struts `(all, before_end)` of a block whose margins collapse through it,
/// rebuilt from its styles in a standards-mode page. None when its subtree is anything else.
fn through_strut(
    doc: &Document,
    styles: &mut Styles<'_>,
    node: NodeId,
    basis: f32,
    height_basis: Option<f32>,
    dir: Direction,
    align: Option<AlignValue>,
) -> Option<(Strut, Strut)> {
    if doc.is_quirks_mode() || doc.is_terminal_mode() {
        return None;
    }
    if styles.pseudo(node, PseudoElement::Before).is_some()
        || styles.pseudo(node, PseudoElement::After).is_some()
    {
        return None;
    }
    let el = doc.element(node)?;
    let style_id = styles.of(el)?;
    let (child_dir, child_align, used) = {
        let entry = styles.get(style_id);
        let style = &entry.style;
        if entry.role != Role::Block
            || style.display != DisplayMode::Block
            || entry.flags & (STYLE_BFC | STYLE_SCROLLS | STYLE_PLACES_ITEMS) != 0
            || style.is_multicol()
            || style.writing_mode.is_vertical()
            || style.has_size_containment()
        {
            return None;
        }
        let used = resolve_in(style, basis.max(0.0), height_basis, dir, align);
        if used.has_top_edge
            || used.has_bottom_edge
            || used
                .height
                .unwrap_or(0.0)
                .max(used.min_height)
                .min(used.max_height)
                > 0.0
        {
            return None;
        }
        (
            style.direction,
            style.rare.as_ref().and_then(|rare| rare.block_align),
            used,
        )
    };
    let mut pending = Strut::default();
    let mut child = flat::first_child(doc, node, false);
    while let Some(id) = child {
        if doc.text(id).is_some() {
            return None;
        }
        let child_el = doc.element(id)?;
        let child_style = styles.of(child_el)?;
        let child_role = styles.get(child_style).role;
        match child_role {
            Role::None | Role::OutOfFlow => {}
            Role::Block => {
                let (all, _) = through_strut(
                    doc,
                    styles,
                    id,
                    used.width,
                    used.pct_height,
                    child_dir,
                    child_align,
                )?;
                pending = pending.with(all);
            }
            _ => return None,
        }
        child = flat::after(doc, node, id, false);
    }
    let before_end = Strut::of(used.margin_top).with(pending);
    let mut all = before_end;
    all.append(used.margin_bottom);
    Some((all, before_end))
}
