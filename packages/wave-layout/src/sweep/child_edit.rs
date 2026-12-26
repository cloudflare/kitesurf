// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Relayout of a block whose child list or style changed, then one splice into the records.

use smallvec::SmallVec;
use style::selector_parser::PseudoElement;
use wave_dom::child_changes::ChildPlace;
use wave_dom::flat_tree::flat_parent;
use wave_dom::{Document, NodeId};

use crate::dirty_nodes::DirtyNodes;

use super::dirty::{Marks, BELOW, CHILDREN, DIRTY, TEXT};
use super::flat;
use super::flow::{resolve_in, Used};
use super::island::{Islands, OldLayout};
use super::kept::Kept;
use super::record::{
    BlockRecord, PositionedRecord, NO_RECORD, RECORD_ATOMIC, RECORD_DEAD, RECORD_FLOATED,
    RECORD_FLOATS_IN, RECORD_POSITIONED, RECORD_THROUGH,
};
use super::shift;
use super::styles::{Role, Styles, STYLE_BFC, STYLE_SCROLLS};
use super::update::{self, Outcome};
use super::walk::nested::Mark;
use super::walk::{Records, State, Sweep};
use super::width_store::WidthStore;
use crate::fc::inline::LineFinder;
use crate::style_extract::{BoxStyle, DisplayMode, PositionKind};

/// Whether the marks name a root whose children or style changed.
pub(super) fn wanted(marks: &Marks) -> bool {
    !marks.counters
        && marks.roots.iter().any(|&root| {
            root != 0
                && marks
                    .bytes
                    .get(root as usize)
                    .is_some_and(|&byte| byte & (DIRTY | TEXT | CHILDREN) != 0)
        })
}

enum Attempt {
    Done,
    Lift,
}

pub(super) fn apply<'a>(
    records: &mut Records,
    doc: &'a Document,
    styles: &mut Styles<'a>,
    finder: &mut LineFinder<'a>,
    marks: &Marks,
    layout: OldLayout<'a>,
) -> Outcome {
    match run(records, doc, styles, finder, marks, layout) {
        Ok(()) => Outcome::Covered,
        Err(reason) => Outcome::NotCovered(reason),
    }
}

fn island_parent(records: &Records, doc: &Document, styles: &mut Styles<'_>, parent: u32) -> bool {
    let id = records
        .blocks
        .get(parent)
        .and_then(|block| doc.element(block.node))
        .and_then(|el| styles.of(el));
    id.is_some_and(|id| {
        matches!(
            styles.get(id).style.display,
            DisplayMode::Flex | DisplayMode::Grid | DisplayMode::Table | DisplayMode::InlineTable
        )
    })
}

fn float_reaches(records: &Records, root: u32, child_top: f32) -> bool {
    let absolute = |mut index: u32| -> Option<f32> {
        let mut y = 0.0f32;
        for _ in 0..4096 {
            let block = records.blocks.get(index)?;
            y += block.y;
            if block.parent == NO_RECORD {
                return Some(y);
            }
            index = block.parent;
        }
        None
    };
    let Some(top) = absolute(root) else {
        return true;
    };
    if !records.has_floats {
        return false;
    }
    let limit = top + child_top;
    records.blocks.live().any(|(id, block)| {
        let margin_bottom = records
            .blocks
            .cold(id)
            .map_or(0.0, |cold| cold.margin_bottom);
        block.flags & RECORD_FLOATED != 0
            && absolute(id).is_none_or(|y| y <= limit && y + block.height + margin_bottom > limit)
    })
}

const MAX_LIFT_SPAN: u32 = 4096;

