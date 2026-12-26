// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Rule 2 of reuse after an edit, for paragraphs: lay out the changed runs with the stored
//! inputs and stop when every output is equal.

use smallvec::SmallVec;
use style::selector_parser::PseudoElement;
use wave_dom::flat_tree::flat_parent;
use wave_dom::{Document, NodeId};

use super::dirty::{Marks, BELOW, CHILDREN, DIRTY, TEXT};
use super::flat;
use super::flow::{resolve_in, Strut, Used};
use super::record::{
    BlockCold, BlockRecord, ParagraphRecord, NO_RECORD, RECORD_AFTER, RECORD_ANONYMOUS,
    RECORD_ATOMIC, RECORD_BEFORE, RECORD_CUT, RECORD_DEAD, RECORD_FLOATED, RECORD_FLOATS_IN,
    RECORD_ISLAND, RECORD_POSITIONED, RECORD_THROUGH,
};
use super::shift;
use super::styles::{is_special, Role, Styles, STYLE_BIDI, STYLE_PLACES_ITEMS};
use super::walk::Records;
use crate::fc::inline::{AtomicLayout, AtomicSpec, LineFinder};
use crate::geometry::Direction;
use crate::style_extract::{
    AlignValue, DisplayMode, FlexDirection, FloatSide, LengthPctAuto, PositionKind,
};

/// What one update found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Outcome {
    /// The records hold the new layout.
    Covered,
    /// The caller has to sweep the page fresh.
    NotCovered(&'static str),
}

struct Prepared {
    node: NodeId,
    style: u32,
    width: f32,
    used: Used,
    flex: bool,
}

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

/// All record writes of one update, applied only after every check passed.
#[derive(Default)]
pub(super) struct Patches {
    pub(super) blocks: Vec<(u32, BlockRecord, BlockCold)>,
    pub(super) paragraphs: Vec<(u32, f32)>,
    pub(super) positioned: Vec<(usize, f32)>,
}

impl Patches {
    pub(super) fn y_of(&self, records: &Records, index: u32) -> bool {
        self.blocks.iter().any(|&(at, block, _)| {
            at == index
                && records
                    .blocks
                    .get(at)
                    .is_some_and(|old| old.y.to_bits() != block.y.to_bits())
        })
    }

    pub(super) fn positioned_moved(&self, index: usize) -> bool {
        self.positioned.iter().any(|&(at, _)| at == index)
    }

    pub(super) fn paragraph_moved(&self, index: u32) -> bool {
        self.paragraphs.iter().any(|&(at, _)| at == index)
    }
}

pub(super) struct PositionedInfo {
    pub(super) origins: Vec<usize>,
    pub(super) inline_origins: Vec<(usize, u32)>,
    pub(super) auto_top: Vec<(usize, u32)>,
    pub(super) height_dependent: Vec<usize>,
}

pub(super) const KNOWN: u32 = RECORD_ISLAND
    | RECORD_FLOATED
    | RECORD_CUT
    | RECORD_THROUGH
    | RECORD_DEAD
    | RECORD_ANONYMOUS
    | RECORD_ATOMIC
    | RECORD_POSITIONED
    | RECORD_BEFORE
    | RECORD_AFTER;

pub(super) fn chain_ids(records: &Records, root: u32) -> Result<SmallVec<[u32; 32]>, &'static str> {
    let mut chain = SmallVec::new();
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

pub(super) fn check_block(
    styles: &Styles<'_>,
    block: &BlockRecord,
    style_id: u32,
    used: &Used,
    allow_floats: bool,
) -> Result<(), &'static str> {
    let entry = styles.get(style_id);
    if block.flags & KNOWN != 0 {
        return Err("flags");
    }
    if !allow_floats && block.flags & RECORD_FLOATS_IN != 0 {
        return Err("floats");
    }
    if entry.role != Role::Block {
        return Err("block");
    }
    if entry.flags & STYLE_PLACES_ITEMS != 0 {
        return Err("items");
    }
    // A definite height keeps the box's height fixed while its children still move, so replay
    // handles it. A percentage with no basis, or quirks fill, stays refused.
    if used.height.is_none() && (!entry.style.height.is_auto() || used.pct_height.is_some()) {
        return Err("height");
    }
    Ok(())
}

