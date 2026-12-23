// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Rule 2 when an edited paragraph changes height: shift its later siblings in place.

use wave_dom::{Document, NodeId};

use super::flat;
use super::flow::{resolve_in, Strut, Used};
use super::record::{
    BlockRecord, ParagraphRecord, NO_BASELINE, NO_RECORD, RECORD_AFTER, RECORD_ANONYMOUS,
    RECORD_ATOMIC, RECORD_BEFORE, RECORD_CUT, RECORD_DEAD, RECORD_FLOATED, RECORD_FLOATS_IN,
    RECORD_ISLAND, RECORD_POSITIONED, RECORD_THROUGH,
};
use super::styles::{Role, Styles, STYLE_BFC, STYLE_PLACES_ITEMS, STYLE_SCROLLS};
use super::update::check_style;
use super::walk::Records;
use crate::geometry::Direction;
use crate::style_extract::{AlignValue, LengthPctAuto};

const KNOWN: u32 = RECORD_ISLAND
    | RECORD_FLOATED
    | RECORD_CUT
    | RECORD_THROUGH
    | RECORD_DEAD
    | RECORD_ANONYMOUS
    | RECORD_ATOMIC
    | RECORD_POSITIONED
    | RECORD_BEFORE
    | RECORD_AFTER;

/// The paragraph whose height changed, with the line positions of its first and last lines.
#[derive(Clone, Copy)]
pub(super) struct ChangedParagraph {
    pub(super) index: u32,
    pub(super) new: ParagraphRecord,
    pub(super) first: (f32, f32),
    pub(super) last: (f32, f32),
    /// Its block has only these lines, so the old engine adds the line offset first.
    pub(super) is_all: bool,
}

/// New values for one block record. Fields not set are left alone.
#[derive(Clone, Copy, Default)]
pub(super) struct BlockPatch {
    pub(super) index: u32,
    pub(super) y: Option<f32>,
    pub(super) height: Option<f32>,
    pub(super) first_baseline: Option<f32>,
    pub(super) last_baseline: Option<f32>,
    pub(super) reach_top: Option<f32>,
    pub(super) reach_bottom: Option<f32>,
}

/// All record writes of one update, applied only after every check passed.
#[derive(Default)]
pub(super) struct Patches {
    pub(super) blocks: Vec<BlockPatch>,
    pub(super) paragraphs: Vec<(u32, f32)>,
    pub(super) positioned: Vec<(usize, f32)>,
}

impl Patches {
    fn block_y(&mut self, index: u32, y: f32) {
        self.blocks.push(BlockPatch {
            index,
            y: Some(y),
            ..Default::default()
        });
    }

    fn block_fields(&mut self, index: u32, value: BlockResult) {
        self.blocks.push(BlockPatch {
            index,
            height: Some(value.height),
            first_baseline: Some(value.first_baseline),
            last_baseline: Some(value.last_baseline),
            reach_top: Some(value.reach_top),
            reach_bottom: Some(value.reach_bottom),
            ..Default::default()
        });
    }

    fn y_of(&self, index: u32) -> bool {
        self.blocks
            .iter()
            .any(|patch| patch.index == index && patch.y.is_some())
    }

    fn positioned_moved(&self, index: usize) -> bool {
        self.positioned.iter().any(|&(at, _)| at == index)
    }
}

/// The new outputs of a block that its parent needs.
#[derive(Clone, Copy)]
struct BlockResult {
    index: u32,
    height: f32,
    first_baseline: f32,
    last_baseline: f32,
    reach_top: f32,
    reach_bottom: f32,
}

#[derive(Clone, Copy)]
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
    Block(&'a BlockResult),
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
    if doc.is_quirks_mode() || doc.is_terminal_mode() {
        return Err("quirks");
    }
    if doc.has_shadow_roots() {
        return Err("flat");
    }
    let chain = chain_ids(records, root)?;
    let infos = chain_infos(records, doc, styles, &chain)?;
    let mut patches = Patches::default();
    let mut child: Option<BlockResult> = None;
    for pos in (0..infos.len()).rev() {
        let change = if pos + 1 == infos.len() {
            Change::Paragraph(&changed)
        } else {
            Change::Block(child.as_ref().ok_or("records")?)
        };
        let result = replay(records, doc, styles, &infos, pos, change, &mut patches)?;
        child = Some(result);
    }
    Ok(patches)
}

fn chain_ids(records: &Records, root: u32) -> Result<Vec<u32>, &'static str> {
    let mut chain = Vec::new();
    let mut current = root;
    loop {
        chain.push(current);
        let block = records.blocks.get(current).ok_or("records")?;
        if block.parent == NO_RECORD {
            break;
        }
        if chain.len() > 4096 {
            return Err("records");
        }
        current = block.parent;
    }
    chain.reverse();
    Ok(chain)
}