fn common_root(records: &Records, roots: &[u32]) -> Result<u32, &'static str> {
    let mut chain: SmallVec<[u32; 32]> = SmallVec::new();
    let mut current = *roots.first().ok_or("multi")?;
    loop {
        chain.push(current);
        let parent = records.blocks.get(current).ok_or("records")?.parent;
        if parent == NO_RECORD {
            break;
        }
        current = parent;
        if chain.len() > 4096 {
            return Err("multi");
        }
    }
    for &other in &roots[1..] {
        let mut at = other;
        let mut steps = 0u32;
        while !chain.contains(&at) {
            let parent = records.blocks.get(at).ok_or("records")?.parent;
            if parent == NO_RECORD || steps > 4096 {
                return Err("multi");
            }
            at = parent;
            steps += 1;
        }
        let pos = chain.iter().position(|&id| id == at).ok_or("multi")?;
        chain.truncate(pos + 1);
    }
    let root = *chain.last().ok_or("multi")?;
    let block = records.blocks.get(root).ok_or("records")?;
    if block.end.saturating_sub(root) > MAX_LIFT_SPAN {
        return Err("multi");
    }
    Ok(root)
}

fn run<'a>(
    records: &mut Records,
    doc: &'a Document,
    styles: &mut Styles<'a>,
    finder: &mut LineFinder<'a>,
    marks: &Marks,
    layout: OldLayout<'a>,
) -> Result<(), &'static str> {
    let mut layout_roots: SmallVec<[u32; 8]> = SmallVec::new();
    let mut detached = false;
    for &candidate in &marks.roots {
        let byte = marks.bytes.get(candidate as usize).copied().unwrap_or(0);
        let paint = byte == DIRTY
            && records.blocks.get(candidate).is_some_and(|block| {
                block.flags & RECORD_POSITIONED != 0
                    && block.end == candidate + 1
                    && doc
                        .element(block.node)
                        .and_then(|el| styles.of(el))
                        .is_some_and(|new_id| {
                            let new: &BoxStyle = &styles.get(new_id).style;
                            layout
                                .box_id(block.node)
                                .and_then(|id| layout.boxes.style(id))
                                .is_some_and(|old| old.with_opacity_of(new) == *new)
                        })
            });
        if paint {
            continue;
        }
        let block = records.blocks.get(candidate).ok_or("records")?;
        let node = block.node;
        if byte == DIRTY
            && (doc.links(node).is_none()
                || (node != doc.root() && flat_parent(doc, node).is_none()))
        {
            detached = true;
            continue;
        }
        if candidate == 0 {
            return Err("multi");
        }
        layout_roots.push(candidate);
    }
    let mut root = match layout_roots.as_slice() {
        [] if detached => return Err("multi"),
        [] => return Ok(()),
        [only] => *only,
        many => common_root(records, many)?,
    };
    check(records, marks, root)?;
    for _ in 0..8 {
        match attempt(records, doc, styles, finder, marks, layout, root)? {
            Attempt::Done => return Ok(()),
            Attempt::Lift => {
                let parent = records.blocks.get(root).ok_or("records")?.parent;
                if parent == NO_RECORD {
                    return Err("root");
                }
                root = parent;
            }
        }
    }
    Err("levels")
}

/// Check one marked record. `seen` counts the marks on the root, so more than one refuses.
fn check_mark(
    records: &Records,
    root: u32,
    end: u32,
    at: u32,
    byte: u8,
    seen: &mut u32,
) -> Result<(), &'static str> {
    if byte & !(DIRTY | TEXT | CHILDREN | BELOW) != 0 {
        return Err("marksBits");
    }
    if byte & (DIRTY | TEXT | CHILDREN) == 0 {
        return Ok(());
    }
    if at == root {
        *seen += 1;
    } else if at < root || at >= end {
        let leaf = records
            .blocks
            .get(at)
            .is_some_and(|b| b.flags & RECORD_POSITIONED != 0 && b.end == at + 1);
        if byte != DIRTY || !leaf {
            return Err("marksNonRoot");
        }
    }
    Ok(())
}

fn check(records: &Records, marks: &Marks, root: u32) -> Result<(), &'static str> {
    if marks.counters {
        return Err("counters");
    }
    let end = records.blocks.get(root).ok_or("records")?.end;
    let mut seen = 0u32;
    if marks.spread() {
        for (index, &byte) in marks.bytes.iter().enumerate() {
            check_mark(records, root, end, index as u32, byte, &mut seen)?;
        }
    } else {
        for (at, byte) in marks.marked_records() {
            check_mark(records, root, end, at, byte, &mut seen)?;
        }
    }
    if seen > 1 {
        return Err("marksRootCount");
    }
    Ok(())
}

