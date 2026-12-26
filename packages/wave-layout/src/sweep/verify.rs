// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compares two complete record sets by structure: block trees first, then the paragraphs and
//! positioned boxes that belong to each block. Record ids may differ.

use rustc_hash::FxHashMap;
use wave_dom::NodeId;

use super::record::{BlockRecord, ParagraphRecord, PositionedRecord, RECORD_DEAD, NO_RECORD};
use super::walk::Records;

const MAX_DIFFERENCES: usize = 50;

/// One field of one record that differs between the old and the new result.
#[derive(Clone, Debug)]
pub(super) struct Difference {
    pub(super) node: NodeId,
    pub(super) field: &'static str,
    pub(super) old: String,
    pub(super) new: String,
}

fn same_f32(a: f32, b: f32) -> bool {
    (a.is_nan() && b.is_nan()) || a.to_bits() == b.to_bits()
}

#[inline(never)]
fn show_f32(value: f32) -> String {
    if value.is_nan() {
        String::from("NaN")
    } else {
        format!("{value} (0x{:08x})", value.to_bits())
    }
}

#[inline(never)]
fn show_option(value: Option<f32>) -> String {
    value.map_or_else(|| String::from("none"), show_f32)
}

/// The children of a block record. This is the only reader of `end`, so that it can become
/// `first`/`next` without touching the rest of the comparison.
fn children<'a>(records: &'a Records, index: u32) -> ChildIter<'a> {
    let end = records.blocks.get(index).map_or(0, |block| block.end);
    ChildIter {
        records,
        next: index.saturating_add(1),
        end,
    }
}

struct ChildIter<'a> {
    records: &'a Records,
    next: u32,
    end: u32,
}

impl<'a> Iterator for ChildIter<'a> {
    type Item = (u32, &'a BlockRecord);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.next >= self.end {
                return None;
            }
            let index = self.next;
            let record = self.records.blocks.get(index)?;
            self.next = record.end.max(index.saturating_add(1));
            if record.flags & RECORD_DEAD == 0 {
                return Some((index, record));
            }
        }
    }
}

fn child_indices(records: &Records, index: u32) -> Vec<u32> {
    children(records, index).map(|(index, _)| index).collect()
}

fn roots(records: &Records) -> Vec<u32> {
    records
        .blocks
        .live()
        .filter(|(_, block)| block.parent == NO_RECORD)
        .map(|(index, _)| index)
        .collect()
}

fn group_by_block(blocks: impl Iterator<Item = u32>) -> FxHashMap<u32, Vec<u32>> {
    let mut groups: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
    for (index, block) in blocks.enumerate() {
        groups.entry(block).or_default().push(index as u32);
    }
    groups
}

/// Compare two complete results and list the first fields that differ, at most 50.
pub(super) fn compare(old: &Records, new: &Records) -> Vec<Difference> {
    let mut differ = Differ {
        old,
        new,
        out: Vec::new(),
        old_paragraphs: group_by_block(old.paragraphs.iter().map(|paragraph| paragraph.block)),
        new_paragraphs: group_by_block(new.paragraphs.iter().map(|paragraph| paragraph.block)),
        old_positioned: group_by_block(old.positioned.iter().map(|record| record.block)),
        new_positioned: group_by_block(new.positioned.iter().map(|record| record.block)),
        paragraphs: FxHashMap::default(),
        positioned_pairs: Vec::new(),
    };
    let old_roots = roots(old);
    let new_roots = roots(new);
    differ.compare_children(&old_roots, &new_roots);
    let pairs = std::mem::take(&mut differ.positioned_pairs);
    for (old_index, new_index) in pairs {
        if differ.full() {
            break;
        }
        let pair = differ
            .old
            .positioned
            .get(old_index as usize)
            .copied()
            .zip(differ.new.positioned.get(new_index as usize).copied());
        if let Some((old, new)) = pair {
            differ.compare_positioned_record(&old, &new);
        }
    }
    differ.out
}

struct Differ<'a> {
    old: &'a Records,
    new: &'a Records,
    out: Vec<Difference>,
    old_paragraphs: FxHashMap<u32, Vec<u32>>,
    new_paragraphs: FxHashMap<u32, Vec<u32>>,
    old_positioned: FxHashMap<u32, Vec<u32>>,
    new_positioned: FxHashMap<u32, Vec<u32>>,
    /// Old paragraph record index to its counterpart in the new result.
    paragraphs: FxHashMap<u32, u32>,
    /// Positioned records matched to a counterpart, compared once the whole tree is matched.
    positioned_pairs: Vec<(u32, u32)>,
}

