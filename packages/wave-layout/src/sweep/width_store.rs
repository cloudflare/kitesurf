// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Min/max-content widths kept across layouts. An answer that did not read the available width
//! is stored without it; the rest keep the width in the key.

use std::mem::size_of;

use wave_dom::NodeId;
use wave_text::font_choice::fnv1a;

use super::intrinsic::{Reason, REASONS};
use super::record::Chunks;
use crate::box_tree::{BoxKind, BoxNode, BoxTree};
use crate::context::ConstraintSpace;
use crate::fc::block::style_uses_room;
use crate::fc::LayoutCtx;
use crate::geometry::IntrinsicSizes;
use crate::style_extract::{
    BoxStyle, DisplayMode, FlexDirection, FlexWrap, FloatSide, GridTrackList, LengthPct,
    LengthPctAuto, OverflowWrap, PositionKind, TrackSize,
};
use crate::BoxId;

const PREV_MASK: u32 = (1 << 27) - 1;

#[derive(Clone, Copy, Debug)]
struct Entry {
    node: u32,
    key: u64,
    min: f32,
    max: f32,
    /// High 5 bits: reason + 1 (0 is Ok). Low 27 bits: previous entry index + 1.
    link: u32,
}

const _: () = assert!(size_of::<Entry>() == 24);

/// Widths by node. At most two entries are kept per node: the newest and one older answer.
#[derive(Debug)]
pub(super) struct WidthStore {
    entries: Chunks<Entry>,
    index: Vec<u32>,
    used: usize,
    pub(super) hits: u32,
    pub(super) misses: u32,
    pub(super) counted: bool,
    refusals: Option<Box<[u32; 9 * 16]>>,
}

#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<WidthStore>() <= 48);

impl Default for WidthStore {
    fn default() -> Self {
        Self {
            entries: Chunks::default(),
            index: Vec::new(),
            used: 0,
            hits: 0,
            misses: 0,
            counted: false,
            refusals: None,
        }
    }
}