fn text_is_blank(text: &str) -> bool {
    text.bytes()
        .all(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0C))
}

fn affects_root_runs(
    doc: &Document,
    styles: &mut Styles<'_>,
    root_node: NodeId,
    start: NodeId,
) -> bool {
    let mut current = Some(start);
    let mut steps = 0u32;
    while let Some(id) = current {
        if id == root_node {
            return true;
        }
        steps += 1;
        if steps > 4096 {
            return false;
        }
        let Some(el) = doc.element(id) else {
            current = flat_parent(doc, id);
            continue;
        };
        let Some(style) = styles.of(el) else {
            return false;
        };
        match styles.get(style).role {
            Role::Contents | Role::Inline => current = flat_parent(doc, id),
            _ => return false,
        }
    }
    false
}

fn safe_sibling(doc: &Document, styles: &mut Styles<'_>, node: NodeId) -> bool {
    if let Some(text) = doc.text(node) {
        return text.is_empty() || text_is_blank(text);
    }
    let Some(el) = doc.element(node) else {
        return true;
    };
    let Some(style) = styles.of(el) else {
        return false;
    };
    matches!(
        styles.get(style).role,
        Role::Block | Role::Island | Role::None
    )
}

fn neighbors_safe(doc: &Document, styles: &mut Styles<'_>, node: NodeId) -> bool {
    let prev = doc
        .prev_sibling(node)
        .and_then(|id| content_sibling(doc, id, false));
    let next = doc
        .links(node)
        .and_then(|links| links.next_sibling)
        .and_then(|id| content_sibling(doc, id, true));
    prev.is_none_or(|id| safe_sibling(doc, styles, id))
        && next.is_none_or(|id| safe_sibling(doc, styles, id))
}

fn root_runs_unchanged(
    doc: &Document,
    styles: &mut Styles<'_>,
    root: u32,
    block: &BlockRecord,
    style: u32,
    marks: &Marks,
) -> bool {
    let byte = marks.bytes.get(root as usize).copied().unwrap_or(0);
    if byte & CHILDREN == 0 || byte & DIRTY != 0 {
        return false;
    }
    if [PseudoElement::Before, PseudoElement::After]
        .into_iter()
        .any(|pseudo| styles.pseudo_of(style, block.node, pseudo).is_some())
    {
        return false;
    }
    let Some(changes) = doc.child_changes() else {
        return false;
    };
    let mut new_changes = 0u32;
    let mut gap_changes = 0u32;
    for change in changes {
        if !affects_root_runs(doc, styles, block.node, change.parent) {
            continue;
        }
        match change.place {
            ChildPlace::New(node) => {
                new_changes += 1;
                if flat_parent(doc, node) != Some(block.node) {
                    return false;
                }
                let Some(el) = doc.element(node) else {
                    return false;
                };
                let Some(child_style) = styles.of(el) else {
                    return false;
                };
                if !matches!(
                    styles.get(child_style).role,
                    Role::Block | Role::Island | Role::None
                ) || !neighbors_safe(doc, styles, node)
                {
                    return false;
                }
            }
            ChildPlace::After(node) | ChildPlace::Before(node) => {
                gap_changes += 1;
                if flat_parent(doc, node) != Some(block.node)
                    || !safe_sibling(doc, styles, node)
                    || !neighbors_safe(doc, styles, node)
                {
                    return false;
                }
            }
        }
    }
    if (new_changes == 0 && gap_changes == 0) || (new_changes > 0 && gap_changes > 0) {
        return false;
    }
    let dirty = DirtyNodes::of(doc);
    for &node in dirty.nodes() {
        if node == block.node || doc.links(node).is_none() {
            continue;
        }
        if affects_root_runs(doc, styles, block.node, node) {
            return false;
        }
    }
    true
}

