// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Checks that the dirty marks of an edit explain every difference between the old sweep and a
//! fresh one.

use std::fmt::Write as _;

use rustc_hash::{FxHashMap, FxHashSet};
use wave_dom::flat_tree::flat_parent;
use wave_dom::{Damage, Document, NodeId};
use wave_text::TextContext;

use super::dirty::{self, Marks};
use super::island::{node_boxes, Islands, OldLayout};
use super::probe::OldPage;
use super::probe::SweepProbe;
use super::record::{RECORD_DEAD, NO_RECORD};
use super::styles::Styles;
use super::update::{self, Outcome};
use super::verify::{self, Difference};
use super::walk::{Records, State, Sweep};
use crate::fc::inline::LineFinder;
use crate::LayoutEngine;

/// The marks of one edit and the node to record map that they were built with.
pub struct ReuseMarks {
    marks: Marks,
    index_of: FxHashMap<NodeId, u32>,
}

impl ReuseMarks {
    pub(super) fn marks(&self) -> &Marks {
        &self.marks
    }
}

fn node_map(records: &Records) -> FxHashMap<NodeId, u32> {
    let mut map = FxHashMap::default();
    for (index, block) in records.blocks.live() {
        map.entry(block.node).or_insert(index);
    }
    map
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
    let index_of = node_map(records);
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
        records.blocks.len(),
        |node| index_of.get(&node).copied(),
        options,
        emptied,
        raw_damage,
        &records.counter_pieces,
        &mut marks,
    );
    ReuseMarks { marks, index_of }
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
    doc: &Document,
    text: &mut TextContext,
    marks: &ReuseMarks,
    _edit: &str,
) -> String {
    let outcome = {
        let mut styles = Styles::new(doc);
        let mut finder = LineFinder::new(text);
        update::apply(
            probe.records_mut(),
            doc,
            &mut styles,
            &mut finder,
            marks.marks(),
            None,
        )
    };
    let (covered, reason) = match outcome {
        Outcome::Covered => (true, ""),
        Outcome::NotCovered(reason) => (false, reason),
    };
    format!("{{\"covered\":{covered},\"reason\":\"{reason}\"}}")
}

/// Update the records and compare them with a fresh sweep. On a miss the fresh sweep replaces
/// them, as the caller does; on a wrong covered update the fresh records are kept for later edits.
pub fn debug_update_check(
    probe: &mut SweepProbe,
    engine: &LayoutEngine,
    doc: &Document,
    text: &mut TextContext,
    marks: &ReuseMarks,
    _edit: &str,
) -> String {
    let before = probe.result();
    let outcome = {
        let mut styles = Styles::new(doc);
        let mut finder = LineFinder::new(text);
        let old = OldPage {
            boxes: &engine.boxes,
            fragments: &engine.fragments,
            backup: &engine.round_backup,
        };
        update::apply(
            probe.records_mut(),
            doc,
            &mut styles,
            &mut finder,
            marks.marks(),
            Some(old),
        )
    };
    let (covered, reason, wrong, differences, first) = match outcome {
        Outcome::Covered => {
            let fresh = sweep_records(engine, doc, text);
            let diffs = verify::compare(probe.records(), &fresh);
            let first = diffs.first().map_or_else(String::new, |diff| {
                format!("{} {}", diff.node.raw(), diff.field)
            });
            let wrong = !diffs.is_empty();
            if wrong {
                *probe.records_mut() = fresh;
            }
            (true, "", wrong, diffs.len(), first)
        }
        Outcome::NotCovered(reason) => {
            let wrong = probe.result() != before;
            let fresh = sweep_records(engine, doc, text);
            *probe.records_mut() = fresh;
            (false, reason, wrong, 0, String::new())
        }
    };
    let mut out = String::from("{");
    let _ = write!(
        out,
        "\"covered\":{covered},\"reason\":\"{reason}\",\"wrong\":{wrong},\"differences\":{differences}"
    );
    if !first.is_empty() {
        let _ = write!(out, ",\"first\":\"{first}\"");
    }
    out.push('}');
    out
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
    let index_usize = index as usize;
    if marked[index_usize] || ancestor[index_usize] || descendant[index_usize] {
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

fn old_block_of(
    diff: &Difference,
    index_of: &FxHashMap<NodeId, u32>,
    doc: &Document,
) -> Option<u32> {
    if let Some(&index) = index_of.get(&diff.node) {
        return Some(index);
    }
    let mut current = flat_parent(doc, diff.node);
    while let Some(id) = current {
        if let Some(&index) = index_of.get(&id) {
            return Some(index);
        }
        current = flat_parent(doc, id);
    }
    None
}

fn escape(text: &str, out: &mut String) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn tag_of(doc: &Document, node: NodeId) -> String {
    doc.element(node)
        .map(|element| element.local_name.to_string())
        .unwrap_or_else(|| String::from("?"))
}

fn check_records(
    old: &Records,
    new: &Records,
    marks: &ReuseMarks,
    doc: &Document,
    edit: &str,
) -> String {
    let differences = verify::compare(old, new);
    let n = old.blocks.len() as usize;
    let mut marked = vec![false; n];
    // A BELOW mark names a changed record below, so a sibling branch's shifts are explained.
    for (index, byte) in marks.marks.bytes.iter().enumerate() {
        marked[index] = *byte != 0;
    }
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
    for difference in &differences {
        let index = old_block_of(difference, &marks.index_of, doc);
        match index {
            Some(index) => {
                changed_blocks.insert(index);
            }
            None => {
                changed_other.insert(difference.node.raw());
            }
        }
        let explained =
            index.is_some_and(|index| covered(&marked, &ancestor, &descendant, old, index));
        if !explained {
            missing.push((
                difference.node,
                tag_of(doc, difference.node),
                difference.field,
                difference.old.clone(),
                difference.new.clone(),
            ));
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
    let mut out = String::from("{");
    let _ = write!(out, "\"edit\":");
    escape(edit, &mut out);
    let _ = write!(
        out,
        ",\"marks\":{any_marks},\"dirty\":{dirty_marks},\"text\":{text_marks},\
         \"children\":{children_marks},\"below\":{below_marks},\
         \"roots\":{},\"counters\":{},\"changed\":{changed},\"differences\":{},\
         \"capped\":{},\"missing\":[",
        marks.marks.roots.len(),
        marks.marks.counters,
        differences.len(),
        differences.len() >= 50,
    );
    for (position, (node, tag, field, old_value, new_value)) in missing.iter().enumerate() {
        if position > 0 {
            out.push(',');
        }
        let _ = write!(out, "{{\"node\":{},\"tag\":", node.raw());
        escape(tag, &mut out);
        let _ = write!(out, ",\"field\":");
        escape(field, &mut out);
        let _ = write!(out, ",\"old\":");
        escape(old_value, &mut out);
        let _ = write!(out, ",\"new\":");
        escape(new_value, &mut out);
        out.push('}');
    }
    out.push_str("]}");
    out
}
