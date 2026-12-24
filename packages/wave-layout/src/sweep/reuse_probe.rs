// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Checks that the dirty marks of an edit explain every difference between the old sweep and a
//! fresh one.

use std::cell::RefCell;

use rustc_hash::FxHashSet;
use smallvec::SmallVec;
use wave_dom::flat_tree::flat_parent;
use wave_dom::{Damage, Document, NodeId};
use wave_text::TextContext;

use super::dirty::{self, Marks};
use super::island::{node_boxes, Islands, OldLayout};
use super::probe::SweepProbe;
use super::record::{RECORD_DEAD, NO_RECORD};
use super::styles::Styles;
use super::product::{escape, push_number};
use super::update::Outcome;
use super::verify::{self, Difference};
use super::walk::{Records, State, Sweep};
use crate::fc::inline::LineFinder;
use crate::LayoutEngine;

/// The marks of one edit.
pub struct ReuseMarks {
    marks: Marks,
}

impl ReuseMarks {
    pub(super) fn marks(&self) -> &Marks {
        &self.marks
    }
}

/// Node to record index for the few nodes an edit names. A lookup scans the live records once
/// and keeps the answer, so an edit that names one node builds no full map.
struct NodeLookup<'a> {
    records: &'a Records,
    found: RefCell<SmallVec<[(NodeId, Option<u32>); 8]>>,
}

impl<'a> NodeLookup<'a> {
    fn new(records: &'a Records) -> Self {
        Self {
            records,
            found: RefCell::new(SmallVec::new()),
        }
    }

    fn get(&self, node: NodeId) -> Option<u32> {
        let found = self.found.borrow();
        if let Some(&(_, index)) = found.iter().find(|&&(seen, _)| seen == node) {
            return index;
        }
        drop(found);
        let index = self
            .records
            .blocks
            .live()
            .find_map(|(index, block)| (block.node == node).then_some(index));
        self.found.borrow_mut().push((node, index));
        index
    }
}

/// Build the dirty marks of the change that `doc` holds, before the old engine clears its lists.
pub fn build_marks(
    probe: &SweepProbe,
    doc: &Document,
    flags: u32,
    emptied: Option<&[NodeId]>,
    raw_damage: Damage,
) -> ReuseMarks {
    let records = probe.records();
    let lookup = NodeLookup::new(records);
    let mut styles = Styles::new(doc);
    let mut marks = Marks::default();
    let options = if flags & 1 != 0 {
        dirty::SKIP_CHILDREN
    } else {
        0
    };
    dirty::build(
        doc,
        &mut styles,
        records,
        |node| lookup.get(node),
        options,
        emptied,
        raw_damage,
        &records.counter_pieces,
        &mut marks,
    );
    ReuseMarks { marks }
}

/// Sweep the page fresh, compare it with the records of `probe` and report whether the marks
/// explain every difference. The fresh records replace the old ones afterwards.
pub fn check(
    probe: &mut SweepProbe,
    engine: &LayoutEngine,
    doc: &Document,
    text: &mut TextContext,
    marks: &ReuseMarks,
    edit: &str,
) -> String {
    let fresh = sweep_records(engine, doc, text);
    let report = check_records(probe.records(), &fresh, marks, doc, edit);
    *probe.records_mut() = fresh;
    report
}

/// Update the records of `probe` after an edit, without a fresh sweep.
pub fn debug_update(
    probe: &mut SweepProbe,
    engine: &LayoutEngine,
    doc: &Document,
    text: &mut TextContext,
    marks: &ReuseMarks,
    _edit: &str,
) -> String {
    if marks.marks().roots.is_empty() && !marks.marks().counters {
        probe.records_mut();
        return "{\"covered\":true,\"reason\":\"\"}".to_owned();
    }
    let outcome = probe.apply_update(engine, doc, text, marks.marks(), None);
    let (covered, reason) = match outcome {
        Outcome::Covered => ("true", ""),
        Outcome::NotCovered(reason) => ("false", reason),
    };
    ["{\"covered\":", covered, ",\"reason\":\"", reason, "\"}"].concat()
}

fn sweep_records(engine: &LayoutEngine, doc: &Document, text: &mut TextContext) -> Records {
    let box_ids = node_boxes(&engine.boxes);
    let old = OldLayout {
        boxes: &engine.boxes,
        box_ids: &box_ids,
    };
    let mut islands = Islands::new(old);
    let (mut records, mut state) = (Records::default(), State::default());
    let (mut styles, mut finder) = (Styles::new(doc), LineFinder::new(text));
    let mut store = super::width_store::WidthStore::default();
    Sweep::new(
        doc,
        &mut styles,
        &mut finder,
        &mut islands,
        &mut records,
        &mut state,
        &mut store,
    )
    .run(f32::INFINITY);
    records
}

