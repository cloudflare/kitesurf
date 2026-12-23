// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Rule 2 of reuse after an edit, for paragraphs: lay out the changed runs with the stored
//! inputs and stop when every output is equal.

use style::selector_parser::PseudoElement;
use style::values::computed::UnicodeBidi;
use wave_dom::flat_tree::flat_parent;
use wave_dom::{Document, NodeId};

use super::dirty::{Marks, BELOW, CHILDREN, DIRTY, TEXT};
use super::flat;
use super::flow::resolve_in;
use super::record::{
    ParagraphRecord, RECORD_ANONYMOUS, RECORD_ATOMIC, RECORD_CUT, RECORD_DEAD, RECORD_FLOATED,
    RECORD_FLOATS_IN, RECORD_ISLAND, RECORD_POSITIONED, RECORD_THROUGH, NO_RECORD,
};
use super::shift::{self, ChangedParagraph, Patches};
use super::styles::{is_special, Role, Styles, STYLE_PLACES_ITEMS};
use super::walk::Records;
use crate::fc::inline::{computed_unicode_bidi, LineFinder};
use crate::geometry::Direction;
use crate::style_extract::{DisplayMode, FloatSide, PositionKind};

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
}

/// Lay out the paragraphs of the dirty blocks again and write their records if nothing moved.
pub(super) fn apply<'a>(
    records: &mut Records,
    doc: &'a Document,
    styles: &mut Styles<'a>,
    finder: &mut LineFinder<'_>,
    marks: &Marks,
) -> Outcome {
    let collected = match collect(records, doc, styles, finder, marks) {
        Ok(collected) => collected,
        Err(reason) => return Outcome::NotCovered(reason),
    };
    let patches = match collected.height {
        None => None,
        Some(changed) => {
            let root = marks.roots[0];
            match shift::propagate(records, doc, styles, root, changed) {
                Ok(patches) => Some(patches),
                Err(reason) => return Outcome::NotCovered(reason),
            }
        }
    };
    write(records, collected.changes, patches);
    Outcome::Covered
}

struct Collected {
    changes: Vec<(u32, ParagraphRecord)>,
    height: Option<ChangedParagraph>,
}