/// Whether an edited island root is a grid, flex or table that the sweep kernel can lay out.
pub(super) fn check_island(
    styles: &Styles<'_>,
    block: &BlockRecord,
    style_id: u32,
    used: &Used,
) -> Result<(), &'static str> {
    let entry = styles.get(style_id);
    if block.flags & KNOWN != 0 {
        return Err("flags");
    }
    if block.flags & RECORD_FLOATS_IN != 0 {
        return Err("floats");
    }
    if !matches!(
        entry.style.display,
        DisplayMode::Flex | DisplayMode::Grid | DisplayMode::Table | DisplayMode::InlineTable
    ) {
        return Err("block");
    }
    if !entry.style.height.is_auto() || used.height.is_some() || used.pct_height.is_some() {
        return Err("height");
    }
    Ok(())
}

/// The containing block basis that the sweep's flow walk would give a child of `parent`.
#[derive(Clone, Copy)]
pub(super) struct FlowParent {
    pub(super) width: f32,
    pub(super) height: Option<f32>,
    pub(super) dir: Direction,
    pub(super) align: Option<AlignValue>,
}

pub(super) fn flow_parent(
    doc: &Document,
    styles: &mut Styles<'_>,
    records: &Records,
    parent: u32,
) -> Result<FlowParent, &'static str> {
    if doc.is_quirks_mode() || doc.is_terminal_mode() {
        return Err("quirks");
    }
    let chain = chain_ids(records, parent)?;
    let viewport = doc.viewport();
    let (mut basis, mut height) = (viewport.width, Some(viewport.height));
    let (mut dir, mut align) = (Direction::Ltr, None);
    for (position, &id) in chain.iter().enumerate() {
        let record = records.blocks.get(id).ok_or("records")?;
        if record.flags & RECORD_FLOATS_IN != 0 {
            return Err("floats");
        }
        if record.flags != 0 {
            return Err("flags");
        }
        let el = doc.element(record.node).ok_or("block")?;
        let style_id = styles.of(el).ok_or("style")?;
        let role = styles.get(style_id).role;
        let display = styles.get(style_id).style.display;
        let container = matches!(
            display,
            DisplayMode::Flex | DisplayMode::Grid | DisplayMode::Table | DisplayMode::InlineTable
        );
        if role != Role::Block && !(role == Role::Island && container) {
            return Err("block");
        }
        let mut used = {
            let entry = styles.get(style_id);
            let style = &entry.style;
            if position == 0 {
                resolve_in(style, basis.max(0.0), height, style.direction, None)
            } else {
                resolve_in(style, basis.max(0.0), height, dir, align)
            }
        };
        if (used.width + used.edges_x).to_bits() != record.width.to_bits() {
            if !styles.get(style_id).style.width.is_auto() {
                return Err("width");
            }
            used.width = (record.width - used.edges_x).max(0.0);
        }
        let entry = styles.get(style_id);
        basis = used.width;
        height = used.height;
        dir = entry.style.direction;
        align = entry.style.rare.as_ref().and_then(|rare| rare.block_align);
    }
    Ok(FlowParent {
        width: basis,
        height,
        dir,
        align,
    })
}

pub(super) fn pct(value: LengthPctAuto) -> bool {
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

pub(super) fn positioned_checks(
    records: &Records,
    doc: &Document,
    styles: &mut Styles<'_>,
    id: u32,
) -> Result<PositionedInfo, &'static str> {
    let mut info = PositionedInfo {
        origins: Vec::new(),
        inline_origins: Vec::new(),
        auto_top: Vec::new(),
        height_dependent: Vec::new(),
    };
    // Without an establishing box the containing block is the viewport, whose height does not
    // change with this record's height.
    let establishes = records
        .blocks
        .get(id)
        .and_then(|block| doc.element(block.node))
        .and_then(|el| styles.of(el))
        .is_some_and(|style_id| styles.get(style_id).style.is_abs_cb());
    for (index, record) in records.positioned.iter().enumerate() {
        if record.origin == id {
            if record.paragraph != NO_RECORD {
                info.inline_origins.push((index, record.paragraph));
            } else {
                info.origins.push(index);
            }
        }
        if record.block != id {
            continue;
        }
        let el = doc.element(record.node).ok_or("positioned")?;
        let style_id = styles.of(el).ok_or("style")?;
        let style = &styles.get(style_id).style;
        if matches!(style.inset()[0], LengthPctAuto::Auto) {
            info.auto_top.push((index, record.origin));
        }
        if style.position == PositionKind::Fixed || !establishes {
            continue;
        }
        if !matches!(style.inset()[2], LengthPctAuto::Auto)
            || !matches!(style.inset()[0], LengthPctAuto::Auto | LengthPctAuto::Px(_))
            || pct(style.height)
            || pct(style.min_height())
            || pct(style.max_height())
        {
            info.height_dependent.push(index);
        }
    }
    Ok(info)
}

