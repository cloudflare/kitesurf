// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A compact record of the shaped items of an inline root, so a new width can lay its lines
//! out again without collecting, choosing fonts or shaping it.

use super::prepared::{ContentKey, SizeUse};
use super::scratch::InlineScratch;
use super::super::baseline::BaselineShift;
use super::{Edge, Item, TextAtom};
use crate::box_tree::BoxTree;
use crate::fragment::{ChunkedMap, SpanArena};
use crate::style_extract::ClearSide;
use crate::{BoxId, NodeId};
use wave_text::bidi_segment::WhiteSpaceMode;

const NO_PART: u8 = 254;
const MAX_METRICS: usize = NO_PART as usize;
const MAX_LENGTH: u32 = u16::MAX as u32;
const COMPACT_DEAD: usize = 64 << 10;
const F_SIDE: u16 = 1 << 7;
const F_BLANK: u16 = 1 << 8;
const F_IS_EDGE: u16 = 1 << 9;
const F_NODE: u16 = 1 << 10;
const F_LONG: u16 = 1 << 11;
const F_BREAK: u16 = 1 << 12;
const F_MASK: u16 = (1 << 7) - 1;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Metric {
    ascent: f32,
    descent: f32,
    line_height: f32,
    font_id: u32,
    font_size_px: f32,
    base: BaselineShift,
}

/// One item: 8 bytes. A text length of 255 means the side entry holds it.
#[derive(Clone, Copy, Debug, Default)]
struct Entry {
    advance: f32,
    flags: u16,
    metric: u8,
    length: u8,
}

/// The spaces at the end of an item and a length over 254: 8 bytes, for few items.
#[derive(Clone, Copy, Debug, Default)]
struct Side {
    trailing_space: f32,
    length: u32,
}

/// The ranges of one root in the flat stores, and the keys that make it fit a width.
#[derive(Clone, Copy, Debug, Default)]
struct RootRecord {
    entries: (u32, u32),
    sides: (u32, u32),
    widest_word: f32,
    flags: u8,
    mode: u8,
}

enum Decoded {
    Restored,
    Missing,
}

/// Records of the inline roots of the page, in flat chunked stores. A width change keeps them;
/// text, style and font changes drop them.
#[derive(Debug, Default)]
pub(crate) struct LineRecords {
    entries: SpanArena<Entry>,
    sides: SpanArena<Side>,
    records: ChunkedMap<RootRecord, BoxId>,
    metrics: Vec<Metric>,
    edges: Vec<Edge>,
    dead: usize,
}

fn key_flags(key: &ContentKey) -> u8 {
    (u8::from(key.central_baseline) << 0)
        | (u8::from(key.quirks) << 1)
        | (u8::from(key.plaintext) << 2)
        | (u8::from(key.base_rtl) << 3)
        | (u8::from(key.ruby_keeps_space) << 4)
        | (u8::from(key.ruby_ends_line) << 5)
}

/// Whether `s` is independent of the width and needs no emit for its lines.
fn recordable(key: &ContentKey, s: &InlineScratch) -> bool {
    if s.size_use.split || s.size_use.basis || s.has_bidi || key.quirks || key.base_rtl {
        return false;
    }
    if key.plaintext || !s.floats.is_empty() || !s.atomics_pool.is_empty() || !s.rubies.is_empty() {
        return false;
    }
    if s.first_line.is_some() || !s.alignment.groups().is_empty() {
        return false;
    }
    if s.text_pieces.iter().any(|piece| piece.letter_box.is_some()) {
        return false;
    }
    let parts = &s.parts_pool;
    if parts.iter().any(|part| {
        part.tab.is_some()
            || part.bidi_only
            || part.level != 0
            || part.trim_leading != 0.0
            || part.trim_trailing != 0.0
    }) {
        return false;
    }
    if parts
        .iter()
        .any(|part| part.offset_x != 0.0 || part.offset_y != 0.0 || part.hidden)
    {
        return false;
    }
    s.items.iter().all(|item| match item {
        Item::Text(text) => text.part_len <= 1 && text.clear == ClearSide::None,
        Item::Edge(index) => s.edges_pool.get(*index as usize).is_some_and(|edge| {
            edge.node_id.is_some()
                && edge.plain
                && !edge.stand_in
                && !edge.is_ruby
                && edge.generated_by.is_none()
        }),
        _ => false,
    })
}