fn write(records: &mut Records, changes: Vec<(u32, ParagraphRecord)>, patches: Option<Patches>) {
    for (index, paragraph) in changes {
        if let Some(slot) = records.paragraphs.get_mut(index) {
            *slot = paragraph;
        }
    }
    let Some(patches) = patches else {
        return;
    };
    for patch in patches.blocks {
        let Some(block) = records.blocks.get_mut(patch.index) else {
            continue;
        };
        if let Some(value) = patch.y {
            block.y = value;
        }
        if let Some(value) = patch.height {
            block.height = value;
        }
        if let Some(value) = patch.first_baseline {
            block.first_baseline = value;
        }
        if let Some(value) = patch.last_baseline {
            block.last_baseline = value;
        }
        if let Some(value) = patch.reach_top {
            block.reach_top = value;
        }
        if let Some(value) = patch.reach_bottom {
            block.reach_bottom = value;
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

fn collect<'a>(
    records: &Records,
    doc: &'a Document,
    styles: &mut Styles<'a>,
    finder: &mut LineFinder<'_>,
    marks: &Marks,
) -> Result<Collected, &'static str> {
    check_marks(marks)?;
    let mut changes = Vec::new();
    let mut height = None;
    for &root in &marks.roots {
        let block = records.blocks.get(root).ok_or("marks")?;
        let prepared = prepare_block(records, doc, styles, root, block)?;
        let mut found = false;
        for (index, paragraph) in records.paragraphs.iter().enumerate() {
            if paragraph.block != root {
                continue;
            }
            found = true;
            match relayout(doc, styles, finder, paragraph, &prepared)? {
                Relaid::Same(new) => changes.push((index as u32, new)),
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
    Ok(Collected { changes, height })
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
                return Err("atomics");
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

fn check_marks(marks: &Marks) -> Result<(), &'static str> {
    if marks.counters {
        return Err("counters");
    }
    let mut roots_seen = 0u32;
    for (index, &byte) in marks.bytes.iter().enumerate() {
        if byte & !(DIRTY | TEXT | CHILDREN | BELOW) != 0 {
            return Err("marks");
        }
        let is_root = marks.roots.contains(&(index as u32));
        if byte & (DIRTY | TEXT | CHILDREN) != 0 {
            if !is_root || byte != TEXT {
                return Err("marks");
            }
            roots_seen += 1;
        }
    }
    if roots_seen as usize != marks.roots.len() {
        return Err("marks");
    }
    Ok(())
}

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
    if doc.has_shadow_roots() {
        return Err("flat");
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
    if flat::needs_flat(el) {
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
    check_style(doc, styles, node, style)?;
    if styles.pseudo(node, PseudoElement::Before).is_some()
        || styles.pseudo(node, PseudoElement::After).is_some()
    {
        return Err("generated");
    }
    check_ancestors(doc, styles, node)?;
    let width = content_width(doc, styles, records, index, block)?;
    Ok(Prepared { node, style, width })
}

pub(super) fn check_style(
    doc: &Document,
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
    if entry.style.line_clamp.is_some() {
        return Err("lineClamp");
    }
    if entry.style.float != FloatSide::None {
        return Err("floats");
    }
    if styles.has_first_styles(node) {
        return Err("firstLine");
    }
    let bidi = computed_unicode_bidi(Some(doc), Some(node));
    if !matches!(bidi, UnicodeBidi::Normal | UnicodeBidi::Isolate) {
        return Err("bidi");
    }
    Ok(())
}

fn check_ancestors(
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
            if flat::needs_flat(el) {
                return Err("flat");
            }
            if let Some(style) = styles.of(el) {
                check_style(doc, styles, parent, style)?;
            }
        }
        current = flat_parent(doc, parent);
    }
    Ok(())
}

fn content_width(
    doc: &Document,
    styles: &mut Styles<'_>,
    records: &Records,
    index: u32,
    block: &super::record::BlockRecord,
) -> Result<f32, &'static str> {
    let mut chain = Vec::new();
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
    for &id in chain.iter().rev() {
        let record = records.blocks.get(id).ok_or("records")?;
        let el = doc.element(record.node).ok_or("records")?;
        let style = styles.of(el).ok_or("records")?;
        let used = resolve_in(
            &styles.get(style).style,
            basis.max(0.0),
            None,
            Direction::Ltr,
            None,
        );
        if id == index {
            if (used.width + used.edges_x).to_bits() != block.width.to_bits() {
                return Err("width");
            }
            return Ok(used.width);
        }
        basis = used.width;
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

fn relayout(
    doc: &Document,
    styles: &mut Styles<'_>,
    finder: &mut LineFinder<'_>,
    old: &ParagraphRecord,
    prepared: &Prepared,
) -> Result<Relaid, &'static str> {
    let nodes = collect_run(doc, styles, finder, prepared.node, old.first)?;
    if old.lines == 0 {
        return Err("lines");
    }
    let entry = styles.get(prepared.style);
    let text_style = finder.text_style(&entry.style);
    let lines = finder.find(
        doc,
        &entry.style,
        entry.address,
        text_style,
        &nodes,
        prepared.width,
        None,
        None,
        &[],
        (0.0, 0.0, 0.0),
        &mut Vec::new(),
        None,
        &[],
        "",
    );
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

fn collect_run(
    doc: &Document,
    styles: &mut Styles<'_>,
    finder: &mut LineFinder<'_>,
    block: NodeId,
    first: NodeId,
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
                    let id = style.ok_or("style")?;
                    validate_inline(doc, styles, finder, node, el, id)?;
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
) -> Result<(), &'static str> {
    if styles.get(style).style.display != DisplayMode::Inline {
        return Err("atomics");
    }
    if is_special(el) {
        return Err("atomics");
    }
    if flat::needs_flat(el) {
        return Err("flat");
    }
    check_style(doc, styles, node, style)?;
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
                    let id = child_style.ok_or("style")?;
                    validate_inline(doc, styles, finder, child, child_el, id)?;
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