pub(super) fn collect_children(
    records: &Records,
    id: u32,
    end: u32,
) -> Result<Vec<u32>, &'static str> {
    let mut blocks = Vec::new();
    let mut next = id.checked_add(1).ok_or("records")?;
    while next < end {
        let child = records.blocks.get(next).ok_or("records")?;
        let after = child.end.max(next + 1);
        if child.parent == id {
            let flags = child.flags;
            if flags & (RECORD_DEAD | RECORD_POSITIONED | RECORD_ATOMIC) != 0 {
            } else if flags & RECORD_THROUGH != 0 {
                if flags != RECORD_THROUGH {
                    return Err("through");
                }
                blocks.push(next);
            } else if flags & (RECORD_ANONYMOUS | RECORD_BEFORE | RECORD_AFTER) != 0 {
                return Err("generated");
            } else {
                blocks.push(next);
            }
        }
        next = after;
    }
    Ok(blocks)
}

pub(super) struct Ending {
    pub(super) height: f32,
    pub(super) margin_bottom: f32,
    pub(super) auto_content: f32,
    pub(super) content: f32,
}

pub(super) fn ending(used: &Used, bfc: bool, cursor: f32, pending: Strut) -> Ending {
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
    let content = used
        .height
        .unwrap_or(auto_content)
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

pub(super) fn check_positioned(
    records: &Records,
    patches: &Patches,
    info: &PositionedInfo,
    id: u32,
    old_height: f32,
    new_height: f32,
) -> Result<(), &'static str> {
    for &(index, origin) in &info.auto_top {
        if patches.positioned_moved(index) {
            return Err("positioned");
        }
        let mut current = origin;
        let mut steps = 0u32;
        while current != id && current != NO_RECORD {
            if patches.y_of(records, current) {
                return Err("positioned");
            }
            let block = records.blocks.get(current).ok_or("records")?;
            current = block.parent;
            steps += 1;
            if steps > 4096 {
                return Err("records");
            }
        }
    }
    for &(_, paragraph) in &info.inline_origins {
        if patches.paragraph_moved(paragraph) {
            return Err("positioned");
        }
    }
    if old_height.to_bits() != new_height.to_bits() && !info.height_dependent.is_empty() {
        return Err("positioned");
    }
    Ok(())
}

/// The child edit path, outlined so its sweep frame stays out of `apply`.
#[inline(never)]
fn child_edit_outcome<'a>(
    records: &mut Records,
    doc: &'a Document,
    styles: &mut Styles<'a>,
    finder: &mut LineFinder<'a>,
    marks: &Marks,
    layout: Option<super::island::OldLayout<'a>>,
) -> Option<Outcome> {
    if !super::child_edit::wanted(marks) {
        return None;
    }
    let layout = layout?;
    match super::child_edit::apply(records, doc, styles, finder, marks, layout) {
        Outcome::Covered => Some(Outcome::Covered),
        Outcome::NotCovered(reason) => {
            let text_only = marks
                .bytes
                .get(marks.roots[0] as usize)
                .is_some_and(|&byte| byte == TEXT);
            if text_only {
                None
            } else {
                Some(Outcome::NotCovered(reason))
            }
        }
    }
}