impl LineRecords {
    /// Record `s` for `root` if its content does not depend on the width.
    pub(super) fn record(&mut self, root: BoxId, key: &ContentKey, s: &InlineScratch) {
        if !recordable(key, s) {
            return;
        }
        let mut entry_buf: Vec<Entry> = Vec::with_capacity(s.items.len());
        let mut side_buf: Vec<Side> = Vec::new();
        let mut current_node = 0;
        for item in &s.items {
            let text = match item {
                Item::Text(text) => text,
                Item::Edge(index) => {
                    let Some(edge) = s.edges_pool.get(*index as usize).copied() else {
                        return;
                    };
                    let Ok(at) = u32::try_from(self.edges.len()) else {
                        return;
                    };
                    self.edges.push(edge);
                    side_buf.push(Side {
                        trailing_space: 0.0,
                        length: at,
                    });
                    entry_buf.push(Entry {
                        flags: F_IS_EDGE | F_SIDE,
                        metric: NO_PART,
                        ..Entry::default()
                    });
                    continue;
                }
                _ => return,
            };
            let part = match text.part_len {
                0 => None,
                1 => match s.parts_pool.get(text.part_start as usize) {
                    Some(part) => Some(part),
                    None => return,
                },
                _ => return,
            };
            let metric_index = match part {
                None => NO_PART,
                Some(part) => {
                    let metric = Metric {
                        ascent: part.ascent,
                        descent: part.descent,
                        line_height: part.line_height,
                        font_id: part.run.font_id,
                        font_size_px: part.run.font_size_px,
                        base: part.base,
                    };
                    match self.metrics.iter().position(|known| *known == metric) {
                        Some(index) => index as u8,
                        None if self.metrics.len() < MAX_METRICS => {
                            self.metrics.push(metric);
                            (self.metrics.len() - 1) as u8
                        }
                        None => return,
                    }
                }
            };
            let mut flags = (u16::from(text.visible) << 0)
                | (u16::from(text.break_after) << 1)
                | (u16::from(text.is_cut) << 2)
                | (u16::from(text.mandatory) << 3)
                | (u16::from(text.forced_break) << 4)
                | (u16::from(text.conditional_hyphen) << 5)
                | (u16::from(text.starts_space) << 6);
            if part.is_some_and(|part| part.is_blank()) {
                flags |= F_BLANK;
            }
            if let Some(part) = part {
                let node = part.node_id.map_or(0, NodeId::raw);
                if node != current_node {
                    flags |= F_NODE;
                    side_buf.push(Side {
                        trailing_space: 0.0,
                        length: node,
                    });
                    current_node = node;
                }
            }
            if text.break_metrics.0.to_bits() != 0 || text.break_metrics.1.to_bits() != 0 {
                flags |= F_BREAK;
                side_buf.push(Side {
                    trailing_space: text.break_metrics.0,
                    length: text.break_metrics.1.to_bits(),
                });
            }
            let length = part.map_or(0, |part| {
                part.run.source_end.saturating_sub(part.run.source_start)
            });
            if length > MAX_LENGTH {
                return;
            }
            let trailing = if part.is_some() {
                text.trailing_space
            } else {
                0.0
            };
            let long = length >= 255;
            if trailing.to_bits() != 0 || long {
                flags |= F_SIDE;
                if long {
                    flags |= F_LONG;
                }
                let side = Side {
                    trailing_space: trailing,
                    length: if long { length } else { 0 },
                };
                side_buf.push(side);
            }
            let entry = Entry {
                advance: part.map_or(0.0, |part| part.run.advance),
                flags,
                metric: metric_index,
                length: if long { 255 } else { length as u8 },
            };
            entry_buf.push(entry);
        }
        let e_start = self.entries.push_span(&entry_buf);
        let s_start = self.sides.push_span(&side_buf);
        let record = RootRecord {
            entries: (e_start, entry_buf.len() as u32),
            sides: (s_start, side_buf.len() as u32),
            widest_word: s.size_use.widest_word,
            flags: key_flags(key),
            mode: key.mode as u8,
        };
        if let Some(old) = self.records.remove(root) {
            self.dead += Self::bytes_of(&old);
        }
        self.records.insert(root, record);
        self.maybe_compact();
    }