fn covered(
    marked: &[bool],
    ancestor: &[bool],
    descendant: &[bool],
    old: &Records,
    index: u32,
) -> bool {
    if marked[index as usize] || ancestor[index as usize] || descendant[index as usize] {
        return true;
    }
    old.blocks
        .get(index)
        .and_then(|block| (block.parent != NO_RECORD).then_some(block.parent))
        .is_some_and(|parent| {
            let parent = parent as usize;
            parent < descendant.len() && descendant[parent]
        })
}

fn old_block_of(diff: &Difference, lookup: &NodeLookup<'_>, doc: &Document) -> Option<u32> {
    let mut current = Some(diff.node);
    while let Some(id) = current {
        if let Some(index) = lookup.get(id) {
            return Some(index);
        }
        current = flat_parent(doc, id);
    }
    None
}

fn tag_of(doc: &Document, node: NodeId) -> &str {
    doc.element(node)
        .map_or("?", |element| &*element.local_name)
}

fn check_records(
    old: &Records,
    new: &Records,
    marks: &ReuseMarks,
    doc: &Document,
    edit: &str,
) -> String {
    let differences = verify::compare(old, new);
    let lookup = NodeLookup::new(old);
    let n = old.blocks.len() as usize;
    // A BELOW mark names a changed record below, so a sibling branch's shifts are explained.
    let marked: Vec<bool> = (0..n)
        .map(|index| marks.marks.bytes.get(index).is_some_and(|byte| *byte != 0))
        .collect();
    let mut ancestor = vec![false; n];
    for index in 0..old.blocks.len() {
        let Some(block) = old.blocks.get(index) else {
            continue;
        };
        if block.flags & RECORD_DEAD != 0 {
            continue;
        }
        let parent = block.parent;
        if parent != NO_RECORD && (parent as usize) < n {
            ancestor[index as usize] = ancestor[parent as usize] || marked[parent as usize];
        }
    }
    let mut descendant = vec![false; n];
    for index in (0..old.blocks.len()).rev() {
        let Some(block) = old.blocks.get(index) else {
            continue;
        };
        if block.flags & RECORD_DEAD != 0 {
            continue;
        }
        let has_mark = marked[index as usize] || descendant[index as usize];
        let parent = block.parent;
        if has_mark && parent != NO_RECORD && (parent as usize) < n {
            descendant[parent as usize] = true;
        }
    }
    let mut missing = Vec::new();
    let mut changed_blocks: FxHashSet<u32> = FxHashSet::default();
    let mut changed_other: FxHashSet<u32> = FxHashSet::default();
    for (position, difference) in differences.iter().enumerate() {
        let index = old_block_of(difference, &lookup, doc);
        match index {
            Some(index) => changed_blocks.insert(index),
            None => changed_other.insert(difference.node.raw()),
        };
        if !index.is_some_and(|index| covered(&marked, &ancestor, &descendant, old, index)) {
            missing.push(position);
        }
    }
    let changed = changed_blocks.len() + changed_other.len();
    let (mut any_marks, mut dirty_marks, mut text_marks, mut children_marks, mut below_marks) =
        (0u32, 0u32, 0u32, 0u32, 0u32);
    for &byte in &marks.marks.bytes {
        any_marks += u32::from(byte & (dirty::DIRTY | dirty::TEXT | dirty::CHILDREN) != 0);
        dirty_marks += u32::from(byte & dirty::DIRTY != 0);
        text_marks += u32::from(byte & dirty::TEXT != 0);
        children_marks += u32::from(byte & dirty::CHILDREN != 0);
        below_marks += u32::from(byte & dirty::BELOW != 0);
    }
    let mut out = String::from("{\"edit\":");
    escape(edit, &mut out);
    for (key, value) in [
        ("marks", any_marks),
        ("dirty", dirty_marks),
        ("text", text_marks),
        ("children", children_marks),
        ("below", below_marks),
        ("roots", marks.marks.roots.len() as u32),
    ] {
        out.push_str(",\"");
        out.push_str(key);
        out.push_str("\":");
        push_number(&mut out, value as usize);
    }
    out.push_str(",\"counters\":");
    out.push_str(flag(marks.marks.counters));
    out.push_str(",\"changed\":");
    push_number(&mut out, changed);
    out.push_str(",\"differences\":");
    push_number(&mut out, differences.len());
    out.push_str(",\"capped\":");
    out.push_str(flag(differences.len() >= 50));
    out.push_str(",\"missing\":[");
    for (at, &position) in missing.iter().enumerate() {
        if at > 0 {
            out.push(',');
        }
        let difference = &differences[position];
        out.push_str("{\"node\":");
        push_number(&mut out, difference.node.raw() as usize);
        out.push_str(",\"tag\":");
        escape(tag_of(doc, difference.node), &mut out);
        out.push_str(",\"field\":");
        escape(difference.field, &mut out);
        out.push_str(",\"old\":");
        escape(&difference.old, &mut out);
        out.push_str(",\"new\":");
        escape(&difference.new, &mut out);
        out.push('}');
    }
    out.push_str("]}");
    out
}

fn flag(value: bool) -> &'static str {
    ["false", "true"][usize::from(value)]
}