/// Lay out the paragraphs of the dirty blocks again and write their records if nothing moved.
pub(super) fn apply<'a>(
    records: &mut Records,
    doc: &'a Document,
    styles: &mut Styles<'a>,
    finder: &mut LineFinder<'a>,
    marks: &Marks,
    live: Option<super::probe::OldPage<'_>>,
    layout: Option<super::island::OldLayout<'a>>,
) -> Outcome {
    let outcome = if marks.roots.is_empty() && !marks.counters {
        Outcome::Covered
    } else if let Some(outcome) = child_edit_outcome(records, doc, styles, finder, marks, layout) {
        outcome
    } else {
        match collect(records, doc, styles, finder, marks, live) {
            Err(reason) => Outcome::NotCovered(reason),
            Ok(collected) => match collected.height {
                None => {
                    write(records, collected.changes, collected.atomics, None);
                    Outcome::Covered
                }
                Some(changed) => {
                    let root = marks.roots[0];
                    match shift::propagate(records, doc, styles, root, changed) {
                        Ok(patches) => {
                            write(records, collected.changes, collected.atomics, Some(patches));
                            Outcome::Covered
                        }
                        Err(reason) => Outcome::NotCovered(reason),
                    }
                }
            },
        }
    };
    if outcome == Outcome::Covered {
        // The patched records describe the new layout, so the old saved ranges no longer match.
        records.reuse = Default::default();
        records.live_memo.clear();
        records.shrink();
    }
    outcome
}

struct Collected {
    changes: Vec<(u32, ParagraphRecord)>,
    atomics: Vec<(u32, f32, f32)>,
    height: Option<ChangedParagraph>,
}

pub(super) fn write_patches(records: &mut Records, patches: Patches) {
    write(records, Vec::new(), Vec::new(), Some(patches));
}

fn write(
    records: &mut Records,
    changes: Vec<(u32, ParagraphRecord)>,
    atomics: Vec<(u32, f32, f32)>,
    patches: Option<Patches>,
) {
    for (index, paragraph) in changes {
        if let Some(slot) = records.paragraphs.get_mut(index) {
            *slot = paragraph;
        }
    }
    for (index, x, y) in atomics {
        if let Some(block) = records.blocks.get_mut(index) {
            block.x = x;
            block.y = y;
        }
    }
    let Some(patches) = patches else {
        return;
    };
    for (index, block, cold) in patches.blocks {
        if block.flags & RECORD_FLOATED != 0 {
            records.has_floats = true;
        }
        if let Some(slot) = records.blocks.get_mut(index) {
            *slot = block;
        }
        if let Some(slot) = records.blocks.cold_mut(index) {
            *slot = cold;
        }
    }
    for (index, y) in patches.paragraphs {
        if let Some(paragraph) = records.paragraphs.get_mut(index) {
            paragraph.y = y;
        }
    }
    for (index, y) in patches.positioned {
        if let Some(position) = records
            .positioned
            .get_mut(index)
            .and_then(|r| r.position.as_mut())
        {
            position.y = y;
        }
    }
}

#[inline(never)]
fn collect<'a>(
    records: &Records,
    doc: &'a Document,
    styles: &mut Styles<'a>,
    finder: &mut LineFinder<'_>,
    marks: &Marks,
    live: Option<super::probe::OldPage<'_>>,
) -> Result<Collected, &'static str> {
    check_marks(records, marks)?;
    let mut changes = Vec::new();
    let mut atomics = Vec::new();
    let mut height = None;
    for &root in &marks.roots {
        let block = records.blocks.get(root).ok_or("marks")?;
        if block.flags & (RECORD_ISLAND | RECORD_CUT) != 0 {
            let old = live.ok_or("live")?;
            let rect = old
                .fragment_of(block.node)
                .and_then(|id| old.exact_rect(id))
                .ok_or("live")?;
            if rect.width.to_bits() != block.width.to_bits()
                || rect.height.to_bits() != block.height.to_bits()
            {
                return Err("liveSize");
            }
            continue;
        }
        let prepared = prepare_block(records, doc, styles, root, block)?;
        let mut found = false;
        for (index, paragraph) in records.paragraphs.iter().enumerate() {
            if paragraph.block != root {
                continue;
            }
            found = true;
            match relayout(
                records,
                doc,
                styles,
                finder,
                paragraph,
                &prepared,
                index as u32,
                &mut atomics,
            )? {
                Relaid::Same(new) => {
                    if prepared.flex {
                        return Err("width");
                    }
                    changes.push((index as u32, new));
                }
                Relaid::Height {
                    record,
                    first,
                    last,
                } => {
                    if height.is_some() || marks.roots.len() != 1 {
                        return Err("multi");
                    }
                    height = Some((root, index as u32, record, first, last));
                    changes.push((index as u32, record));
                }
            }
        }
        if !found {
            return Err("noParagraph");
        }
    }
    if changes
        .iter()
        .any(|(index, _)| records.paragraphs.get(*index).is_none())
    {
        return Err("records");
    }
    let height = match height {
        None => None,
        Some((root, index, new, first, last)) => {
            let is_all = paragraph_is_all(records, root)?;
            Some(ChangedParagraph {
                index,
                new,
                first,
                last,
                is_all,
            })
        }
    };
    Ok(Collected {
        changes,
        atomics,
        height,
    })
}

