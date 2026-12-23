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
use super::styles::{is_special, Role, Styles, STYLE_MARKER, STYLE_PLACES_ITEMS};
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
pub(super) fn apply(
    records: &mut Records,
    doc: &Document,
    styles: &mut Styles<'_>,
    finder: &mut LineFinder<'_>,
    marks: &Marks,
) -> Outcome {
    let changes = match collect(records, doc, styles, finder, marks) {
        Ok(changes) => changes,
        Err(reason) => return Outcome::NotCovered(reason),
    };
    for (index, paragraph) in changes {
        if let Some(slot) = records.paragraphs.get_mut(index) {
            *slot = paragraph;
        }
    }
    Outcome::Covered
}

fn collect(
    records: &Records,
    doc: &Document,
    styles: &mut Styles<'_>,
    finder: &mut LineFinder<'_>,
    marks: &Marks,
) -> Result<Vec<(u32, ParagraphRecord)>, &'static str> {
    check_marks(marks)?;
    let mut changes = Vec::new();
    for &root in &marks.roots {
        let block = records.blocks.get(root).ok_or("marks")?;
        let prepared = prepare_block(records, doc, styles, root, block)?;
        let mut found = false;
        for (index, paragraph) in records.paragraphs.iter().enumerate() {
            if paragraph.block != root {
                continue;
            }
            found = true;
            let new = relayout(doc, styles, finder, paragraph, &prepared)?;
            changes.push((index as u32, new));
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
    Ok(changes)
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
    if entry.flags & STYLE_MARKER != 0 {
        return Err("marker");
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

fn check_style(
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

fn relayout(
    doc: &Document,
    styles: &mut Styles<'_>,
    finder: &mut LineFinder<'_>,
    old: &ParagraphRecord,
    prepared: &Prepared,
) -> Result<ParagraphRecord, &'static str> {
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
    let last_baseline = lines.last.0 + lines.last.1;
    let same = lines.height.to_bits() == old.height.to_bits()
        && lines.count == old.lines
        && first_baseline.to_bits() == old.first_baseline.to_bits()
        && last_baseline.to_bits() == old.last_baseline.to_bits();
    if !same {
        return Err("outputs");
    }
    Ok(ParagraphRecord {
        block: old.block,
        first: old.first,
        lines: lines.count,
        y: old.y,
        height: lines.height,
        first_baseline,
        last_baseline,
        widths: lines.widths,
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