fn content_sibling(doc: &Document, mut node: NodeId, forward: bool) -> Option<NodeId> {
    for _ in 0..4096 {
        node = if forward {
            doc.links(node)?.next_sibling?
        } else {
            doc.prev_sibling(node)?
        };
        if doc.element(node).is_some()
            || doc
                .text(node)
                .is_some_and(|text| !text.is_empty() && !text_is_blank(text))
        {
            return Some(node);
        }
    }
    None
}

fn root_matches_dom(
    doc: &Document,
    styles: &mut Styles<'_>,
    records: &Records,
    root: u32,
    block: &BlockRecord,
) -> bool {
    let mut old = records
        .blocks
        .iter()
        .filter(|record| record.parent == root)
        .map(|record| record.node);
    let mut child = flat::first_child(doc, block.node, false);
    while let Some(node) = child {
        child = flat::after(doc, block.node, node, false);
        let is_block = doc
            .element(node)
            .and_then(|el| styles.of(el))
            .is_some_and(|style| matches!(styles.get(style).role, Role::Block | Role::Island));
        if is_block && old.next() != Some(node) {
            return false;
        }
    }
    old.next().is_none()
}

fn attempt<'a>(
    records: &mut Records,
    doc: &'a Document,
    styles: &mut Styles<'a>,
    finder: &mut LineFinder<'a>,
    marks: &Marks,
    layout: OldLayout<'a>,
    root: u32,
) -> Result<Attempt, &'static str> {
    let block = *records.blocks.get(root).ok_or("records")?;
    let block_cold = *records.blocks.cold(root).ok_or("records")?;
    let el = doc.element(block.node).ok_or("block")?;
    if update::needs_flat(doc, block.node, el) {
        return Err("flat");
    }
    let style = styles.of(el).ok_or("block")?;
    if matches!(
        styles.get(style).style.position,
        PositionKind::Absolute | PositionKind::Fixed
    ) {
        return Err("positioned");
    }
    let parent = if styles.get(style).role == Role::Island {
        Some(update::flow_parent(doc, styles, records, block.parent)?)
    } else {
        None
    };
    let used = match parent {
        Some(parent) => resolve_in(
            &styles.get(style).style,
            parent.width.max(0.0),
            parent.height,
            parent.dir,
            parent.align,
        ),
        None => update::content_width(doc, styles, records, root, &block)?.1,
    };
    update::check_style(styles, block.node, style)?;
    update::check_ancestors(doc, styles, block.node)?;
    if parent.is_none() && island_parent(records, doc, styles, block.parent) {
        return Ok(Attempt::Lift);
    }
    if parent.is_none() {
        let floats = block.flags & RECORD_FLOATS_IN != 0;
        update::check_block(styles, &block, style, &used, floats)?;
        if marks
            .bytes
            .get(root as usize)
            .is_some_and(|&byte| byte & CHILDREN != 0 && byte & (DIRTY | TEXT) == 0)
        {
            if let Ok(attempt) = list_attempt(
                records, doc, styles, finder, marks, layout, root, &block, style, &used,
            ) {
                return Ok(attempt);
            }
        }
        if floats {
            return Err("floats");
        }
    } else {
        update::check_island(styles, &block, style, &used)?;
    }
    if parent.is_none() {
        let entry = styles.get(style);
        let hash = entry.hash;
        if block_cold.key != [hash as u32, (hash >> 32) as u32]
            || block.width.to_bits() != (used.width + used.edges_x).to_bits()
            || block_cold.margin_top.to_bits() != used.margin_top.to_bits()
        {
            return Ok(Attempt::Lift);
        }
    } else if block_cold.key != [0; 2]
        || block_cold.margin_top.to_bits() != used.margin_top.to_bits()
    {
        return Ok(Attempt::Lift);
    }
    let old_end = block.end;
    let runs_unchanged = root_runs_unchanged(doc, styles, root, &block, style, marks);
    let local_old = records.extract(root..old_end)?;
    let mut local_marks = marks.local(root, old_end);
    if runs_unchanged {
        if let Some(byte) = local_marks.bytes.get_mut(0) {
            *byte = 0;
        }
    }
    let mut kept = Kept::default();
    kept.start(local_old, finder.text.fonts.generation());
    let mut scratch = Records::default();
    let mut islands = Islands::new(layout);
    let mut state = State::default();
    let mut store = WidthStore::default();
    let mut sweep = Sweep::new(
        doc,
        styles,
        finder,
        &mut islands,
        &mut scratch,
        &mut state,
        &mut store,
    );
    sweep.kept = Some(&mut kept);
    sweep.marks = Some(&local_marks);
    let result = match parent {
        Some(parent) => sweep.island_subtree(block.node, style, used, parent),
        None => sweep.subtree(block.node, style, used),
    };
    if result.is_err() {
        if parent.is_none()
            && runs_unchanged
            && records
                .paragraphs
                .iter()
                .any(|paragraph| paragraph.block == root && paragraph.lines > 0)
        {
            if root_matches_dom(doc, styles, records, root, &block) {
                return Ok(Attempt::Done);
            }
            if let Ok(attempt) = list_attempt(
                records, doc, styles, finder, marks, layout, root, &block, style, &used,
            ) {
                return Ok(attempt);
            }
        }
        return Err("subtree");
    }
    let outside = outside_positioned(
        records,
        doc,
        styles,
        root,
        &kept.records.positioned,
        &mut scratch,
    )?;
    if !outside.is_empty() {
        strip_outside_positioned(&mut scratch, &outside)?;
    }
    let mut new_root = *scratch.blocks.get(0).ok_or("subtree")?;
    let new_cold = *scratch.blocks.cold(0).ok_or("subtree")?;
    if new_root.end != scratch.blocks.len() {
        return Err("subtree");
    }
    new_root.x = block.x;
    new_root.y = block.y;
    if let Some(slot) = scratch.blocks.get_mut(0) {
        *slot = new_root;
    }
    let same = |a: f32, b: f32| a.to_bits() == b.to_bits();
    if !same(new_root.width, block.width)
        || !same(new_cold.margin_top, block_cold.margin_top)
        || new_root.flags != block.flags
        || new_cold.key != block_cold.key
    {
        return Ok(Attempt::Lift);
    }
    let moved = !same(new_root.height, block.height)
        || !same(new_cold.margin_bottom, block_cold.margin_bottom)
        || !same(new_cold.first_baseline, block_cold.first_baseline)
        || !same(new_cold.last_baseline, block_cold.last_baseline)
        || !same(new_cold.reach_top, block_cold.reach_top)
        || !same(new_cold.reach_bottom, block_cold.reach_bottom);
    let patches = if moved {
        if block.parent == NO_RECORD {
            None
        } else if island_parent(records, doc, styles, block.parent) {
            return Ok(Attempt::Lift);
        } else {
            Some(shift::propagate_block(
                records, doc, styles, root, &new_root, &new_cold,
            )?)
        }
    } else {
        None
    };
    if let Some(patches) = patches {
        update::write_patches(records, patches);
    }
    records.splice(root..old_end, scratch)?;
    Ok(Attempt::Done)
}