/// Whether a paragraph of the root block is the only content of the block, so lines are all of it.
fn paragraph_is_all(records: &Records, root: u32) -> Result<bool, &'static str> {
    let block = records.blocks.get(root).ok_or("records")?;
    let mut next = root.checked_add(1).ok_or("records")?;
    while next < block.end {
        let child = records.blocks.get(next).ok_or("records")?;
        let after = child.end.max(next + 1);
        if child.parent == root
            && child.flags & RECORD_DEAD == 0
            && child.flags & RECORD_POSITIONED == 0
        {
            if child.flags & RECORD_ATOMIC != 0 {
                next = after;
                continue;
            }
            if child.flags & (RECORD_FLOATED | RECORD_ISLAND | RECORD_CUT) != 0 {
                return Ok(false);
            }
            if child.flags == 0 {
                return Ok(false);
            }
            return Err("flags");
        }
        next = after;
    }
    let count = records
        .paragraphs
        .iter()
        .filter(|paragraph| paragraph.block == root)
        .count();
    if count == 1 {
        Ok(true)
    } else {
        Err("lines")
    }
}

/// Check one marked record. `roots_seen` counts the roots whose marks the update handles.
fn check_mark(
    records: &Records,
    marks: &Marks,
    index: u32,
    byte: u8,
    roots_seen: &mut u32,
) -> Result<(), &'static str> {
    if byte & !(DIRTY | TEXT | CHILDREN | BELOW) != 0 {
        return Err("marksBits");
    }
    if byte & (DIRTY | TEXT | CHILDREN) == 0 {
        return Ok(());
    }
    if !marks.roots.contains(&index) {
        return Err("marksNonRoot");
    }
    if byte == TEXT {
        *roots_seen += 1;
        return Ok(());
    }
    let live = records
        .blocks
        .get(index)
        .is_some_and(|block| block.flags & (RECORD_ISLAND | RECORD_CUT) != 0);
    if byte == (TEXT | DIRTY) && live {
        *roots_seen += 1;
        return Ok(());
    }
    if byte & DIRTY != 0 {
        return Err("marksRootDirty");
    }
    if byte & CHILDREN != 0 {
        return Err("marksRootChildren");
    }
    if byte & BELOW != 0 {
        return Err("marksRootBelow");
    }
    Err("marksRootByte")
}

fn check_marks(records: &Records, marks: &Marks) -> Result<(), &'static str> {
    if marks.counters {
        return Err("counters");
    }
    let mut roots_seen = 0u32;
    if marks.spread() {
        for (index, &byte) in marks.bytes.iter().enumerate() {
            check_mark(records, marks, index as u32, byte, &mut roots_seen)?;
        }
    } else {
        for (index, byte) in marks.marked_records() {
            check_mark(records, marks, index, byte, &mut roots_seen)?;
        }
    }
    if roots_seen as usize != marks.roots.len() {
        return Err("marksRootCount");
    }
    Ok(())
}