fn pct(value: LengthPctAuto) -> bool {
    matches!(
        value,
        LengthPctAuto::Percent(_)
            | LengthPctAuto::Calc { .. }
            | LengthPctAuto::MinConstPct { .. }
            | LengthPctAuto::MaxConstPct { .. }
            | LengthPctAuto::CalcExpr(_)
            | LengthPctAuto::CalcSize { .. }
    )
}

fn chain_infos<'d>(
    records: &Records,
    doc: &'d Document,
    styles: &mut Styles<'d>,
    chain: &[u32],
) -> Result<Vec<ChainInfo>, &'static str> {
    let viewport = doc.viewport();
    let mut basis = viewport.width;
    let mut height_basis = Some(viewport.height);
    let mut parent_style = None;
    let mut infos: Vec<ChainInfo> = Vec::with_capacity(chain.len());
    for &id in chain {
        let block = *records.blocks.get(id).ok_or("records")?;
        let el = doc.element(block.node).ok_or("block")?;
        if flat::needs_flat(el) {
            return Err("flat");
        }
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
        check_block(doc, styles, &block, style_id, &used)?;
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

fn check_block(
    doc: &Document,
    styles: &mut Styles<'_>,
    block: &BlockRecord,
    style_id: u32,
    used: &Used,
) -> Result<(), &'static str> {
    let (role, flags, auto_height, align_content) = {
        let entry = styles.get(style_id);
        (
            entry.role,
            entry.flags,
            entry.style.height.is_auto(),
            entry.style.align_content,
        )
    };
    if block.flags & KNOWN != 0 {
        return Err("flags");
    }
    if block.flags & RECORD_FLOATS_IN != 0 {
        return Err("floats");
    }
    if role != Role::Block {
        return Err("block");
    }
    if flags & STYLE_PLACES_ITEMS != 0 {
        return Err("items");
    }
    check_style(doc, styles, block.node, style_id)?;
    if !auto_height || used.height.is_some() || used.pct_height.is_some() {
        return Err("height");
    }
    if !matches!(align_content, AlignValue::Normal | AlignValue::LastBaseline) {
        return Err("align-content");
    }
    let style = &styles.get(style_id).style;
    if pct(style.min_height) || pct(style.max_height) {
        return Err("heightLimit");
    }
    if (used.width + used.edges_x).to_bits() != block.width.to_bits() {
        return Err("width");
    }
    Ok(())
}

fn replay<'d>(
    records: &Records,
    doc: &'d Document,
    styles: &mut Styles<'d>,
    infos: &[ChainInfo],
    pos: usize,
    change: Change<'_>,
    patches: &mut Patches,
) -> Result<BlockResult, &'static str> {
    let info = &infos[pos];
    let block = *records.blocks.get(info.id).ok_or("records")?;
    let (blocks, paragraphs) = collect_children(records, info, block.end)?;
    let positioned = positioned_checks(records, doc, styles, info)?;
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
            top_open: !info.bfc && !info.used.has_top_edge,
            ..Default::default()
        },
        new: FlowState {
            top_open: !info.bfc && !info.used.has_top_edge,
            ..Default::default()
        },
        old_reach: (0.0, 0.0),
        new_reach: (0.0, 0.0),
        first: None,
        last: None,
        old_first: block.first_baseline,
        old_last: block.last_baseline,
        origin_records: positioned.origins,
        origin_seen: Vec::new(),
        auto_top: positioned.auto_top,
        changed_hit: false,
        mixed: !blocks.is_empty(),
        block,
    };
    run.origin_seen = vec![false; run.origin_records.len()];
    run.run(blocks, paragraphs)?;
    let result = run.finish()?;
    Ok(result)
}

fn collect_children(
    records: &Records,
    info: &ChainInfo,
    end: u32,
) -> Result<(Vec<u32>, Vec<u32>), &'static str> {
    let mut blocks = Vec::new();
    let mut next = info.id.checked_add(1).ok_or("records")?;
    while next < end {
        let child = records.blocks.get(next).ok_or("records")?;
        let after = child.end.max(next + 1);
        if child.parent == info.id {
            let flags = child.flags;
            if flags & (RECORD_DEAD | RECORD_POSITIONED) != 0 {
            } else if flags & RECORD_FLOATED != 0 {
                return Err("floats");
            } else if flags & RECORD_ATOMIC != 0 {
                return Err("atomics");
            } else if flags & RECORD_THROUGH != 0 {
                return Err("through");
            } else if flags & (RECORD_ANONYMOUS | RECORD_BEFORE | RECORD_AFTER) != 0 {
                return Err("generated");
            } else {
                blocks.push(next);
            }
        }
        next = after;
    }
    let mut paragraphs = Vec::new();
    for (index, paragraph) in records.paragraphs.iter().enumerate() {
        if paragraph.block != info.id {
            continue;
        }
        if paragraph.first == info.node {
            return Err("generated");
        }
        paragraphs.push(index as u32);
    }
    Ok((blocks, paragraphs))
}