/// Keep positioned records whose containing block is above the spliced range on the page root.
/// Any other outside containing block would be placed at the wrong rect, so refuse it.
fn outside_positioned(
    records: &Records,
    doc: &Document,
    styles: &mut Styles<'_>,
    root: u32,
    old: &[PositionedRecord],
    local: &mut Records,
) -> Result<Vec<NodeId>, &'static str> {
    let root_node = records.blocks.get(root).ok_or("records")?.node;
    let mut outside = Vec::new();
    for position in &mut local.positioned {
        if position.block != 0 {
            continue;
        }
        let el = doc.element(position.node).ok_or("positioned")?;
        let style_id = styles.of(el).ok_or("style")?;
        let fixed = styles.get(style_id).style.position == PositionKind::Fixed;
        let mut ancestor = flat_parent(doc, position.node);
        let mut passed_root = false;
        let initial = loop {
            let Some(id) = ancestor else {
                break true;
            };
            if let Some(el) = doc.element(id) {
                let establishes = styles.of(el).is_some_and(|style_id| {
                    let entry = styles.get(style_id);
                    !matches!(
                        entry.style.display,
                        DisplayMode::None | DisplayMode::Contents
                    ) && if fixed {
                        entry.style.is_fixed_cb()
                    } else {
                        entry.style.is_abs_cb()
                    }
                });
                if establishes && passed_root {
                    return Err("positioned");
                }
                if establishes {
                    break false;
                }
            }
            if id == root_node {
                passed_root = true;
            }
            ancestor = flat_parent(doc, id);
        };
        if !initial {
            continue;
        }
        let kept = old
            .iter()
            .find(|record| record.node == position.node)
            .ok_or("positioned")?;
        if kept.position != position.position {
            return Err("positioned");
        }
        position.block = super::splice::OUTSIDE | position.block;
        position.done = true;
        outside.push(position.node);
    }
    Ok(outside)
}