fn home(node: u32, mask: usize) -> usize {
    let key = u64::from(node);
    ((key ^ (key >> 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15) as usize) & mask
}

/// The index size for `used` heads, at most half full so a lookup probes few slots.
fn index_slots(used: usize) -> usize {
    used.saturating_add(1)
        .saturating_mul(2)
        .max(64)
        .next_power_of_two()
}

fn decode_parts(min: f32, max: f32, plus: u32) -> Result<IntrinsicSizes, Reason> {
    if plus == 0 {
        Ok(IntrinsicSizes {
            min_content: min,
            max_content: max,
        })
    } else {
        Err(Reason::from_index((plus - 1) as u8).unwrap_or(Reason::Unsupported))
    }
}

fn decode(entry: &Entry) -> Result<IntrinsicSizes, Reason> {
    decode_parts(entry.min, entry.max, entry.link >> 27)
}

fn encode(result: Result<IntrinsicSizes, Reason>) -> (f32, f32, u32) {
    match result {
        Ok(sizes) => (sizes.min_content, sizes.max_content, 0),
        Err(reason) => (0.0, 0.0, reason as u32 + 1),
    }
}

impl WidthStore {
    pub(super) fn reset_stats(&mut self) {
        self.hits = 0;
        self.misses = 0;
        self.refusals = if self.counted {
            Some(Box::new([0; 9 * 16]))
        } else {
            None
        };
    }

    pub(super) fn note_refusal(&mut self, kind: u8, reason: Reason) {
        if self.counted {
            let refusals = self.refusals.get_or_insert_with(|| Box::new([0; 9 * 16]));
            refusals[kind as usize * 16 + reason as usize] += 1;
        }
    }

    pub(super) fn refusals_json(&self) -> String {
        const KINDS: [&str; 9] = [
            "Block",
            "Flex",
            "Grid",
            "Table",
            "InlineBlock",
            "Replaced",
            "Inline",
            "Other",
            "Cell",
        ];
        let mut out = String::from("{");
        let Some(refusals) = self.refusals.as_deref() else {
            out.push('}');
            return out;
        };
        for (kind, chunk) in refusals.chunks(16).enumerate() {
            for (index, &count) in chunk.iter().enumerate() {
                if count == 0 {
                    continue;
                }
                let reason = REASONS.get(index).map_or("?", |(_, name)| *name);
                if out.len() > 1 {
                    out.push(',');
                }
                out.push_str(&format!("\"{}:{}\":{}", KINDS[kind], reason, count));
            }
        }
        out.push('}');
        out
    }

    pub(super) fn bytes(&self) -> usize {
        self.entries.bytes() + self.index.capacity() * size_of::<u32>()
    }

    pub(super) fn clear(&mut self) {
        self.entries = Chunks::default();
        self.index.clear();
        self.index.shrink_to_fit();
        self.used = 0;
    }

    pub(super) fn shrink(&mut self) {
        self.entries.shrink();
        self.index.shrink_to_fit();
    }

    /// Drop the entries whose node keep rejects. Kept entries stay in their chunks and the index
    /// is rebuilt for them, so a small drop copies nothing; the chunks are rebuilt only when most
    /// of them would stay wasted.
    pub(super) fn retain(&mut self, keep: impl Fn(NodeId) -> bool) {
        let old = std::mem::take(&mut self.index);
        let mut heads: Vec<u32> = Vec::with_capacity(self.used.min(old.len()));
        let mut kept = 0usize;
        for &head in &old {
            if head == 0 {
                continue;
            }
            let Some(first) = self.entries.get(head - 1) else {
                continue;
            };
            let Some(node) = NodeId::from_raw(first.node) else {
                continue;
            };
            if !keep(node) {
                continue;
            }
            heads.push(head);
            kept += 1 + usize::from(first.link & PREV_MASK != 0);
        }
        if heads.is_empty() {
            self.clear();
        } else if kept.saturating_mul(2).saturating_add(32) < self.entries.len() as usize {
            self.rewrite(&heads);
        } else {
            self.reindex(&heads, old);
        }
    }

    /// Put the kept heads into an index sized for them, leaving the entry chunks in place. The old
    /// index is reused when it is already the right size, so a small drop allocates nothing.
    fn reindex(&mut self, heads: &[u32], old: Vec<u32>) {
        let slots = index_slots(heads.len());
        let mut index = if old.len() == slots {
            let mut kept = old;
            kept.fill(0);
            kept
        } else {
            vec![0u32; slots]
        };
        let mask = index.len() - 1;
        let mut used = 0usize;
        for &head in heads {
            let Some(node) = self.entries.get(head - 1).map(|entry| entry.node) else {
                continue;
            };
            let mut slot = home(node, mask);
            while index[slot] != 0 {
                slot = (slot + 1) & mask;
            }
            index[slot] = head;
            used += 1;
        }
        self.index = index;
        self.used = used;
    }

    /// Move the kept chains into fresh chunks, dropping the entries that were not kept.
    fn rewrite(&mut self, heads: &[u32]) {
        let old = std::mem::take(&mut self.entries);
        self.index = Vec::new();
        self.used = 0;
        for &head in heads {
            let mut chain = [(0u64, 0.0f32, 0.0f32, 0u32); 2];
            let mut count = 0usize;
            let mut next = head;
            while next != 0 && count < 2 {
                let index = next - 1;
                let Some(entry) = old.get(index) else {
                    break;
                };
                chain[count] = (entry.key, entry.min, entry.max, entry.link >> 27);
                count += 1;
                next = entry.link & PREV_MASK;
            }
            let Some(node) = old
                .get(head - 1)
                .and_then(|entry| NodeId::from_raw(entry.node))
            else {
                continue;
            };
            for &(key, min, max, plus) in chain[..count].iter().rev() {
                self.put(node, key, decode_parts(min, max, plus));
            }
        }
    }

    pub(super) fn get(&self, node: NodeId, key: u64) -> Option<Result<IntrinsicSizes, Reason>> {
        if self.index.is_empty() {
            return None;
        }
        let mask = self.index.len() - 1;
        let mut slot = home(node.raw(), mask);
        loop {
            let head = self.index[slot];
            if head == 0 {
                return None;
            }
            let head_index = head - 1;
            let entry = self.entries.get(head_index)?;
            if entry.node == node.raw() {
                let mut index = head_index;
                for _ in 0..2 {
                    let entry = self.entries.get(index)?;
                    if entry.key == key {
                        return Some(decode(entry));
                    }
                    let prev = entry.link & PREV_MASK;
                    if prev == 0 {
                        return None;
                    }
                    index = prev - 1;
                }
                return None;
            }
            slot = (slot + 1) & mask;
        }
    }

    pub(super) fn put(&mut self, node: NodeId, key: u64, result: Result<IntrinsicSizes, Reason>) {
        if self.index.is_empty() {
            self.index = vec![0u32; 64];
        }
        if (self.used + 1) * 2 > self.index.len() {
            self.grow();
        }
        let (min, max, plus) = encode(result);
        let mask = self.index.len() - 1;
        let mut slot = home(node.raw(), mask);
        loop {
            let head = self.index[slot];
            if head == 0 {
                if let Some(index) = self.push(node, key, min, max, plus, 0) {
                    self.index[slot] = index + 1;
                    self.used += 1;
                }
                return;
            }
            let head_index = head - 1;
            let Some(entry) = self.entries.get(head_index).copied() else {
                return;
            };
            if entry.node != node.raw() {
                slot = (slot + 1) & mask;
                continue;
            }
            if entry.key == key {
                self.set_entry(
                    head_index,
                    node,
                    key,
                    min,
                    max,
                    plus,
                    entry.link & PREV_MASK,
                );
                return;
            }
            let room = key >> 63 != 0;
            let head_room = entry.key >> 63 != 0;
            let prev = entry.link & PREV_MASK;
            if prev == 0 {
                if !room && head_room {
                    // Keep the room-free head and put the full key behind it.
                    if let Some(index) = self.push(node, key, min, max, plus, 0) {
                        self.set_link(head_index, entry.link >> 27, index + 1);
                    }
                } else if let Some(index) = self.push(node, key, min, max, plus, head) {
                    self.index[slot] = index + 1;
                }
                return;
            }
            let prev_index = prev - 1;
            let Some(older) = self.entries.get(prev_index).copied() else {
                return;
            };
            if older.key == key {
                self.set_entry(
                    prev_index,
                    node,
                    key,
                    min,
                    max,
                    plus,
                    older.link & PREV_MASK,
                );
                return;
            }
            let prev_room = older.key >> 63 != 0;
            if room {
                if prev_room {
                    self.set_entry(
                        prev_index,
                        node,
                        key,
                        min,
                        max,
                        plus,
                        older.link & PREV_MASK,
                    );
                } else {
                    // Replace the older full entry and make the new room-free one the head.
                    let head_plus = entry.link >> 27;
                    self.set_entry(prev_index, node, key, min, max, plus, head);
                    self.set_link(head_index, head_plus, 0);
                    self.index[slot] = prev_index + 1;
                }
                return;
            }
            if head_room {
                // Keep the room-free head; replace the full entry behind it.
                self.set_entry(prev_index, node, key, min, max, plus, 0);
                return;
            }
            if prev_room {
                // Keep the room-free older entry; replace the full head.
                self.set_entry(head_index, node, key, min, max, plus, prev);
                return;
            }
            // Two full entries are held: replace the older one and make it the head.
            let head_plus = entry.link >> 27;
            self.set_entry(prev_index, node, key, min, max, plus, head);
            self.set_link(head_index, head_plus, 0);
            self.index[slot] = prev_index + 1;
            return;
        }
    }

    fn set_entry(
        &mut self,
        index: u32,
        node: NodeId,
        key: u64,
        min: f32,
        max: f32,
        plus: u32,
        prev: u32,
    ) {
        if let Some(slot) = self.entries.get_mut(index) {
            *slot = Entry {
                node: node.raw(),
                key,
                min,
                max,
                link: (plus << 27) | prev,
            };
        }
    }

    fn set_link(&mut self, index: u32, plus: u32, prev: u32) {
        if let Some(slot) = self.entries.get_mut(index) {
            slot.link = (plus << 27) | prev;
        }
    }

    fn push(
        &mut self,
        node: NodeId,
        key: u64,
        min: f32,
        max: f32,
        plus: u32,
        prev: u32,
    ) -> Option<u32> {
        if self.entries.len() + 1 > PREV_MASK {
            return None;
        }
        let link = (plus << 27) | prev;
        Some(self.entries.push(Entry {
            node: node.raw(),
            key,
            min,
            max,
            link,
        }))
    }

    fn grow(&mut self) {
        let next = (self.index.len() * 2).max(64);
        let old = std::mem::take(&mut self.index);
        self.index = vec![0u32; next];
        let mask = next - 1;
        for head in old {
            if head == 0 {
                continue;
            }
            let Some(node) = self.entries.get(head - 1).map(|entry| entry.node) else {
                continue;
            };
            let mut slot = home(node, mask);
            while self.index[slot] != 0 {
                slot = (slot + 1) & mask;
            }
            self.index[slot] = head;
        }
    }
}

/// Key of one answer of the sweep walk. A room-free answer leaves the width out.
pub(super) fn own_key(node: NodeId, space: &ConstraintSpace, style_hash: u64, width: bool) -> u64 {
    let mut hash = fnv1a(0xcbf2_9ce4_8422_2325, node.raw().to_le_bytes().into_iter());
    hash = fnv1a(hash, style_hash.to_le_bytes().into_iter());
    for word in super::intrinsic::space_key(space, width) {
        hash = fnv1a(hash, word.to_le_bytes().into_iter());
    }
    flag(hash, !width)
}

/// Key of one answer of the old engine, with its own salt so it cannot meet a walk key.
pub(super) fn old_key(hash: u64, room_free: bool) -> u64 {
    flag(
        fnv1a(0x6c62_272e_07bb_0142, hash.to_le_bytes().into_iter()),
        room_free,
    )
}

fn flag(hash: u64, room_free: bool) -> u64 {
    (hash & (u64::MAX >> 1)) | (u64::from(room_free) << 63)
}

/// Intrinsic widths of the old engine through the store. The old engine reports reads_room for
/// its own answers; an answer that cannot name a node keeps the width in its key.
pub(super) fn old_measure(
    store: &mut WidthStore,
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    node: Option<NodeId>,
    space: &ConstraintSpace,
    cell: bool,
) -> IntrinsicSizes {
    let Some(style_id) = ctx.boxes.get(box_id).map(|node| node.style_id) else {
        return IntrinsicSizes::default();
    };
    let (free, full) = ctx.intrinsic_keys(box_id, style_id, space, cell);
    let (free_key, full_key) = (old_key(free, true), old_key(full, false));
    if let Some(node) = node {
        if let Some(Ok(sizes)) = store.get(node, free_key) {
            store.hits += 1;
            return sizes;
        }
        if let Some(Ok(sizes)) = store.get(node, full_key) {
            store.hits += 1;
            ctx.reads_room = true;
            return sizes;
        }
        store.misses += 1;
    }
    let saved = ctx.reads_room;
    ctx.reads_room = false;
    let sizes = if cell {
        ctx.measure_cell(box_id, space)
    } else {
        ctx.measure_intrinsic(box_id, space)
    };
    let read = ctx.reads_room && !room_free(ctx, box_id);
    ctx.reads_room = saved || ctx.reads_room;
    if let Some(node) = node {
        let key = if read { full_key } else { free_key };
        store.put(node, key, Ok(sizes));
    }
    sizes
}

/// Whether the box and everything below it answer the same intrinsic widths at every room.
fn room_free(ctx: &LayoutCtx<'_>, id: BoxId) -> bool {
    let boxes = ctx.boxes;
    let mut stack = vec![id];
    while let Some(id) = stack.pop() {
        let Some(node) = boxes.get(id) else {
            return false;
        };
        let style = boxes.style_by_id(node.style_id);
        if !room_free_style(style)
            || ctx.first_line_sources.contains_key(&id)
            || !room_free_kind(boxes, id, node, style)
        {
            return false;
        }
        stack.extend(boxes.children(id));
    }
    true
}

fn room_free_style(style: &BoxStyle) -> bool {
    let stretch = |value: LengthPctAuto| value.has_stretch_basis();
    let inline_relative = style.position == PositionKind::Relative
        && (matches!(
            style.display,
            DisplayMode::Inline
                | DisplayMode::InlineBlock
                | DisplayMode::InlineFlex
                | DisplayMode::InlineGrid
                | DisplayMode::InlineTable
        ) || style.display.is_ruby_part());
    !style_uses_room(style)
        && !style.display.is_ruby_part()
        && style.aspect_ratio().is_none()
        && !inline_relative
        && style.float == FloatSide::None
        && matches!(style.text_indent(), LengthPct::Px(_))
        && matches!(style.row_gap(), LengthPct::Px(_))
        && matches!(style.column_gap(), LengthPct::Px(_))
        && !matches!(
            style.overflow_wrap,
            OverflowWrap::BreakWord | OverflowWrap::Anywhere
        )
        && !stretch(style.width)
        && !stretch(style.min_width())
        && !stretch(style.max_width())
        && !stretch(style.height)
        && !stretch(style.min_height())
        && !stretch(style.max_height())
}

fn room_free_kind(boxes: &BoxTree, id: BoxId, node: &BoxNode, style: &BoxStyle) -> bool {
    match node.kind {
        BoxKind::Ruby => false,
        BoxKind::Replaced => !boxes.meta_of(node).is_form_control,
        BoxKind::Flex => room_free_flex(boxes, id, style),
        BoxKind::Grid => room_free_grid(style),
        _ => true,
    }
}

fn room_free_flex(boxes: &BoxTree, id: BoxId, style: &BoxStyle) -> bool {
    let is_row = matches!(
        style.flex_direction(),
        FlexDirection::Row | FlexDirection::RowReverse
    );
    if !is_row && style.flex_wrap() != FlexWrap::NoWrap {
        return false;
    }
    boxes.children(id).all(|child| {
        let Some(child_style) = boxes.style(child) else {
            return false;
        };
        let basis = child_style.flex_basis();
        !basis.has_stretch_basis()
            && !basis.is_auto_basis_calc()
            && !matches!(basis, LengthPctAuto::CalcSize { .. })
    })
}

fn room_free_grid(style: &BoxStyle) -> bool {
    tracks_room_free(style.grid_template_columns())
        && tracks_room_free(style.grid_template_rows())
        && track_room_free(style.grid_auto_columns())
        && track_room_free(style.grid_auto_rows())
}

fn tracks_room_free(list: &GridTrackList) -> bool {
    match list {
        GridTrackList::Tracks(tracks) => tracks.iter().all(track_room_free),
        _ => false,
    }
}

fn track_room_free(track: &TrackSize) -> bool {
    match track {
        TrackSize::Px(_)
        | TrackSize::Auto
        | TrackSize::MinContent
        | TrackSize::MaxContent
        | TrackSize::Fr(_) => true,
        TrackSize::MinMax(least, most) => track_room_free(least) && track_room_free(most),
        TrackSize::FitContent(LengthPct::Px(_)) => true,
        TrackSize::Percent(_)
        | TrackSize::Calc { .. }
        | TrackSize::Math(_)
        | TrackSize::FitContent(_) => false,
    }
}