    fn bytes_of(record: &RootRecord) -> usize {
        record.entries.1 as usize * std::mem::size_of::<Entry>()
            + record.sides.1 as usize * std::mem::size_of::<Side>()
    }

    /// Rebuild the shaped items of `box_id` in `s`, or clear `s` and return false.
    pub(super) fn restore(
        &mut self,
        box_id: BoxId,
        key: &ContentKey,
        inline: f32,
        white_space: WhiteSpaceMode,
        s: &mut InlineScratch,
    ) -> bool {
        let Some(record) = self.records.get(box_id).copied() else {
            return false;
        };
        match self.decode(record, key, inline, white_space, s) {
            Decoded::Restored => true,
            Decoded::Missing => {
                s.clear_for_pass();
                false
            }
        }
    }

    fn decode(
        &self,
        record: RootRecord,
        key: &ContentKey,
        inline: f32,
        white_space: WhiteSpaceMode,
        s: &mut InlineScratch,
    ) -> Decoded {
        let flags_ok = record.flags == key_flags(key);
        if !flags_ok || record.mode != key.mode as u8 || record.widest_word > inline {
            return Decoded::Missing;
        }
        let entries = self
            .entries
            .get(record.entries.0, record.entries.1 as usize);
        let sides = self.sides.get(record.sides.0, record.sides.1 as usize);
        if entries.len() != record.entries.1 as usize {
            return Decoded::Missing;
        }
        let pre_wrap = white_space == WhiteSpaceMode::PreWrap;
        let break_spaces = white_space == WhiteSpaceMode::BreakSpaces;
        let (mut side_at, mut source, mut node_raw) = (0usize, 0u32, 0);
        for entry in entries {
            if entry.flags & F_IS_EDGE != 0 {
                let Some(side) = sides.get(side_at).copied() else {
                    return Decoded::Missing;
                };
                side_at += 1;
                let Some(edge) = self.edges.get(side.length as usize).copied() else {
                    return Decoded::Missing;
                };
                let index = u32::try_from(s.edges_pool.len()).unwrap_or(u32::MAX);
                s.edges_pool.push(edge);
                s.items.push(Item::Edge(index));
                continue;
            }
            if entry.flags & F_NODE != 0 {
                let Some(side) = sides.get(side_at).copied() else {
                    return Decoded::Missing;
                };
                side_at += 1;
                node_raw = side.length;
            }
            let mut break_metrics = (0.0, 0.0);
            if entry.flags & F_BREAK != 0 {
                let Some(side) = sides.get(side_at).copied() else {
                    return Decoded::Missing;
                };
                side_at += 1;
                break_metrics = (side.trailing_space, f32::from_bits(side.length));
            }
            let side = if entry.flags & F_SIDE != 0 {
                let Some(side) = sides.get(side_at).copied() else {
                    return Decoded::Missing;
                };
                side_at += 1;
                side
            } else {
                Side::default()
            };
            let length = if entry.flags & F_LONG != 0 {
                side.length
            } else {
                entry.length as u32
            };
            let mandatory = entry.flags & (1 << 3) != 0;
            let trailing_space = side.trailing_space;
            let trailing_width = if break_spaces || (pre_wrap && mandatory) {
                0.0
            } else {
                trailing_space
            };
            let kept_space = if pre_wrap { trailing_space } else { 0.0 };
            let (part_start, part_len) = if entry.metric != NO_PART {
                let Some(metric) = self.metrics.get(entry.metric as usize).copied() else {
                    return Decoded::Missing;
                };
                let blank = entry.flags & F_BLANK != 0;
                let mut part = super::bidi_part(
                    source,
                    source.saturating_add(length),
                    0,
                    key.mode.is_vertical(),
                    0,
                    0.0,
                    0.0,
                );
                part.run.font_id = metric.font_id;
                part.run.font_size_px = metric.font_size_px;
                part.run.glyph_len = u32::from(blank);
                part.run.advance = entry.advance;
                part.node_id = NodeId::from_raw(node_raw);
                part.trailing_len = u16::from(blank);
                part.line_height = metric.line_height;
                part.ascent = metric.ascent;
                part.descent = metric.descent;
                part.base = metric.base;
                part.soft_hyphen = entry.flags & (1 << 5) != 0;
                part.bidi_only = false;
                let start = u32::try_from(s.parts_pool.len()).unwrap_or(u32::MAX);
                s.parts_pool.push(part);
                (start, 1u16)
            } else {
                (u32::try_from(s.parts_pool.len()).unwrap_or(u32::MAX), 0u16)
            };
            let flags = entry.flags & F_MASK;
            let atom = TextAtom {
                part_start,
                part_len,
                trailing_width,
                trailing_space,
                kept_space,
                starts_space: flags & (1 << 6) != 0,
                visible: flags & 1 != 0,
                break_after: flags & (1 << 1) != 0,
                is_cut: flags & (1 << 2) != 0,
                mandatory,
                forced_break: flags & (1 << 4) != 0,
                conditional_hyphen: flags & (1 << 5) != 0,
                clear: ClearSide::None,
                break_metrics,
                newline: None,
            };
            s.items.push(Item::Text(atom));
            source = source.saturating_add(length);
        }
        s.sync_item_soa();
        s.refresh_pass_flags(false);
        if s.has_clone {
            s.refresh_clone_widths();
        }
        s.size_use = SizeUse {
            basis: false,
            split: false,
            widest_word: record.widest_word,
        };
        Decoded::Restored
    }