#[inline(never)]
fn prepare_block(
    records: &Records,
    doc: &Document,
    styles: &mut Styles<'_>,
    index: u32,
    block: &super::record::BlockRecord,
) -> Result<Prepared, &'static str> {
    if doc.is_quirks_mode() || doc.is_terminal_mode() {
        return Err("quirks");
    }
    if block.flags & RECORD_FLOATS_IN != 0 {
        return Err("floats");
    }
    let known = RECORD_ISLAND
        | RECORD_FLOATED
        | RECORD_CUT
        | RECORD_THROUGH
        | RECORD_DEAD
        | RECORD_ANONYMOUS
        | RECORD_ATOMIC
        | RECORD_POSITIONED;
    if block.flags & known != 0 {
        return Err("flags");
    }
    let node = block.node;
    let el = doc.element(node).ok_or("block")?;
    if needs_flat(doc, node, el) {
        return Err("flat");
    }
    let style = styles.of(el).ok_or("block")?;
    let entry = styles.get(style);
    if entry.role != Role::Block {
        return Err("block");
    }
    if entry.flags & STYLE_PLACES_ITEMS != 0 {
        return Err("items");
    }
    if matches!(
        entry.style.position,
        PositionKind::Absolute | PositionKind::Fixed
    ) {
        return Err("positioned");
    }
    check_style(styles, node, style)?;
    if styles.pseudo(node, PseudoElement::Before).is_some()
        || styles.pseudo(node, PseudoElement::After).is_some()
    {
        return Err("generated");
    }
    check_ancestors(doc, styles, node)?;
    let (width, used, flex) = content_width(doc, styles, records, index, block)?;
    Ok(Prepared {
        node,
        style,
        width,
        used,
        flex,
    })
}

pub(super) fn check_style(
    styles: &mut Styles<'_>,
    node: NodeId,
    style: u32,
) -> Result<(), &'static str> {
    let entry = styles.get(style);
    if entry.style.is_multicol() {
        return Err("columns");
    }
    if entry.style.writing_mode.is_vertical() {
        return Err("vertical");
    }
    if entry.style.line_clamp().is_some() {
        return Err("lineClamp");
    }
    if entry.style.float != FloatSide::None {
        return Err("floats");
    }
    if styles.has_first_styles(node) {
        return Err("firstLine");
    }
    if entry.flags & STYLE_BIDI != 0 {
        return Err("bidi");
    }
    Ok(())
}

pub(super) fn check_ancestors(
    doc: &Document,
    styles: &mut Styles<'_>,
    node: NodeId,
) -> Result<(), &'static str> {
    let mut current = flat_parent(doc, node);
    let mut steps = 0u32;
    while let Some(parent) = current {
        steps += 1;
        if steps > 4096 {
            return Err("ancestors");
        }
        if let Some(el) = doc.element(parent) {
            if needs_flat(doc, parent, el) {
                return Err("flat");
            }
            if let Some(style) = styles.of(el) {
                check_style(styles, parent, style)?;
            }
        }
        current = flat_parent(doc, parent);
    }
    Ok(())
}

pub(super) fn needs_flat(
    doc: &Document,
    node: NodeId,
    el: &wave_dom::element::ElementData,
) -> bool {
    if !flat::needs_flat(el) {
        return false;
    }
    if el.ns.is_html() && &*el.local_name == "details" {
        if flat::is_closed(doc, node) {
            return true;
        }
        let first = doc.links(node).and_then(|links| links.first_child());
        return flat::summary(doc, node).is_some_and(|summary| first != Some(summary));
    }
    true
}