impl Differ<'_> {
    fn full(&self) -> bool {
        self.out.len() >= MAX_DIFFERENCES
    }

    #[inline(never)]
    fn push(&mut self, node: NodeId, field: &'static str, old: String, new: String) {
        if self.full() {
            return;
        }
        self.out.push(Difference {
            node,
            field,
            old,
            new,
        });
    }

    fn u32_field(&mut self, node: NodeId, field: &'static str, old: u32, new: u32) {
        if old != new {
            self.push(node, field, old.to_string(), new.to_string());
        }
    }

    #[inline(never)]
    fn f32_field(&mut self, node: NodeId, field: &'static str, old: f32, new: f32) {
        if !same_f32(old, new) {
            self.push(node, field, show_f32(old), show_f32(new));
        }
    }

    #[inline(never)]
    fn option_field(
        &mut self,
        node: NodeId,
        field: &'static str,
        old: Option<f32>,
        new: Option<f32>,
    ) {
        let same = match (old, new) {
            (None, None) => true,
            (Some(a), Some(b)) => same_f32(a, b),
            _ => false,
        };
        if !same {
            self.push(node, field, show_option(old), show_option(new));
        }
    }

    /// Match two sibling lists by node and report blocks that only one side has.
    #[inline(never)]
    fn compare_children(&mut self, old_children: &[u32], new_children: &[u32]) {
        let mut used = vec![false; new_children.len()];
        for &old_index in old_children {
            if self.full() {
                return;
            }
            let Some(old_block) = self.old.blocks.get(old_index) else {
                continue;
            };
            let matched = new_children
                .iter()
                .enumerate()
                .find(|&(position, &new_index)| {
                    !used[position]
                        && self
                            .new
                            .blocks
                            .get(new_index)
                            .is_some_and(|block| block.node.raw() == old_block.node.raw())
                });
            match matched {
                Some((position, &new_index)) => {
                    used[position] = true;
                    self.compare_block(old_index, new_index);
                }
                None => {
                    let summary = block_summary(old_block);
                    self.push(old_block.node, "block", summary, String::from("missing"));
                }
            }
        }
        for (position, &new_index) in new_children.iter().enumerate() {
            if self.full() {
                return;
            }
            if used[position] {
                continue;
            }
            if let Some(new_block) = self.new.blocks.get(new_index) {
                let summary = block_summary(new_block);
                self.push(new_block.node, "block", String::from("missing"), summary);
            }
        }
    }

    #[inline(never)]
    fn compare_block(&mut self, old_index: u32, new_index: u32) {
        if self.full() {
            return;
        }
        let (Some(old), Some(new)) = (
            self.old.blocks.get(old_index).copied(),
            self.new.blocks.get(new_index).copied(),
        ) else {
            return;
        };
        let (Some(old_cold), Some(new_cold)) = (
            self.old.blocks.cold(old_index).copied(),
            self.new.blocks.cold(new_index).copied(),
        ) else {
            return;
        };
        let node = old.node;
        self.u32_field(node, "node", old.node.raw(), new.node.raw());
        self.u32_field(node, "flags", old.flags, new.flags);
        for (field, a, b) in [
            ("x", old.x, new.x),
            ("y", old.y, new.y),
            ("width", old.width, new.width),
            ("height", old.height, new.height),
            (
                "first_baseline",
                old_cold.first_baseline,
                new_cold.first_baseline,
            ),
            (
                "last_baseline",
                old_cold.last_baseline,
                new_cold.last_baseline,
            ),
            ("margin_top", old_cold.margin_top, new_cold.margin_top),
            (
                "margin_bottom",
                old_cold.margin_bottom,
                new_cold.margin_bottom,
            ),
            ("reach_top", old_cold.reach_top, new_cold.reach_top),
            ("reach_bottom", old_cold.reach_bottom, new_cold.reach_bottom),
        ] {
            self.f32_field(node, field, a, b);
        }
        self.u32_field(node, "key0", old_cold.key[0], new_cold.key[0]);
        self.u32_field(node, "key1", old_cold.key[1], new_cold.key[1]);
        self.compare_paragraphs(old_index, new_index, old.node, new.node);
        self.compare_positioned(old_index, new_index);
        let old_children = child_indices(self.old, old_index);
        let new_children = child_indices(self.new, new_index);
        self.compare_children(&old_children, &new_children);
    }

    #[inline(never)]
    fn compare_paragraphs(
        &mut self,
        old_block: u32,
        new_block: u32,
        old_node: NodeId,
        new_node: NodeId,
    ) {
        let old_list = self
            .old_paragraphs
            .get(&old_block)
            .cloned()
            .unwrap_or_default();
        let new_list = self
            .new_paragraphs
            .get(&new_block)
            .cloned()
            .unwrap_or_default();
        let count = old_list.len().max(new_list.len());
        for position in 0..count {
            if self.full() {
                return;
            }
            match (old_list.get(position), new_list.get(position)) {
                (Some(&a), Some(&b)) => {
                    self.paragraphs.insert(a, b);
                    let (Some(old), Some(new)) = (
                        self.old.paragraphs.get(a).copied(),
                        self.new.paragraphs.get(b).copied(),
                    ) else {
                        continue;
                    };
                    self.compare_paragraph(old_node, &old, &new);
                }
                (Some(&a), None) => {
                    if let Some(old) = self.old.paragraphs.get(a) {
                        let summary = paragraph_summary(old);
                        self.push(old_node, "paragraph", summary, String::from("missing"));
                    }
                }
                (None, Some(&b)) => {
                    if let Some(new) = self.new.paragraphs.get(b) {
                        let summary = paragraph_summary(new);
                        self.push(new_node, "paragraph", String::from("missing"), summary);
                    }
                }
                (None, None) => {}
            }
        }
    }

    #[inline(never)]
    fn compare_paragraph(&mut self, node: NodeId, old: &ParagraphRecord, new: &ParagraphRecord) {
        self.u32_field(node, "paragraph.first", old.first.raw(), new.first.raw());
        self.u32_field(node, "paragraph.lines", old.lines, new.lines);
        for (field, a, b) in [
            ("paragraph.y", old.y, new.y),
            ("paragraph.height", old.height, new.height),
            (
                "paragraph.first_baseline",
                old.first_baseline,
                new.first_baseline,
            ),
            ("paragraph.last_top", old.last_top, new.last_top),
            ("paragraph.last_ascent", old.last_ascent, new.last_ascent),
            ("paragraph.widths0", old.widths[0], new.widths[0]),
            ("paragraph.widths1", old.widths[1], new.widths[1]),
        ] {
            self.f32_field(node, field, a, b);
        }
    }

    #[inline(never)]
    fn compare_positioned(&mut self, old_block: u32, new_block: u32) {
        let old_list = self
            .old_positioned
            .get(&old_block)
            .cloned()
            .unwrap_or_default();
        let new_list = self
            .new_positioned
            .get(&new_block)
            .cloned()
            .unwrap_or_default();
        let mut used = vec![false; new_list.len()];
        for old_index in old_list {
            if self.full() {
                return;
            }
            let Some(old) = self.old.positioned.get(old_index as usize).copied() else {
                continue;
            };
            let matched = new_list.iter().enumerate().find(|&(position, &new_index)| {
                !used[position]
                    && self
                        .new
                        .positioned
                        .get(new_index as usize)
                        .is_some_and(|record| record.node.raw() == old.node.raw())
            });
            match matched {
                Some((position, &new_index)) => {
                    used[position] = true;
                    self.positioned_pairs.push((old_index, new_index));
                }
                None => {
                    let summary = positioned_summary(&old);
                    self.push(old.node, "positioned", summary, String::from("missing"));
                }
            }
        }
        for (position, &new_index) in new_list.iter().enumerate() {
            if self.full() {
                return;
            }
            if used[position] {
                continue;
            }
            if let Some(new) = self.new.positioned.get(new_index as usize) {
                let summary = positioned_summary(new);
                self.push(new.node, "positioned", String::from("missing"), summary);
            }
        }
    }

    #[inline(never)]
    fn compare_positioned_record(&mut self, old: &PositionedRecord, new: &PositionedRecord) {
        if self.full() {
            return;
        }
        let node = old.node;
        self.u32_field(node, "positioned.node", old.node.raw(), new.node.raw());
        let old_paragraph = old.paragraph;
        let new_paragraph = new.paragraph;
        let expected = if old_paragraph == NO_RECORD {
            NO_RECORD
        } else {
            self.paragraphs
                .get(&old_paragraph)
                .copied()
                .unwrap_or(NO_RECORD)
        };
        if expected != new_paragraph {
            self.push(
                node,
                "positioned.paragraph",
                old_paragraph.to_string(),
                new_paragraph.to_string(),
            );
        }
        self.u32_field(node, "positioned.line", old.line, new.line);
        self.f32_field(node, "positioned.offset", old.offset, new.offset);
        match (old.position, new.position) {
            (None, None) => {}
            (Some(a), Some(b)) => {
                self.f32_field(node, "positioned.position.x", a.x, b.x);
                self.f32_field(node, "positioned.position.y", a.y, b.y);
                self.u32_field(
                    node,
                    "positioned.position.x_end",
                    u32::from(a.x_end),
                    u32::from(b.x_end),
                );
                self.u32_field(
                    node,
                    "positioned.position.y_end",
                    u32::from(a.y_end),
                    u32::from(b.y_end),
                );
                self.option_field(node, "positioned.position.x_center", a.x_center, b.x_center);
                self.option_field(node, "positioned.position.y_center", a.y_center, b.y_center);
            }
            (old_position, new_position) => {
                self.push(
                    node,
                    "positioned.position",
                    format!("{old_position:?}"),
                    format!("{new_position:?}"),
                );
            }
        }
    }
}

#[inline(never)]
fn block_summary(block: &BlockRecord) -> String {
    format!(
        "flags {} at ({},{}) {}x{}",
        block.flags, block.x, block.y, block.width, block.height
    )
}

#[inline(never)]
fn paragraph_summary(paragraph: &ParagraphRecord) -> String {
    format!(
        "first {} lines {} y {} height {}",
        paragraph.first.raw(),
        paragraph.lines,
        paragraph.y,
        paragraph.height
    )
}

#[inline(never)]
fn positioned_summary(record: &PositionedRecord) -> String {
    format!(
        "node {} line {} offset {}",
        record.node.raw(),
        record.line,
        record.offset
    )
}