/// Drop the placed records of outside positioned boxes; the old tail records stay in place.
fn strip_outside_positioned(local: &mut Records, outside: &[NodeId]) -> Result<(), &'static str> {
    let mut tail = None;
    for index in 0..local.blocks.len() {
        let block = local.blocks.get(index).ok_or("block")?;
        if block.flags & RECORD_POSITIONED != 0 && outside.contains(&block.node) {
            tail = Some(tail.map_or(index, |first: u32| first.min(index)));
        }
    }
    let Some(tail) = tail else {
        return Ok(());
    };
    let len = local.blocks.len();
    for index in tail..len {
        let block = local.blocks.get(index).ok_or("block")?;
        let inside = block.parent >= tail
            || (block.flags & RECORD_POSITIONED != 0 && outside.contains(&block.node));
        if !inside {
            return Err("positioned");
        }
    }
    local
        .positioned
        .retain(|position| position.block < tail || position.block & super::splice::OUTSIDE != 0);
    let paragraph = local
        .paragraphs
        .iter()
        .take_while(|p| p.block < tail)
        .count() as u32;
    let overflows = local
        .paragraph_overflows
        .iter()
        .take_while(|o| o.paragraph < paragraph)
        .count();
    let atomic_ranges = local
        .atomic_ranges
        .iter()
        .take_while(|r| r.paragraph < paragraph)
        .count();
    let atomics = local
        .atomic_ranges
        .get(atomic_ranges)
        .map_or(local.atomics.len(), |range| range.start as usize);
    let exclusion_ranges = local
        .exclusion_ranges
        .iter()
        .take_while(|r| r.paragraph < paragraph)
        .count();
    let exclusions = local
        .exclusion_ranges
        .get(exclusion_ranges)
        .map_or(local.exclusions.len(), |range| range.start as usize);
    let mark = Mark {
        block: tail,
        paragraph,
        paragraph_overflows: overflows,
        atomics,
        atomic_ranges,
        exclusions,
        exclusion_ranges,
        positioned: local.positioned.len(),
    };
    local.rollback(mark);
    local.blocks.get_mut(0).ok_or("block")?.end = tail;
    local.recount_positioned();
    Ok(())
}

/// Whether a mark outside the root's own child list leaves the root's runs alone.
fn mark_is_quiet(root: u32, end: u32, index: u32, byte: u8) -> bool {
    if index == root {
        return byte & DIRTY == 0;
    }
    index <= root || index >= end || byte & (DIRTY | TEXT | CHILDREN) == 0
}