pub(super) fn content_width(
    doc: &Document,
    styles: &mut Styles<'_>,
    records: &Records,
    index: u32,
    block: &super::record::BlockRecord,
) -> Result<(f32, Used, bool), &'static str> {
    let mut chain: SmallVec<[u32; 32]> = SmallVec::new();
    let mut current = index;
    loop {
        chain.push(current);
        let record = records.blocks.get(current).ok_or("records")?;
        if record.parent == NO_RECORD {
            break;
        }
        if chain.len() > 4096 {
            return Err("records");
        }
        current = record.parent;
    }
    let mut basis = doc.viewport().width;
    let mut height_basis = Some(doc.viewport().height);
    let mut flex = false;
    let mut flex_parent: Option<u32> = None;
    for &id in chain.iter().rev() {
        let record = records.blocks.get(id).ok_or("records")?;
        let el = doc.element(record.node).ok_or("records")?;
        let style = styles.of(el).ok_or("records")?;
        let mut used = resolve_in(
            &styles.get(style).style,
            basis.max(0.0),
            height_basis,
            Direction::Ltr,
            None,
        );
        if let Some(parent) = flex_parent.take() {
            let container = &styles.get(parent).style;
            let item = &styles.get(style).style;
            let definite = !item.width.is_auto();
            let stretch = matches!(
                container.display,
                DisplayMode::Flex | DisplayMode::InlineFlex
            ) && matches!(
                container.flex_direction(),
                FlexDirection::Column | FlexDirection::ColumnReverse
            ) && matches!(
                container.align_items(),
                AlignValue::Normal | AlignValue::Stretch
            ) && item.width.is_auto()
                && (!container.width.is_auto()
                    || !matches!(container.display, DisplayMode::InlineFlex));
            let grow = item.flex_grow() > 0.0
                && matches!(
                    item.flex_basis(),
                    LengthPctAuto::Px(_) | LengthPctAuto::Percent(_) | LengthPctAuto::Calc { .. }
                )
                && matches!(
                    item.min_width(),
                    LengthPctAuto::Px(_) | LengthPctAuto::Percent(_) | LengthPctAuto::Calc { .. }
                );
            if !(definite || stretch || grow) {
                flex = true;
            }
        }
        if matches!(
            styles.get(style).style.display,
            DisplayMode::Flex | DisplayMode::Grid | DisplayMode::Table | DisplayMode::InlineTable
        ) {
            flex_parent = Some(style);
        }
        if id == index {
            if (used.width + used.edges_x).to_bits() != block.width.to_bits() {
                if !styles.get(style).style.width.is_auto() {
                    return Err("width");
                }
                used.width = (block.width - used.edges_x).max(0.0);
            }
            return Ok((used.width, used, flex));
        }
        basis = if (used.width + used.edges_x).to_bits() == record.width.to_bits() {
            used.width
        } else {
            record.width - used.edges_x
        };
        height_basis = used.pct_height;
    }
    Err("records")
}

enum Relaid {
    Same(ParagraphRecord),
    Height {
        record: ParagraphRecord,
        first: (f32, f32),
        last: (f32, f32),
    },
}

#[inline(never)]
fn relayout(
    records: &Records,
    doc: &Document,
    styles: &mut Styles<'_>,
    finder: &mut LineFinder<'_>,
    old: &ParagraphRecord,
    prepared: &Prepared,
    index: u32,
    atomics_out: &mut Vec<(u32, f32, f32)>,
) -> Result<Relaid, &'static str> {
    let specs = records
        .atomic_ranges
        .binary_search_by_key(&index, |range| range.paragraph)
        .ok()
        .map(|at| {
            let range = records.atomic_ranges[at];
            let start = range.start as usize;
            records.atomics[start..start + range.len as usize].to_vec()
        })
        .unwrap_or_default();
    let nodes = collect_run(doc, styles, finder, prepared.node, old.first, &specs)?;
    if old.lines == 0 {
        return Err("lines");
    }
    let is_all = paragraph_is_all(records, old.block)?;
    let mut positions = Vec::new();
    let entry = styles.get(prepared.style);
    let text_style = finder.text_style(&entry.style);
    let edges = (
        if is_all { prepared.used.edge_left } else { 0.0 },
        prepared.used.edge_top,
        prepared.width + prepared.used.edges_x,
    );
    let layout = (!specs.is_empty()).then(|| AtomicLayout {
        specs: &specs,
        origin: if is_all {
            (prepared.used.edge_left, prepared.used.edge_top)
        } else {
            (0.0, 0.0)
        },
        border_inline: if is_all {
            prepared.width + prepared.used.edges_x
        } else {
            prepared.width
        },
        positions: &mut positions,
        block_basis: if is_all {
            prepared.used.height
        } else {
            prepared.used.pct_height
        },
    });
    let lines = finder.find(
        doc,
        &entry.style,
        entry.address,
        text_style,
        &nodes,
        prepared.width,
        None,
        layout,
        &[],
        edges,
        &mut Vec::new(),
        None,
        &[],
        "",
    );
    if !specs.is_empty() {
        let (left, top) = if is_all {
            (0.0, 0.0)
        } else {
            (prepared.used.edge_left, old.y)
        };
        let mut children = Vec::new();
        let end = records.blocks.get(old.block).map_or(0, |block| block.end);
        let mut next = old.block.checked_add(1).ok_or("records")?;
        while next < end {
            let block = records.blocks.get(next).ok_or("records")?;
            let after = block.end.max(next + 1);
            if block.parent == old.block && block.flags & RECORD_ATOMIC != 0 {
                children.push((block.node, next));
            }
            next = after;
        }
        let mut child = 0;
        for position in &positions {
            while child < children.len() && children[child].0 != position.node {
                child += 1;
            }
            if let Some(&(_, record)) = children.get(child) {
                atomics_out.push((record, left + position.x, top + position.y));
                child += 1;
            }
        }
    }
    let first_baseline = lines.first.0 + lines.first.1;
    let same = lines.height.to_bits() == old.height.to_bits()
        && lines.count == old.lines
        && first_baseline.to_bits() == old.first_baseline.to_bits()
        && lines.last.0.to_bits() == old.last_top.to_bits()
        && lines.last.1.to_bits() == old.last_ascent.to_bits();
    let record = ParagraphRecord {
        block: old.block,
        first: old.first,
        lines: lines.count,
        y: old.y,
        height: lines.height,
        first_baseline,
        last_top: lines.last.0,
        last_ascent: lines.last.1,
        widths: lines.widths,
    };
    if same {
        return Ok(Relaid::Same(record));
    }
    if lines.height.to_bits() == old.height.to_bits() {
        return Err("outputs");
    }
    if lines.count == 0 {
        return Err("lines");
    }
    Ok(Relaid::Height {
        record,
        first: lines.first,
        last: lines.last,
    })
}