    /// Drop the record of `box_id`, whose text or style changed.
    pub(crate) fn forget(&mut self, box_id: BoxId) {
        let Some(record) = self.records.remove(box_id) else {
            return;
        };
        self.dead += Self::bytes_of(&record);
        self.maybe_clear_metrics();
        self.maybe_compact();
    }

    /// Drop the records that can hold the old style of `box_id`: its own and its ancestors.
    pub(crate) fn forget_around(&mut self, boxes: &BoxTree, box_id: BoxId) {
        let mut current = Some(box_id);
        while let Some(id) = current {
            self.forget(id);
            current = boxes.get(id).and_then(|node| node.parent);
        }
    }

    /// Carry the records of boxes over to their new ids, dropping those that are gone.
    pub(crate) fn keep_boxes(&mut self, new_id: impl Fn(BoxId) -> Option<BoxId>) {
        self.records.rename(|id| new_id(id));
        self.maybe_clear_metrics();
    }

    fn maybe_clear_metrics(&mut self) {
        if self.records.is_empty() {
            self.entries = SpanArena::default();
            self.sides = SpanArena::default();
            self.metrics = Vec::new();
            self.edges = Vec::new();
            self.dead = 0;
        }
    }

    fn maybe_compact(&mut self) {
        let held = self.entries.bytes_used() + self.sides.bytes_used();
        if self.dead < COMPACT_DEAD || self.dead * 2 < held {
            return;
        }
        self.entries = SpanArena::default();
        self.sides = SpanArena::default();
        self.records = ChunkedMap::default();
        self.metrics.clear();
        self.edges.clear();
        self.dead = 0;
    }

    /// Bytes that the records of the page hold, for tests.
    #[cfg(test)]
    pub(crate) fn bytes(&self) -> usize {
        self.entries.bytes_used()
            + self.sides.bytes_used()
            + self.records.len() * std::mem::size_of::<RootRecord>()
            + self.edges.capacity() * std::mem::size_of::<Edge>()
            + self.metrics.capacity() * std::mem::size_of::<Metric>()
    }
}