fn list_place(
    doc: &Document,
    styles: &mut Styles<'_>,
    marks: &Marks,
    root: u32,
    block: &BlockRecord,
) -> Result<ChildPlace, &'static str> {
    let quiet = if marks.spread() {
        let bytes = marks
            .bytes
            .get(root as usize..block.end as usize)
            .unwrap_or(&[]);
        let rest = bytes.get(1..).unwrap_or(&[]);
        bytes.first().is_none_or(|&byte| byte & DIRTY == 0)
            && rest
                .iter()
                .all(|&byte| byte & (DIRTY | TEXT | CHILDREN) == 0)
    } else {
        marks
            .marked_records()
            .all(|(index, byte)| mark_is_quiet(root, block.end, index, byte))
    };
    if !quiet {
        return Err("marks");
    }
    let changes = doc.child_changes().ok_or("children")?;
    let mut found = None;
    for change in changes {
        if !affects_root_runs(doc, styles, block.node, change.parent) {
            continue;
        }
        if found.is_some() {
            return Err("children");
        }
        found = Some(change.place);
    }
    found.ok_or("children")
}

/// Append or remove one last block child of a plain root.
fn list_attempt<'a>(
    records: &mut Records,
    doc: &'a Document,
    styles: &mut Styles<'a>,
    finder: &mut LineFinder<'a>,
    marks: &Marks,
    layout: OldLayout<'a>,
    root: u32,
    block: &BlockRecord,
    style: u32,
    used: &Used,
) -> Result<Attempt, &'static str> {
    match list_place(doc, styles, marks, root, block)? {
        ChildPlace::New(node) => append_last(
            records, doc, styles, finder, layout, root, block, style, used, node,
        )?,
        ChildPlace::After(node) => {
            remove_last(records, doc, styles, root, block, style, used, node)?
        }
        ChildPlace::Before(_) => return Err("children"),
    }
    Ok(Attempt::Done)
}

fn append_last<'a>(
    records: &mut Records,
    doc: &'a Document,
    styles: &mut Styles<'a>,
    finder: &mut LineFinder<'a>,
    layout: OldLayout<'a>,
    root: u32,
    block: &BlockRecord,
    style: u32,
    used: &Used,
    node: NodeId,
) -> Result<(), &'static str> {
    if flat::after(doc, block.node, node, false).is_some() {
        return Err("children");
    }
    let el = doc.element(node).ok_or("child")?;
    let child_style = styles.of(el).ok_or("child")?;
    let entry = styles.get(child_style);
    let positioned = !matches!(
        entry.style.position,
        PositionKind::Static | PositionKind::Relative
    );
    if update::needs_flat(doc, node, el) || entry.role != Role::Block || positioned {
        return Err("child");
    }
    update::check_style(styles, node, child_style)?;
    let root_style = styles.get(style);
    let align = root_style.style.rare.as_ref().and_then(|r| r.block_align);
    let child_used = resolve_in(
        &styles.get(child_style).style,
        used.width.max(0.0),
        used.pct_height,
        root_style.style.direction,
        align,
    );
    let old_end = block.end;
    let mut local = records.extract(root..old_end)?;
    let added = local.blocks.len();
    let mut islands = Islands::new(layout);
    let mut state = State::default();
    let mut ws = WidthStore::default();
    let mut sweep = Sweep::new(
        doc,
        styles,
        finder,
        &mut islands,
        &mut local,
        &mut state,
        &mut ws,
    );
    if sweep.subtree(node, child_style, child_used).is_err() {
        return Err("subtree");
    }
    let len = local.blocks.len();
    if added == len
        || !local.blocks.get(added).is_some_and(|r| r.end == len)
        || !local.counter_pieces.is_empty()
    {
        return Err("subtree");
    }
    if local
        .blocks
        .iter()
        .skip(added as usize)
        .any(|r| r.flags & RECORD_FLOATED != 0)
    {
        return Err("floats");
    }
    if local
        .blocks
        .get(added)
        .is_some_and(|r| r.flags & RECORD_THROUGH != 0)
    {
        return Err("through");
    }
    let is_body = el.ns.is_html() && &*el.local_name == "body";
    let entry = styles.get(style);
    let bfc = entry.flags & STYLE_BFC != 0 || (entry.flags & STYLE_SCROLLS != 0 && !is_body);
    let child = local.blocks.get_mut(added).ok_or("records")?;
    child.parent = 0;
    child.x = used.edge_left + child_used.margin_left + child_used.shift.0;
    local.blocks.get_mut(0).ok_or("records")?.end = len;
    let (new_root, new_cold) =
        shift::replay_children(&mut local, doc, styles, style, *used, bfc, (added, len))?;
    let child_top = local.blocks.get(added).ok_or("records")?.y;
    if float_reaches(records, root, child_top) {
        return Err("floats");
    }
    let patches = shift::propagate_block(records, doc, styles, root, &new_root, &new_cold)?;
    update::write_patches(records, patches);
    records.splice(root..old_end, local)?;
    Ok(())
}