#[inline(never)]
fn collect_run(
    doc: &Document,
    styles: &mut Styles<'_>,
    finder: &mut LineFinder<'_>,
    block: NodeId,
    first: NodeId,
    specs: &[AtomicSpec],
) -> Result<Vec<NodeId>, &'static str> {
    if first == block {
        return Err("generated");
    }
    let mut nodes = Vec::new();
    let mut next = Some(first);
    let mut steps = 0u32;
    while let Some(node) = next {
        steps += 1;
        if steps > 100_000 {
            return Err("run");
        }
        if let Some(el) = doc.element(node) {
            let style = styles.of(el);
            let role = style.map_or(Role::None, |id| styles.get(id).role);
            match role {
                Role::Inline => {
                    if !specs.iter().any(|spec| spec.node == node) {
                        let id = style.ok_or("style")?;
                        validate_inline(doc, styles, finder, node, el, id, specs)?;
                    }
                    nodes.push(node);
                }
                Role::None => nodes.push(node),
                Role::OutOfFlow => return Err("positioned"),
                Role::Float => return Err("floats"),
                Role::Block | Role::Island => break,
                Role::Contents => return Err("contents"),
            }
        } else {
            nodes.push(node);
        }
        next = flat::after(doc, block, node, false);
    }
    if nodes.is_empty() {
        return Err("nodes");
    }
    Ok(nodes)
}

fn validate_inline(
    doc: &Document,
    styles: &mut Styles<'_>,
    finder: &mut LineFinder<'_>,
    node: NodeId,
    el: &wave_dom::element::ElementData,
    style: u32,
    specs: &[AtomicSpec],
) -> Result<(), &'static str> {
    if styles.get(style).style.display != DisplayMode::Inline || is_special(el) {
        return Err("atomics");
    }
    if needs_flat(doc, node, el) {
        return Err("flat");
    }
    check_style(styles, node, style)?;
    if styles.pseudo(node, PseudoElement::Before).is_some()
        || styles.pseudo(node, PseudoElement::After).is_some()
    {
        return Err("generated");
    }
    let entry = styles.get(style);
    finder.note_style(entry.address, &entry.style);
    let mut next = doc.links(node).and_then(|links| links.first_child());
    while let Some(child) = next {
        if let Some(child_el) = doc.element(child) {
            let child_style = styles.of(child_el);
            let role = child_style.map_or(Role::None, |id| styles.get(id).role);
            match role {
                Role::Inline => {
                    if specs.iter().any(|spec| spec.node == child) {
                        next = doc.links(child).and_then(|links| links.next_sibling);
                        continue;
                    }
                    let id = child_style.ok_or("style")?;
                    validate_inline(doc, styles, finder, child, child_el, id, specs)?;
                }
                Role::None => {}
                Role::OutOfFlow => return Err("positioned"),
                Role::Float => return Err("floats"),
                Role::Block | Role::Island => return Err("block"),
                Role::Contents => return Err("contents"),
            }
        }
        next = doc.links(child).and_then(|links| links.next_sibling);
    }
    Ok(())
}