struct PositionedInfo {
    origins: Vec<usize>,
    auto_top: Vec<(usize, u32)>,
}

fn positioned_checks(
    records: &Records,
    doc: &Document,
    styles: &mut Styles<'_>,
    info: &ChainInfo,
) -> Result<PositionedInfo, &'static str> {
    let mut origins = Vec::new();
    let mut auto_top = Vec::new();
    for (index, record) in records.positioned.iter().enumerate() {
        if record.origin == info.id {
            let position = record.position.ok_or("positioned")?;
            if record.paragraph != NO_RECORD
                || !record.logical
                || position.x_center.is_some()
                || position.y_center.is_some()
            {
                return Err("positioned");
            }
            origins.push(index);
        }
        if record.block != info.id {
            continue;
        }
        let el = doc.element(record.node).ok_or("positioned")?;
        let style_id = styles.of(el).ok_or("style")?;
        let style = &styles.get(style_id).style;
        if !matches!(style.inset[2], LengthPctAuto::Auto) {
            return Err("positioned");
        }
        if !matches!(style.inset[0], LengthPctAuto::Auto | LengthPctAuto::Px(_)) {
            return Err("positioned");
        }
        if pct(style.height) || pct(style.min_height) || pct(style.max_height) {
            return Err("positioned");
        }
        if matches!(style.inset[0], LengthPctAuto::Auto) {
            auto_top.push((index, record.origin));
        }
    }
    Ok(PositionedInfo { origins, auto_top })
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
    origin_records: Vec<usize>,
    origin_seen: Vec<bool>,
    auto_top: Vec<(usize, u32)>,
    changed_hit: bool,
    mixed: bool,
    block: BlockRecord,
}

enum Item {
    Block(u32),
    Paragraph(u32),
}

impl Replay<'_, '_> {
    fn run(&mut self, blocks: Vec<u32>, paragraphs: Vec<u32>) -> Result<(), &'static str> {
        let need_dom =
            !self.origin_records.is_empty() || (!blocks.is_empty() && !paragraphs.is_empty());
        if !need_dom {
            if blocks.is_empty() {
                for paragraph in paragraphs {
                    self.step(Item::Paragraph(paragraph))?;
                }
            } else {
                for block in blocks {
                    self.step(Item::Block(block))?;
                }
            }
            return Ok(());
        }
        let mut ib = 0;
        let mut ip = 0;
        let mut remaining = self.origin_records.len();
        let mut current = flat::first_child(self.doc, self.info.node, false);
        while let Some(node) = current {
            let matched_block = ib < blocks.len()
                && self
                    .records
                    .blocks
                    .get(blocks[ib])
                    .is_some_and(|block| block.node == node);
            if matched_block {
                self.step(Item::Block(blocks[ib]))?;
                ib += 1;
                current = flat::after(self.doc, self.info.node, node, false);
                continue;
            }
            let matched_para = ip < paragraphs.len()
                && self
                    .records
                    .paragraphs
                    .get(paragraphs[ip])
                    .is_some_and(|paragraph| paragraph.first == node);
            if matched_para {
                self.step(Item::Paragraph(paragraphs[ip]))?;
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
                    remaining = remaining.saturating_sub(self.seen_at(node));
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

    fn seen_at(&self, node: NodeId) -> usize {
        self.origin_records
            .iter()
            .enumerate()
            .filter(|&(_, &index)| {
                self.records
                    .positioned
                    .get(index)
                    .is_some_and(|record| record.node == node)
            })
            .count()
    }

    fn oof(&mut self, node: NodeId) -> Result<(), &'static str> {
        let old_block = self.flow_block(self.old);
        let new_block = self.flow_block(self.new);
        for position in 0..self.origin_records.len() {
            let index = self.origin_records[position];
            let record = self
                .records
                .positioned
                .get(index)
                .copied()
                .ok_or("positioned")?;
            if record.node != node || self.origin_seen[position] {
                continue;
            }
            let stored = record.position.ok_or("positioned")?;
            if stored.y.to_bits() != old_block.to_bits() {
                return Err("positioned");
            }
            self.origin_seen[position] = true;
            if new_block.to_bits() != old_block.to_bits() {
                let el = self.doc.element(node).ok_or("positioned")?;
                let style_id = self.styles.of(el).ok_or("style")?;
                let top = self.styles.get(style_id).style.inset[0];
                if matches!(top, LengthPctAuto::Auto) {
                    return Err("positioned");
                }
                self.patches.positioned.push((index, new_block));
            }
        }
        Ok(())
    }

    fn flow_block(&self, state: FlowState) -> f32 {
        let used = &self.info.used;
        used.edge_top
            + state.cursor
            + if state.top_open {
                0.0
            } else {
                state.pending.sum()
            }
    }

    fn step(&mut self, item: Item) -> Result<(), &'static str> {
        match item {
            Item::Block(index) => self.block_item(index),
            Item::Paragraph(index) => self.paragraph_item(index),
        }
    }