fn removed_safe(records: &Records, doc: &Document, removed_at: u32, local: &Records) -> bool {
    let live = |node: NodeId| doc.links(node).is_some();
    local.positioned.iter().all(|position| live(position.node))
        && local.atomics.iter().all(|atomic| live(atomic.node))
        && records
            .blocks
            .live()
            .all(|(id, block)| id == removed_at || live(block.node))
        && records.positioned.iter().all(|position| {
            live(position.node) || position.origin == removed_at || position.block == removed_at
        })
}

fn remove_last<'a>(
    records: &mut Records,
    doc: &'a Document,
    styles: &mut Styles<'a>,
    root: u32,
    block: &BlockRecord,
    style: u32,
    used: &Used,
    gap: NodeId,
) -> Result<(), &'static str> {
    if content_sibling(doc, gap, true).is_some() {
        return Err("children");
    }
    let old_end = block.end;
    let mut local = records.extract(root..old_end)?;
    let mut children = Vec::new();
    let mut next = 1u32;
    while next < local.blocks.len() {
        let child = *local.blocks.get(next).ok_or("records")?;
        let after = child.end.max(next + 1);
        if child.parent == 0
            && child.flags & (RECORD_DEAD | RECORD_POSITIONED | RECORD_ATOMIC | RECORD_FLOATED) == 0
        {
            children.push((next, child));
        }
        next = after;
    }
    let Some(&(removed_at, removed)) = children.last() else {
        return Err("children");
    };
    if removed.flags != 0 || flat_parent(doc, removed.node) == Some(block.node) {
        return Err("child");
    }
    let mut expect: Vec<NodeId> = children.iter().map(|(_, child)| child.node).collect();
    expect.pop();
    let mut at = 0;
    let mut child = flat::first_child(doc, block.node, false);
    while let Some(node) = child {
        child = flat::after(doc, block.node, node, false);
        let is_block = doc
            .element(node)
            .and_then(|el| styles.of(el))
            .is_some_and(|style| matches!(styles.get(style).role, Role::Block | Role::Island));
        if is_block {
            if expect.get(at).copied() != Some(node) {
                return Err("order");
            }
            at += 1;
        }
    }
    if at != expect.len() || removed.end != removed_at + 1 {
        return Err("child");
    }
    let mut dead = Records::default();
    let mut record = removed;
    let removed_cold = *local.blocks.cold(removed_at).ok_or("records")?;
    record.flags = RECORD_DEAD;
    record.parent = NO_RECORD;
    record.end = 1;
    dead.blocks.push(record, removed_cold);
    dead.first_dead = Some(0);
    local.splice(removed_at..removed.end, dead)?;
    if !removed_safe(records, doc, root + removed_at, &local) {
        return Err("child");
    }
    let is_body = doc
        .element(block.node)
        .is_some_and(|el| el.ns.is_html() && &*el.local_name == "body");
    let entry = styles.get(style);
    let bfc = entry.flags & STYLE_BFC != 0 || (entry.flags & STYLE_SCROLLS != 0 && !is_body);
    let (new_root, new_cold) = shift::replay_removed(
        &mut local,
        doc,
        styles,
        style,
        *used,
        bfc,
        &removed,
        &removed_cold,
    )?;
    let patches = shift::propagate_block(records, doc, styles, root, &new_root, &new_cold)?;
    update::write_patches(records, patches);
    records.splice(root..old_end, local)?;
    Ok(())
}