    fn block_item(&mut self, index: u32) -> Result<(), &'static str> {
        let old_rec = *self.records.blocks.get(index).ok_or("records")?;
        let changed = matches!(self.change, Change::Block(c) if c.index == index);
        let (new_h, new_first, new_last, new_rt, new_rb) = match self.change {
            Change::Block(c) if c.index == index => (
                c.height,
                c.first_baseline,
                c.last_baseline,
                c.reach_top,
                c.reach_bottom,
            ),
            _ => (
                old_rec.height,
                old_rec.first_baseline,
                old_rec.last_baseline,
                old_rec.reach_top,
                old_rec.reach_bottom,
            ),
        };
        let old_placed = self.place(self.old, old_rec.margin_top);
        let new_placed = self.place(self.new, old_rec.margin_top);
        let edge = self.info.used.edge_top;
        let shift = self.block_shift(index, &old_rec, edge, old_placed)?;
        let old_y = (edge + old_placed) + shift;
        let new_y = (edge + new_placed) + shift;
        if old_y.to_bits() != old_rec.y.to_bits() {
            return Err("layout");
        }
        if changed {
            self.changed_hit = true;
            if new_y.to_bits() != old_y.to_bits() {
                return Err("layout");
            }
        } else if new_y.to_bits() != old_y.to_bits() {
            self.patches.block_y(index, new_y);
        }
        self.advance_block(
            old_rec.margin_bottom,
            old_rec.height,
            new_h,
            old_placed,
            new_placed,
        );
        self.note_reach(
            old_y + old_rec.reach_top,
            old_y + old_rec.reach_bottom,
            new_y + new_rt,
            new_y + new_rb,
        );
        self.note_block_baseline(index, new_y, new_first, new_last)?;
        Ok(())
    }

    fn paragraph_item(&mut self, index: u32) -> Result<(), &'static str> {
        let old_rec = *self.records.paragraphs.get(index).ok_or("records")?;
        let changed = matches!(self.change, Change::Paragraph(c) if c.index == index);
        let new_h = match self.change {
            Change::Paragraph(c) if c.index == index => c.new.height,
            _ => old_rec.height,
        };
        let old_placed = self.place(self.old, 0.0);
        let new_placed = self.place(self.new, 0.0);
        let edge = self.info.used.edge_top;
        let old_y = edge + old_placed;
        let new_y = edge + new_placed;
        if old_y.to_bits() != old_rec.y.to_bits() {
            return Err("layout");
        }
        if changed {
            self.changed_hit = true;
            if new_y.to_bits() != old_y.to_bits() {
                return Err("layout");
            }
        } else if new_y.to_bits() != old_y.to_bits() {
            self.patches.paragraphs.push((index, new_y));
        }
        self.advance_paragraph(old_rec.height, new_h, old_placed, new_placed);
        self.note_reach(old_y, old_y + old_rec.height, new_y, new_y + new_h);
        self.note_paragraph_baseline(&old_rec, new_y, changed);
        Ok(())
    }

    fn place(&self, state: FlowState, margin_top: f32) -> f32 {
        if state.top_open {
            return 0.0;
        }
        let mut pending = state.pending;
        pending.append(margin_top);
        state.cursor + pending.sum()
    }

    fn advance_block(
        &mut self,
        margin_bottom: f32,
        old_h: f32,
        new_h: f32,
        old_placed: f32,
        new_placed: f32,
    ) {
        self.old.cursor = old_placed + old_h.max(0.0);
        self.old.pending = Strut::of(margin_bottom);
        self.old.top_open = false;
        self.new.cursor = new_placed + new_h.max(0.0);
        self.new.pending = Strut::of(margin_bottom);
        self.new.top_open = false;
    }

    fn advance_paragraph(&mut self, old_h: f32, new_h: f32, old_placed: f32, new_placed: f32) {
        self.old.cursor = old_placed + old_h;
        self.old.pending = Strut::default();
        self.old.top_open = false;
        self.new.cursor = new_placed + new_h;
        self.new.pending = Strut::default();
        self.new.top_open = false;
    }

    fn note_reach(&mut self, old_top: f32, old_bottom: f32, new_top: f32, new_bottom: f32) {
        self.old_reach.0 = self.old_reach.0.min(old_top);
        self.old_reach.1 = self.old_reach.1.max(old_bottom);
        self.new_reach.0 = self.new_reach.0.min(new_top);
        self.new_reach.1 = self.new_reach.1.max(new_bottom);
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
        let shift = if index == self.infos[self.pos + 1].id {
            self.infos[self.pos + 1].used.shift.1
        } else {
            let el = self.doc.element(old_rec.node).ok_or("block")?;
            let style_id = self.styles.of(el).ok_or("style")?;
            let used = resolve_in(
                &self.styles.get(style_id).style,
                self.info.used.width.max(0.0),
                self.info.used.pct_height,
                self.info.dir,
                self.info.align,
            );
            used.shift.1
        };
        if (base + shift).to_bits() != old_rec.y.to_bits() {
            return Err("layout");
        }
        Ok(shift)
    }

    fn block_hidden(&mut self, index: u32) -> Result<bool, &'static str> {
        if index == self.infos[self.pos + 1].id {
            return Ok(self.infos[self.pos + 1].hides);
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

    fn finish(mut self) -> Result<BlockResult, &'static str> {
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
        let old = ending(
            &self.info.used,
            self.info.bfc,
            self.old.cursor,
            self.old.pending,
        );
        if old.height.to_bits() != self.block.height.to_bits()
            || old.margin_bottom.to_bits() != self.block.margin_bottom.to_bits()
        {
            return Err("layout");
        }
        if old.content.to_bits() != old.auto_content.to_bits() {
            return Err("heightLimit");
        }
        let old_rb = self.old_reach.1.max(old.height);
        if self.old_reach.0.to_bits() != self.block.reach_top.to_bits()
            || old_rb.to_bits() != self.block.reach_bottom.to_bits()
        {
            return Err("layout");
        }
        let new = ending(
            &self.info.used,
            self.info.bfc,
            self.new.cursor,
            self.new.pending,
        );
        if new.margin_bottom.to_bits() != self.block.margin_bottom.to_bits() {
            return Err("margin");
        }
        if new.content.to_bits() != new.auto_content.to_bits() {
            return Err("heightLimit");
        }
        let new_rb = self.new_reach.1.max(new.height);
        self.check_positioned()?;
        let result = BlockResult {
            index: self.info.id,
            height: new.height,
            first_baseline: first,
            last_baseline: last,
            reach_top: self.new_reach.0,
            reach_bottom: new_rb,
        };
        self.patches.block_fields(self.info.id, result);
        Ok(result)
    }

    fn check_positioned(&self) -> Result<(), &'static str> {
        for &(index, origin) in &self.auto_top {
            if self.patches.positioned_moved(index) {
                return Err("positioned");
            }
            if origin == NO_RECORD {
                continue;
            }
            let mut current = origin;
            let mut steps = 0u32;
            while current != self.info.id {
                if self.patches.y_of(current) {
                    return Err("positioned");
                }
                let block = self.records.blocks.get(current).ok_or("records")?;
                if block.parent == NO_RECORD {
                    break;
                }
                current = block.parent;
                steps += 1;
                if steps > 4096 {
                    return Err("records");
                }
            }
        }
        Ok(())
    }
}

struct Ending {
    height: f32,
    margin_bottom: f32,
    auto_content: f32,
    content: f32,
}

fn ending(used: &Used, bfc: bool, cursor: f32, pending: Strut) -> Ending {
    let collapses_end = !bfc
        && !used.has_bottom_edge
        && used.height.is_none()
        && used.min_height <= cursor.max(0.0) + 1e-4;
    let (auto_content, margin_bottom) = if collapses_end {
        let end = Strut::of(used.margin_bottom).with(pending);
        (cursor.max(0.0), end.sum())
    } else {
        ((cursor + pending.sum()).max(0.0), used.margin_bottom)
    };
    let content = used.height.unwrap_or(auto_content);
    let content = content
        .max(0.0)
        .max(used.min_height)
        .min(used.max_height)
        .max(0.0);
    Ending {
        height: content + used.edges_y,
        margin_bottom,
        auto_content,
        content,
    }
}
