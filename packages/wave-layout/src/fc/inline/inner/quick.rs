// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lines of plain ASCII text from word widths alone: no items, no parts, no plans.
//! Anything the quick path does not know returns `None`, and the caller runs the full path.

use rustc_hash::FxHashMap;
use wave_dom::Document;
use wave_text::bidi_segment::{BreakOpportunity, WhiteSpaceMode};
use wave_text::fonts::{FontId, FontRegistry};
use wave_text::shape::{ShapeContext, ShapeFeatures, ShapeRunOptions, ShapeRunParams, Shaper};
use wave_text::TextContext;

use super::spacing_trim::{punct_class, trimmed_mark, Punct, Trimmed};
use super::super::baseline::AlignGroup;
use super::*;
use crate::context::{mix_key, ExclusionSpace};

/// Text that has no DOM node, inside `node`: before its content, or after it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Piece {
    pub(crate) node: NodeId,
    pub(crate) after: bool,
    pub(crate) start: u32,
    pub(crate) end: u32,
    /// Where the computed style of the text is, noted with `note_style`.
    pub(crate) style: usize,
}

/// One atomic box of a paragraph, already laid out.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AtomicSpec {
    pub(crate) node: NodeId,
    pub(crate) size: PhysicalSize,
    pub(crate) margins: PhysicalEdges,
    pub(crate) baseline: f32,
}

/// Where the line breaker put an atomic box, in the border box of its block.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AtomicPos {
    pub(crate) node: NodeId,
    pub(crate) x: f32,
    pub(crate) y: f32,
}

/// The lines of one paragraph, from the top of its first line.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Lines {
    pub(crate) height: f32,
    pub(crate) count: u32,
    /// Tops and ascents of the first and the last line, apart so that sums keep their order.
    pub(crate) first: (f32, f32),
    pub(crate) last: (f32, f32),
    /// The lines stay the same in this range of widths.
    pub(crate) widths: [f32; 2],
    /// Overflow of the lines relative to the content box of their block.
    pub(crate) scroll: PhysicalRect,
    pub(crate) ink: PhysicalRect,
}

/// One atomic box of a paragraph, in the order its item comes in the line.
#[derive(Clone, Copy, Debug)]
pub(super) struct AtomicItem {
    pub(super) node: NodeId,
    pub(super) margin_left: f32,
    pub(super) baseline: f32,
}

/// One atomic event of the paragraph, kept out of the event list so events stay small.
#[derive(Clone, Copy)]
pub(super) struct AtomicEvent {
    pub(super) width: f32,
    pub(super) over: f32,
    pub(super) under: f32,
    pub(super) line_height: f32,
    pub(super) base: BaselineShift,
    pub(super) break_after: bool,
    pub(super) node: NodeId,
    pub(super) margin_left: f32,
    pub(super) baseline: f32,
}

/// Where the quick line breaker writes the atomic boxes it places.
pub(super) struct Boxes<'a> {
    pub(super) positions: &'a mut Vec<AtomicPos>,
    pub(super) origin: (f32, f32),
}

pub(super) struct AtomicOut<'a, 'b> {
    pub(super) items: &'a [AtomicItem],
    pub(super) positions: &'b mut Vec<AtomicPos>,
    pub(super) origin: (f32, f32),
}

/// The inline size, baseline extents and height of an atomic box in a left-to-right line.
pub(super) fn atomic_metrics(spec: &AtomicSpec) -> (f32, f32, f32, f32) {
    let m = spec.margins;
    let width = spec.size.width + m.left + m.right;
    let over = m.top + spec.baseline;
    let under = spec.size.height + m.bottom - spec.baseline;
    (width, over, under, m.top + spec.size.height + m.bottom)
}

pub(super) struct FloatBand<'a> {
    pub(super) space: &'a mut ExclusionSpace,
    pub(super) origin: f32,
    pub(super) block_origin: f32,
}

impl FloatBand<'_> {
    pub(super) fn band(&mut self, at: f32, step: f32, inline: f32) -> (f32, f32) {
        line_band(self.space, at, step, self.origin, inline)
    }

    pub(super) fn next_band(&mut self, at: f32, step: f32, inline: f32) -> f32 {
        let within = (self.origin, self.origin + inline);
        let (next, _, _) = self.space.find_band_for_box(at, FIT_SLACK, step, within);
        next
    }

    pub(super) fn retry(
        &mut self,
        at: f32,
        width: f32,
        band_width: f32,
        first_indent: f32,
        step: f32,
        inline: f32,
    ) -> Option<f32> {
        let within = (self.origin, self.origin + inline);
        first_item_retry(
            self.space,
            at,
            width,
            band_width,
            first_indent,
            step,
            within,
        )
    }
}
use crate::style_extract::{LineBreakStrictnessMode, WordBreak};
mod ascii;
mod quick_rtl;

const SLOT_BYTES: usize = 16;
const INITIAL_SLOTS: usize = 256;
/// 65,536 slots of 16 bytes is 1 MB, the most that the table may take.
const MAX_SLOTS: usize = 1 << 16;
const LOAD_NUM: usize = 3;
const LOAD_DEN: usize = 4;

/// Why a paragraph left the quick path. The order is the order of `REASON_NAMES`.
pub(super) const R_BLOCK_STYLE: u8 = 0;
pub(super) const R_INLINE_STYLE: u8 = 1;
pub(super) const R_ELEMENT: u8 = 2;
pub(super) const R_WORD_NONASCII: u8 = 3;
pub(super) const R_ATOMIC: u8 = 4;
pub(super) const R_BREAK: u8 = 5;
pub(super) const R_OVERFLOW: u8 = 6;
pub(super) const R_TAB: u8 = 7;
pub(super) const R_QUIRKS: u8 = 9;
pub(super) const REASON_COUNT: usize = 10;
pub(super) const REASON_NAMES: [&str; REASON_COUNT] = [
    "blockStyle",
    "inlineStyle",
    "element",
    "wordNonAscii",
    "atomic",
    "break",
    "overflowWrap",
    "tab",
    "keptSpace",
    "quirks",
];

/// One counter per check in `style_reason`, in its order.
pub(super) const STYLE_CHECKS: usize = 13;
pub(super) const STYLE_CHECK_NAMES: [&str; STYLE_CHECKS] = [
    "direction",
    "writingMode",
    "letterSpacing",
    "wordSpacing",
    "textTransform",
    "overflowWrap",
    "wordBreak",
    "whiteSpace",
    "lineBreak",
    "fontVariantCaps",
    "centralBaseline",
    "textIndent",
    "lineClamp",
];

/// Why the text around a line break in two pieces cannot be shaped apart.
pub(super) const SPAN_CAUSES: usize = 4;
pub(super) const SPAN_CAUSE_NAMES: [&str; SPAN_CAUSES] =
    ["adjacent", "zeroEdge", "otherEdge", "nonAscii"];

#[derive(Clone, Copy, Debug)]
struct Slot {
    /// Zero marks an empty slot, so a stored key is never zero.
    key: u64,
    width: f32,
    trailing: f32,
}

const EMPTY_SLOT: Slot = Slot {
    key: 0,
    width: 0.0,
    trailing: 0.0,
};

const _: () = assert!(std::mem::size_of::<Slot>() <= SLOT_BYTES);

const RARE_SLOT_BYTES: usize = 24;
const INITIAL_RARE_SLOTS: usize = 64;
const MAX_RARE_SLOTS: usize = 1 << 14;

#[derive(Clone, Copy, Debug)]
struct RareSlot {
    key: u64,
    first: f32,
    last: f32,
    widest: f32,
    trimmed: f32,
}

const EMPTY_RARE: RareSlot = RareSlot {
    key: 0,
    first: 0.0,
    last: 0.0,
    widest: 0.0,
    trimmed: 0.0,
};

const _: () = assert!(std::mem::size_of::<RareSlot>() <= RARE_SLOT_BYTES);

/// Cluster extents and internal spacing trim of the rare segments that need them.
#[derive(Debug, Default)]
struct RareWidths {
    slots: Vec<RareSlot>,
    len: usize,
}

impl RareWidths {
    fn lookup(&self, key: u64) -> Option<RareSlot> {
        let mask = self.slots.len().checked_sub(1)?;
        let mut bucket = WordWidths::home(key, mask);
        loop {
            let slot = *self.slots.get(bucket)?;
            if slot.key == key {
                return Some(slot);
            }
            if slot.key == 0 {
                return None;
            }
            bucket = (bucket + 1) & mask;
        }
    }

    fn insert(&mut self, slot: RareSlot) {
        if self.slots.is_empty() {
            self.slots = vec![EMPTY_RARE; INITIAL_RARE_SLOTS];
        } else if (self.len + 1) * LOAD_DEN >= self.slots.len() * LOAD_NUM {
            if self.slots.len() >= MAX_RARE_SLOTS {
                let Some(mask) = self.slots.len().checked_sub(1) else {
                    return;
                };
                let bucket = WordWidths::home(slot.key, mask);
                if let Some(entry) = self.slots.get_mut(bucket) {
                    *entry = slot;
                }
                return;
            }
            self.grow();
        }
        let Some(mask) = self.slots.len().checked_sub(1) else {
            return;
        };
        let mut bucket = WordWidths::home(slot.key, mask);
        loop {
            let Some(entry) = self.slots.get_mut(bucket) else {
                return;
            };
            if entry.key == 0 {
                *entry = slot;
                self.len += 1;
                return;
            }
            if entry.key == slot.key {
                *entry = slot;
                return;
            }
            bucket = (bucket + 1) & mask;
        }
    }

    #[cold]
    #[inline(never)]
    fn grow(&mut self) {
        let next = (self.slots.len() * 2).clamp(INITIAL_RARE_SLOTS, MAX_RARE_SLOTS);
        let old = std::mem::replace(&mut self.slots, vec![EMPTY_RARE; next]);
        self.len = 0;
        let Some(mask) = self.slots.len().checked_sub(1) else {
            return;
        };
        for slot in old {
            if slot.key == 0 {
                continue;
            }
            let mut bucket = WordWidths::home(slot.key, mask);
            loop {
                let Some(entry) = self.slots.get_mut(bucket) else {
                    break;
                };
                if entry.key == 0 {
                    *entry = slot;
                    break;
                }
                bucket = (bucket + 1) & mask;
            }
            self.len += 1;
        }
    }

    fn bytes(&self) -> usize {
        self.slots.len() * RARE_SLOT_BYTES
    }
}

/// Open-addressed table of segment widths. The first word takes 256 slots, and it doubles up to
/// 1 MB. A key holds the font generation, so the table stays valid from one layout to the next.
/// When it is at its largest and three quarters full it keeps what it holds and new words
/// are shaped without being stored, so a page with many distinct words stays correct.
#[derive(Debug, Default)]
pub(crate) struct WordWidths {
    slots: Vec<Slot>,
    len: usize,
    rare: RareWidths,
    /// ASCII advance tables, invalidated by the font generation.
    ascii: ascii::AsciiLuts,
    /// Segmented items of paragraphs already seen, keyed by everything that shapes them.
    para_items: ParaItems,
    para_variants: ParaVariants,
    para_variant_map: FxHashMap<ParaVariant, u16>,
    para_align: Vec<AlignGroup>,
    para_rare: Vec<RareItem>,
    para_atomics: Vec<AtomicItem>,
    para_map: FxHashMap<u64, ParaRange>,
    /// Paragraph items by the identity of inputs that do not depend on the width.
    para_id: FxHashMap<u64, PackedRange>,
    /// Full ranges and broken lines for paragraphs that need them.
    para_extra: Vec<ParaExtra>,
    pub(super) evicted: u32,
}

/// Approximate bytes of a map, with its buckets and control bytes.
fn hash_bytes<K, V>(map: &FxHashMap<K, V>) -> usize {
    let cap = map.capacity();
    (cap + cap / 8 + 1) * (std::mem::size_of::<(K, V)>() + 1)
}

/// The index of a paragraph variant, adding it when it is new.
#[cold]
#[inline(never)]
fn para_variant_id(
    variants: &mut ParaVariants,
    map: &mut FxHashMap<ParaVariant, u16>,
    wanted: ParaVariant,
) -> Option<u16> {
    if let Some(&at) = map.get(&wanted) {
        return Some(at);
    }
    let at = variants.len;
    if at >= PARA_VARIANT_SLOTS {
        return None;
    }
    let slots = variants
        .slots
        .get_or_insert_with(|| Box::new([EMPTY_VARIANT; PARA_VARIANT_SLOTS]));
    slots[at] = wanted;
    variants.len = at + 1;
    map.insert(wanted, at as u16);
    Some(at as u16)
}

/// The shared variant of one item: baseline, extents and trailing space.
#[inline]
fn item_variant(item: &QItem) -> ParaVariant {
    let (shift, group) = item.base.bits();
    ParaVariant {
        shift,
        group,
        over: item.over.to_bits(),
        under: item.under.to_bits(),
        line_height: item.line_height.to_bits(),
        trail: item.trailing.to_bits(),
    }
}

/// One packed paragraph item with its shared variant index.
#[inline]
fn packed_item(item: &QItem, variant: u16) -> ParaItem {
    let meta = kind_code(item.kind)
        | (u8::from(item.visible) << 3)
        | (u8::from(item.break_after) << 4)
        | (u8::from(item.kept_space != 0.0) << 5);
    ParaItem {
        width: item.width,
        packed: u16::from(meta) | (variant << ITEM_META_BITS),
    }
}

impl WordWidths {
    #[inline]
    fn home(key: u64, mask: usize) -> usize {
        ((key ^ (key >> 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15) as usize) & mask
    }

    #[inline]
    fn lookup(&self, key: u64) -> Option<(f32, f32)> {
        let pairs = self.slots.as_chunks::<2>().0;
        let mask = pairs.len().checked_sub(1)?;
        let mut bucket = Self::home(key, mask);
        loop {
            let pair = pairs.get(bucket)?;
            let (low, high) = (&pair[0], &pair[1]);
            let low_diff = low.key ^ key;
            let high_diff = high.key ^ key;
            // The minimum diff is zero when either slot matches, so one branch checks both.
            if low_diff.min(high_diff) == 0 {
                let (width, trailing) = if low_diff == 0 {
                    (low.width, low.trailing)
                } else {
                    (high.width, high.trailing)
                };
                return Some((width, trailing));
            }
            if low.key == 0 || high.key == 0 {
                return None;
            }
            bucket = (bucket + 1) & mask;
        }
    }

    fn insert(&mut self, slot: Slot) {
        let key = slot.key;
        if (self.len + 1) * LOAD_DEN >= self.slots.len() * LOAD_NUM {
            if self.slots.len() >= MAX_SLOTS {
                // At the cap a new word takes the older of the two slots of its home bucket.
                let pairs = self.slots.as_chunks_mut::<2>().0;
                let Some(mask) = pairs.len().checked_sub(1) else {
                    return;
                };
                let Some(pair) = pairs.get_mut(Self::home(key, mask)) else {
                    return;
                };
                if pair[0].key == key {
                    pair[0] = slot;
                } else if pair[1].key == key {
                    pair[1] = slot;
                } else {
                    self.evicted += 1;
                    pair[1] = pair[0];
                    pair[0] = slot;
                }
                return;
            }
            self.grow();
        }
        let pairs = self.slots.as_chunks_mut::<2>().0;
        let Some(mask) = pairs.len().checked_sub(1) else {
            return;
        };
        let mut bucket = Self::home(key, mask);
        loop {
            let Some(pair) = pairs.get_mut(bucket) else {
                return;
            };
            if pair[0].key == 0 {
                pair[0] = slot;
                self.len += 1;
                return;
            }
            if pair[0].key == key {
                pair[0] = slot;
                return;
            }
            if pair[1].key == 0 {
                pair[1] = slot;
                self.len += 1;
                return;
            }
            if pair[1].key == key {
                pair[1] = slot;
                return;
            }
            bucket = (bucket + 1) & mask;
        }
    }

    #[cold]
    #[inline(never)]
    fn grow(&mut self) {
        let next = (self.slots.len() * 2).clamp(INITIAL_SLOTS, MAX_SLOTS);
        let old = std::mem::replace(&mut self.slots, vec![EMPTY_SLOT; next]);
        self.len = 0;
        let pairs = self.slots.as_chunks_mut::<2>().0;
        let Some(mask) = pairs.len().checked_sub(1) else {
            return;
        };
        for slot in old {
            if slot.key == 0 {
                continue;
            }
            let mut bucket = Self::home(slot.key, mask);
            loop {
                let Some(pair) = pairs.get_mut(bucket) else {
                    break;
                };
                if pair[0].key == 0 {
                    pair[0] = slot;
                    break;
                }
                if pair[1].key == 0 {
                    pair[1] = slot;
                    break;
                }
                bucket = (bucket + 1) & mask;
            }
            self.len += 1;
        }
    }

    fn bytes(&self) -> usize {
        self.slots.len() * SLOT_BYTES + self.rare.bytes()
    }

    fn para_bytes(&self) -> usize {
        self.para_items.bytes()
            + self.para_variants.bytes()
            + self.para_align.len() * std::mem::size_of::<AlignGroup>()
            + self.para_rare.len() * std::mem::size_of::<RareItem>()
            + self.para_atomics.len() * std::mem::size_of::<AtomicItem>()
            + self.para_extra.len() * std::mem::size_of::<ParaExtra>()
            + hash_bytes(&self.para_map)
            + hash_bytes(&self.para_id)
    }

    /// The segmented items of the paragraph with this key, when they were kept.
    fn para_get(&self, key: u64) -> Option<ParaRange> {
        self.para_map.get(&key).copied()
    }

    /// The full span range of a packed paragraph entry.
    fn para_range(&self, packed: PackedRange) -> Option<ParaRange> {
        match packed.extra() {
            Some(index) => self
                .para_extra
                .get(index)
                .map(|extra| extra.range.with_flags(packed.flags())),
            None => Some(ParaRange::plain(packed.items(), packed.flags())),
        }
    }

    /// The lines of the last width a packed paragraph entry was broken at.
    fn para_lines(&self, packed: PackedRange) -> Option<(u32, Lines)> {
        let index = packed.extra()?;
        self.para_extra.get(index)?.lines.as_deref().copied()
    }

    /// Keep the lines of a paragraph, moving a plain entry to the extra table when needed.
    fn para_set_lines(&mut self, ident: u64, keep: bool, bits: u32, lines: Lines) {
        let Some(packed) = self.para_id.get(&ident).copied() else {
            return;
        };
        if let Some(index) = packed.extra() {
            let Some(extra) = self.para_extra.get_mut(index) else {
                return;
            };
            if keep || extra.lines.is_some() {
                extra.lines = Some(Box::new((bits, lines)));
            }
            return;
        }
        if !keep {
            return;
        }
        let Some(packed) = packed.with_extra(self.para_extra.len()) else {
            return;
        };
        self.para_extra.push(ParaExtra {
            range: ParaRange::plain(packed.items(), packed.flags()),
            lines: Some(Box::new((bits, lines))),
        });
        self.para_id.insert(ident, packed);
    }

    /// Undo a paragraph that was cut off after it started writing items.
    fn para_rollback(&mut self, items: usize, variants: usize) {
        self.para_items.truncate(items);
        self.para_variants
            .truncate(variants, &mut self.para_variant_map);
        self.para_align.shrink_to_fit();
        self.para_rare.shrink_to_fit();
        self.para_atomics.shrink_to_fit();
    }

    /// Drop all cached paragraphs when they outgrow the limit.
    fn para_cut(&mut self, items: usize, variants: usize) {
        self.para_rollback(items, variants);
        self.para_extra = Vec::new();
    }

    /// Keep the segmented items of a paragraph while the budget holds.
    fn para_put(
        &mut self,
        key: Option<u64>,
        items: &[QItem],
        rare: &[RareItem],
        atomics: &[AtomicItem],
        groups: &[AlignGroup],
    ) -> Option<PackedRange> {
        if let Some(key) = key {
            if let Some(range) = self.para_map.get(&key) {
                return Some(PackedRange::plain(range.items()));
            }
        }
        let empty = items.is_empty() && groups.is_empty() && rare.is_empty() && atomics.is_empty();
        let bytes_before = self.para_bytes();
        if !empty && bytes_before >= MAX_PARA_BYTES {
            return None;
        }
        let mark = (
            self.para_items.len(),
            self.para_variants.len,
            self.para_align.len(),
            self.para_rare.len(),
            self.para_atomics.len(),
        );
        let chunks_before = self.para_items.chunks.len();
        let needed = (mark.0 + items.len()).div_ceil(PARA_CHUNK);
        grow_para_chunks(&mut self.para_items, needed);
        let mut written = 0usize;
        let mut last: Option<(ParaVariant, u16)> = None;
        let mut full = false;
        while written < items.len() && !full {
            let index = mark.0 + written;
            let at = index % PARA_CHUNK;
            let take = (PARA_CHUNK - at).min(items.len() - written);
            let (Some(chunk), Some(src)) = (
                self.para_items.chunks.get_mut(index / PARA_CHUNK),
                items.get(written..written + take),
            ) else {
                full = true;
                break;
            };
            let Some(slots) = chunk.get_mut(at..at + take) else {
                full = true;
                break;
            };
            for (slot, item) in slots.iter_mut().zip(src) {
                let wanted = item_variant(item);
                let variant = match last {
                    Some((prev, id)) if prev == wanted => id,
                    _ => match para_variant_id(
                        &mut self.para_variants,
                        &mut self.para_variant_map,
                        wanted,
                    ) {
                        Some(id) => {
                            last = Some((wanted, id));
                            id
                        }
                        None => {
                            full = true;
                            break;
                        }
                    },
                };
                *slot = packed_item(item, variant);
            }
            written += take;
        }
        if full {
            self.para_rollback(mark.0, mark.1);
            return None;
        }
        self.para_items.len = mark.0 + items.len();
        let grew = (self.para_items.chunks.len() - chunks_before)
            * PARA_CHUNK
            * std::mem::size_of::<ParaItem>()
            + (self.para_variants.len - mark.1) * std::mem::size_of::<ParaVariant>();
        if bytes_before + grew > MAX_PARA_BYTES {
            self.para_rollback(mark.0, mark.1);
            return None;
        }
        let spans = (
            ParaSpan::new(mark.0, items.len()),
            ParaSpan::new(mark.2, groups.len()),
            ParaSpan::new(mark.3, rare.len()),
            ParaSpan::new(mark.4, atomics.len()),
        );
        let (Some(items_span), Some(align), Some(rare_span), Some(atomics_span)) = spans else {
            self.para_rollback(mark.0, mark.1);
            return None;
        };
        let Some(range) = ParaRange::pack(items_span, align, rare_span, atomics_span) else {
            self.para_rollback(mark.0, mark.1);
            return None;
        };
        let extra_index = match key {
            None if !groups.is_empty() || !rare.is_empty() || !atomics.is_empty() => {
                Some(self.para_extra.len())
            }
            _ => None,
        };
        let packed = match extra_index {
            Some(index) => match PackedRange::plain(range.items()).with_extra(index) {
                Some(packed) => packed,
                None => {
                    self.para_rollback(mark.0, mark.1);
                    return None;
                }
            },
            None => PackedRange::plain(range.items()),
        };
        self.para_align.extend_from_slice(groups);
        self.para_rare.extend_from_slice(rare);
        self.para_atomics.extend_from_slice(atomics);
        if let Some(key) = key {
            self.para_map.insert(key, range);
            return Some(PackedRange::plain(range.items()));
        }
        if extra_index.is_some() {
            self.para_extra.push(ParaExtra { range, lines: None });
        }
        Some(packed)
    }
}

#[derive(Clone, Copy)]
struct FontPick {
    /// -2 is not resolved yet, -1 is no font, otherwise the font index.
    font: i32,
    weight: f32,
}

const UNRESOLVED: FontPick = FontPick {
    font: -2,
    weight: 0.0,
};

/// What the quick path needs of one style, worked out once per computed style.
pub(super) struct QuickStyle {
    ok: bool,
    pub(super) font_key: u64,
    /// Hash of every field that decides the width of a segment, as `shapes_alike` checks them.
    pub(super) shape_key: u64,
    /// Hash of the style fields that `segment_events` reads, for the paragraph item cache.
    key: u64,
    /// Hash of every field of the style that affects layout, for the width-change cache.
    style_hash: u64,
    /// Rounded font metrics of the font that the style resolves with no text.
    ascent: f32,
    descent: f32,
    x_height: f32,
    font_size: f32,
    /// Leading-inclusive extents of that font: the strut, and the box of an inline edge.
    pub(super) extents: BoxExtents,
    font_weight: f32,
    kerning: bool,
    ligatures: bool,
    white_space: WhiteSpaceMode,
    transform: bool,
    anywhere: bool,
    spacing_trim: bool,
    features: ShapeFeatures,
    /// Index into `picks` for each ASCII first byte, or `u8::MAX` when it was not resolved.
    pick_index: [u8; 128],
    /// Font choices by the first byte of a piece, added as they are resolved.
    picks: Vec<FontPick>,
    /// Font choices by the first character of a piece that is not ASCII.
    wide_picks: Vec<(u32, FontPick)>,
    /// Part metrics by font key (0 for none, index + 1 otherwise).
    pub(super) metrics: Vec<(u32, f32, f32, f32)>,
    /// FNV prefix of the last measured segment; stale when the font generation, face or
    /// weight changes, which the three checks below catch.
    key_cached: bool,
    key_gen: u32,
    key_font: u32,
    key_weight: u32,
    key_prefix: u64,
    /// Extents of the font of the cached prefix, so a hot call scans no metrics.
    key_over: f32,
    key_under: f32,
    key_line_height: f32,
}

impl QuickStyle {
    /// The cached font choice for an ASCII first byte, when it was resolved.
    #[inline]
    fn pick(&self, code: usize) -> Option<FontPick> {
        let at = *self.pick_index.get(code)?;
        if at == u8::MAX {
            return None;
        }
        self.picks.get(at as usize).copied()
    }

    #[inline]
    fn set_pick(&mut self, code: usize, pick: FontPick) {
        let Some(&at) = self.pick_index.get(code) else {
            return;
        };
        if at == u8::MAX {
            let next = self.picks.len();
            if next < 128 {
                if let Some(slot) = self.pick_index.get_mut(code) {
                    *slot = next as u8;
                }
                self.picks.push(pick);
            }
            return;
        }
        if let Some(slot) = self.picks.get_mut(at as usize) {
            *slot = pick;
        }
    }
}

/// Styles in fixed chunks, so adding one never moves or copies the others.
const STYLE_CHUNK: usize = 16;

#[derive(Default)]
pub(super) struct StyleList {
    chunks: Vec<Vec<QuickStyle>>,
    len: usize,
}

impl StyleList {
    fn len(&self) -> usize {
        self.len
    }

    fn push(&mut self, style: QuickStyle) {
        if self.len % STYLE_CHUNK == 0 {
            self.chunks.push(Vec::with_capacity(STYLE_CHUNK));
        }
        if let Some(chunk) = self.chunks.last_mut() {
            chunk.push(style);
            self.len += 1;
        }
    }

    fn get(&self, index: usize) -> Option<&QuickStyle> {
        self.chunks
            .get(index / STYLE_CHUNK)?
            .get(index % STYLE_CHUNK)
    }

    fn get_mut(&mut self, index: usize) -> Option<&mut QuickStyle> {
        self.chunks
            .get_mut(index / STYLE_CHUNK)?
            .get_mut(index % STYLE_CHUNK)
    }
}

impl std::ops::Index<usize> for StyleList {
    type Output = QuickStyle;

    fn index(&self, index: usize) -> &QuickStyle {
        &self.chunks[index / STYLE_CHUNK][index % STYLE_CHUNK]
    }
}

impl std::ops::IndexMut<usize> for StyleList {
    fn index_mut(&mut self, index: usize) -> &mut QuickStyle {
        &mut self.chunks[index / STYLE_CHUNK][index % STYLE_CHUNK]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Text,
    EdgeStart,
    EdgeEnd,
    /// A kept newline: no width, and it ends the line also when wrapping is off.
    Break,
    /// An atomic inline box, one item with its own margins and baseline.
    Atomic,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct QItem {
    pub(super) kind: Kind,
    pub(super) width: f32,
    pub(super) trailing: f32,
    pub(super) kept_space: f32,
    pub(super) visible: bool,
    pub(super) break_after: bool,
    pub(super) flags: u8,
    pub(super) base: BaselineShift,
    pub(super) over: f32,
    pub(super) under: f32,
    pub(super) line_height: f32,
}

const Q_OPAQUE: u8 = 1;
const _: () = assert!(std::mem::size_of::<QItem>() <= 41);

#[derive(Clone, Copy)]
struct RareFacts {
    cluster_first: f32,
    cluster_last: f32,
    cluster_widest: f32,
    punct_first: u8,
    punct_last: u8,
    trim_cap: f32,
    trimmed: f32,
}

impl Default for RareFacts {
    fn default() -> Self {
        Self {
            cluster_first: 0.0,
            cluster_last: 0.0,
            cluster_widest: -1.0,
            punct_first: 0,
            punct_last: 0,
            trim_cap: 0.0,
            trimmed: 0.0,
        }
    }
}

impl RareFacts {
    /// Clear only the fields that `push_text_item` tests; the rest are set with them.
    fn clear(&mut self) {
        self.cluster_widest = -1.0;
        self.punct_first = 0;
        self.punct_last = 0;
        self.trimmed = 0.0;
    }

    /// Whether this item records cluster or punctuation facts.
    fn has_item(&self) -> bool {
        self.cluster_widest >= 0.0
            || self.punct_first != 0
            || self.punct_last != 0
            || self.trimmed != 0.0
    }
}

/// Facts that only rare items need: anywhere clusters and CJK punctuation trim.
#[derive(Clone, Copy, Debug)]
pub(super) struct RareItem {
    pub(super) index: u32,
    pub(super) cluster_first: f32,
    pub(super) cluster_last: f32,
    /// Negative when the item has no anywhere clusters.
    pub(super) cluster_widest: f32,
    pub(super) punct_first: u8,
    pub(super) punct_last: u8,
    pub(super) trim_cap: f32,
    pub(super) trimmed: f32,
}

#[derive(Clone, Copy)]
enum Frame {
    Enter(NodeId, StyleId, u32, BaselineShift),
    /// The closing bidi controls of an inline element that wraps its content, by code.
    Exit(StyleId, u32, bool, u8, Option<NodeId>),
    /// A generated text piece, by index in the caller's list, with its parent's base and style.
    Piece(u32, BaselineShift, u32),
}

/// A code for the closing bidi controls of `inline_bidi_wrap`, which are one of four strings.
fn close_code(close: &'static str) -> u8 {
    match close {
        "" => 0,
        "\u{2069}" => 1,
        "\u{202C}" => 2,
        _ => 3,
    }
}

fn close_text(code: u8) -> &'static str {
    match code {
        0 => "",
        1 => "\u{2069}",
        2 => "\u{202C}",
        _ => "\u{202C}\u{2069}",
    }
}

/// What the paragraph holds, in document order, before shaping.
#[derive(Clone, Copy)]
pub(super) enum Event {
    Text {
        start: u32,
        len: u32,
        style_id: StyleId,
        qs: u32,
        base: BaselineShift,
        lang: u8,
    },
    EdgeStart {
        width: f32,
        opaque: bool,
        base: BaselineShift,
        over: f32,
        under: f32,
        node: Option<NodeId>,
        ascent: f32,
        descent: f32,
    },
    EdgeEnd {
        width: f32,
        opaque: bool,
        node: Option<NodeId>,
    },
    /// A <br>: it ends the line also when wrapping is off.
    Break,
    Atomic(u32),
}

/// Bytes of cached paragraph tables that a width change keeps for reuse.
const MAX_PARA_BYTES: usize = 4 << 20;
/// Paragraphs whose broken lines stay cached.
const MAX_LINE_ENTRIES: usize = 8192;

/// Items of one paragraph in a fixed chunk, so the store never doubles and copies nothing.
/// 32 items of 6 bytes stay in the small-allocation fast path instead of the large-bin tree.
const PARA_CHUNK: usize = 32;

/// Bits of the per-item meta byte that sits beside the shared variant index.
const ITEM_META_BITS: u32 = 6;
const ITEM_META_MASK: u16 = (1 << ITEM_META_BITS) - 1;

/// One item of a cached paragraph, with its shared variant by index.
#[repr(C, packed)]
#[derive(Clone, Copy)]
struct ParaItem {
    width: f32,
    packed: u16,
}

const _: () = assert!(std::mem::size_of::<ParaItem>() == 6);
const _: () = assert!(PARA_VARIANT_SLOTS <= 1 << (16 - ITEM_META_BITS));

impl ParaItem {
    #[inline]
    fn meta(self) -> u8 {
        (self.packed & ITEM_META_MASK) as u8
    }

    #[inline]
    fn variant(self) -> u16 {
        self.packed >> ITEM_META_BITS
    }
}

impl std::fmt::Debug for ParaItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (width, packed) = (self.width, self.packed);
        let meta = (packed & ITEM_META_MASK) as u8;
        let variant = packed >> ITEM_META_BITS;
        f.debug_struct("ParaItem")
            .field("width", &width)
            .field("variant", &variant)
            .field("meta", &meta)
            .finish()
    }
}

/// Zeroed item that a fresh chunk starts with before the item loop writes every slot.
const EMPTY_ITEM: ParaItem = ParaItem {
    width: 0.0,
    packed: 0,
};

/// Paragraph items in chunks that never move, indexed by the item's place in the table.
#[derive(Debug, Default)]
struct ParaItems {
    chunks: Vec<Box<[ParaItem; PARA_CHUNK]>>,
    len: usize,
}

impl ParaItems {
    fn len(&self) -> usize {
        self.len
    }

    fn bytes(&self) -> usize {
        self.chunks.len() * PARA_CHUNK * std::mem::size_of::<ParaItem>()
    }

    fn truncate(&mut self, len: usize) {
        if len <= self.len {
            self.chunks.truncate(len.div_ceil(PARA_CHUNK));
            self.len = len;
        }
    }

    /// Whether the items at and after at, len of them, were pushed and not cut off again.
    fn fits(&self, at: usize, len: usize) -> bool {
        at.checked_add(len).is_some_and(|end| end <= self.len)
    }

    /// The chunk that holds at, the offset in it, and how many of len items it holds.
    fn run(&self, at: usize, len: usize) -> Option<(&[ParaItem], usize, usize)> {
        let chunk: &[ParaItem; PARA_CHUNK] = self.chunks.get(at / PARA_CHUNK)?;
        let from = at % PARA_CHUNK;
        Some((&chunk[..], from, (PARA_CHUNK - from).min(len)))
    }
}

/// Add the item chunks a paragraph store needs before its item loop writes them.
#[inline(never)]
fn grow_para_chunks(items: &mut ParaItems, needed: usize) {
    while items.chunks.len() < needed {
        items.chunks.push(Box::new([EMPTY_ITEM; PARA_CHUNK]));
    }
}

/// Baseline and extents shared by items of one paragraph, stored once.
/// The two fields the plain breaker reads sit together at the head, so one word load reads both.
#[repr(C, align(8))]
#[derive(Clone, Copy, Debug, Hash)]
struct ParaVariant {
    trail: u32,
    line_height: u32,
    shift: u32,
    group: u32,
    over: u32,
    under: u32,
}

impl PartialEq for ParaVariant {
    fn eq(&self, other: &Self) -> bool {
        (self.shift ^ other.shift)
            | (self.group ^ other.group)
            | (self.over ^ other.over)
            | (self.under ^ other.under)
            | (self.line_height ^ other.line_height)
            | (self.trail ^ other.trail)
            == 0
    }
}

impl Eq for ParaVariant {}

/// Variant slots of the paragraph cache, a power of two so an item index masks to a slot.
const PARA_VARIANT_SLOTS: usize = 512;
const PARA_VARIANT_MASK: usize = PARA_VARIANT_SLOTS - 1;
const EMPTY_VARIANT: ParaVariant = ParaVariant {
    shift: 0,
    group: 0,
    over: 0,
    under: 0,
    line_height: 0,
    trail: 0,
};

/// Shared paragraph variants in a fixed table that items index with a mask.
#[derive(Debug, Default)]
struct ParaVariants {
    slots: Option<Box<[ParaVariant; PARA_VARIANT_SLOTS]>>,
    len: usize,
}

impl ParaVariants {
    fn bytes(&self) -> usize {
        self.len * std::mem::size_of::<ParaVariant>()
    }

    fn slots(&self) -> Option<&[ParaVariant; PARA_VARIANT_SLOTS]> {
        self.slots.as_deref()
    }

    /// The fixed slot table has no spare capacity to release.
    fn shrink_to_fit(&mut self) {}

    fn truncate(&mut self, len: usize, map: &mut FxHashMap<ParaVariant, u16>) {
        if len >= self.len {
            return;
        }
        if let Some(slots) = self.slots.as_deref() {
            for variant in &slots[len..self.len] {
                map.remove(variant);
            }
        }
        self.len = len;
    }
}

/// A start and length in a paragraph table.
#[derive(Clone, Copy, Debug)]
struct ParaSpan {
    start: u32,
    len: u32,
}

impl ParaSpan {
    const BITS: u32 = 19;
    const MASK: u32 = (1 << Self::BITS) - 1;

    fn new(start: usize, len: usize) -> Option<Self> {
        let start = u32::try_from(start).ok()?;
        let len = u32::try_from(len).ok()?;
        (start <= Self::MASK && len <= Self::MASK).then_some(Self { start, len })
    }

    fn start(self) -> usize {
        self.start as usize
    }

    fn len(self) -> usize {
        self.len as usize
    }
}

/// Where the segmented output of one paragraph sits in the word table's item buffers.
/// The eight span bounds take 19 bits each, and the paragraph flags take the last byte.
#[derive(Clone, Copy, Debug)]
struct ParaRange {
    bits: [u32; 5],
}

impl ParaRange {
    const FLAGS_WORD: usize = 4;
    const FLAGS_SHIFT: u32 = 24;
    const FLAGS_MASK: u32 = 0xFF << Self::FLAGS_SHIFT;

    /// A range with only the item span and paragraph flags set.
    fn plain(items: ParaSpan, flags: u8) -> Self {
        let bits = [
            items.start | (items.len << ParaSpan::BITS),
            items.len >> (32 - ParaSpan::BITS),
            0,
            0,
            0,
        ];
        Self { bits }.with_flags(flags)
    }

    fn pack(items: ParaSpan, align: ParaSpan, rare: ParaSpan, atomics: ParaSpan) -> Option<Self> {
        let values = [
            items.start,
            items.len,
            align.start,
            align.len,
            rare.start,
            rare.len,
            atomics.start,
            atomics.len,
        ];
        let mut bits = [0u32; 5];
        for (index, value) in values.into_iter().enumerate() {
            if value > ParaSpan::MASK {
                return None;
            }
            let at = index as u32 * ParaSpan::BITS;
            let word = (at / 32) as usize;
            let shift = at % 32;
            let slot = bits.get_mut(word)?;
            *slot |= value << shift;
            if shift + ParaSpan::BITS > 32 {
                if let Some(next) = bits.get_mut(word + 1) {
                    *next |= value >> (32 - shift);
                }
            }
        }
        Some(Self { bits })
    }

    #[inline]
    fn value(self, index: u32) -> u32 {
        let at = index * ParaSpan::BITS;
        let word = (at / 32) as usize;
        let shift = at % 32;
        let mut value = self.bits.get(word).copied().unwrap_or(0) >> shift;
        if shift + ParaSpan::BITS > 32 {
            value |= self.bits.get(word + 1).copied().unwrap_or(0) << (32 - shift);
        }
        value & ParaSpan::MASK
    }

    #[inline]
    fn span(self, index: u32) -> ParaSpan {
        ParaSpan {
            start: self.value(index * 2),
            len: self.value(index * 2 + 1),
        }
    }

    fn items(self) -> ParaSpan {
        self.span(0)
    }

    fn align(self) -> ParaSpan {
        self.span(1)
    }

    fn rare(self) -> ParaSpan {
        self.span(2)
    }

    fn atomics(self) -> ParaSpan {
        self.span(3)
    }

    fn with_flags(self, flags: u8) -> Self {
        let mut out = self;
        let masked = out.bits[Self::FLAGS_WORD] & !Self::FLAGS_MASK;
        out.bits[Self::FLAGS_WORD] = masked | (u32::from(flags) << Self::FLAGS_SHIFT);
        out
    }
}

/// Bits of the paragraph flags kept beside the items of a cached paragraph.
const PARA_RARE: u8 = 1;
const PARA_PUNCT: u8 = 2;
const PARA_CJK: u8 = 4;
const PARA_RTL: u8 = 8;
/// Plain paragraph: no break or atomic item and no item grows the line extents.
const PARA_PLAIN: u8 = 16;

/// A compact paragraph range: item span and flags in one word, with an optional extra index.
#[derive(Clone, Copy, Debug)]
struct PackedRange(u64);

impl PackedRange {
    const FLAGS_SHIFT: u32 = ParaSpan::BITS * 2;
    const FLAGS_MASK: u64 = 0x1F << Self::FLAGS_SHIFT;
    const EXTRA_BIT: u32 = Self::FLAGS_SHIFT + 5;
    const EXTRA_SHIFT: u32 = Self::EXTRA_BIT + 1;
    const EXTRA_BITS: u32 = 20;
    const MAX_EXTRA: usize = 1 << Self::EXTRA_BITS;

    fn plain(items: ParaSpan) -> Self {
        Self(u64::from(items.start) | (u64::from(items.len) << ParaSpan::BITS))
    }

    fn items(self) -> ParaSpan {
        let mask = u64::from(ParaSpan::MASK);
        ParaSpan {
            start: (self.0 & mask) as u32,
            len: ((self.0 >> ParaSpan::BITS) & mask) as u32,
        }
    }

    fn flags(self) -> u8 {
        ((self.0 >> Self::FLAGS_SHIFT) & 0x1F) as u8
    }

    fn with_flags(self, flags: u8) -> Self {
        Self((self.0 & !Self::FLAGS_MASK) | (u64::from(flags & 0x1F) << Self::FLAGS_SHIFT))
    }

    fn extra(self) -> Option<usize> {
        if (self.0 >> Self::EXTRA_BIT) & 1 == 0 {
            return None;
        }
        Some((self.0 >> Self::EXTRA_SHIFT) as usize)
    }

    fn with_extra(self, index: usize) -> Option<Self> {
        if index >= Self::MAX_EXTRA {
            return None;
        }
        let clear =
            !((1u64 << Self::EXTRA_BIT) | (((1u64 << Self::EXTRA_BITS) - 1) << Self::EXTRA_SHIFT));
        Some(Self(
            (self.0 & clear) | (1u64 << Self::EXTRA_BIT) | ((index as u64) << Self::EXTRA_SHIFT),
        ))
    }
}

/// Full span ranges and broken lines for paragraphs that are not plain.
#[derive(Debug)]
struct ParaExtra {
    range: ParaRange,
    /// The lines of the last width they were broken at, with that width's bits.
    lines: Option<Box<(u32, Lines)>>,
}

const _: () = assert!(std::mem::size_of::<(u64, PackedRange)>() == 16);

fn kind_code(kind: Kind) -> u8 {
    match kind {
        Kind::Text => 0,
        Kind::EdgeStart => 1,
        Kind::EdgeEnd => 2,
        Kind::Break => 3,
        Kind::Atomic => 4,
    }
}

fn kind_from_code(code: u8) -> Kind {
    match code {
        0 => Kind::Text,
        1 => Kind::EdgeStart,
        2 => Kind::EdgeEnd,
        3 => Kind::Break,
        _ => Kind::Atomic,
    }
}

/// Items that the line breaker reads: working items or a cached paragraph's chunk store.
trait QItemSource {
    type Chunk<'a>
    where
        Self: 'a;
    type Item<'a>: ItemView
    where
        Self: 'a;
    fn item_count(&self) -> usize;
    fn item_at(&self, at: usize) -> QItem;
    /// The kind at `at`, without loading the rest of the item.
    fn kind_at(&self, at: usize) -> Kind {
        self.item_at(at).kind
    }
    /// The chunk of items that starts at `at`, and how many of `len` items it holds.
    fn chunk(&self, at: usize, len: usize) -> (Self::Chunk<'_>, usize);
    /// The item at `at` of a chunk, as a view that loads its fields on use.
    fn item_in<'a>(&'a self, chunk: &Self::Chunk<'a>, at: usize) -> Self::Item<'a>;
    /// The items of a chunk in order, without indexing it again.
    type Iter<'a>: Iterator<Item = Self::Item<'a>>
    where
        Self: 'a;
    fn chunk_iter<'a>(&'a self, chunk: &Self::Chunk<'a>) -> Self::Iter<'a>;
}

/// The fields that the line breaker reads from one item, loaded where they are used.
trait ItemView {
    fn kind(&self) -> Kind;
    fn width(&self) -> f32;
    fn trailing(&self) -> f32;
    fn kept_space(&self) -> f32;
    fn visible(&self) -> bool;
    fn break_after(&self) -> bool;
    fn line_height(&self) -> f32;
    fn extents(&self) -> (BaselineShift, f32, f32);
}

impl ItemView for &QItem {
    fn kind(&self) -> Kind {
        self.kind
    }
    fn width(&self) -> f32 {
        self.width
    }
    fn trailing(&self) -> f32 {
        self.trailing
    }
    fn kept_space(&self) -> f32 {
        self.kept_space
    }
    fn visible(&self) -> bool {
        self.visible
    }
    fn break_after(&self) -> bool {
        self.break_after
    }
    fn line_height(&self) -> f32 {
        self.line_height
    }
    fn extents(&self) -> (BaselineShift, f32, f32) {
        (self.base, self.over, self.under)
    }
}

impl ItemView for (&ParaItem, &ParaVariant) {
    fn kind(&self) -> Kind {
        kind_from_code(self.0.meta() & 7)
    }
    fn width(&self) -> f32 {
        self.0.width
    }
    fn trailing(&self) -> f32 {
        f32::from_bits(self.1.trail)
    }
    fn kept_space(&self) -> f32 {
        if self.0.meta() & 32 != 0 {
            f32::from_bits(self.1.trail)
        } else {
            0.0
        }
    }
    fn visible(&self) -> bool {
        self.0.meta() & 8 != 0
    }
    fn break_after(&self) -> bool {
        self.0.meta() & 16 != 0
    }
    fn line_height(&self) -> f32 {
        f32::from_bits(self.1.line_height)
    }
    fn extents(&self) -> (BaselineShift, f32, f32) {
        (
            BaselineShift::from_bits(self.1.shift, self.1.group),
            f32::from_bits(self.1.over),
            f32::from_bits(self.1.under),
        )
    }
}

impl QItemSource for [QItem] {
    type Chunk<'a>
        = &'a [QItem]
    where
        Self: 'a;
    type Item<'a>
        = &'a QItem
    where
        Self: 'a;

    fn item_count(&self) -> usize {
        self.len()
    }

    #[inline(always)]
    fn item_at(&self, at: usize) -> QItem {
        self[at]
    }

    #[inline(always)]
    fn chunk(&self, at: usize, len: usize) -> (&[QItem], usize) {
        let end = self.len().min(at + len);
        (&self[at..end], end - at)
    }

    #[inline(always)]
    fn item_in<'a>(&'a self, chunk: &&'a [QItem], at: usize) -> &'a QItem {
        let items = *chunk;
        &items[at]
    }

    type Iter<'a>
        = std::slice::Iter<'a, QItem>
    where
        Self: 'a;

    #[inline(always)]
    fn chunk_iter<'a>(&'a self, chunk: &&'a [QItem]) -> Self::Iter<'a> {
        (*chunk).iter()
    }
}

#[inline(always)]
fn para_item(
    chunk: &[ParaItem],
    offset: usize,
    variants: &[ParaVariant; PARA_VARIANT_SLOTS],
) -> QItem {
    let item = &chunk[offset];
    let meta = item.meta();
    let variant = &variants[usize::from(item.variant()) & PARA_VARIANT_MASK];
    let trail = f32::from_bits(variant.trail);
    QItem {
        kind: kind_from_code(meta & 7),
        width: item.width,
        trailing: trail,
        kept_space: if meta & 32 != 0 { trail } else { 0.0 },
        visible: meta & 8 != 0,
        break_after: meta & 16 != 0,
        flags: 0,
        base: BaselineShift::from_bits(variant.shift, variant.group),
        over: f32::from_bits(variant.over),
        under: f32::from_bits(variant.under),
        line_height: f32::from_bits(variant.line_height),
    }
}

/// A paragraph's stored items, read through chunk cursors while line breaking.
#[derive(Clone, Copy)]
struct ParaView<'a> {
    items: &'a ParaItems,
    variants: &'a [ParaVariant; PARA_VARIANT_SLOTS],
    start: usize,
    len: usize,
}

impl ParaView<'_> {
    fn new<'a>(
        items: &'a ParaItems,
        variants: &'a ParaVariants,
        range: ParaRange,
    ) -> Option<ParaView<'a>> {
        let span = range.items();
        let (start, len) = (span.start(), span.len());
        let slots = variants.slots()?;
        if !items.fits(start, len) {
            return None;
        }
        Some(ParaView {
            items,
            variants: slots,
            start,
            len,
        })
    }
}

/// The chunk of paragraph items at `at`, which `fits` says is always there.
#[cold]
#[inline(never)]
fn chunk_missing(at: usize, len: usize) -> ! {
    panic!("index out of bounds: the len is {len} but the index is {at}");
}

/// The items of one chunk from `from` to `end`, which `fits` says are always there.
#[cold]
#[inline(never)]
fn chunk_short(end: usize, len: usize) -> ! {
    panic!("range end index {end} out of range for slice of length {len}");
}

impl QItemSource for ParaView<'_> {
    type Chunk<'a>
        = &'a [ParaItem]
    where
        Self: 'a;
    type Item<'a>
        = (&'a ParaItem, &'a ParaVariant)
    where
        Self: 'a;

    fn item_count(&self) -> usize {
        self.len
    }

    #[inline(never)]
    fn item_at(&self, at: usize) -> QItem {
        let index = self.start + at;
        let chunk: &[ParaItem; PARA_CHUNK] = &self.items.chunks[index / PARA_CHUNK];
        para_item(&chunk[..], index % PARA_CHUNK, self.variants)
    }

    #[inline(always)]
    fn kind_at(&self, at: usize) -> Kind {
        let index = self.start + at;
        let chunk: &[ParaItem; PARA_CHUNK] = &self.items.chunks[index / PARA_CHUNK];
        kind_from_code(chunk[index % PARA_CHUNK].meta() & 7)
    }

    #[inline(always)]
    fn chunk(&self, at: usize, len: usize) -> (&[ParaItem], usize) {
        let index = self.start + at;
        let Some(chunk) = self.items.chunks.get(index / PARA_CHUNK) else {
            chunk_missing(index / PARA_CHUNK, self.items.chunks.len());
        };
        let chunk: &[ParaItem; PARA_CHUNK] = chunk;
        let slice = &chunk[..];
        let from = index % PARA_CHUNK;
        let count = (PARA_CHUNK - from).min(len.min(self.len - at));
        let Some(items) = slice.get(from..from + count) else {
            chunk_short(from + count, slice.len());
        };
        (items, count)
    }

    #[inline(always)]
    fn item_in<'a>(&'a self, chunk: &&'a [ParaItem], at: usize) -> (&'a ParaItem, &'a ParaVariant) {
        let items = *chunk;
        let item = &items[at];
        let variant = &self.variants[usize::from(item.variant()) & PARA_VARIANT_MASK];
        (item, variant)
    }

    type Iter<'a>
        = ParaChunkIter<'a>
    where
        Self: 'a;

    #[inline(always)]
    fn chunk_iter<'a>(&'a self, chunk: &&'a [ParaItem]) -> Self::Iter<'a> {
        ParaChunkIter {
            items: (*chunk).iter(),
            variants: self.variants,
        }
    }
}

/// The items of one `ParaView` chunk, each paired with its shared variant.
struct ParaChunkIter<'a> {
    items: std::slice::Iter<'a, ParaItem>,
    variants: &'a [ParaVariant; PARA_VARIANT_SLOTS],
}

impl<'a> Iterator for ParaChunkIter<'a> {
    type Item = (&'a ParaItem, &'a ParaVariant);

    fn next(&mut self) -> Option<Self::Item> {
        let item = self.items.next()?;
        let variant = &self.variants[usize::from(item.variant()) & PARA_VARIANT_MASK];
        Some((item, variant))
    }
}

/// State that the quick path keeps across paragraphs of one sweep.
pub(super) struct Quick {
    pub(super) table: WordWidths,
    /// Computed style address to index in `style_list`.
    styles: FxHashMap<usize, u32>,
    pub(super) style_list: StyleList,
    pub(super) cjk: quick_cjk::CjkCache,
    pub(super) lang: Option<&'static str>,
    pub(super) cjk_para: bool,
    /// Whether the document of the last paragraph laid out is in quirks mode.
    pub(super) quirks: bool,
    pub(super) flow: String,
    scratch: String,
    pub(super) events: Vec<Event>,
    pub(super) breaks: Vec<BreakOpportunity>,
    bidi: Vec<BidiRun>,
    /// Whether the last collected text holds a character that can start a right-to-left run.
    text_rtl: bool,
    /// Text collection accumulators of the paragraph being collected.
    text_bytes: u64,
    text_seen: bool,
    text_prior_space: bool,
    text_prev_punct: Option<Punct>,
    bidi_open: Vec<&'static str>,
    /// The bidi level and font of the piece that `measure_segment` shapes next.
    piece_level: u8,
    piece_face: Option<(i32, f32)>,
    probe_breaks: Vec<BreakOpportunity>,
    /// Results of non-ASCII boundary probes, so repeated ones skip ICU.
    boundary_cache: FxHashMap<BoundaryKey, bool>,
    pub(super) items: Vec<QItem>,
    pub(super) rare: Vec<RareItem>,
    rare_para: bool,
    punct_para: bool,
    rare_facts: RareFacts,
    has_punct: bool,
    saved: Vec<QItem>,
    saved_map: FxHashMap<(usize, u64), (u32, u32)>,
    /// Where the items of the last segmented paragraph were stored.
    last_para: Option<PackedRange>,
    shaped: ShapedBuffer,
    stack: Vec<Frame>,
    children: Vec<NodeId>,
    alignment: Alignment,
    pub(super) quick_paragraphs: u32,
    pub(super) fallback_paragraphs: u32,
    pub(super) quick_bytes: u64,
    pub(super) fallback_bytes: u64,
    pub(super) reasons: [u32; REASON_COUNT],
    pub(super) style_fails: [u32; STYLE_CHECKS],
    pub(super) span_causes: [u32; SPAN_CAUSES],
    pub(super) table_hits: u64,
    pub(super) table_misses: u64,
    pub(super) atomics: Vec<AtomicItem>,
    pub(super) atomic_events: Vec<AtomicEvent>,
    line_state: LineState,
    /// Whether the paragraph being laid out is an evicted one, whose inline elements stay plain.
    plain_elems: bool,
    /// The nodes the evicted walk visited, to register them all on the block's fragment.
    visited: Vec<NodeId>,
    /// The inline edges of the evicted paragraph, in item order.
    edge_marks: Vec<EdgeMark>,
    /// The decoration rects of the inline elements of the evicted paragraph.
    spans: Vec<(NodeId, PhysicalRect)>,
    plain_stack: Vec<PlainFrame>,
    plain_kids: Vec<NodeId>,
}

impl Quick {
    pub(super) fn new(table: WordWidths) -> Self {
        Self {
            table,
            styles: FxHashMap::default(),
            style_list: StyleList::default(),
            cjk: quick_cjk::CjkCache::default(),
            lang: None,
            cjk_para: false,
            quirks: false,
            flow: String::new(),
            scratch: String::new(),
            events: Vec::new(),
            breaks: Vec::new(),
            bidi: Vec::new(),
            text_rtl: false,
            text_bytes: 0,
            text_seen: false,
            text_prior_space: false,
            text_prev_punct: None,
            bidi_open: Vec::new(),
            piece_level: 0,
            piece_face: None,
            probe_breaks: Vec::new(),
            boundary_cache: FxHashMap::default(),
            items: Vec::new(),
            rare: Vec::new(),
            rare_para: false,
            punct_para: false,
            rare_facts: RareFacts::default(),
            has_punct: false,
            atomics: Vec::new(),
            atomic_events: Vec::new(),
            line_state: LineState::default(),
            plain_elems: false,
            visited: Vec::new(),
            edge_marks: Vec::new(),
            spans: Vec::new(),
            plain_stack: Vec::new(),
            plain_kids: Vec::new(),
            saved: Vec::new(),
            saved_map: FxHashMap::default(),
            last_para: None,
            shaped: ShapedBuffer::default(),
            stack: Vec::new(),
            children: Vec::new(),
            alignment: Alignment::default(),
            quick_paragraphs: 0,
            fallback_paragraphs: 0,
            quick_bytes: 0,
            fallback_bytes: 0,
            reasons: [0; REASON_COUNT],
            style_fails: [0; STYLE_CHECKS],
            span_causes: [0; SPAN_CAUSES],
            table_hits: 0,
            table_misses: 0,
        }
    }

    pub(super) fn table_bytes(&self) -> usize {
        self.table.bytes()
    }

    pub(super) fn table_slots(&self) -> usize {
        self.table.slots.len()
    }

    #[inline(never)]
    pub(super) fn fail(&mut self, doc: &Document, nodes: &[NodeId], reason: u8) {
        self.fallback_paragraphs += 1;
        self.reasons[reason as usize] += 1;
        self.fallback_bytes += count_bytes(doc, nodes);
    }

    /// Refuse a paragraph before scanning it: count it without walking its text.
    #[inline(never)]
    pub(super) fn refuse(&mut self, reason: u8) {
        self.fallback_paragraphs += 1;
        self.reasons[reason as usize] += 1;
    }
}

fn count_bytes(doc: &Document, nodes: &[NodeId]) -> u64 {
    let mut total = 0u64;
    let mut stack: Vec<NodeId> = nodes.to_vec();
    while let Some(node) = stack.pop() {
        if let Some(text) = doc.text(node) {
            total += text.len() as u64;
        } else if doc.element(node).is_some() {
            push_flat_children(doc, node, &mut stack);
        }
    }
    total
}

/// Push the flat-tree children of `node` into `out`, keeping the shadow walk out of callers.
#[inline(never)]
fn push_flat_children(doc: &Document, node: NodeId, out: &mut Vec<NodeId>) {
    for_each_flat_child(doc, node, |child| out.push(child));
}

/// Whether the inline edges of a style resolve to the same width at every paragraph width.
fn fixed_inline_edges(style: &BoxStyle) -> bool {
    style
        .padding()
        .iter()
        .all(|v| matches!(v, LengthPct::Px(_)))
        && style
            .margin
            .iter()
            .all(|v| matches!(v, LengthPctAuto::Px(_) | LengthPctAuto::Auto))
}

fn style_reason(style: &BoxStyle, fails: &mut [u32; STYLE_CHECKS]) -> Option<u8> {
    let fail = |fails: &mut [u32; STYLE_CHECKS], check: usize| {
        fails[check] += 1;
        Some(R_BLOCK_STYLE)
    };
    if style.writing_mode != WritingMode::HorizontalTb {
        return fail(fails, 1);
    }
    if !matches!(style.word_break, WordBreak::Normal | WordBreak::BreakAll) {
        return fail(fails, 6);
    }
    if !matches!(
        style.white_space,
        WhiteSpaceMode::Normal
            | WhiteSpaceMode::Nowrap
            | WhiteSpaceMode::Pre
            | WhiteSpaceMode::PreWrap
            | WhiteSpaceMode::BreakSpaces
    ) {
        return fail(fails, 7);
    }
    if style.line_break == LineBreakStrictnessMode::Anywhere {
        return fail(fails, 8);
    }
    if !matches!(
        style.font_variant_caps(),
        FontVariantCapsMode::Normal
            | FontVariantCapsMode::SmallCaps
            | FontVariantCapsMode::AllSmallCaps
    ) {
        return fail(fails, 9);
    }
    if style.uses_central_baseline() {
        return fail(fails, 10);
    }
    if style.indented_lines() != crate::style_extract::IndentedLines::First {
        return fail(fails, 11);
    }
    if !matches!(style.text_indent(), LengthPct::Px(_)) {
        return fail(fails, 11);
    }
    if style.line_clamp().is_some() {
        return fail(fails, 12);
    }
    None
}

fn build_style(style: &BoxStyle, fonts: &FontRegistry, ok: bool) -> QuickStyle {
    if !ok {
        return QuickStyle {
            ok: false,
            font_key: 0,
            shape_key: 0,
            key: 0,
            style_hash: 0,
            ascent: 0.0,
            descent: 0.0,
            x_height: 0.0,
            font_size: 0.0,
            extents: BoxExtents::default(),
            font_weight: 0.0,
            kerning: false,
            ligatures: false,
            white_space: WhiteSpaceMode::Normal,
            transform: false,
            anywhere: false,
            spacing_trim: false,
            features: ShapeFeatures {
                small_caps: false,
                caps: wave_text::shape::CapsMode::Normal,
                unicase_small_caps: false,
                synthetic_caps: false,
                extra_features: Box::new([]),
                language: None,
            },
            pick_index: [u8::MAX; 128],
            picks: Vec::new(),
            wide_picks: Vec::new(),
            metrics: Vec::new(),
            key_cached: false,
            key_gen: 0,
            key_font: 0,
            key_weight: 0,
            key_prefix: 0,
            key_over: 0.0,
            key_under: 0.0,
            key_line_height: 0.0,
        };
    }
    let primary = resolve_style_font(fonts, style, None).map(|resolved| resolved.id);
    let metrics = rounded_metrics(fonts, primary, style.font_size);
    let extents = leading_extents(&metrics, style);
    let primary_key = primary.map_or(0, |id| id.index() + 1);
    let mut shape_key = wave_text::font_choice::fnv1a(
        0xcbf2_9ce4_8422_2325,
        style.font_size.to_bits().to_le_bytes().into_iter(),
    );
    let style_bytes = match style.font_style {
        wave_text::fonts::FontStyle::Normal => [0u8; 5],
        wave_text::fonts::FontStyle::Italic => [1, 0, 0, 0, 0],
        wave_text::fonts::FontStyle::Oblique(degrees) => {
            let mut bytes = [2u8, 0, 0, 0, 0];
            bytes[1..].copy_from_slice(&degrees.to_bits().to_le_bytes());
            bytes
        }
    };
    shape_key = wave_text::font_choice::fnv1a(shape_key, style_bytes.into_iter());
    shape_key = wave_text::font_choice::fnv1a(
        shape_key,
        style.letter_spacing().to_bits().to_le_bytes().into_iter(),
    );
    shape_key = wave_text::font_choice::fnv1a(
        shape_key,
        style.word_spacing().to_bits().to_le_bytes().into_iter(),
    );
    shape_key = wave_text::font_choice::fnv1a(
        shape_key,
        [
            style.font_kerning() as u8,
            style.font_ligatures() as u8,
            style.font_variant_caps() as u8,
            style.text_spacing_trim() as u8,
        ]
        .into_iter(),
    );
    for (tag, value) in style.font_feature_settings() {
        shape_key = wave_text::font_choice::fnv1a(
            shape_key,
            tag.iter().copied().chain(value.to_le_bytes()),
        );
    }
    let font_key = style.font_choice_key();
    let key = style_key(style, shape_key, font_key);
    QuickStyle {
        ok: true,
        font_key,
        shape_key,
        key,
        style_hash: style.hash64(),
        ascent: metrics.ascent,
        descent: metrics.descent,
        x_height: metrics.x_height,
        font_size: style.font_size,
        extents,
        font_weight: style.font_weight,
        kerning: style.font_kerning(),
        ligatures: style.font_ligatures(),
        white_space: style.white_space,
        transform: style.text_transform_uppercase()
            || style.text_transform_lowercase()
            || style.text_transform_capitalize(),
        anywhere: style.overflow_wrap == OverflowWrap::Anywhere && style.white_space.allows_wrap(),
        spacing_trim: style.text_spacing_trim(),
        features: shape_features_for(style),
        pick_index: [u8::MAX; 128],
        picks: Vec::new(),
        wide_picks: Vec::new(),
        metrics: vec![(
            primary_key,
            extents.over,
            extents.under,
            extents.line_height,
        )],
        key_cached: false,
        key_gen: 0,
        key_font: 0,
        key_weight: 0,
        key_prefix: 0,
        key_over: 0.0,
        key_under: 0.0,
        key_line_height: 0.0,
    }
}

/// Where the lines of one paragraph stay the same, and what they come to.
#[derive(Clone, Copy, Default, Debug)]
#[rustfmt::skip]
pub(super) struct QuickRange {
    lo: f32, hi: f32, height: f32, first_ascent: f32, last_block: f32, last_ascent: f32, right: f32, count: u32,
}

#[rustfmt::skip]
impl QuickRange {
    fn from_lines(l: &Lines) -> Self { Self { lo: l.widths[0], hi: l.widths[1], height: l.height, first_ascent: l.first.1, last_block: l.last.0, last_ascent: l.last.1, right: l.scroll.x + l.scroll.width, count: l.count } }
    fn covers(self, w: f32) -> bool { self.count > 0 && w >= self.lo && if self.lo == self.hi { w == self.lo } else { w < self.hi } }
    fn lines(self) -> Lines { Lines { height: self.height, count: self.count, first: (0.0, self.first_ascent), last: (self.last_block, self.last_ascent), widths: [self.lo, self.hi], scroll: PhysicalRect { x: 0.0, y: 0.0, width: self.right, height: self.height }, ink: PhysicalRect::default() } }
}

/// The quick path state of one layout engine: the bounded word table, and the width ranges.
pub(crate) struct QuickState {
    quick: Quick,
    ranges: Vec<QuickRange>,
}

#[rustfmt::skip]
impl Default for QuickState {
    fn default() -> Self { Self { quick: Quick::new(WordWidths::default()), ranges: Vec::new() } }
}

#[rustfmt::skip]
impl std::fmt::Debug for QuickState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.debug_struct("QuickState").field("table_bytes", &self.quick.table_bytes()).field("ranges", &self.ranges.len()).finish() }
}

#[rustfmt::skip]
impl QuickState {
    /// Clear the styles of a pass, and keep the word table and the width ranges.
    pub(crate) fn begin_pass(&mut self) { self.quick.styles.clear(); self.quick.style_list = StyleList::default(); self.quick.boundary_cache.clear(); self.quick.cjk = quick_cjk::CjkCache::default(); self.quick.last_para = None; }
    /// Drop the buffers of a pass, and keep only the bounded word table and the ranges.
    pub(crate) fn end_pass(&mut self) { let table = std::mem::take(&mut self.quick.table); self.quick = Quick::new(table); }
    pub(crate) fn forget(&mut self, box_id: BoxId) { if let Some(slot) = self.ranges.get_mut(box_id.index() as usize) { *slot = QuickRange::default(); } }
    pub(crate) fn keep_boxes(&mut self, new_id: impl Fn(BoxId) -> Option<BoxId>) { self.begin_pass(); let mut kept = Vec::new(); for (index, range) in std::mem::take(&mut self.ranges).into_iter().enumerate() { if let Some(id) = u32::try_from(index).ok().and_then(BoxId::from_index).and_then(&new_id) { let at = id.index() as usize; if kept.len() <= at { kept.resize(at + 1, QuickRange::default()); } kept[at] = range; } } self.ranges = kept; }
    pub(crate) fn retain(&mut self, keep: impl Fn(BoxId) -> bool) { for (index, range) in self.ranges.iter_mut().enumerate() { let live = u32::try_from(index).ok().and_then(BoxId::from_index).is_some_and(&keep); if range.count > 0 && !live { *range = QuickRange::default(); } } }
    /// The lines of a box at this width, when its last layout still covers the width.
    pub(crate) fn lines(&mut self, box_id: BoxId, width: f32) -> Option<Lines> { let range = self.ranges.get(box_id.index() as usize).copied()?; if !range.covers(width) { return None; } self.quick.visited.clear(); self.quick.spans.clear(); Some(range.lines()) }
    /// Whether the last evicted paragraph visited text nodes only, so its range can be kept.
    pub(crate) fn text_only(&self, doc: &Document) -> bool { self.quick.spans.is_empty() && self.quick.visited.iter().all(|&node| doc.links(node).is_some_and(|links| links.kind == NodeKind::Text)) }
    /// Try the quick path for a plain paragraph, and remember its width range.
    pub(crate) fn find_plain(&mut self, text: &mut TextContext, boxes: &BoxTree, doc: &Document, style: &BoxStyle, style_id: StyleId, node: NodeId, inline: f32) -> Option<Lines> { find_plain(&mut self.quick, text, boxes, doc, style, style_id, node, inline) }
    /// The nodes that the last evicted paragraph visited, text and inline elements alike.
    pub(crate) fn visited(&self) -> &[NodeId] { &self.quick.visited }
    /// The decoration rects of the inline elements of the last evicted paragraph.
    pub(crate) fn spans(&self) -> &[(NodeId, PhysicalRect)] { &self.quick.spans }
    pub(crate) fn record(&mut self, box_id: BoxId, lines: &Lines) { let at = box_id.index() as usize; if self.ranges.len() <= at { self.ranges.resize(at + 1, QuickRange::default()); } self.ranges[at] = QuickRange::from_lines(lines); }
}

/// The style record of an effective style id, built on first use. Styles live for one pass.
#[rustfmt::skip]
#[inline(never)]
fn ensure_style_id(quick: &mut Quick, boxes: &BoxTree, style_id: StyleId, fonts: &FontRegistry) -> Result<u32, u8> {
    let key = style_id.0 as usize;
    if let Some(&existing) = quick.styles.get(&key) { return if quick.style_list[existing as usize].ok { Ok(existing) } else { Err(R_BLOCK_STYLE) }; }
    let style = boxes.style_by_id(style_id);
    let reason = style_reason(style, &mut quick.style_fails);
    let position = quick.style_list.len() as u32;
    quick.style_list.push(build_style(style, fonts, reason.is_none()));
    quick.styles.insert(key, position);
    if reason.is_some() { Err(R_BLOCK_STYLE) } else { Ok(position) }
}

/// Try the quick path for an evicted paragraph of text and plain inline elements.
#[rustfmt::skip]
#[inline(never)]
fn find_plain(quick: &mut Quick, text: &mut TextContext, boxes: &BoxTree, doc: &Document, style: &BoxStyle, style_id: StyleId, node: NodeId, inline: f32) -> Option<Lines> {
    quick.quirks = false;
    quick.plain_elems = true;
    let block_qs = match ensure_style_id(quick, boxes, style_id, &text.fonts) { Ok(index) => index, Err(reason) => { quick.plain_elems = false; quick.fail(doc, &[node], reason); return None; } };
    let (mut flow, mut events, mut breaks, mut children) = (std::mem::take(&mut quick.flow), std::mem::take(&mut quick.events), std::mem::take(&mut quick.breaks), std::mem::take(&mut quick.children));
    flow.clear(); events.clear(); children.clear();
    quick.rare_para = false; quick.punct_para = false; quick.cjk_para = false; quick.text_rtl = false;
    quick.text_bytes = 0; quick.text_seen = false; quick.text_prior_space = false; quick.text_prev_punct = None;
    quick.bidi_open.clear(); quick.alignment.clear();
    quick.visited.clear(); quick.edge_marks.clear(); quick.spans.clear();
    push_flat_children(doc, node, &mut children);
    let outcome = (|| -> Result<(), u8> {
        walk_plain(quick, text, boxes, doc, style_id, block_qs, &children, &mut flow, &mut events)?;
        let (mut scratch, mut bidi) = (std::mem::take(&mut quick.scratch), std::mem::take(&mut quick.bidi));
        let result = segment_events_inner(quick, text, boxes, &flow, &events, &mut breaks, &mut scratch, &mut bidi, false, false);
        quick.scratch = scratch; quick.bidi = bidi;
        result
    })();
    quick.flow = flow; quick.events = events; quick.breaks = breaks; quick.children = children;
    quick.plain_elems = false;
    if let Err(reason) = outcome { quick.fail(doc, &[node], reason); return None; }
    if overflow_refused(quick, style, inline) { quick.fail(doc, &[node], R_OVERFLOW); return None; }
    quick.quick_paragraphs += 1;
    let edged = !quick.edge_marks.is_empty();
    quick.line_state.record = edged;
    let lines = break_para(quick, style, block_qs, inline, None, None, false);
    quick.line_state.record = false;
    if edged { span_rects(quick, style, block_qs, inline); }
    Some(lines)
}

/// Walk the flat children of an evicted paragraph: text runs and plain inline elements.
#[rustfmt::skip]
#[allow(clippy::too_many_arguments)]
fn walk_plain(quick: &mut Quick, text: &mut TextContext, boxes: &BoxTree, doc: &Document, style_id: StyleId, block_qs: u32, children: &[NodeId], flow: &mut String, events: &mut Vec<Event>) -> Result<(), u8> {
    let mut stack = std::mem::take(&mut quick.plain_stack);
    stack.clear();
    for &child in children.iter().rev() { stack.push(PlainFrame::Enter(child, style_id, block_qs)); }
    let mut outcome = Ok(());
    while let Some(frame) = stack.pop() {
        let (node, node_style, qs) = match frame {
            PlainFrame::Enter(node, node_style, qs) => (node, node_style, qs),
            PlainFrame::Exit(node) => { events.push(Event::EdgeEnd { width: 0.0, opaque: false, node: Some(node) }); continue; }
        };
        let Some(links) = doc.links(node) else { continue };
        match links.kind {
            NodeKind::Text => {
                let raw = doc.text(node).unwrap_or("");
                quick.text_bytes += raw.len() as u64;
                if raw.is_empty() { continue; }
                quick.visited.push(node);
                if let Err(reason) = push_text_run(quick, doc, flow, events, raw, node_style, qs, BaselineShift::default(), Some(node)) { outcome = Err(reason); break; }
            }
            NodeKind::Element => if let Err(reason) = plain_element(quick, text, boxes, doc, node, node_style, flow, events, &mut stack) { outcome = Err(reason); break; },
            _ => {}
        }
    }
    quick.plain_stack = stack;
    outcome
}

/// Enter one inline element of an evicted paragraph when it lays out as plain inline text.
#[rustfmt::skip]
#[allow(clippy::too_many_arguments)]
fn plain_element(quick: &mut Quick, text: &mut TextContext, boxes: &BoxTree, doc: &Document, node: NodeId, parent_style: StyleId, flow: &mut String, events: &mut Vec<Event>, stack: &mut Vec<PlainFrame>) -> Result<(), u8> {
    let Some(el) = doc.element(node) else { return Ok(()) };
    if !el.ns.is_html() || el.shadow_root().is_some() { return Err(R_ELEMENT); }
    if crate::box_builder::is_unused_embed(doc, node, el) { return Ok(()); }
    let Some((style_id, ub)) = element_style_id(boxes, doc, node) else { return Err(R_ELEMENT) };
    if &*el.local_name == "br" {
        if boxes.style_by_id(style_id).clear != ClearSide::None { return Err(R_BREAK); }
        quick.visited.push(node);
        events.push(Event::Break);
        flow.push('\n');
        for open in &quick.bidi_open { flow.push_str(open); }
        quick.text_seen = false; quick.text_prior_space = false;
        return Ok(());
    }
    let style = boxes.style_by_id(style_id);
    if style.display == DisplayMode::None { return Ok(()); }
    if ub != UnicodeBidi::Normal || !plain_inline_ok(doc, node, style, boxes.style_by_id(parent_style)) { return Err(R_ELEMENT); }
    let qs_index = match ensure_style_id(quick, boxes, style_id, &text.fonts) { Ok(index) => index, Err(_) => return Err(R_INLINE_STYLE) };
    let (extents, ascent, descent) = { let qs = &quick.style_list[qs_index as usize]; (qs.extents, qs.ascent, qs.descent) };
    quick.visited.push(node);
    events.push(Event::EdgeStart { width: 0.0, opaque: false, base: BaselineShift::default(), over: extents.over, under: extents.under, node: Some(node), ascent, descent });
    stack.push(PlainFrame::Exit(node));
    let mut kids = std::mem::take(&mut quick.plain_kids);
    kids.clear();
    push_flat_children(doc, node, &mut kids);
    for &child in kids.iter().rev() { stack.push(PlainFrame::Enter(child, style_id, qs_index)); }
    quick.plain_kids = kids;
    Ok(())
}

/// Whether an inline element of an evicted paragraph lays out like its parent's plain text.
#[rustfmt::skip]
fn plain_inline_ok(doc: &Document, node: NodeId, style: &BoxStyle, parent: &BoxStyle) -> bool {
    let Some(el) = doc.element(node) else { return false };
    &*el.local_name != "wbr"
        && style.display == DisplayMode::Inline
        && style.position == PositionKind::Static
        && style.float == FloatSide::None
        && matches!(style.vertical_align, VerticalAlign::Baseline)
        && !style.has_inline_edges()
        && style.transform().is_none()
        && !style.clips_paint_contain()
        && matches!(style.overflow_x, OverflowMode::Visible)
        && matches!(style.overflow_y, OverflowMode::Visible)
        && style.line_height == parent.line_height
        && style.direction == parent.direction
        && matches!(style.text_wrap, TextWrapStyle::Auto)
        && !style.text_spacing_trim()
        && doc.with_computed_style(node, |cv| !crate::style_extract::paints_own_box(cv)).unwrap_or(false)
}

/// The style of an inline element, from the computed styles that the box tree already holds.
#[rustfmt::skip]
fn element_style_id(boxes: &BoxTree, doc: &Document, node: NodeId) -> Option<(StyleId, UnicodeBidi)> {
    doc.with_computed_style(node, |computed| {
        let address = computed as *const _ as usize;
        boxes.style_id_for_computed(address).map(|id| (id, *computed.get_unicode_bidi()))
    }).flatten()
}

/// The decoration rects of the inline elements of an evicted paragraph, one per line and element.
#[rustfmt::skip]
#[inline(never)]
fn span_rects(quick: &mut Quick, style: &BoxStyle, block_qs: u32, inline: f32) {
    let marks = std::mem::take(&mut quick.edge_marks);
    let ranges = std::mem::take(&mut quick.line_state.ranges);
    quick.spans.clear();
    let cfg = line_cfg(style, &quick.style_list[block_qs as usize], inline, quick.quirks);
    let mut open: Vec<(NodeId, f32, f32, f32)> = Vec::new();
    let mut at = 0usize;
    for (index, range) in ranges.iter().enumerate() {
        let mut x = if index == 0 { cfg.indent } else { 0.0 };
        for slot in open.iter_mut() { slot.3 = x; }
        let items = &quick.items[range.start as usize..range.end as usize];
        for item in items {
            match item.kind {
                Kind::EdgeStart => {
                    if let Some(mark) = marks.get(at) { at += 1; if let Some(node) = mark.node { open.push((node, mark.ascent, mark.descent, x)); } }
                }
                Kind::EdgeEnd => {
                    if let Some(mark) = marks.get(at) {
                        at += 1;
                        if let Some(node) = mark.node {
                            if let Some(pos) = open.iter().rposition(|slot| slot.0 == node) {
                                let (node, ascent, descent, min_x) = open.remove(pos);
                                quick.spans.push((node, span_rect(range.block, range.ascent, ascent, descent, min_x, x)));
                            }
                        }
                    }
                }
                _ => {}
            }
            x += item.width;
        }
        for &(node, ascent, descent, min_x) in &open {
            quick.spans.push((node, span_rect(range.block, range.ascent, ascent, descent, min_x, x)));
        }
    }
    quick.edge_marks = marks;
    quick.line_state.ranges = ranges;
}

/// The rect of one line of an inline element's decoration, in the content box of its block.
#[rustfmt::skip]
fn span_rect(block: f32, line_ascent: f32, ascent: f32, descent: f32, min_x: f32, max_x: f32) -> PhysicalRect {
    PhysicalRect { x: min_x, y: block + line_ascent - ascent, width: (max_x - min_x).max(0.0), height: (ascent + descent).max(0.0) }
}

/// The style record of `address`, built on first use. `address` is a computed style pointer, or
/// the block's text style key, which is the same pointer with its aligned low bit set.
#[inline(never)]
pub(super) fn ensure_style(
    quick: &mut Quick,
    boxes: &mut BoxTree,
    address: usize,
    make_id: impl FnOnce(&mut BoxTree) -> StyleId,
    fonts: &FontRegistry,
    bad: u8,
) -> Result<u32, u8> {
    if let Some(&existing) = quick.styles.get(&address) {
        return if quick.style_list[existing as usize].ok {
            Ok(existing)
        } else {
            Err(bad)
        };
    }
    let style_id = make_id(boxes);
    let style = boxes.style_by_id(style_id);
    let reason = style_reason(style, &mut quick.style_fails);
    let built = build_style(style, fonts, reason.is_none());
    let position = quick.style_list.len() as u32;
    quick.style_list.push(built);
    quick.styles.insert(address, position);
    match reason {
        Some(_) => Err(bad),
        None => Ok(position),
    }
}

pub(super) fn block_style_id(boxes: &mut BoxTree, style: &BoxStyle) -> StyleId {
    let hash = style.hash64();
    if let Some(id) = boxes.find_style_with_hash(style, hash) {
        return id;
    }
    boxes.push_style_hashed(style.clone(), hash)
}

/// Resolve the style of an inline element, once per computed style.
#[inline(never)]
fn element_style(
    boxes: &mut BoxTree,
    doc: &Document,
    node: NodeId,
) -> Option<(StyleId, usize, UnicodeBidi)> {
    doc.with_computed_style(node, |computed| {
        let address = computed as *const _ as usize;
        let ub = *computed.get_unicode_bidi();
        if let Some(id) = boxes.style_id_for_computed(address) {
            return (id, address, ub);
        }
        let style = extract_box_style(computed);
        let id = boxes.push_style(style);
        boxes.cache_computed_style(address, id);
        (id, address, ub)
    })
}

/// The font and weight of a segment whose first character is `ch`, cached per style.
pub(super) fn resolve_pick(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &BoxTree,
    style_id: StyleId,
    qs_index: u32,
    ch: char,
) -> (i32, f32) {
    let Some(qs) = quick.style_list.get_mut(qs_index as usize) else {
        return (-1, 0.0);
    };
    let code = ch as u32;
    let cached = if code < 128 {
        qs.pick(code as usize)
    } else {
        qs.wide_picks
            .iter()
            .find(|entry| entry.0 == code)
            .map(|entry| entry.1)
    };
    if let Some(pick) = cached {
        if pick.font != -2 {
            return (pick.font, pick.weight);
        }
    }
    resolve_pick_qs(qs, text, boxes, style_id, ch)
}

/// The font and weight of a segment whose first character is `ch`, cached in `qs`.
#[cold]
#[inline(never)]
fn resolve_pick_qs(
    qs: &mut QuickStyle,
    text: &mut TextContext,
    boxes: &BoxTree,
    style_id: StyleId,
    ch: char,
) -> (i32, f32) {
    let code = ch as u32;
    let cached = if code < 128 {
        qs.pick(code as usize)
    } else {
        qs.wide_picks
            .iter()
            .find(|entry| entry.0 == code)
            .map(|entry| entry.1)
    };
    let pick = match cached {
        Some(pick) => pick,
        None => UNRESOLVED,
    };
    if pick.font != -2 {
        return (pick.font, pick.weight);
    }
    let style = boxes.style_by_id(style_id);
    let mut buf = [0u8; 4];
    let base = ch.encode_utf8(&mut buf);
    let resolved = choose_font(
        &mut text.font_choices,
        &text.fonts,
        qs.font_key,
        style,
        base,
        None,
    );
    let (font, weight) = match resolved {
        Some((id, weight)) => (id.index() as i32, weight),
        None => (-1, qs.font_weight),
    };
    let pick = FontPick { font, weight };
    if code < 128 {
        qs.set_pick(code as usize, pick);
    } else {
        qs.wide_picks.push((code, pick));
    }
    (font, weight)
}

/// Non-ASCII characters with simple left-to-right shaping: no joining, combining or complex script.
fn simple_non_ascii(ch: char) -> bool {
    let code = ch as u32;
    matches!(
        code,
        0x00A0..=0x00FF
            | 0x0100..=0x024F
            | 0x0250..=0x02AF
            | 0x0370..=0x03FF
            | 0x0400..=0x0482
            | 0x048A..=0x04FF
            | 0x0530..=0x058F
            | 0x0590..=0x05FF
            | 0x0600..=0x06FF
            | 0x0750..=0x077F
            | 0x08A0..=0x08FF
            | 0x10A0..=0x10FF
            | 0x1100..=0x11FF
            | 0x13A0..=0x13FF
            | 0x1680..=0x169F
            | 0x16A0..=0x16FF
            | 0x1C90..=0x1CBF
            | 0x1E00..=0x1EFF
            | 0x2000..=0x200A
            | 0x200C..=0x200F
            | 0x2010..=0x2027
            | 0x202F
            | 0x2030..=0x203A
            | 0x20AC
            | 0x2100..=0x218F
            | 0x2190..=0x21FF
            | 0x2200..=0x22FF
            | 0x2300..=0x243F
            | 0x25A0..=0x25FF
            | 0x2600..=0x26FF
            | 0x2700..=0x27BF
            | 0x2C60..=0x2C7F
            | 0x2D00..=0x2D2F
            | 0x2E80..=0x2EFF
            | 0x3000..=0x303F
            | 0x3040..=0x30FF
            | 0x3100..=0x312F
            | 0x3130..=0x318F
            | 0x3190..=0x31FF
            | 0x3200..=0x32FF
            | 0x3300..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA720..=0xA7FF
            | 0xA960..=0xA97F
            | 0xAB70..=0xABBF
            | 0xAC00..=0xD7AF
            | 0xD7B0..=0xD7FF
            | 0xF900..=0xFAFF
            | 0xFB50..=0xFDFF
            | 0xFE30..=0xFE4F
            | 0xFE70..=0xFEFE
            | 0xFF00..=0xFFEF
            | 0x1F000..=0x1FAFF
            | 0x20000..=0x2FA1F
    ) && code != 0x00AD
        && code != 0x061C
}

/// Whether the text is simple to shape, whether it forms a trim pair with the text before,
/// the punctuation class of its last character, whether it can start a right-to-left run,
/// and whether it holds CJK characters. One class pass over non-ASCII text.
fn simple_text(
    text: &str,
    ascii: bool,
    prev: Option<Punct>,
    rtl: &mut bool,
) -> (bool, bool, Option<Punct>, bool) {
    if ascii {
        return (true, false, None, false);
    }
    simple_text_non_ascii(text, prev, rtl)
}

/// The non-ASCII pass of `simple_text`.
#[inline(never)]
fn simple_text_non_ascii(
    text: &str,
    mut prev: Option<Punct>,
    rtl: &mut bool,
) -> (bool, bool, Option<Punct>, bool) {
    let bytes = text.as_bytes();
    let (mut simple, mut pair, mut cjk, mut index) = (true, false, false, 0usize);
    while index < bytes.len() {
        if bytes[index] < 0x80 {
            prev = None;
            index += 1;
            continue;
        }
        let Some(ch) = text[index..].chars().next() else {
            break;
        };
        if !simple_non_ascii(ch) {
            simple = false;
        }
        let code = ch as u32;
        if code >= 0x2E80 && quick_cjk::is_cjk(ch) {
            cjk = true;
        }
        if code >= 0x590 && quick_rtl::strong_rtl(ch) {
            *rtl = true;
        }
        let current = punct_class(ch);
        if let (Some(left), Some(right)) = (prev, current) {
            pair |= trimmed_mark(left, right).is_some();
        }
        prev = current;
        index += ch.len_utf8();
    }
    (simple, pair, prev, cjk)
}

fn punct_code(ch: char) -> u8 {
    match punct_class(ch) {
        None => 0,
        Some(Punct::Cl) => 1,
        Some(Punct::Op) => 2,
        Some(Punct::Middle) => 3,
        Some(Punct::OpenQuote) => 4,
        Some(Punct::CloseQuote) => 5,
    }
}

fn code_to_punct(code: u8) -> Option<Punct> {
    match code {
        1 => Some(Punct::Cl),
        2 => Some(Punct::Op),
        3 => Some(Punct::Middle),
        4 => Some(Punct::OpenQuote),
        5 => Some(Punct::CloseQuote),
        _ => None,
    }
}

/// Total width that spacing-trim takes from punctuation pairs inside one segment.
fn internal_trim(source: &str, glyphs: &[ShapedGlyph], font_size: f32, allowed: bool) -> f32 {
    if !allowed || source.is_ascii() {
        return 0.0;
    }
    let cap = font_size * 0.5;
    let (mut total, mut prev) = (0.0f32, None::<(Punct, f32)>);
    let mut glyph_index = 0usize;
    for (offset, ch) in source.char_indices() {
        let end = offset + ch.len_utf8();
        let mut advance = 0.0f32;
        while let Some(glyph) = glyphs.get(glyph_index) {
            let cluster = glyph.cluster as usize;
            if cluster >= end {
                break;
            }
            if cluster >= offset {
                advance += glyph.x_advance;
            }
            glyph_index += 1;
        }
        let class = punct_class(ch);
        if let (Some((left, left_advance)), Some(right)) = (prev, class) {
            if let Some(kind) = trimmed_mark(left, right) {
                let target = match kind {
                    Trimmed::Left => left_advance,
                    Trimmed::Right => advance,
                };
                let amount = cap.min(target * 0.5);
                if amount > 0.0 {
                    total += amount;
                }
            }
        }
        prev = class.map(|class| (class, advance));
    }
    total
}

/// Trim punctuation pairs that meet at item boundaries, as `spacing_trim::apply` does.
fn apply_boundary_trim(items: &mut [QItem], rare: &mut [RareItem]) {
    let mut prev: Option<(usize, u8)> = None;
    let mut rare_index = 0usize;
    for index in 0..items.len() {
        match items[index].kind {
            Kind::Break | Kind::Atomic => prev = None,
            Kind::EdgeStart | Kind::EdgeEnd => {
                if items[index].flags & Q_OPAQUE != 0 {
                    prev = None;
                }
            }
            Kind::Text => {
                let Some(entry) = rare
                    .get(rare_index)
                    .filter(|entry| entry.index as usize == index)
                    .copied()
                else {
                    prev = None;
                    continue;
                };
                if let (Some((previous, left)), Some(right)) =
                    (prev, code_to_punct(entry.punct_first))
                {
                    if let Some(left) = code_to_punct(left) {
                        let target = match trimmed_mark(left, right) {
                            Some(Trimmed::Left) => Some((previous, rare[previous].cluster_last)),
                            Some(Trimmed::Right) => Some((rare_index, entry.cluster_first)),
                            None => None,
                        };
                        if let Some((at, advance)) = target {
                            let amount = rare[at].trim_cap.min(advance * 0.5);
                            if amount > 0.0 {
                                items[rare[at].index as usize].width -= amount;
                                rare[at].trimmed += amount;
                            }
                        }
                    }
                }
                prev = (entry.punct_last != 0).then_some((rare_index, entry.punct_last));
                rare_index += 1;
            }
        }
    }
}

/// Widths of the glyph clusters of a shaped segment, as `Clusters::of` finds them.
fn cluster_extents(runs: &[ShapedRun], glyphs: &[ShapedGlyph]) -> (f32, f32, f32) {
    let (mut first, mut last, mut widest, mut seen) = (0.0f32, 0.0f32, 0.0f32, false);
    for run in runs {
        let start = run.glyph_start as usize;
        let end = start.saturating_add(run.glyph_len as usize);
        let Some(slice) = glyphs.get(start..end) else {
            continue;
        };
        for cluster in slice.chunk_by(|a, b| a.cluster == b.cluster) {
            let width: f32 = cluster.iter().map(|glyph| glyph.x_advance).sum();
            if !seen {
                first = width;
                seen = true;
            }
            last = width;
            widest = widest.max(width);
        }
    }
    (first, last, widest)
}

/// FNV-1a over a byte slice, inlined: `font_choice::fnv1a` is in another crate and stays a call.
#[inline]
fn fnv_bytes(mut key: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        key = (key ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    key
}

/// Key of a variable-length slice, eight bytes at a time with a branchless tail, so a short
/// segment has no per-byte loop branch that mispredicts on its length.
#[inline]
fn fnv_segment(mut key: u64, bytes: &[u8]) -> u64 {
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let Ok(word) = <&[u8; 8]>::try_from(chunk) else {
            break;
        };
        key = mix_key(key, u64::from_le_bytes(*word));
    }
    // The tail has at most seven bytes, so the length fits above it and tells trailing NULs apart.
    let tail = tail_word(chunks.remainder());
    mix_key(key, tail | (bytes.len() as u64) << 56)
}

/// The little-endian word of the bytes of `tail`, which holds fewer than eight bytes. Building
/// it from at most three loads keeps the byte loop out of the inlined hash, where it became a
/// call to `memory.copy` that spilled every live local on each measured segment.
#[inline]
fn tail_word(tail: &[u8]) -> u64 {
    let len = tail.len();
    let mut word = 0u64;
    let mut at = 0usize;
    if let Some(head) = tail.first_chunk::<4>() {
        word = u64::from(u32::from_le_bytes(*head));
        at = 4;
    }
    if len - at >= 2 {
        if let Some(pair) = tail.get(at..).and_then(|rest| rest.first_chunk::<2>()) {
            word |= u64::from(u16::from_le_bytes(*pair)) << (at * 8);
        }
        at += 2;
    }
    if let Some(&byte) = tail.get(at) {
        word |= u64::from(byte) << (at * 8);
    }
    word
}

/// The hash of one style that the item cache key of a paragraph holds.
fn style_key(style: &BoxStyle, shape_key: u64, font_key: u64) -> u64 {
    let mut key = fnv_bytes(0xcbf2_9ce4_8422_2325, &shape_key.to_le_bytes());
    key = fnv_bytes(key, &font_key.to_le_bytes());
    key = fnv_bytes(key, &style.flags.to_le_bytes());
    key = fnv_bytes(
        key,
        &[
            style.white_space as u8,
            style.word_break as u8,
            style.overflow_wrap as u8,
            style.line_break as u8,
            style.direction as u8,
        ],
    );
    key
}

/// A hash of everything `segment_events` reads: the flow, the events, their styles and the fonts.
fn para_key(
    quick: &Quick,
    text: &TextContext,
    boxes: &BoxTree,
    flow: &str,
    events: &[Event],
    base_rtl: bool,
) -> u64 {
    let mut key = 0xcbf2_9ce4_8422_2325;
    key = fnv_segment(key, flow.as_bytes());
    key = mix_key(key, u64::from(base_rtl));
    key = mix_key(key, u64::from(quick.rare_para));
    key = mix_key(key, u64::from(quick.punct_para));
    key = mix_key(key, u64::from(quick.cjk_para));
    key = mix_key(key, u64::from(quick.text_rtl));
    key = mix_key(key, u64::from(text.fonts.generation()));
    for event in events {
        match *event {
            Event::Text {
                start,
                len,
                style_id,
                qs,
                base,
                lang,
            } => {
                let (shift, group) = base.bits();
                key = mix_key(key, 1);
                key = mix_key(key, u64::from(lang));
                key = mix_key(key, u64::from(start));
                key = mix_key(key, u64::from(len));
                key = mix_key(key, u64::from(shift));
                key = mix_key(key, u64::from(group));
                key = mix_key(key, quick.style_list[qs as usize].key);
                let style = boxes.style_by_id(style_id);
                key = mix_key(key, u64::from(style.white_space as u8));
                key = mix_key(key, u64::from(style.overflow_wrap as u8));
            }
            Event::EdgeStart {
                width,
                opaque,
                base,
                over,
                under,
                ..
            } => {
                let (shift, group) = base.bits();
                key = mix_key(key, 2);
                key = mix_key(key, u64::from(opaque));
                key = mix_key(key, u64::from(width.to_bits()));
                key = mix_key(key, u64::from(over.to_bits()));
                key = mix_key(key, u64::from(under.to_bits()));
                key = mix_key(key, u64::from(shift));
                key = mix_key(key, u64::from(group));
            }
            Event::EdgeEnd { width, opaque, .. } => {
                key = mix_key(key, 3);
                key = mix_key(key, u64::from(opaque));
                key = mix_key(key, u64::from(width.to_bits()));
            }
            Event::Break => key = mix_key(key, 4),
            Event::Atomic(index) => {
                key = mix_key(key, 5);
                key = mix_key(key, u64::from(index));
                if let Some(atom) = quick.atomic_events.get(index as usize) {
                    let (shift, group) = atom.base.bits();
                    key = mix_key(key, u64::from(atom.width.to_bits()));
                    key = mix_key(key, u64::from(atom.over.to_bits()));
                    key = mix_key(key, u64::from(atom.under.to_bits()));
                    key = mix_key(key, u64::from(atom.line_height.to_bits()));
                    key = mix_key(key, u64::from(atom.break_after));
                    key = mix_key(key, u64::from(shift));
                    key = mix_key(key, u64::from(group));
                    key = mix_key(key, u64::from(atom.node.raw()));
                    key = mix_key(key, u64::from(atom.margin_left.to_bits()));
                    key = mix_key(key, u64::from(atom.baseline.to_bits()));
                }
            }
        }
    }
    key | u64::from(key == 0)
}

/// Identity of a paragraph's inputs that stay the same when only the width changes.
#[inline(never)]
fn para_ident(doc: &Document, style_hash: u64, nodes: &[NodeId], fonts: &FontRegistry) -> u64 {
    let mut key = 0xcbf2_9ce4_8422_2325;
    key = mix_key(key, doc as *const Document as usize as u64);
    key = mix_key(key, u64::from(doc.style_epoch()));
    key = mix_key(key, u64::from(doc.style_text_epoch()));
    key = mix_key(key, u64::from(fonts.generation()));
    key = mix_key(key, style_hash);
    key = mix_key(key, nodes_key(nodes));
    key | u64::from(key == 0)
}

/// Which rare facts a segment needs, worked out only on the rare path.
#[derive(Clone, Copy)]
struct RarePlan {
    clusters: bool,
    first: u8,
    last: u8,
    pair: bool,
}

impl RarePlan {
    const NONE: RarePlan = RarePlan {
        clusters: false,
        first: 0,
        last: 0,
        pair: false,
    };

    fn needs(self) -> bool {
        self.clusters || self.first != 0 || self.last != 0 || self.pair
    }
}

/// Clear the rare facts of the last item and work out what this segment needs.
#[cold]
#[inline(never)]
fn rare_plan(quick: &mut Quick, segment: &str, anywhere: bool, spacing_trim: bool) -> RarePlan {
    quick.rare_facts.clear();
    let clusters = anywhere && multi_char(segment);
    let (first, last, pair) = if spacing_trim {
        segment_punct(segment)
    } else {
        (0, 0, false)
    };
    RarePlan {
        clusters,
        first,
        last,
        pair,
    }
}

/// The rare table's facts of a segment the word table hit, or None when they are missing.
#[cold]
#[inline(never)]
fn rare_hit(
    quick: &mut Quick,
    boxes: &BoxTree,
    style_id: StyleId,
    segment: &str,
    anywhere: bool,
    spacing_trim: bool,
    key: u64,
    measured: (f32, f32, f32, f32, f32),
) -> Option<(f32, f32, f32, f32, f32)> {
    let plan = rare_plan(quick, segment, anywhere, spacing_trim);
    if !plan.needs() {
        quick.table_hits += 1;
        return Some(measured);
    }
    let rare = quick.table.rare.lookup(key)?;
    quick.table_hits += 1;
    let facts = &mut quick.rare_facts;
    facts.cluster_first = rare.first;
    facts.cluster_last = rare.last;
    facts.cluster_widest = if plan.clusters { rare.widest } else { -1.0 };
    facts.punct_first = plan.first;
    facts.punct_last = plan.last;
    facts.trim_cap = if plan.first != 0 || plan.last != 0 {
        boxes.style_by_id(style_id).font_size * 0.5
    } else {
        0.0
    };
    facts.trimmed = rare.trimmed;
    Some(measured)
}

/// A segment width from the table, or from the same shaping call that the full path uses.
#[inline(always)]
fn measure_segment(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &BoxTree,
    style: (StyleId, u32),
    segment: &str,
    trim: usize,
    context: ShapeContext<'_>,
    rare: bool,
) -> Option<(f32, f32, f32, f32, f32)> {
    measure_segment_in(
        quick, text, boxes, style, segment, trim, context, rare, false,
    )
}

/// The measure of a segment, with `known_ascii` skipping the ASCII scan of every byte.
fn measure_segment_in(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &BoxTree,
    style: (StyleId, u32),
    segment: &str,
    trim: usize,
    context: ShapeContext<'_>,
    rare: bool,
    known_ascii: bool,
) -> Option<(f32, f32, f32, f32, f32)> {
    let (style_id, qs_index) = style;
    let (level, face) = (quick.piece_level, quick.piece_face);
    let Some(qs) = quick.style_list.get_mut(qs_index as usize) else {
        return None;
    };
    let (font, weight) = match face {
        Some(face) => face,
        None => {
            let first_char = segment.chars().next().unwrap_or(' ');
            let code = first_char as usize;
            let picked = if code < 128 { qs.pick(code) } else { None };
            let (font, weight) = match picked {
                Some(pick) if pick.font != -2 => (pick.font, pick.weight),
                _ => resolve_pick_qs(qs, text, boxes, style_id, first_char),
            };
            if !known_ascii
                && !segment_is_ascii(segment.as_bytes())
                && !segment_same_face(qs, text, boxes, style_id, segment, font, weight)
            {
                return None;
            }
            (font, weight)
        }
    };
    let (anywhere, spacing_trim) = if rare {
        (qs.anywhere, qs.spacing_trim)
    } else {
        (false, false)
    };
    let generation = text.fonts.generation();
    let weight_bits = weight.to_bits();
    let (mut key, over, under, line_height) = if qs.key_cached
        && qs.key_gen == generation
        && qs.key_font == font as u32
        && qs.key_weight == weight_bits
    {
        (qs.key_prefix, qs.key_over, qs.key_under, qs.key_line_height)
    } else {
        cached_segment_key(qs, text, boxes, style_id, generation, font, weight_bits)
    };
    key = fnv_segment(key, segment.as_bytes());
    // The same bytes keep or drop their trailing spaces, depending on the white-space mode.
    key ^= (trim as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    if level != 0 || !context.before.is_empty() || !context.after.is_empty() {
        key = key_with_context(key, level, context);
    }
    key |= u64::from(key == 0);
    if let Some((width, trailing)) = quick.table.lookup(key) {
        if !rare {
            quick.table_hits += 1;
            return Some((width, trailing, over, under, line_height));
        }
        let measured = (width, trailing, over, under, line_height);
        if let Some(hit) = rare_hit(
            quick,
            boxes,
            style_id,
            segment,
            anywhere,
            spacing_trim,
            key,
            measured,
        ) {
            return Some(hit);
        }
    }
    quick.table_misses += 1;
    let (width, trailing) = measure_segment_miss(
        quick,
        text,
        boxes,
        style_id,
        qs_index,
        font,
        weight,
        segment,
        trim,
        context,
        key,
        level,
        rare,
        anywhere,
        spacing_trim,
    )?;
    Some((width, trailing, over, under, line_height))
}

/// Recompute the key prefix and extents of a style whose cached prefix is stale.
#[cold]
#[inline(never)]
fn cached_segment_key(
    qs: &mut QuickStyle,
    text: &mut TextContext,
    boxes: &BoxTree,
    style_id: StyleId,
    generation: u32,
    font: i32,
    weight_bits: u32,
) -> (u64, f32, f32, f32) {
    let font_key = font_key_of(font);
    let known = qs.metrics.iter().find(|entry| entry.0 == font_key).copied();
    let (over, under, line_height) = match known {
        Some((_, over, under, line_height)) => (over, under, line_height),
        None => segment_metrics(text, boxes.style_by_id(style_id), &mut qs.metrics, font_key),
    };
    qs.key_over = over;
    qs.key_under = under;
    qs.key_line_height = line_height;
    let shape_key = qs.shape_key;
    let key = key_prefix(qs, generation, shape_key, font, weight_bits);
    (key, over, under, line_height)
}

/// Whether every byte of a segment is ASCII, eight bytes at a time.
#[inline(never)]
fn segment_is_ascii(bytes: &[u8]) -> bool {
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let Ok(word) = <&[u8; 8]>::try_from(chunk) else {
            return false;
        };
        if u64::from_le_bytes(*word) & TRIM_HI != 0 {
            return false;
        }
    }
    tail_word(chunks.remainder()) & TRIM_HI == 0
}

/// Whether every character of a non-ASCII segment resolves to the face of its first one.
#[cold]
#[inline(never)]
fn segment_same_face(
    qs: &mut QuickStyle,
    text: &mut TextContext,
    boxes: &BoxTree,
    style_id: StyleId,
    segment: &str,
    font: i32,
    weight: f32,
) -> bool {
    for ch in segment.chars().skip(1) {
        let (other, other_weight) = resolve_pick_qs(qs, text, boxes, style_id, ch);
        if other != font || other_weight.to_bits() != weight.to_bits() {
            return false;
        }
    }
    true
}

/// FNV prefix of a style's key, recomputed when the font generation, face or weight changes.
#[cold]
#[inline(never)]
fn key_prefix(
    qs: &mut QuickStyle,
    generation: u32,
    shape_key: u64,
    font: i32,
    weight_bits: u32,
) -> u64 {
    let mut prefix = fnv_bytes(0xcbf2_9ce4_8422_2325, &generation.to_le_bytes());
    prefix = fnv_bytes(prefix, &shape_key.to_le_bytes());
    prefix = fnv_bytes(prefix, &font.to_le_bytes());
    prefix = fnv_bytes(prefix, &weight_bits.to_le_bytes());
    qs.key_cached = true;
    qs.key_gen = generation;
    qs.key_font = font as u32;
    qs.key_weight = weight_bits;
    qs.key_prefix = prefix;
    prefix
}

/// Fold the bidi level and the joined context of a segment into its table key.
#[cold]
#[inline(never)]
fn key_with_context(mut key: u64, level: u8, context: ShapeContext<'_>) -> u64 {
    if level != 0 {
        key = fnv_bytes(key, &[level]);
    }
    if !context.before.is_empty() || !context.after.is_empty() {
        key = fnv_segment(key, context.before.as_bytes());
        key = fnv_bytes(key, &[0xff]);
        key = fnv_segment(key, context.after.as_bytes());
        key = fnv_bytes(key, &[0xfe]);
    }
    key
}

/// Metrics of a font that the style has not measured yet.
#[cold]
#[inline(never)]
fn segment_metrics(
    text: &TextContext,
    style: &BoxStyle,
    metrics: &mut Vec<(u32, f32, f32, f32)>,
    font_key: u32,
) -> (f32, f32, f32) {
    let font_id = if font_key == 0 {
        None
    } else {
        FontId::from_index(font_key - 1)
    };
    let rounded = rounded_metrics(&text.fonts, font_id, style.font_size);
    let extents = leading_extents(&rounded, style);
    metrics.push((font_key, extents.over, extents.under, extents.line_height));
    (extents.over, extents.under, extents.line_height)
}

/// The metric-table key of a font id: 0 for no font, index + 1 otherwise.
#[inline]
fn font_key_of(font: i32) -> u32 {
    if font < 0 {
        0
    } else {
        font as u32 + 1
    }
}

/// Shape a segment that is not in the word table and keep its width there.
#[cold]
#[inline(never)]
fn measure_segment_miss(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &BoxTree,
    style_id: StyleId,
    qs_index: u32,
    font: i32,
    weight: f32,
    segment: &str,
    trim: usize,
    context: ShapeContext<'_>,
    key: u64,
    level: u8,
    rare: bool,
    anywhere: bool,
    spacing_trim: bool,
) -> Option<(f32, f32)> {
    let plan = if rare {
        rare_plan(quick, segment, anywhere, spacing_trim)
    } else {
        RarePlan::NONE
    };
    let clusters_wanted = plan.clusters;
    let (punct_first, punct_last, punct_pair) = (plan.first, plan.last, plan.pair);
    let needs_rare = plan.needs();
    let style = boxes.style_by_id(style_id);
    let generation = text.fonts.generation();
    let font_key = font_key_of(font);
    let font_id = if font_key == 0 {
        None
    } else {
        FontId::from_index(font_key - 1)
    };
    let (bytes, face) = font_id
        .and_then(|id| text.fonts.font_data(id))
        .unwrap_or((&[], 0));
    let font_blob = font_id
        .and_then(|id| text.fonts.font_blob(id))
        .map(|(blob, _)| blob);
    let Some(qs) = quick.style_list.get(qs_index as usize) else {
        return None;
    };
    let params = ShapeRunParams {
        font_id: font_id.map_or(0, FontId::index),
        font_generation: generation,
        font_bytes: bytes,
        font_blob,
        face_index: face,
        font_size_px: style.font_size,
        text: segment,
        source_offset: 0,
        is_rtl: level & 1 == 1,
        is_vertical: false,
        letter_spacing: style.letter_spacing(),
        word_spacing: style.word_spacing(),
        options: ShapeRunOptions {
            weight,
            optical_size: true,
            kerning: qs.kerning,
            ligatures: qs.ligatures,
        },
    };
    let features = &qs.features;
    if let Some(ascii) = quick.table.ascii.measure(
        &mut text.shaper,
        &params,
        features,
        trim,
        context,
        clusters_wanted,
        &mut quick.shaped,
    ) {
        let (width, trailing, first, last, widest) = ascii;
        let slot = needs_rare.then_some(RareSlot {
            key,
            first,
            last,
            widest,
            trimmed: 0.0,
        });
        store_measured(
            quick,
            key,
            width,
            trailing,
            slot,
            clusters_wanted,
            (0, 0),
            style.font_size,
        );
        return Some((width, trailing));
    }
    // The width table keeps this measurement, so leave the word out of the glyph cache.
    // A leading neutral space makes the joined context text hold whitespace, which the
    // shaper refuses to cache, and leaves the segment's own glyphs unchanged.
    let context = match neutral_space(&mut text.shaper, &params, context, features, segment) {
        Some(before) => ShapeContext {
            before,
            after: context.after,
        },
        None => context,
    };
    let glyph_mark = quick.shaped.glyphs.len();
    let run_mark = quick.shaped.runs.len();
    text.shaper
        .shape_run_in_context_with_features(params, context, features, &mut quick.shaped);
    let Some(runs) = quick.shaped.runs.get(run_mark..) else {
        return None;
    };
    let Some(glyphs) = quick.shaped.glyphs.get(glyph_mark..) else {
        return None;
    };
    let width: f32 = runs.iter().map(|run| run.advance).sum();
    let trimmed = if punct_pair {
        internal_trim(segment, glyphs, style.font_size, true)
    } else {
        0.0
    };
    let width = width - trimmed;
    let len = segment.len();
    let trailing = if trim < len {
        glyphs
            .iter()
            .filter(|glyph| {
                let cluster = glyph.cluster as usize;
                cluster >= trim && cluster < len
            })
            .map(|glyph| glyph.x_advance)
            .sum()
    } else {
        0.0
    };
    let (first, last, widest) =
        if needs_rare && (clusters_wanted || punct_first != 0 || punct_last != 0) {
            cluster_extents(runs, glyphs)
        } else {
            (0.0, 0.0, 0.0)
        };
    quick.shaped.glyphs.truncate(glyph_mark);
    quick.shaped.runs.truncate(run_mark);
    let slot = needs_rare.then_some(RareSlot {
        key,
        first,
        last,
        widest,
        trimmed,
    });
    store_measured(
        quick,
        key,
        width,
        trailing,
        slot,
        clusters_wanted,
        (punct_first, punct_last),
        style.font_size,
    );
    Some((width, trailing))
}

/// Keep a measured segment in the word and rare tables, with the rare facts it needs.
#[inline(never)]
fn store_measured(
    quick: &mut Quick,
    key: u64,
    width: f32,
    trailing: f32,
    rare: Option<RareSlot>,
    clusters_wanted: bool,
    punct: (u8, u8),
    font_size: f32,
) {
    quick.table.insert(Slot {
        key,
        width,
        trailing,
    });
    let Some(slot) = rare else {
        return;
    };
    quick.table.rare.insert(slot);
    let facts = &mut quick.rare_facts;
    facts.cluster_first = slot.first;
    facts.cluster_last = slot.last;
    facts.cluster_widest = if clusters_wanted { slot.widest } else { -1.0 };
    facts.punct_first = punct.0;
    facts.punct_last = punct.1;
    facts.trim_cap = if punct.0 != 0 || punct.1 != 0 {
        font_size * 0.5
    } else {
        0.0
    };
    facts.trimmed = slot.trimmed;
}

/// A single whitespace character that shapes apart from the first character of `text`.
/// Used as leading context so the shaper does not cache the measured segment.
fn neutral_space(
    shaper: &mut Shaper,
    params: &ShapeRunParams<'_>,
    context: ShapeContext<'_>,
    features: &ShapeFeatures,
    text: &str,
) -> Option<&'static str> {
    if !context.before.is_empty() || features != &ShapeFeatures::default() {
        return None;
    }
    let first_len = text.chars().next()?.len_utf8();
    let first = text.get(..first_len)?;
    const SPACES: [&str; 5] = [" ", "\t", "\u{00A0}", "\u{2003}", "\u{3000}"];
    SPACES
        .into_iter()
        .find(|space| !shaper.graphemes_interact(*params, space, first))
}

/// Arguments of `measure_segment` that the CJK handler passes from another module.
pub(super) struct Segment<'a, 'b> {
    pub(super) style_id: StyleId,
    pub(super) qs: u32,
    pub(super) text: &'a str,
    pub(super) trim: usize,
    pub(super) context: ShapeContext<'b>,
}

pub(super) fn measure_plain(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &BoxTree,
    segment: Segment<'_, '_>,
) -> Option<(f32, f32, f32, f32, f32)> {
    measure_segment(
        quick,
        text,
        boxes,
        (segment.style_id, segment.qs),
        segment.text,
        segment.trim,
        segment.context,
        false,
    )
}

fn multi_char(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some() && chars.next().is_some()
}

fn segment_punct(segment: &str) -> (u8, u8, bool) {
    if segment.is_ascii() {
        return (0, 0, false);
    }
    let mut chars = segment.chars();
    let first = chars.next().map_or(0, punct_code);
    let mut last = first;
    let mut prev = first;
    let mut pair = false;
    for ch in chars {
        let code = punct_code(ch);
        if prev != 0 && code != 0 {
            if let (Some(left), Some(right)) = (code_to_punct(prev), code_to_punct(code)) {
                pair |= trimmed_mark(left, right).is_some();
            }
        }
        prev = code;
        last = code;
    }
    (first, last, pair)
}

#[derive(Clone, Copy)]
struct TextItem {
    trailing: f32,
    kept_space: f32,
    visible: bool,
    break_after: bool,
    base: BaselineShift,
}

#[inline]
fn push_text_item(
    quick: &mut Quick,
    measured: (f32, f32, f32, f32, f32),
    item: TextItem,
    rare: bool,
) {
    let (width, _trailing, over, under, line_height) = measured;
    if rare && quick.rare_facts.has_item() {
        push_rare_item(quick);
    }
    quick.items.push(QItem {
        kind: Kind::Text,
        width,
        trailing: item.trailing,
        kept_space: item.kept_space,
        visible: item.visible,
        break_after: item.break_after,
        flags: 0,
        base: item.base,
        over,
        under,
        line_height,
    });
}

/// Push the item of a shaped breaker segment, so its growth path stays out of the loop.
#[inline(never)]
fn push_breaker_item(
    quick: &mut Quick,
    measured: (f32, f32, f32, f32, f32),
    item: TextItem,
    rare: bool,
) {
    push_text_item(quick, measured, item, rare);
}

/// Byte classes of the ASCII word scan: 0 bails, 1 is a word byte, 2 trailing punctuation,
/// 3 space.
const WORD_CLASS: [u8; 256] = {
    let mut table = [0u8; 256];
    let mut at = 0usize;
    while at < 256 {
        let byte = at as u8;
        table[at] = match byte {
            b' ' => 3,
            b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' | b'_' | b'\'' | b'"' => 1,
            b'.' | b',' | b';' | b':' | b')' | b']' | b'!' | b'?' => 2,
            _ => 0,
        };
        at += 1;
    }
    table
};

/// Whether the byte is one the word scan keeps inside a word.
#[inline]
const fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'\'' | b'"')
}

/// Whether the byte is safe trailing punctuation of a word.
#[inline]
const fn is_trail_punct(byte: u8) -> bool {
    matches!(byte, b'.' | b',' | b';' | b':' | b')' | b']' | b'!' | b'?')
}

/// The byte predicates and the word class table agree on every byte.
const _: () = {
    let mut at = 0usize;
    while at < 256 {
        let byte = at as u8;
        assert!(is_word_byte(byte) == (WORD_CLASS[at] == 1));
        assert!(is_trail_punct(byte) == (WORD_CLASS[at] == 2));
        at += 1;
    }
};

/// A 16-byte unaligned load; LLVM lowers `u64x2` of two little-endian words to `v128.load`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn load_v128(chunk: &[u8; 16]) -> core::arch::wasm32::v128 {
    let lo = u64::from_le_bytes([
        chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
    ]);
    let hi = u64::from_le_bytes([
        chunk[8], chunk[9], chunk[10], chunk[11], chunk[12], chunk[13], chunk[14], chunk[15],
    ]);
    core::arch::wasm32::u64x2(lo, hi)
}

/// Word byte classes by low nibble: a byte is a word byte when its nibble entries share a bit.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
const WORD_LO: [u8; 16] = [
    168, 248, 252, 248, 248, 248, 248, 252, 248, 248, 240, 80, 80, 80, 80, 112,
];

/// Word byte classes by high nibble, one bit per nibble below eight; the rest match nothing.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
const WORD_HI: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 0, 0, 0, 0, 0, 0, 0, 0];

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
const _: () = {
    let mut at = 0usize;
    while at < 256 {
        let byte = at as u8;
        let hit = (WORD_LO[(byte & 0x0f) as usize] & WORD_HI[(byte >> 4) as usize]) != 0;
        assert!(hit == (WORD_CLASS[at] == 1));
        at += 1;
    }
};

/// A 16-byte splat that stays in a register instead of being remade at each use.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn splat_byte(byte: u8) -> core::arch::wasm32::v128 {
    core::arch::wasm32::u8x16_splat(std::hint::black_box(byte))
}

/// A 16-byte table held in a register across a scan loop.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn table_v128(table: &[u8; 16]) -> core::arch::wasm32::v128 {
    let lo = u64::from_le_bytes([
        table[0], table[1], table[2], table[3], table[4], table[5], table[6], table[7],
    ]);
    let hi = u64::from_le_bytes([
        table[8], table[9], table[10], table[11], table[12], table[13], table[14], table[15],
    ]);
    core::arch::wasm32::u64x2(std::hint::black_box(lo), std::hint::black_box(hi))
}

/// The length of the leading run of word bytes of `bytes`.
#[inline]
fn word_run(bytes: &[u8]) -> usize {
    let mut at = 0usize;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        if bytes.len() >= 16 {
            use core::arch::wasm32::{
                u8x16_bitmask, u8x16_ne, u8x16_shr, u8x16_splat, u8x16_swizzle, v128_and,
            };
            let lo_table = table_v128(&WORD_LO);
            let hi_table = table_v128(&WORD_HI);
            let low_mask = splat_byte(0x0f);
            let zero = u8x16_splat(0);
            while at + 16 <= bytes.len() {
                let Some(slice) = bytes.get(at..at + 16) else {
                    break;
                };
                let Ok(chunk) = <&[u8; 16]>::try_from(slice) else {
                    break;
                };
                let value = load_v128(chunk);
                let lo = u8x16_swizzle(lo_table, v128_and(value, low_mask));
                let hi = u8x16_swizzle(hi_table, u8x16_shr(value, 4));
                let word = u8x16_ne(v128_and(lo, hi), zero);
                let run = u8x16_bitmask(word).trailing_zeros();
                at += run as usize;
                if run < 16 {
                    return at;
                }
            }
        }
    }
    while let Some(&byte) = bytes.get(at) {
        if !is_word_byte(byte) {
            break;
        }
        at += 1;
    }
    at
}

/// The offset of the first `needle` in `bytes`, or `bytes.len()`.
#[inline]
fn find_byte(bytes: &[u8], needle: u8) -> usize {
    let mut at = 0usize;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        if bytes.len() >= 16 {
            use core::arch::wasm32::{u8x16_bitmask, u8x16_eq};
            let target = splat_byte(needle);
            while at + 16 <= bytes.len() {
                let Some(slice) = bytes.get(at..at + 16) else {
                    break;
                };
                let Ok(chunk) = <&[u8; 16]>::try_from(slice) else {
                    break;
                };
                let bits = u8x16_bitmask(u8x16_eq(load_v128(chunk), target));
                if bits != 0 {
                    return at + bits.trailing_zeros() as usize;
                }
                at += 16;
            }
        }
    }
    while let Some(&byte) = bytes.get(at) {
        if byte == needle {
            break;
        }
        at += 1;
    }
    at
}

/// Where the word at the front of `bytes` ends, or `None` when a byte before the space is not a
/// word byte or safe trailing punctuation.
#[inline]
fn word_scan(bytes: &[u8]) -> Option<usize> {
    let at = word_run(bytes);
    let Some(&byte) = bytes.get(at) else {
        return Some(at);
    };
    if byte == b' ' {
        return Some(at);
    }
    let alnum_prev = at > 0
        && bytes
            .get(at - 1)
            .is_some_and(|byte| byte.is_ascii_alphanumeric());
    if !is_trail_punct(byte) || !alnum_prev {
        return None;
    }
    let mut end = at + 1;
    while let Some(&byte) = bytes.get(end) {
        if !is_trail_punct(byte) {
            break;
        }
        end += 1;
    }
    match bytes.get(end) {
        None => Some(end),
        Some(&b' ') => Some(end),
        Some(_) => None,
    }
}

fn text_event<'a>(flow: &'a str, events: &[Event], from: usize) -> Option<&'a str> {
    for event in &events[from..] {
        match *event {
            Event::Text { start, len, .. } => {
                let start = start as usize;
                return flow.get(start..start + len as usize);
            }
            Event::Break | Event::Atomic(_) => return None,
            _ => {}
        }
    }
    None
}

fn prev_text_event<'a>(flow: &'a str, events: &[Event], before: usize) -> Option<&'a str> {
    for event in events[..before].iter().rev() {
        match *event {
            Event::Text { start, len, .. } => {
                let start = start as usize;
                return flow.get(start..start + len as usize);
            }
            Event::Break | Event::Atomic(_) => return None,
            _ => {}
        }
    }
    None
}

/// The most non-ASCII boundary probes kept in `Quick`, each one skipping an ICU call.
const MAX_BOUNDARY_CACHE: usize = 256;

/// A boundary probe and its line-breaking config, as the key of the boundary cache.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct BoundaryKey {
    probe: [u8; 16],
    len: u8,
    boundary: u8,
    cfg: u32,
}

/// Whether a break is allowed at the end of `source`, as `boundary_break_after` finds it.
pub(super) fn boundary_break(
    quick: &mut Quick,
    flow: &str,
    events: &[Event],
    index: usize,
    source: &str,
    cfg: LineBreakConfig,
) -> bool {
    if !cfg.white_space.allows_wrap() {
        return false;
    }
    if source.is_empty() {
        return false;
    }
    let next = text_event(flow, events, index + 1);
    let Some(next) = next else {
        return source.ends_with(' ');
    };
    if next.is_empty() {
        return source.ends_with(' ');
    }
    let default_cfg = cfg.word_break != WordBreak::BreakAll
        && cfg.line_break != LineBreakStrictnessMode::Anywhere
        && cfg.white_space != WhiteSpaceMode::BreakSpaces;
    let last = source.as_bytes()[source.len() - 1];
    let next_bytes = next.as_bytes();
    let first = next_bytes[0];
    let second = next_bytes.get(1).copied();
    if default_cfg
        && last.is_ascii()
        && first.is_ascii()
        && second.is_none_or(|byte| byte.is_ascii())
    {
        let before = if source.len() >= 2 {
            let byte = source.as_bytes()[source.len() - 2];
            if !byte.is_ascii() {
                return fallback_boundary_break(quick, flow, events, index, source, next, cfg);
            }
            byte
        } else {
            match prev_text_event(flow, events, index).and_then(|prev| prev.as_bytes().last()) {
                Some(&byte) if byte.is_ascii() => byte,
                Some(_) => {
                    return fallback_boundary_break(quick, flow, events, index, source, next, cfg);
                }
                None => 0,
            }
        };
        return ascii_break_between(before, last, first);
    }
    fallback_boundary_break(quick, flow, events, index, source, next, cfg)
}

/// A boundary break for a probe that holds non-ASCII text or a non-default config, cached.
#[inline(never)]
fn fallback_boundary_break(
    quick: &mut Quick,
    flow: &str,
    events: &[Event],
    index: usize,
    source: &str,
    next: &str,
    cfg: LineBreakConfig,
) -> bool {
    let mut buf = [0u8; 16];
    let mut len = 0usize;
    let mut tail = source.chars().rev();
    let last = tail.next();
    let previous = tail
        .next()
        .or_else(|| prev_text_event(flow, events, index).and_then(|prev| prev.chars().next_back()));
    for ch in [previous, last].into_iter().flatten() {
        len += ch.encode_utf8(&mut buf[len..]).len();
    }
    let boundary = len;
    for ch in next.chars().take(2) {
        if len + ch.len_utf8() <= buf.len() {
            len += ch.encode_utf8(&mut buf[len..]).len();
        }
    }
    let cfg_key = (cfg.word_break as u32)
        | ((cfg.line_break as u32) << 8)
        | ((cfg.white_space as u32) << 16)
        | (u32::from(cfg.ja_zh_locale) << 24);
    let key = BoundaryKey {
        probe: buf,
        len: len as u8,
        boundary: boundary as u8,
        cfg: cfg_key,
    };
    if let Some(&result) = quick.boundary_cache.get(&key) {
        return result;
    }
    let probe = std::str::from_utf8(&buf[..len]).unwrap_or("");
    quick.probe_breaks.clear();
    line_break_opportunities_configured(probe, probe.is_ascii(), cfg, &mut quick.probe_breaks);
    let result = quick
        .probe_breaks
        .iter()
        .any(|item| item.byte_offset as usize == boundary && !item.mandatory && !item.soft_hyphen);
    if quick.boundary_cache.len() < MAX_BOUNDARY_CACHE {
        quick.boundary_cache.insert(key, result);
    }
    result
}

/// Bytes that may break before an opening bracket, from `bidi_segment`'s ASCII table.
const ASCII_BEFORE_OPEN: [u8; 19] = *b"!\"#%&)*+,.:;=>\\]|}~";

/// Whether the ASCII line-break table allows a non-mandatory break between `prev` and `next`,
/// with `before` the byte in front of `prev` (zero when there is none). Mirrors
/// `bidi_segment`'s ASCII rule for the default line-breaking config.
fn ascii_break_between(before: u8, prev: u8, next: u8) -> bool {
    if matches!(next, b' ' | b'\t' | b'\n' | b'\r') {
        return false;
    }
    if matches!(prev, b' ' | b'\t') {
        return true;
    }
    if matches!(prev, b'-' | b'?') {
        if prev == b'-' {
            if next.is_ascii_digit() {
                return before.is_ascii_alphanumeric();
            }
            if matches!(
                next,
                b'!' | b'$' | b')' | b',' | b'.' | b'/' | b':' | b';' | b'?' | b']' | b'}'
            ) {
                return false;
            }
            return true;
        }
        return !matches!(
            next,
            b'!' | b'"' | b'\'' | b')' | b',' | b'.' | b'/' | b':' | b';' | b'?' | b']' | b'}'
        );
    }
    if ASCII_BEFORE_OPEN.contains(&prev) {
        return matches!(next, b'(' | b'<' | b'[' | b'{');
    }
    false
}

/// Whether overflow-wrap needs a word cut, or anywhere changes min-content widths.
#[inline(never)]
pub(super) fn overflow_refused(quick: &Quick, style: &BoxStyle, inline: f32) -> bool {
    items_overflow(&quick.items, &quick.rare, style, inline)
}

#[inline(never)]
fn items_overflow(items: &[QItem], rare: &[RareItem], style: &BoxStyle, inline: f32) -> bool {
    match style.overflow_wrap {
        OverflowWrap::Normal => false,
        OverflowWrap::Anywhere | OverflowWrap::BreakWord => {
            if rare.is_empty() {
                return items
                    .iter()
                    .any(|item| item.kind == Kind::Text && item.width > inline);
            }
            let mut rare_index = 0usize;
            for (index, item) in items.iter().enumerate() {
                let mut trimmed = 0.0;
                if rare
                    .get(rare_index)
                    .is_some_and(|entry| entry.index as usize == index)
                {
                    trimmed = rare[rare_index].trimmed;
                    rare_index += 1;
                }
                if item.kind == Kind::Text && item.width + trimmed > inline {
                    return true;
                }
            }
            false
        }
    }
}

impl QItem {
    fn trail_after(&self, width: f32, tail: f32) -> f32 {
        self.trailing
            + if width > 0.0 && self.kept_space >= width {
                tail
            } else {
                0.0
            }
    }
}

#[inline]
pub(super) fn push_item(quick: &mut Quick, item: QItem) {
    quick.items.push(item);
}

fn piece_index(pieces: &[Piece], node: NodeId, after: bool) -> Option<u32> {
    pieces
        .iter()
        .position(|piece| piece.node == node && piece.after == after)
        .map(|index| index as u32)
}

/// A kept newline: it has no width, ends the line also when wrapping is off, and makes a line
/// even when that is empty. Like the full path's empty break item it adds no metrics; `over`
/// and `under` are its break metrics, which a quirks-mode line without visible content uses.
#[inline]
pub(super) fn newline_item(over: f32, under: f32) -> QItem {
    QItem {
        kind: Kind::Break,
        width: 0.0,
        trailing: 0.0,
        kept_space: 0.0,
        visible: true,
        break_after: false,
        flags: 0,
        base: BaselineShift::default(),
        over,
        under,
        line_height: 0.0,
    }
}

/// The paragraph that `find` lays out.
#[derive(Clone, Copy)]
pub(super) struct Para<'a> {
    pub(super) doc: &'a Document,
    pub(super) style: &'a BoxStyle,
    /// Where the computed style of the block is.
    pub(super) style_addr: usize,
    pub(super) text_style: StyleId,
    pub(super) nodes: &'a [NodeId],
    pub(super) inline: f32,
    /// The block whose `::before` and `::after` are in `pieces`.
    pub(super) container: Option<NodeId>,
    pub(super) pieces: &'a [Piece],
    /// The caller's buffer that the pieces point into.
    pub(super) buffer: &'a str,
    pub(super) atomics: &'a [AtomicSpec],
}

#[derive(Clone, Copy)]
pub(super) struct Walk<'a> {
    pub(super) doc: &'a Document,
    pub(super) nodes: &'a [NodeId],
    pub(super) text_style: StyleId,
    pub(super) text_qs: u32,
    pub(super) inline: f32,
    pub(super) container: Option<NodeId>,
    pub(super) pieces: &'a [Piece],
    pub(super) buffer: &'a str,
    pub(super) atomics: &'a [AtomicSpec],
    pub(super) base_rtl: bool,
}

/// Whether the language of `node` starts with `ja` or `zh`, without lowercasing.
fn lang_is_ja_zh_at(doc: &Document, node: NodeId) -> bool {
    let Some(lang) = node_language(Some(doc), Some(node)) else {
        return false;
    };
    let bytes = lang.as_bytes();
    if bytes.len() < 2 {
        return false;
    }
    let first = bytes[0].to_ascii_lowercase();
    let second = bytes[1].to_ascii_lowercase();
    matches!((first, second), (b'j', b'a') | (b'z', b'h'))
}

/// Whether a preserved whitespace run holds a tab, which the quick path leaves to the full path.
#[cold]
#[inline(never)]
fn tab_refused(raw: &str) -> bool {
    raw.as_bytes().contains(&b'\t')
}

/// The language tag of a text event that needs CJK or non-ASCII language handling.
#[cold]
#[inline(never)]
fn text_lang(quick: &mut Quick, doc: &Document, node: NodeId, cjk: bool, raw: &str) -> u8 {
    quick.cjk_para |= cjk;
    if cjk {
        0x80 | quick_cjk::lang_kind(doc, node)
    } else if !raw.is_ascii() && lang_is_ja_zh_at(doc, node) {
        0x40
    } else {
        0
    }
}

/// Append one text run to `flow` and push its event. `node` is None for generated content.
#[inline(never)]
fn push_text_run(
    quick: &mut Quick,
    doc: &Document,
    flow: &mut String,
    events: &mut Vec<Event>,
    raw: &str,
    style_id: StyleId,
    qs: u32,
    base: BaselineShift,
    node: Option<NodeId>,
) -> Result<(), u8> {
    let ascii = raw.is_ascii();
    let (simple, pair, last_punct, cjk) =
        simple_text(raw, ascii, quick.text_prev_punct, &mut quick.text_rtl);
    quick.text_prev_punct = last_punct;
    if !simple {
        return Err(R_WORD_NONASCII);
    }
    let (anywhere, white_space) = {
        let qs_style = &quick.style_list[qs as usize];
        (qs_style.anywhere, qs_style.white_space)
    };
    quick.rare_para |= anywhere;
    quick.punct_para |= pair;
    let trims = !quick.text_seen || quick.text_prior_space;
    let start = flow.len();
    let tab_refused_fn: fn(&str) -> bool = tab_refused;
    if !white_space.collapses_spaces() && std::hint::black_box(tab_refused_fn)(raw) {
        return Err(R_TAB);
    }
    collapse_whitespace_into_ascii_flag(raw, white_space, trims, flow);
    let len = flow.len() - start;
    if len == 0 {
        return Ok(());
    }
    quick.text_prior_space = flow.ends_with(' ');
    quick.text_seen = true;
    let lang = match node {
        Some(node) if cjk || !ascii => text_lang(quick, doc, node, cjk, raw),
        _ => 0,
    };
    events.push(Event::Text {
        start: u32::try_from(start).unwrap_or(u32::MAX),
        len: u32::try_from(len).unwrap_or(u32::MAX),
        style_id,
        qs,
        base,
        lang,
    });
    Ok(())
}

/// The shift of a child box whose vertical-align is not the baseline.
#[cold]
#[inline(never)]
fn child_shift(
    quick: &mut Quick,
    base: BaselineShift,
    valign: VerticalAlign,
    extents: BoxExtents,
    parent_qs: u32,
) -> BaselineShift {
    let parent = &quick.style_list[parent_qs as usize];
    let metrics = ParentMetrics {
        ascent: parent.ascent,
        descent: parent.descent,
        x_height: parent.x_height,
        font_size: parent.font_size,
    };
    quick.alignment.child(base, valign, extents, || metrics)
}

/// The closing edge of an inline element.
#[cold]
#[inline(never)]
fn exit_frame(
    quick: &mut Quick,
    boxes: &BoxTree,
    flow: &mut String,
    events: &mut Vec<Event>,
    style_id: StyleId,
    qs_index: u32,
    emit: bool,
    code: u8,
    inline: f32,
    node: Option<NodeId>,
) {
    let close = close_text(code);
    if !close.is_empty() {
        quick.bidi_open.pop();
        flow.push_str(close);
    }
    if !emit {
        return;
    }
    let style = boxes.style_by_id(style_id);
    let (ascent, descent) = {
        let qs = &quick.style_list[qs_index as usize];
        (qs.ascent, qs.descent)
    };
    let edge = inline_edge(None, style, inline, false, 0.0, 0.0, ascent, descent, false);
    events.push(Event::EdgeEnd {
        width: edge.width,
        opaque: edge.width != 0.0 || edge.margin != 0.0,
        node,
    });
}

/// A generated `::before` or `::after` piece of an inline element.
#[cold]
#[inline(never)]
fn piece_frame(
    quick: &mut Quick,
    doc: &Document,
    text: &TextContext,
    boxes: &mut BoxTree,
    pieces: &[Piece],
    buffer: &str,
    flow: &mut String,
    events: &mut Vec<Event>,
    index: u32,
    base: BaselineShift,
    parent_qs: u32,
) -> Result<(), u8> {
    let Some(piece) = pieces.get(index as usize) else {
        return Ok(());
    };
    let Some(style_id) = boxes.style_id_for_computed(piece.style) else {
        return Err(R_ELEMENT);
    };
    let style_addr = piece.style;
    let qs_index = ensure_style(
        quick,
        boxes,
        style_addr,
        |_| style_id,
        &text.fonts,
        R_INLINE_STYLE,
    )?;
    let (extents, valign) = {
        let qs = &quick.style_list[qs_index as usize];
        (qs.extents, boxes.style_by_id(style_id).vertical_align)
    };
    let child_base = if matches!(valign, VerticalAlign::Baseline) {
        base
    } else {
        child_shift(quick, base, valign, extents, parent_qs)
    };
    let raw = buffer
        .get(piece.start as usize..piece.end as usize)
        .unwrap_or("");
    quick.text_bytes += raw.len() as u64;
    if raw.is_empty() {
        return Ok(());
    }
    push_text_run(
        quick, doc, flow, events, raw, style_id, qs_index, child_base, None,
    )
}

/// A `<br>` element, which ends the line also when wrapping is off.
#[cold]
#[inline(never)]
fn break_node(
    quick: &mut Quick,
    boxes: &mut BoxTree,
    doc: &Document,
    node: NodeId,
    flow: &mut String,
    events: &mut Vec<Event>,
) -> Result<(), u8> {
    let Some((style_id, _, _)) = element_style(boxes, doc, node) else {
        return Err(R_ELEMENT);
    };
    if boxes.style_by_id(style_id).clear != ClearSide::None {
        return Err(R_BREAK);
    }
    events.push(Event::Break);
    // The full path keeps a newline in its collapsed text, and it is a
    // paragraph separator for the bidi runs around it.
    flow.push('\n');
    for open in &quick.bidi_open {
        flow.push_str(open);
    }
    quick.text_seen = false;
    quick.text_prior_space = false;
    Ok(())
}

/// An atomic inline box, one item with its own margins and baseline.
#[cold]
#[inline(never)]
fn push_atomic_event(
    quick: &mut Quick,
    events: &mut Vec<Event>,
    spec: &AtomicSpec,
    node: NodeId,
    base: BaselineShift,
    parent_qs: u32,
) {
    let (width, over, under, line_height) = atomic_metrics(spec);
    let break_after = quick.style_list[parent_qs as usize]
        .white_space
        .allows_wrap();
    quick.atomic_events.push(AtomicEvent {
        width,
        over,
        under,
        line_height,
        base,
        break_after,
        node,
        margin_left: spec.margins.left,
        baseline: spec.baseline,
    });
    events.push(Event::Atomic(quick.atomic_events.len() as u32 - 1));
    quick.text_seen = true;
    quick.text_prior_space = false;
}

/// Push the frames of one inline element and its edges, keeping `collect_events` small.
#[cold]
#[inline(never)]
fn enter_element(
    quick: &mut Quick,
    doc: &Document,
    text: &TextContext,
    boxes: &mut BoxTree,
    inline: f32,
    flow: &mut String,
    events: &mut Vec<Event>,
    node: NodeId,
    base: BaselineShift,
    parent_qs: u32,
    pieces: &[Piece],
    atomics: &[AtomicSpec],
    has_atomics: bool,
    next_atomic: &mut usize,
) -> Result<(), u8> {
    let Some(el) = doc.element(node) else {
        return Ok(());
    };
    if has_atomics && *next_atomic < atomics.len() && atomics[*next_atomic].node == node {
        let spec = &atomics[*next_atomic];
        *next_atomic += 1;
        push_atomic_event(quick, events, spec, node, base, parent_qs);
        return Ok(());
    }
    if &*el.local_name == "br" {
        return break_node(quick, boxes, doc, node, flow, events);
    }
    if !el.ns.is_html() || el.shadow_root().is_some() {
        return Err(R_ELEMENT);
    }
    let Some((style_id, style_addr, ub)) = element_style(boxes, doc, node) else {
        return Err(R_ELEMENT);
    };
    let display = boxes.style_by_id(style_id).display;
    if display == DisplayMode::None {
        return Ok(());
    }
    if display != DisplayMode::Inline {
        return Err(R_ELEMENT);
    }
    let qs_index = ensure_style(
        quick,
        boxes,
        style_addr,
        |_| style_id,
        &text.fonts,
        R_INLINE_STYLE,
    )?;
    let (extents, valign, ascent, descent) = {
        let qs = &quick.style_list[qs_index as usize];
        let style = boxes.style_by_id(style_id);
        (qs.extents, style.vertical_align, qs.ascent, qs.descent)
    };
    let child_base = if matches!(valign, VerticalAlign::Baseline) {
        base
    } else {
        child_shift(quick, base, valign, extents, parent_qs)
    };
    let style = boxes.style_by_id(style_id);
    let skip_edges = &*el.local_name == "li" && !style.has_inline_edges();
    if !skip_edges && !fixed_inline_edges(style) {
        return Err(R_INLINE_STYLE);
    }
    let (open, close) = if skip_edges {
        ("", "")
    } else {
        bidi_wrap(ub, style.direction)
    };
    if !skip_edges {
        let edge = inline_edge(
            Some(node),
            style,
            inline,
            true,
            0.0,
            0.0,
            ascent,
            descent,
            false,
        );
        events.push(Event::EdgeStart {
            width: edge.width,
            opaque: edge.width != 0.0 || edge.margin != 0.0,
            base: child_base,
            over: extents.over,
            under: extents.under,
            node: Some(node),
            ascent,
            descent,
        });
    }
    if !open.is_empty() {
        quick.bidi_open.push(open);
        flow.push_str(open);
    }
    quick.stack.push(Frame::Exit(
        style_id,
        qs_index,
        !skip_edges,
        close_code(close),
        Some(node),
    ));
    if !pieces.is_empty() {
        if let Some(index) = piece_index(pieces, node, true) {
            quick.stack.push(Frame::Piece(index, child_base, qs_index));
        }
    }
    quick.children.clear();
    push_flat_children(doc, node, &mut quick.children);
    for &child in quick.children.iter().rev() {
        quick
            .stack
            .push(Frame::Enter(child, style_id, qs_index, child_base));
    }
    if !pieces.is_empty() {
        if let Some(index) = piece_index(pieces, node, false) {
            quick.stack.push(Frame::Piece(index, child_base, qs_index));
        }
    }
    Ok(())
}

/// Walk the nodes and fill `flow` and `events`. Returns the text bytes that it read.
pub(super) fn collect_events(
    quick: &mut Quick,
    text: &TextContext,
    boxes: &mut BoxTree,
    walk: &Walk<'_>,
    flow: &mut String,
    events: &mut Vec<Event>,
) -> Result<u64, u8> {
    let Walk {
        doc,
        nodes,
        text_style,
        text_qs,
        inline,
        container,
        pieces,
        buffer,
        atomics,
        base_rtl,
    } = *walk;
    let has_atomics = !atomics.is_empty();
    let mut next_atomic = 0usize;
    flow.clear();
    events.clear();
    quick.rare_para = false;
    quick.punct_para = false;
    quick.cjk_para = false;
    quick.text_rtl = false;
    quick.text_bytes = 0;
    quick.text_seen = false;
    quick.text_prior_space = false;
    quick.text_prev_punct = None;
    quick.bidi_open.clear();
    if has_atomics {
        quick.atomic_events.clear();
    }
    quick.alignment.clear();
    quick.stack.clear();
    // The block's own `::after` comes after every node, and its `::before` before every node.
    for (index, piece) in pieces.iter().enumerate() {
        if Some(piece.node) == container && piece.after {
            quick.stack.push(Frame::Piece(
                index as u32,
                BaselineShift::default(),
                text_qs,
            ));
        }
    }
    for &node in nodes.iter().rev() {
        quick.stack.push(Frame::Enter(
            node,
            text_style,
            text_qs,
            BaselineShift::default(),
        ));
    }
    for (index, piece) in pieces.iter().enumerate().rev() {
        if Some(piece.node) == container && !piece.after {
            quick.stack.push(Frame::Piece(
                index as u32,
                BaselineShift::default(),
                text_qs,
            ));
        }
    }
    while let Some(frame) = quick.stack.pop() {
        match frame {
            Frame::Exit(style_id, qs_index, emit, code, node) => {
                exit_frame(
                    quick, boxes, flow, events, style_id, qs_index, emit, code, inline, node,
                );
            }
            Frame::Piece(index, base, parent_qs) => {
                piece_frame(
                    quick, doc, text, boxes, pieces, buffer, flow, events, index, base, parent_qs,
                )?;
            }
            Frame::Enter(node, parent_style, parent_qs, base) => {
                let Some(links) = doc.links(node) else {
                    continue;
                };
                match links.kind {
                    NodeKind::Text => {
                        let raw = doc.text(node).unwrap_or("");
                        quick.text_bytes += raw.len() as u64;
                        if raw.is_empty() {
                            continue;
                        }
                        push_text_run(
                            quick,
                            doc,
                            flow,
                            events,
                            raw,
                            parent_style,
                            parent_qs,
                            base,
                            Some(node),
                        )?;
                    }
                    NodeKind::Element => {
                        enter_element(
                            quick,
                            doc,
                            text,
                            boxes,
                            inline,
                            flow,
                            events,
                            node,
                            base,
                            parent_qs,
                            pieces,
                            atomics,
                            has_atomics,
                            &mut next_atomic,
                        )?;
                    }
                    _ => {}
                }
            }
        }
    }
    if (base_rtl || quick.text_rtl) && has_atomics {
        return Err(R_WORD_NONASCII);
    }
    Ok(quick.text_bytes)
}

/// Turn the events into items: words split at spaces with SIMD, other ASCII text by the breaker.
#[derive(Clone, Copy)]
struct PrevText {
    start: u32,
    len: u32,
    style_id: StyleId,
    qs: u32,
    font: i32,
    weight: f32,
}

pub(super) fn word_start_before(source: &str, at: usize) -> bool {
    source[..at]
        .chars()
        .next_back()
        .is_none_or(|ch| !ch.is_alphanumeric())
}

pub(super) fn transform_segment<'a>(
    style: &BoxStyle,
    on: bool,
    segment: &'a str,
    word_start: bool,
    out: &'a mut String,
) -> Result<&'a str, u8> {
    if !on {
        return Ok(segment);
    }
    match transform_text_for_style(segment, style, word_start) {
        Some((text, map)) if map.is_none() && text.len() == segment.len() => {
            out.clear();
            out.push_str(&text);
            Ok(out.as_str())
        }
        _ => Err(R_WORD_NONASCII),
    }
}

/// Copy the items of a cached paragraph range into the working buffers.
fn load_para_items(quick: &mut Quick, range: ParaRange) -> bool {
    let (items_span, rare_span, atomics_span) = (range.items(), range.rare(), range.atomics());
    let (items_start, items_len) = (items_span.start(), items_span.len());
    let (rare_start, rare_len) = (rare_span.start(), rare_span.len());
    let (atomics_start, atomics_len) = (atomics_span.start(), atomics_span.len());
    let Some(kinds) = quick.table.para_variants.slots() else {
        return false;
    };
    let rare = quick.table.para_rare.get(rare_start..rare_start + rare_len);
    let atomics = quick
        .table
        .para_atomics
        .get(atomics_start..atomics_start + atomics_len);
    let items_fit = quick.table.para_items.fits(items_start, items_len);
    let (true, Some(rare), Some(atomics)) = (items_fit, rare, atomics) else {
        return false;
    };
    quick.items.clear();
    quick.items.reserve(items_len);
    let mut done = 0usize;
    while done < items_len {
        let Some((chunk, from, count)) = quick
            .table
            .para_items
            .run(items_start + done, items_len - done)
        else {
            break;
        };
        for at in from..from + count {
            let item = &chunk[at];
            let meta = item.meta();
            let variant = &kinds[usize::from(item.variant()) & PARA_VARIANT_MASK];
            let trailing = f32::from_bits(variant.trail);
            quick.items.push(QItem {
                kind: kind_from_code(meta & 7),
                width: item.width,
                trailing,
                kept_space: if meta & 32 != 0 { trailing } else { 0.0 },
                visible: meta & 8 != 0,
                break_after: meta & 16 != 0,
                flags: 0,
                base: BaselineShift::from_bits(variant.shift, variant.group),
                over: f32::from_bits(variant.over),
                under: f32::from_bits(variant.under),
                line_height: f32::from_bits(variant.line_height),
            });
        }
        done += count;
    }
    quick.rare.clear();
    quick.rare.extend_from_slice(rare);
    quick.atomics.clear();
    quick.atomics.extend_from_slice(atomics);
    true
}

/// Restore the quick flags of a cached paragraph's events.
#[inline(never)]
fn set_para_flags(quick: &mut Quick, flags: u8) {
    quick.rare_para = flags & PARA_RARE != 0;
    quick.punct_para = flags & PARA_PUNCT != 0;
    quick.cjk_para = flags & PARA_CJK != 0;
    quick.text_rtl = flags & PARA_RTL != 0;
    if quick.cjk_para {
        quick_cjk::trim_reset(quick);
    }
}

/// Load a cached paragraph by identity: its items, alignment groups and event flags.
#[inline(never)]
fn load_para_entry(quick: &mut Quick, range: ParaRange, flags: u8) -> bool {
    let align = range.align();
    let (start, len) = (align.start(), align.len());
    let end = match start.checked_add(len) {
        Some(end) if end <= quick.table.para_align.len() => end,
        _ => return false,
    };
    if !load_para_items(quick, range) {
        return false;
    }
    let groups = &quick.table.para_align[start..end];
    quick.alignment.clear();
    quick.alignment.restore(groups);
    set_para_flags(quick, flags);
    true
}

/// Break a cached paragraph's stored items at a new width without loading them into `items`.
#[inline(never)]
fn cached_lines(
    quick: &mut Quick,
    ident: u64,
    range: ParaRange,
    flags: u8,
    cached: Option<(u32, Lines)>,
    style: &BoxStyle,
    block_qs: u32,
    inline: f32,
    quirks: bool,
    floats: &mut Option<FloatBand<'_>>,
) -> Option<Lines> {
    let align = range.align();
    let (start, len) = (align.start(), align.len());
    let end = start.checked_add(len)?;
    let no_floats = floats.is_none();
    let bits = inline.to_bits();
    let reused = no_floats && cached.is_some_and(|(at, _)| at == bits);
    let lines = {
        let Quick {
            table,
            alignment,
            style_list,
            line_state,
            ..
        } = quick;
        let groups = table.para_align.get(start..end)?;
        alignment.clear();
        alignment.restore(groups);
        if reused {
            cached?.1
        } else {
            let view = ParaView::new(&table.para_items, &table.para_variants, range)?;
            let cfg = line_cfg(style, &style_list[block_qs as usize], inline, quirks);
            let plain = no_floats
                && range.atomics().len() == 0
                && groups.is_empty()
                && cfg.wrap
                && !cfg.break_word
                && !cfg.quirks
                && flags & PARA_PLAIN != 0;
            if plain {
                break_lines_para_plain(&view, &cfg, line_state)
            } else {
                break_lines(alignment, &view, &cfg, floats.take(), None, line_state)
            }
        }
    };
    if no_floats {
        let keep = quick.table.para_id.len() <= MAX_LINE_ENTRIES;
        quick.table.para_set_lines(ident, keep, bits, lines);
    }
    Some(lines)
}

pub(super) fn segment_events(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &BoxTree,
    flow: &str,
    events: &[Event],
    breaks: &mut Vec<BreakOpportunity>,
    base_rtl: bool,
) -> Result<(), u8> {
    let key = para_key(quick, text, boxes, flow, events, base_rtl);
    segment_events_keyed(
        quick,
        text,
        boxes,
        flow,
        events,
        breaks,
        base_rtl,
        Some(key),
    )
}

fn segment_events_keyed(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &BoxTree,
    flow: &str,
    events: &[Event],
    breaks: &mut Vec<BreakOpportunity>,
    base_rtl: bool,
    key: Option<u64>,
) -> Result<(), u8> {
    quick.last_para = None;
    if let Some(key) = key {
        if let Some(range) = quick.table.para_get(key) {
            if load_para_items(quick, range) {
                quick.last_para = Some(PackedRange::plain(range.items()));
                if quick.cjk_para {
                    quick_cjk::trim_reset(quick);
                }
                return Ok(());
            }
        }
    }
    let mut scratch = std::mem::take(&mut quick.scratch);
    let mut bidi = std::mem::take(&mut quick.bidi);
    let rare = quick.rare_para || quick.punct_para;
    let result = segment_events_inner(
        quick,
        text,
        boxes,
        flow,
        events,
        breaks,
        &mut scratch,
        &mut bidi,
        base_rtl,
        rare,
    );
    quick.scratch = scratch;
    quick.bidi = bidi;
    if result.is_ok() {
        quick.last_para = store_para_items(quick, key);
    }
    result
}

/// Trim the paragraph identity map after removals. The paragraph map only grows, so its
/// capacity already matches its length.
#[cold]
#[inline(never)]
fn shrink_para_id(table: &mut WordWidths) {
    crate::fc::measure_cache::shrink_map(&mut table.para_id);
}

/// Keep the segmented items of a paragraph in the table, out of the lookup path.
#[inline(never)]
fn store_para_items(quick: &mut Quick, key: Option<u64>) -> Option<PackedRange> {
    let groups = quick.alignment.groups();
    let range = quick
        .table
        .para_put(key, &quick.items, &quick.rare, &quick.atomics, groups);
    let shrink: fn(&mut WordWidths) = shrink_para_id;
    std::hint::black_box(shrink)(&mut quick.table);
    range
}

/// Record the facts of a rare item before its text item is pushed.
#[cold]
#[inline(never)]
fn push_rare_item(quick: &mut Quick) {
    let facts = quick.rare_facts;
    quick.has_punct |= facts.trim_cap > 0.0 && (facts.punct_first != 0 || facts.punct_last != 0);
    quick.rare.push(RareItem {
        index: quick.items.len() as u32,
        cluster_first: facts.cluster_first,
        cluster_last: facts.cluster_last,
        cluster_widest: facts.cluster_widest,
        punct_first: facts.punct_first,
        punct_last: facts.punct_last,
        trim_cap: facts.trim_cap,
        trimmed: facts.trimmed,
    });
}

const TRIM_LO: u64 = 0x0101_0101_0101_0101;
const TRIM_HI: u64 = 0x8080_8080_8080_8080;
const TRIM_LOW_BITS: u64 = 0x7f7f_7f7f_7f7f_7f7f;

#[inline]
fn is_trim_byte(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0c)
}

/// High bit of each byte lane set when that byte equals `byte`.
#[inline]
fn trim_byte_high(word: u64, byte: u8) -> u64 {
    let diff = word ^ (u64::from(byte) * TRIM_LO);
    let low = diff & TRIM_LOW_BITS;
    !((low.wrapping_add(TRIM_LOW_BITS)) | diff) & TRIM_HI
}

/// High bit of each byte lane set when that byte is collapsible whitespace.
#[inline]
fn trim_ws_high(word: u64) -> u64 {
    trim_byte_high(word, b' ')
        | trim_byte_high(word, b'\t')
        | trim_byte_high(word, b'\n')
        | trim_byte_high(word, b'\r')
        | trim_byte_high(word, 0x0c)
}

/// The byte length after stripping the trailing whitespace of `bytes[..end]`.
#[inline(never)]
fn trim_run_end(bytes: &[u8], end: usize) -> usize {
    let mut at = end;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{u8x16_bitmask, u8x16_eq, u8x16_splat, v128_or};
        let space = u8x16_splat(b' ');
        let tab = u8x16_splat(b'\t');
        let lf = u8x16_splat(b'\n');
        let cr = u8x16_splat(b'\r');
        let ff = u8x16_splat(0x0c);
        while at >= 16 {
            let Some(slice) = bytes.get(at - 16..at) else {
                break;
            };
            let Ok(chunk) = <&[u8; 16]>::try_from(slice) else {
                break;
            };
            let value = load_v128(chunk);
            let ws = v128_or(
                v128_or(u8x16_eq(value, space), u8x16_eq(value, tab)),
                v128_or(
                    v128_or(u8x16_eq(value, lf), u8x16_eq(value, cr)),
                    u8x16_eq(value, ff),
                ),
            );
            let bits = u32::from(u8x16_bitmask(ws));
            if bits != 0xffff {
                let nonws = !bits & 0xffff;
                return at - 16 + (31 - nonws.leading_zeros()) as usize + 1;
            }
            at -= 16;
        }
    }
    while at >= 8 {
        let Some(slice) = bytes.get(at - 8..at) else {
            break;
        };
        let Ok(chunk) = <&[u8; 8]>::try_from(slice) else {
            break;
        };
        let ws = trim_ws_high(u64::from_le_bytes(*chunk));
        if ws != TRIM_HI {
            let nonws = !ws & TRIM_HI;
            return at - 8 + (63 - nonws.leading_zeros()) as usize / 8 + 1;
        }
        at -= 8;
    }
    let Some(tail) = bytes.get(..at) else {
        return 0;
    };
    let ws = trim_ws_high(tail_word(tail));
    let nonws = !ws & TRIM_HI & ((1u64 << (at * 8)) - 1);
    if nonws == 0 {
        return 0;
    }
    ((63 - nonws.leading_zeros()) as usize / 8) + 1
}

/// Byte length of the segment without its trailing collapsible whitespace.
#[inline]
fn trim_segment(segment: &str, keep: bool, wrap: bool, break_spaces: bool) -> usize {
    if (keep && !wrap) || break_spaces {
        return segment.len();
    }
    let bytes = segment.as_bytes();
    let mut end = bytes.len();
    let Some(&last) = bytes.last() else {
        return end;
    };
    if !is_trim_byte(last) {
        return end;
    }
    end -= 1;
    let Some(&prev) = end.checked_sub(1).and_then(|at| bytes.get(at)) else {
        return end;
    };
    if !is_trim_byte(prev) {
        return end;
    }
    trim_run_end(bytes, end - 1)
}

/// Shape a CJK text event and return the font and weight of its last character.
#[cold]
#[inline(never)]
fn cjk_text_event(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &BoxTree,
    flow: &str,
    events: &[Event],
    index: usize,
    source: &str,
    style_id: StyleId,
    qs: u32,
    base: BaselineShift,
    before: Option<&str>,
    lang: u8,
    breaks: &mut Vec<BreakOpportunity>,
) -> Result<(i32, f32), u8> {
    let (_, font, weight) = quick_cjk::segment_text(
        quick,
        text,
        quick_cjk::Job {
            boxes,
            flow,
            events,
            index,
            source,
            style_id,
            qs,
            base,
            before,
            lang,
            breaks,
        },
    )?;
    Ok((font, weight))
}

/// One text event and the style settings its pieces share, for the fast path and the breaker.
#[derive(Clone, Copy)]
struct TextEvent<'a, 'b> {
    flow: &'a str,
    events: &'a [Event],
    index: usize,
    source: &'a str,
    style: &'b BoxStyle,
    style_id: StyleId,
    qs: u32,
    base: BaselineShift,
    before: Option<&'a str>,
    start: usize,
    cfg: LineBreakConfig,
    boundary: bool,
    transform: bool,
    keep: bool,
    wrap: bool,
    prewrap: bool,
    break_spaces: bool,
    rare: bool,
}

/// Whether every byte of the text is ASCII, out of the breaker's body.
#[inline(never)]
fn text_is_ascii(source: &str) -> bool {
    source.is_ascii()
}

/// Whether the text ends with a character that joins to the next piece.
#[inline(never)]
fn ends_joins_across(source: &str) -> bool {
    source.chars().next_back().is_some_and(joins_across)
}

/// The visible end of a mandatory break in a text that is not ASCII.
#[cold]
#[inline(never)]
fn visible_end_nonascii(source: &str, end: usize) -> usize {
    source
        .get(..end)
        .and_then(|head| head.char_indices().next_back())
        .map_or(end, |(offset, _)| offset)
}

/// The transformed text of one segment; only styles with text-transform take it.
#[cold]
#[inline(never)]
fn segment_transformed<'a>(
    style: &BoxStyle,
    source: &str,
    segment_start: usize,
    segment: &'a str,
    scratch: &'a mut String,
) -> Result<&'a str, u8> {
    transform_segment(
        style,
        true,
        segment,
        word_start_before(source, segment_start),
        scratch,
    )
}

/// The next piece that joins to the end of the event's last segment.
#[cold]
#[inline(never)]
fn segment_join_after<'a>(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &BoxTree,
    event: &TextEvent<'a, '_>,
    segment: &str,
) -> Option<&'a str> {
    let first = segment.chars().next().unwrap_or(' ');
    let (font, weight) = resolve_pick(quick, text, boxes, event.style_id, event.qs, first);
    join_after(
        quick,
        text,
        boxes,
        event.flow,
        event.events,
        event.index,
        (font, weight),
    )
}

/// Shape one bidi segment piece by piece; only paragraphs with runs take it.
#[cold]
#[inline(never)]
fn measure_bidi_segment(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &BoxTree,
    event: &TextEvent<'_, '_>,
    shaped: &str,
    trim: usize,
    context: ShapeContext<'_>,
    runs: &[BidiRun],
    segment_start: usize,
) -> Option<(f32, f32, f32, f32, f32)> {
    quick_rtl::measure(
        quick,
        text,
        boxes,
        event.style_id,
        event.qs,
        &quick_rtl::Bidi {
            text: shaped,
            trim,
            context,
            base: event.start as u32 + segment_start as u32,
            runs,
        },
    )
}

/// Push the item of a mandatory break.
#[inline(never)]
fn push_break_item(quick: &mut Quick, over: f32, under: f32) {
    quick.items.push(newline_item(over, under));
}

/// The first character of the segment at `at`, or of the whole text when it is None.
#[inline(never)]
fn segment_first_char(source: &str, at: Option<usize>) -> char {
    let tail = match at {
        Some(at) => &source[at..],
        None => source,
    };
    tail.chars().next().unwrap_or(' ')
}

/// Segment a text event by the breaker's break opportunities.
#[inline(never)]
fn segment_text_breaker(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &BoxTree,
    event: &TextEvent<'_, '_>,
    breaks: &mut Vec<BreakOpportunity>,
    scratch: &mut String,
    runs: &[BidiRun],
) -> Result<char, u8> {
    if !runs.is_empty() {
        return segment_text_breaker_runs(quick, text, boxes, event, breaks, scratch, runs);
    }
    let source = event.source;
    let source_len = source.len();
    let wrap = event.wrap;
    let rare = event.rare;
    let extents = quick.style_list[event.qs as usize].extents;
    let (break_over, break_under) = (extents.over, extents.under);
    breaks.clear();
    let ascii = text_is_ascii(source);
    // A single character has no internal break opportunity, so the ICU segmenter can skip it.
    if source.chars().nth(1).is_some() {
        line_break_opportunities_configured(source, ascii, event.cfg, breaks);
    }
    breaks.push(BreakOpportunity::new(
        u32::try_from(source_len).unwrap_or(u32::MAX),
        event.keep && source.ends_with('\n'),
    ));
    let last_break = breaks.len().saturating_sub(1);
    let source_joins = ends_joins_across(source);
    let white_space = event.style.white_space;
    let known_ascii = ascii && !event.transform;
    let mut segment_start = 0usize;
    let mut last_start: Option<usize> = None;
    let mut first_segment = true;
    for (br_index, br) in breaks.iter().copied().enumerate() {
        let end = (br.byte_offset as usize).min(source_len);
        if end < segment_start {
            continue;
        }
        let visible_end = if br.mandatory {
            if ascii {
                end.saturating_sub(1)
            } else {
                visible_end_nonascii(source, end)
            }
        } else {
            end
        };
        if visible_end > segment_start {
            let Some(segment) = source.get(segment_start..visible_end) else {
                continue;
            };
            let shaped = if event.transform {
                segment_transformed(event.style, source, segment_start, segment, scratch)?
            } else {
                segment
            };
            let break_after = if br.mandatory {
                false
            } else if br_index == last_break {
                event.boundary
            } else {
                wrap && !br.soft_hyphen
            };
            let after = if visible_end == source_len && source_joins {
                segment_join_after(quick, text, boxes, event, segment)
            } else {
                None
            };
            let context = ShapeContext {
                before: if first_segment {
                    event.before.unwrap_or("")
                } else {
                    ""
                },
                after: after.unwrap_or(""),
            };
            let trim = trim_segment(segment, event.keep, wrap, event.break_spaces);
            let measured = measure_segment_in(
                quick,
                text,
                boxes,
                (event.style_id, event.qs),
                shaped,
                trim,
                context,
                rare,
                known_ascii,
            )
            .ok_or(R_WORD_NONASCII)?;
            let trailing = measured.1;
            push_breaker_item(
                quick,
                measured,
                TextItem {
                    trailing: if br.mandatory { 0.0 } else { trailing },
                    kept_space: if event.prewrap { trailing } else { 0.0 },
                    visible: content(segment, white_space),
                    break_after,
                    base: event.base,
                },
                rare,
            );
            last_start = Some(segment_start);
            first_segment = false;
        }
        if br.mandatory {
            push_break_item(quick, break_over, break_under);
            first_segment = false;
        }
        segment_start = end;
    }
    Ok(segment_first_char(source, last_start))
}

/// Segment a text event whose bidi runs take the shaped measure path.
#[cold]
#[inline(never)]
fn segment_text_breaker_runs(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &BoxTree,
    event: &TextEvent<'_, '_>,
    breaks: &mut Vec<BreakOpportunity>,
    scratch: &mut String,
    runs: &[BidiRun],
) -> Result<char, u8> {
    let source = event.source;
    let source_len = source.len();
    let wrap = event.wrap;
    let rare = event.rare;
    let extents = quick.style_list[event.qs as usize].extents;
    let (break_over, break_under) = (extents.over, extents.under);
    breaks.clear();
    let ascii = text_is_ascii(source);
    if source.chars().nth(1).is_some() {
        line_break_opportunities_configured(source, ascii, event.cfg, breaks);
    }
    breaks.push(BreakOpportunity::new(
        u32::try_from(source_len).unwrap_or(u32::MAX),
        event.keep && source.ends_with('\n'),
    ));
    let last_break = breaks.len().saturating_sub(1);
    let source_joins = ends_joins_across(source);
    let white_space = event.style.white_space;
    let mut segment_start = 0usize;
    let mut last_start: Option<usize> = None;
    let mut first_segment = true;
    for (br_index, br) in breaks.iter().copied().enumerate() {
        let end = (br.byte_offset as usize).min(source_len);
        if end < segment_start {
            continue;
        }
        let visible_end = if br.mandatory {
            if ascii {
                end.saturating_sub(1)
            } else {
                visible_end_nonascii(source, end)
            }
        } else {
            end
        };
        if visible_end > segment_start {
            let Some(segment) = source.get(segment_start..visible_end) else {
                continue;
            };
            let shaped = if event.transform {
                segment_transformed(event.style, source, segment_start, segment, scratch)?
            } else {
                segment
            };
            let break_after = if br.mandatory {
                false
            } else if br_index == last_break {
                event.boundary
            } else {
                wrap && !br.soft_hyphen
            };
            let after = if visible_end == source_len && source_joins {
                segment_join_after(quick, text, boxes, event, segment)
            } else {
                None
            };
            if after.is_some() {
                return Err(R_WORD_NONASCII);
            }
            let context = ShapeContext {
                before: if first_segment {
                    event.before.unwrap_or("")
                } else {
                    ""
                },
                after: after.unwrap_or(""),
            };
            let trim = trim_segment(segment, event.keep, wrap, event.break_spaces);
            let measured = measure_bidi_segment(
                quick,
                text,
                boxes,
                event,
                shaped,
                trim,
                context,
                runs,
                segment_start,
            )
            .ok_or(R_WORD_NONASCII)?;
            let trailing = measured.1;
            push_breaker_item(
                quick,
                measured,
                TextItem {
                    trailing: if br.mandatory { 0.0 } else { trailing },
                    kept_space: if event.prewrap { trailing } else { 0.0 },
                    visible: content(segment, white_space),
                    break_after,
                    base: event.base,
                },
                rare,
            );
            last_start = Some(segment_start);
            first_segment = false;
        }
        if br.mandatory {
            push_break_item(quick, break_over, break_under);
            first_segment = false;
        }
        segment_start = end;
    }
    Ok(segment_first_char(source, last_start))
}

/// Shape one plain ASCII word piece of a text event, join it to its neighbours, and push its item.
/// Returns false when the piece cannot take the quick path.
#[inline(never)]
fn shape_ascii_piece(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &BoxTree,
    event: &TextEvent<'_, '_>,
    scratch: &mut String,
    runs: &[BidiRun],
    segment: &str,
    trim: usize,
    offset: usize,
    first_segment: bool,
    at_end: bool,
) -> bool {
    let (style_id, qs, rare) = (event.style_id, event.qs, event.rare);
    let shaped = if event.transform {
        match segment_transformed(event.style, event.source, offset, segment, scratch) {
            Ok(shaped) => shaped,
            Err(_) => return false,
        }
    } else {
        segment
    };
    let after = if at_end && ends_joins_across(event.source) {
        segment_join_after(quick, text, boxes, event, segment)
    } else {
        None
    };
    if !runs.is_empty() && after.is_some() {
        return false;
    }
    let context = ShapeContext {
        before: if first_segment {
            event.before.unwrap_or("")
        } else {
            ""
        },
        after: after.unwrap_or(""),
    };
    let measured = if runs.is_empty() {
        measure_segment_in(
            quick,
            text,
            boxes,
            (style_id, qs),
            shaped,
            trim,
            context,
            rare,
            !event.transform,
        )
    } else {
        quick_rtl::measure(
            quick,
            text,
            boxes,
            style_id,
            qs,
            &quick_rtl::Bidi {
                text: shaped,
                trim,
                context,
                base: event.start as u32 + offset as u32,
                runs,
            },
        )
    };
    let Some(measured) = measured else {
        return false;
    };
    let trailing = measured.1;
    push_text_item(
        quick,
        measured,
        TextItem {
            trailing,
            kept_space: if event.prewrap { trailing } else { 0.0 },
            visible: true,
            break_after: event.wrap,
            base: event.base,
        },
        rare,
    );
    true
}

/// Shape one plain ASCII space piece, join it to its neighbours, and push its item.
#[inline]
fn shape_ascii_space(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &BoxTree,
    event: &TextEvent<'_, '_>,
    runs: &[BidiRun],
    offset: usize,
    first_segment: bool,
) -> bool {
    let (style_id, qs, rare) = (event.style_id, event.qs, event.rare);
    let context = ShapeContext {
        before: if first_segment {
            event.before.unwrap_or("")
        } else {
            ""
        },
        after: "",
    };
    let trim = trim_segment(" ", event.keep, event.wrap, event.break_spaces);
    let measured = if runs.is_empty() {
        measure_segment_in(
            quick,
            text,
            boxes,
            (style_id, qs),
            " ",
            trim,
            context,
            rare,
            true,
        )
    } else {
        quick_rtl::measure(
            quick,
            text,
            boxes,
            style_id,
            qs,
            &quick_rtl::Bidi {
                text: " ",
                trim,
                context,
                base: event.start as u32 + offset as u32,
                runs,
            },
        )
    };
    let Some(measured) = measured else {
        return false;
    };
    let trailing = measured.1;
    push_text_item(
        quick,
        measured,
        TextItem {
            trailing,
            kept_space: if event.prewrap { trailing } else { 0.0 },
            visible: event.keep,
            break_after: event.wrap,
            base: event.base,
        },
        rare,
    );
    true
}

/// Segment the plain ASCII words of one text event into items. Returns the last character shaped,
/// or None when the breaker must handle the event instead.
#[inline(never)]
fn fast_ascii_words(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &BoxTree,
    event: &TextEvent<'_, '_>,
    scratch: &mut String,
    runs: &[BidiRun],
) -> Result<Option<char>, u8> {
    let source = event.source;
    let keep = event.keep;
    let keep_trim = (event.keep && !event.wrap) || event.break_spaces;
    let boundary = event.boundary;
    let extents = quick.style_list[event.qs as usize].extents;
    let (break_over, break_under) = (extents.over, extents.under);
    let items_start = quick.items.len();
    let bytes = source.as_bytes();
    let mut pos = 0usize;
    let mut quick_ok = true;
    let mut last_item: Option<usize> = None;
    let mut last_char = source.chars().next().unwrap_or(' ');
    let mut chunk_ends_word = false;
    let mut first_segment = true;
    while pos < bytes.len() && quick_ok {
        let Some(rest) = bytes.get(pos..) else {
            break;
        };
        if keep && rest.first() == Some(&b'\n') {
            // A word right before a kept newline is one item with it in the full path.
            if chunk_ends_word {
                if let Some(entry) = last_item.and_then(|item| quick.items.get_mut(item)) {
                    entry.break_after = false;
                }
            }
            push_break_item(quick, break_over, break_under);
            last_item = None;
            last_char = '\n';
            first_segment = false;
            pos += 1;
            continue;
        }
        let chunk = if keep {
            rest.get(..find_byte(rest, b'\n')).unwrap_or(rest)
        } else {
            rest
        };
        let mut at = 0usize;
        while at < chunk.len() {
            let Some(tail) = chunk.get(at..) else {
                break;
            };
            if tail.first() == Some(&b' ') {
                if !shape_ascii_space(quick, text, boxes, event, runs, pos + at, first_segment) {
                    return Err(R_WORD_NONASCII);
                }
                last_item = quick.items.len().checked_sub(1);
                last_char = ' ';
                chunk_ends_word = false;
                first_segment = false;
                at += 1;
                continue;
            }
            let word_start = pos + at;
            let Some(len) = word_scan(tail) else {
                quick_ok = false;
                break;
            };
            let has_space = len < tail.len();
            let segment_end = word_start + len + usize::from(has_space);
            let Some(segment) = source.get(word_start..segment_end) else {
                quick_ok = false;
                break;
            };
            let trim = if keep_trim { segment.len() } else { len };
            if !shape_ascii_piece(
                quick,
                text,
                boxes,
                event,
                scratch,
                runs,
                segment,
                trim,
                word_start,
                first_segment,
                segment_end == bytes.len(),
            ) {
                return Err(R_WORD_NONASCII);
            }
            last_item = quick.items.len().checked_sub(1);
            last_char = segment.chars().next().unwrap_or(' ');
            chunk_ends_word = !has_space;
            first_segment = false;
            at += len + usize::from(has_space);
        }
        pos += chunk.len();
    }
    if !quick_ok {
        quick.items.truncate(items_start);
        return Ok(None);
    }
    if let Some(entry) = last_item.and_then(|item| quick.items.get_mut(item)) {
        entry.break_after = boundary;
    }
    Ok(Some(last_char))
}

/// Push an inline edge item and return whether it hides the text on both sides.
#[inline(never)]
fn push_edge(
    quick: &mut Quick,
    kind: Kind,
    width: f32,
    opaque: bool,
    base: BaselineShift,
    over: f32,
    under: f32,
) -> bool {
    if opaque && quick.cjk_para {
        quick_cjk::trim_reset(quick);
    }
    push_item(
        quick,
        QItem {
            kind,
            width,
            trailing: 0.0,
            kept_space: 0.0,
            visible: width != 0.0,
            break_after: false,
            flags: if opaque { Q_OPAQUE } else { 0 },
            base,
            over,
            under,
            line_height: 0.0,
        },
    );
    opaque
}

/// Push the item of an atomic inline box, and return whether the event names a known box.
#[inline(never)]
fn push_atomic(quick: &mut Quick, index: u32) -> bool {
    let Some(atom) = quick.atomic_events.get(index as usize).copied() else {
        return false;
    };
    quick.atomics.push(AtomicItem {
        node: atom.node,
        margin_left: atom.margin_left,
        baseline: atom.baseline,
    });
    push_item(
        quick,
        QItem {
            kind: Kind::Atomic,
            width: atom.width,
            trailing: 0.0,
            kept_space: 0.0,
            visible: true,
            break_after: atom.break_after,
            flags: 0,
            base: atom.base,
            over: atom.over,
            under: atom.under,
            line_height: atom.line_height,
        },
    );
    if quick.cjk_para {
        quick_cjk::trim_reset(quick);
    }
    true
}

/// Segment one text event that is not CJK, and return the font and weight of its last character.
#[inline(never)]
fn segment_text_event(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &BoxTree,
    flow: &str,
    events: &[Event],
    index: usize,
    source: &str,
    style: &BoxStyle,
    style_id: StyleId,
    qs: u32,
    base: BaselineShift,
    before: Option<&str>,
    start: usize,
    lang: u8,
    breaks: &mut Vec<BreakOpportunity>,
    scratch: &mut String,
    runs: &[BidiRun],
    rare: bool,
) -> Result<(i32, f32), u8> {
    let ja_zh = lang & 0x40 != 0 || (lang & 0x80 != 0 && lang & 0x3f != 0);
    let cfg = LineBreakConfig {
        word_break: style.word_break,
        overflow_wrap: style.overflow_wrap,
        line_break: style.line_break,
        white_space: style.white_space,
        ja_zh_locale: ja_zh,
    };
    let boundary = boundary_break(quick, flow, events, index, source, cfg);
    let white_space = style.white_space;
    let text_event = TextEvent {
        flow,
        events,
        index,
        source,
        style,
        style_id,
        qs,
        base,
        before,
        start,
        cfg,
        boundary,
        transform: quick.style_list[qs as usize].transform,
        keep: !white_space.collapses_spaces(),
        wrap: white_space.allows_wrap(),
        prewrap: white_space == WhiteSpaceMode::PreWrap,
        // Spaces hang before a break, and stay in the width only when nothing wraps.
        break_spaces: white_space == WhiteSpaceMode::BreakSpaces,
        rare,
    };
    let last_char = if style.word_break == WordBreak::Normal {
        match fast_ascii_words(quick, text, boxes, &text_event, scratch, runs)? {
            Some(last_char) => last_char,
            None => segment_text_breaker(quick, text, boxes, &text_event, breaks, scratch, runs)?,
        }
    } else {
        segment_text_breaker(quick, text, boxes, &text_event, breaks, scratch, runs)?
    };
    Ok(resolve_pick(quick, text, boxes, style_id, qs, last_char))
}

#[inline(never)]
fn segment_events_inner(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &BoxTree,
    flow: &str,
    events: &[Event],
    breaks: &mut Vec<BreakOpportunity>,
    scratch: &mut String,
    bidi: &mut Vec<BidiRun>,
    base_rtl: bool,
    rare: bool,
) -> Result<(), u8> {
    quick.items.clear();
    quick.rare.clear();
    if quick.cjk_para {
        quick_cjk::trim_reset(quick);
    }
    if rare {
        quick.has_punct = false;
    }
    if !quick.atomics.is_empty() {
        quick.atomics.clear();
    }
    // Punctuation trim and anywhere clusters are not kept for the pieces of a bidi segment.
    let bidi_mode = base_rtl || quick.text_rtl;
    if rare && bidi_mode {
        return Err(R_WORD_NONASCII);
    }
    bidi.clear();
    if bidi_mode {
        quick_rtl::runs(flow, base_rtl, bidi);
    }
    let runs = bidi.as_slice();
    let mut opaque_between = false;
    let mut prev_text: Option<PrevText> = None;
    for (index, event) in events.iter().enumerate() {
        match *event {
            Event::EdgeStart {
                width,
                opaque,
                base,
                over,
                under,
                node,
                ascent,
                descent,
            } => {
                opaque_between |=
                    push_edge(quick, Kind::EdgeStart, width, opaque, base, over, under);
                if quick.plain_elems {
                    quick.edge_marks.push(EdgeMark {
                        node,
                        ascent,
                        descent,
                    });
                }
            }
            Event::EdgeEnd {
                width,
                opaque,
                node,
            } => {
                opaque_between |= push_edge(
                    quick,
                    Kind::EdgeEnd,
                    width,
                    opaque,
                    BaselineShift::default(),
                    0.0,
                    0.0,
                );
                if quick.plain_elems {
                    quick.edge_marks.push(EdgeMark {
                        node,
                        ascent: 0.0,
                        descent: 0.0,
                    });
                }
            }
            Event::Break => {
                push_item(quick, newline_item(0.0, 0.0));
                if quick.cjk_para {
                    quick_cjk::trim_reset(quick);
                }
                opaque_between = true;
            }
            Event::Atomic(atom_index) => {
                if push_atomic(quick, atom_index) {
                    opaque_between = true;
                    prev_text = None;
                }
            }
            Event::Text {
                start,
                len,
                style_id,
                qs,
                base,
                lang,
            } => {
                let start = start as usize;
                let Some(source) = flow.get(start..start + len as usize) else {
                    continue;
                };
                if source.is_empty() {
                    continue;
                }
                let style = boxes.style_by_id(style_id);
                let before = match prev_text {
                    Some(prev) if !opaque_between => {
                        join_before(quick, text, boxes, flow, events, index, prev)
                    }
                    _ => None,
                };
                if lang & 0x80 != 0 {
                    if !runs.is_empty() || base_rtl {
                        return Err(R_WORD_NONASCII);
                    }
                    let (font, weight) = cjk_text_event(
                        quick, text, boxes, flow, events, index, source, style_id, qs, base,
                        before, lang, breaks,
                    )?;
                    prev_text = Some(PrevText {
                        start: start as u32,
                        len,
                        style_id,
                        qs,
                        font,
                        weight,
                    });
                    opaque_between = false;
                    continue;
                }
                // A context at a text edge is shaped with the item's own level, which the quick
                // path does not know here.
                if !runs.is_empty() && before.is_some() {
                    return Err(R_WORD_NONASCII);
                }
                if quick.cjk_para && quick_cjk::trim_active(quick) {
                    if source.is_ascii() {
                        quick_cjk::trim_reset(quick);
                    } else {
                        quick_cjk::trim_plain(quick, style, source);
                    }
                }
                let (font, weight) = segment_text_event(
                    quick, text, boxes, flow, events, index, source, style, style_id, qs, base,
                    before, start, lang, breaks, scratch, runs, rare,
                )?;
                prev_text = Some(PrevText {
                    start: start as u32,
                    len,
                    style_id,
                    qs,
                    font,
                    weight,
                });
                opaque_between = false;
            }
        }
    }
    if rare && quick.has_punct {
        apply_boundary_trim(&mut quick.items, &mut quick.rare);
    }
    Ok(())
}

/// The item behind the last end edge and where the edge gap ends.
#[inline(never)]
fn edge_scan<I: QItemSource + ?Sized>(items: &I, from: usize) -> (usize, usize) {
    let len = items.item_count();
    let mut last = from;
    for at in from..len {
        match items.kind_at(at) {
            Kind::EdgeStart => {}
            Kind::EdgeEnd => last = at + 1,
            _ => return (last, at),
        }
    }
    (last, len)
}

#[cold]
#[inline(never)]
fn edge_hangs<I: QItemSource + ?Sized>(
    items: &I,
    index: usize,
    tail: f32,
    len: usize,
    wrap: bool,
    gap: &mut (usize, usize),
) -> (bool, bool) {
    if index >= gap.1 {
        *gap = edge_scan(items, index);
    }
    let hangs = tail > 0.0 && index < gap.0;
    (hangs, wrap && !(hangs && gap.0 < len))
}

/// Whether a line that starts at `from` takes up width.
fn needs_width<I: QItemSource + ?Sized>(items: &I, from: usize) -> bool {
    let (mut used, mut tail) = (0.0f32, 0.0f32);
    for at in from..items.item_count() {
        let item = items.item_at(at);
        let width = item.width;
        used += width;
        let empty = matches!(item.kind, Kind::EdgeStart | Kind::EdgeEnd)
            || (width == 0.0 && item.kind == Kind::Break);
        if !empty {
            tail = item.trail_after(width, tail);
        }
        if used - tail > FIT_SLACK {
            return true;
        }
        if item.kind == Kind::Break {
            return false;
        }
    }
    false
}

/// The band of the next line beside floats: its width, or minus the block delta to move past a
/// float that leaves too little room for the line.
#[inline(never)]
fn float_line_band<I: QItemSource + ?Sized>(
    floats: &mut Option<FloatBand<'_>>,
    items: &I,
    index: usize,
    block: f32,
    count: u32,
    inline: f32,
    indent: f32,
    strut_height: f32,
) -> f32 {
    let Some(band) = floats.as_mut() else {
        return inline;
    };
    let at = band.block_origin + block;
    let step = strut_height.max(FIT_SLACK);
    let free = band.band(at, step, inline);
    if free.1 - free.0 <= FIT_SLACK && inline > FIT_SLACK && needs_width(items, index) {
        let next = band.next_band(at, step, inline);
        if next > at + FIT_SLACK {
            return -(next - at);
        }
    }
    if index < items.item_count() {
        let first_indent = if count == 0 { indent } else { 0.0 };
        let width = items.item_at(index).width;
        if let Some(delta) = band.retry(at, width, free.1 - free.0, first_indent, step, inline) {
            return -delta.max(FIT_SLACK);
        }
    }
    free.1 - free.0
}

/// The block and style facts that line breaking and line finishing share.
struct LineCfg<'a> {
    style: &'a BoxStyle,
    inline: f32,
    indent: f32,
    strut_height: f32,
    wrap: bool,
    break_word: bool,
    base_ascent: f32,
    base_descent: f32,
    base_line_height: f32,
    has_line_height: bool,
    /// Quirks mode without the strut of a list item, as `line_metrics` treats it.
    quirks: bool,
}

/// One line's running state when it is finished.
#[derive(Clone, Copy, Default)]
struct LineRun {
    start: usize,
    index: usize,
    block: f32,
    plan_height: f32,
    first_indent: f32,
    used: f32,
    tail: f32,
    count: u32,
}

#[derive(Clone, Copy, Default)]
struct BreakPos {
    at: usize,
    height: f32,
}

impl BreakPos {
    fn index(self) -> usize {
        self.at >> 1
    }
}

const FLAG_SHOWN: u32 = 1;
const FLAG_PREV_BREAK: u32 = 1 << 1;
const FLAG_HAS_OPENED: u32 = 1 << 2;
const FLAG_OPEN_EDGE: u32 = 1 << 3;

#[inline(never)]
fn line_cfg<'a>(style: &'a BoxStyle, qs: &QuickStyle, inline: f32, quirks: bool) -> LineCfg<'a> {
    LineCfg {
        style,
        inline,
        indent: match style.text_indent() {
            LengthPct::Px(px) => px,
            _ => 0.0,
        },
        strut_height: qs.extents.line_height.max(0.0),
        wrap: style.white_space.allows_wrap(),
        break_word: style.overflow_wrap != OverflowWrap::Normal,
        base_ascent: qs.extents.over,
        base_descent: qs.extents.under,
        base_line_height: qs.extents.line_height,
        has_line_height: style.line_height.is_some(),
        // A list item keeps the strut and the extents of its text in quirks mode.
        quirks: quirks && style.display != DisplayMode::ListItem,
    }
}

/// Whether every item of the paragraph leaves the line extents at the block base, and none is a
/// break or atomic item. Such paragraphs take the plain line breaker and finisher.
fn plain_para(items: &[QItem], style: &BoxStyle, qs: &QuickStyle) -> bool {
    let cfg = line_cfg(style, qs, 0.0, false);
    items.iter().all(|item| {
        if matches!(item.kind, Kind::Break | Kind::Atomic) {
            return false;
        }
        let plain = item.kind == Kind::Text
            && item.base == BaselineShift::default()
            && item.line_height <= cfg.base_line_height + FIT_SLACK
            && (cfg.has_line_height
                || (item.over <= cfg.base_ascent + FIT_SLACK
                    && item.under <= cfg.base_descent + FIT_SLACK));
        if plain || item.kind == Kind::EdgeEnd {
            return true;
        }
        item.base == BaselineShift::default()
            && item.over <= cfg.base_ascent
            && item.under <= cfg.base_descent
    })
}

#[cold]
#[inline(never)]
fn wrap_here<I: QItemSource + ?Sized>(
    items: &I,
    index: usize,
    start: usize,
    closes_content: bool,
    breaks_at_prev: bool,
    plan_height: f32,
    shown: bool,
    threshold: f32,
    previous: BreakPos,
    open_at: usize,
    open_height: f32,
    state: &mut LineState,
) -> bool {
    let opened = open_at != 0;
    let open_at = if opened { open_at - 1 } else { index };
    let prev_at = if previous.index() > start && previous.index() <= index {
        previous.index()
    } else {
        0
    };
    let next = if breaks_at_prev {
        edge_scan(items, open_at).0
    } else if prev_at == 0 {
        usize::MAX
    } else {
        edge_scan(items, prev_at).0
    };
    if next == usize::MAX {
        return false;
    }
    let (plan_height, shown) = if breaks_at_prev {
        (if opened { open_height } else { plan_height }, shown)
    } else {
        (previous.height, previous.at & 1 != 0)
    };
    if threshold < state.hi {
        state.hi = threshold;
    }
    state.wrap_index = next;
    state.wrap_plan = plan_height;
    state.wrap_shown = shown;
    true
}

/// One line that the quick breaker finished, for the span rects of an evicted paragraph.
#[derive(Clone, Copy)]
struct LineRange {
    start: u32,
    end: u32,
    block: f32,
    ascent: f32,
    height: f32,
}

/// An inline edge of the evicted walk, with the node that owns it and its font box.
#[derive(Clone, Copy)]
struct EdgeMark {
    node: Option<NodeId>,
    ascent: f32,
    descent: f32,
}

/// A frame of the walk over the inline elements of an evicted paragraph.
#[derive(Clone, Copy)]
enum PlainFrame {
    Enter(NodeId, StyleId, u32),
    Exit(NodeId),
}

/// What the quick breaker has recorded of the lines it finished so far.
#[derive(Default)]
struct LineState {
    first: (f32, f32),
    last: (f32, f32),
    scroll: PhysicalRect,
    ink: PhysicalRect,
    run: LineRun,
    block: f32,
    count: u32,
    atomic_seen: usize,
    lo: f32,
    hi: f32,
    wrap_index: usize,
    wrap_plan: f32,
    wrap_shown: bool,
    /// The lines of the last break, kept when the paragraph has inline edges to place.
    ranges: Vec<LineRange>,
    record: bool,
}

impl LineState {
    fn reset(&mut self) {
        self.ranges.clear();
        self.first = (f32::NAN, f32::NAN);
        self.last = (f32::NAN, f32::NAN);
        self.block = 0.0;
        self.count = 0;
        self.atomic_seen = 0;
        self.lo = 0.0;
        self.hi = f32::INFINITY;
    }
}

/// Add one item that is not plain text to the line's alignment groups.
#[cold]
#[inline(never)]
fn add_line_extent(alignment: &mut Alignment, base: BaselineShift, over: f32, under: f32) {
    alignment.add(base, over, under);
}

/// Place the atomic boxes of a finished line and advance their cursor.
#[cold]
#[inline(never)]
fn place_atomics<I: QItemSource + ?Sized>(
    out: &mut AtomicOut<'_, '_>,
    floats: &mut Option<FloatBand<'_>>,
    cfg: &LineCfg<'_>,
    items: &I,
    state: &mut LineState,
) {
    if state.atomic_seen >= out.items.len() {
        return;
    }
    let run = state.run;
    let (block, ascent) = state.last;
    let band_start = floats.as_mut().map_or(0.0, |band| {
        let at = band.block_origin + block;
        let step = cfg.strut_height.max(FIT_SLACK);
        band.band(at, step, cfg.inline).0
    });
    out.positions.reserve(out.items.len() - state.atomic_seen);
    let mut cursor = out.origin.0 + band_start + run.first_indent;
    let end = run.index.min(items.item_count());
    for at in run.start..end {
        let item = items.item_at(at);
        if item.kind == Kind::Atomic {
            if let Some(info) = out.items.get(state.atomic_seen) {
                out.positions.push(AtomicPos {
                    node: info.node,
                    x: cursor + info.margin_left,
                    y: out.origin.1 + block + ascent - info.baseline,
                });
            }
            state.atomic_seen += 1;
        }
        cursor += item.width;
    }
}

/// Add the extents of a quirks-mode line's items, which has no strut: visible text counts,
/// invisible text counts only between visible items, and edges are refused. Returns the break
/// metrics of a line without visible content.
#[inline(never)]
fn line_extents_quirks<I: QItemSource + ?Sized>(
    alignment: &mut Alignment,
    items: &I,
    start: usize,
    end: usize,
) -> Option<(f32, f32)> {
    let last_visible = (start..end).rev().find(|&at| {
        let item = items.item_at(at);
        item.kind == Kind::Text && item.visible
    });
    let (mut break_over, mut break_under) = (0.0f32, 0.0f32);
    let mut has_visible = false;
    for at in start..end {
        let item = items.item_at(at);
        match item.kind {
            Kind::Text => {
                has_visible |= item.visible;
                let interior = last_visible.is_some_and(|last| at < last) && item.width > 0.0;
                if !item.visible && !interior {
                    continue;
                }
                alignment.add(item.base, item.over, item.under);
            }
            Kind::Break => {
                break_over = break_over.max(item.over);
                break_under = break_under.max(item.under);
            }
            _ => {}
        }
    }
    if !has_visible && (break_over > 0.0 || break_under > 0.0) {
        return Some((break_over, break_under));
    }
    None
}

/// Finish one line of the quick breaker: its extents, the first and last line records, and its
/// overflow, ink and atomic positions. Returns the line height.
#[inline(never)]
fn finish_line<I: QItemSource + ?Sized>(
    alignment: &mut Alignment,
    cfg: &LineCfg<'_>,
    items: &I,
    state: &mut LineState,
    floats: &mut Option<FloatBand<'_>>,
    atoms: &mut Option<AtomicOut<'_, '_>>,
) -> f32 {
    let run = state.run;
    let (start, index, block) = (run.start, run.index, run.block);
    let end = index.min(items.item_count());
    let quirks = cfg.quirks;
    if quirks {
        alignment.start_line(None);
    } else {
        alignment.start_line(Some((cfg.base_ascent, cfg.base_descent)));
    }
    if !quirks {
        let mut at = start;
        while at < end {
            let (chunk, count) = items.chunk(at, end - at);
            for offset in 0..count {
                let item = items.item_in(&chunk, offset);
                let kind = item.kind();
                let (base, over, under) = item.extents();
                let plain = (kind == Kind::Text)
                    & (base == BaselineShift::default())
                    & (item.line_height() <= cfg.base_line_height + FIT_SLACK)
                    & (cfg.has_line_height
                        | ((over <= cfg.base_ascent + FIT_SLACK)
                            & (under <= cfg.base_descent + FIT_SLACK)));
                if !plain && !matches!(kind, Kind::EdgeEnd | Kind::Break) {
                    add_line_extent(alignment, base, over, under);
                }
                at += 1;
            }
        }
    }
    let break_metrics = if quirks {
        line_extents_quirks(alignment, items, start, end)
    } else {
        None
    };
    let (ascent, descent) = match break_metrics {
        Some(metrics) => metrics,
        None => {
            let (ascent, descent) = alignment.finish_line();
            let extra = (run.plan_height - (ascent + descent)).max(0.0) * 0.5;
            (ascent + extra, descent + extra)
        }
    };
    let height = (ascent + descent).max(run.plan_height);
    if run.count == 0 {
        state.first = (block, ascent);
    }
    state.last = (block, ascent);
    let plan = Plan {
        start,
        end: index,
        block,
        height,
        ascent,
        descent,
        band: (0.0, cfg.inline),
        indent: run.first_indent,
        used: run.used,
        trailing: run.tail,
        tail_first_end: 0.0,
        start_pad: 0.0,
        visible: true,
        wrapped: false,
        truncated: false,
        hidden: false,
        tail_split: false,
        base_rtl: false,
        bottom_gap: 0.0,
        own_extents: (ascent, descent),
    };
    let one = plan_overflow(cfg.style, cfg.inline, plan);
    if run.count == 0 {
        state.scroll = one.scroll;
        state.ink = one.ink;
    } else {
        state.scroll = union_rect(state.scroll, one.scroll);
        state.ink = union_rect(state.ink, one.ink);
    }
    if let Some(out) = atoms.as_mut() {
        place_atomics(out, floats, cfg, items, state);
    }
    height
}

/// Finish a line of a plain paragraph: the line extents stay at the block base.
#[inline(never)]
fn finish_line_plain(cfg: &LineCfg<'_>, state: &mut LineState) -> f32 {
    let run = state.run;
    let (start, index, block) = (run.start, run.index, run.block);
    let (ascent, descent) = (cfg.base_ascent, cfg.base_descent);
    let extra = (run.plan_height - (ascent + descent)).max(0.0) * 0.5;
    let (ascent, descent) = (ascent + extra, descent + extra);
    let height = (ascent + descent).max(run.plan_height);
    if run.count == 0 {
        state.first = (block, ascent);
    }
    state.last = (block, ascent);
    let plan = Plan {
        start,
        end: index,
        block,
        height,
        ascent,
        descent,
        band: (0.0, cfg.inline),
        indent: run.first_indent,
        used: run.used,
        trailing: run.tail,
        tail_first_end: 0.0,
        start_pad: 0.0,
        visible: true,
        wrapped: false,
        truncated: false,
        hidden: false,
        tail_split: false,
        base_rtl: false,
        bottom_gap: 0.0,
        own_extents: (ascent, descent),
    };
    let one = plan_overflow(cfg.style, cfg.inline, plan);
    if run.count == 0 {
        state.scroll = one.scroll;
        state.ink = one.ink;
    } else {
        state.scroll = union_rect(state.scroll, one.scroll);
        state.ink = union_rect(state.ink, one.ink);
    }
    height
}

/// Build the lines result from what the quick breaker recorded of its lines.
#[inline(never)]
fn finish_lines<I: QItemSource + ?Sized>(
    state: &LineState,
    items: &I,
    height: f32,
    count: u32,
    cfg: &LineCfg<'_>,
    range: bool,
) -> Lines {
    let (mut width_lo, mut width_hi) = (cfg.inline, cfg.inline);
    if range {
        width_lo = state.lo;
        width_hi = state.hi;
        if cfg.break_word {
            let mut widest = 0.0f32;
            for at in 0..items.item_count() {
                let item = items.item_at(at);
                if item.kind == Kind::Text && item.width > widest {
                    widest = item.width;
                }
            }
            width_lo = width_lo.max(widest);
        }
    }
    let (scroll, ink) = if count == 0 {
        (PhysicalRect::default(), PhysicalRect::default())
    } else {
        (state.scroll, state.ink)
    };
    Lines {
        height,
        count,
        first: state.first,
        last: state.last,
        widths: [width_lo, width_hi],
        scroll,
        ink,
    }
}

/// Where the trailing end edges of the paragraph start.
#[inline(never)]
fn closing_start<I: QItemSource + ?Sized>(items: &I) -> usize {
    (0..items.item_count())
        .rfind(|&at| items.kind_at(at) != Kind::EdgeEnd)
        .map_or(0, |at| at + 1)
}

#[inline(never)]
fn break_line<I: QItemSource + ?Sized>(
    items: &I,
    wrap: bool,
    first_indent: f32,
    start: usize,
    len: usize,
    closing_start: usize,
    band_width: f32,
    strut: f32,
    quirks: bool,
    state: &mut LineState,
) -> (usize, bool) {
    let mut gap = (0usize, 0usize);
    let mut open_at = 0usize;
    let mut open_height = 0.0f32;
    let mut last_break = BreakPos::default();
    let mut content_break = BreakPos::default();
    let mut lo = state.lo;
    let mut index = start;
    let mut used = 0.0f32;
    let mut tail = 0.0f32;
    let mut flags = 0u32;
    let mut plan_height = strut;
    'lines: while index < len {
        let (chunk, _) = items.chunk(index, len - index);
        for item in items.chunk_iter(&chunk) {
            let kind = item.kind();
            let width = item.width();
            if kind == Kind::Text {
                let trailing = item.trailing();
                let kept = item.kept_space();
                let trail = trailing
                    + if width > 0.0 && kept >= width {
                        tail
                    } else {
                        0.0
                    };
                if wrap {
                    let threshold = used + width - trail.max(kept) + first_indent - FIT_SLACK;
                    let over = threshold > band_width;
                    // An item below the known lower end that fits changes nothing here.
                    let matters =
                        ((flags & FLAG_SHOWN) != 0) & (index > start) & (over | (threshold > lo));
                    if matters {
                        let breaks_at_prev = (flags & FLAG_PREV_BREAK) != 0;
                        if over {
                            if wrap_here(
                                items,
                                index,
                                start,
                                false,
                                breaks_at_prev,
                                plan_height,
                                (flags & FLAG_SHOWN) != 0,
                                threshold,
                                last_break,
                                open_at,
                                open_height,
                                state,
                            ) {
                                index = state.wrap_index;
                                plan_height = state.wrap_plan;
                                flags = (flags & !FLAG_SHOWN)
                                    | if state.wrap_shown { FLAG_SHOWN } else { 0 };
                                break 'lines;
                            }
                        } else if breaks_at_prev
                            || (last_break.index() > start && last_break.index() <= index)
                        {
                            lo = threshold;
                        }
                    }
                }
                if flags & FLAG_OPEN_EDGE != 0 {
                    open_at = 0;
                    flags &= !FLAG_OPEN_EDGE;
                }
                used += width;
                flags |= u32::from(item.visible());
                // Invisible text adds no height to a quirks-mode line.
                if !quirks || item.visible() {
                    plan_height = plan_height.max(item.line_height());
                }
                if !(trailing > 0.0 && trailing >= width) {
                    content_break = last_break;
                    flags &= !FLAG_HAS_OPENED;
                }
                tail = trail;
                let break_after = wrap
                    && item.break_after()
                    && !(tail > 0.0 && index + 1 < len && index + 1 >= closing_start);
                flags = (flags & !FLAG_PREV_BREAK) | (u32::from(break_after) << 1);
                if break_after {
                    last_break = BreakPos {
                        at: ((index + 1) << 1) | usize::from((flags & FLAG_SHOWN) != 0),
                        height: plan_height,
                    };
                }
                index += 1;
                continue;
            }
            let (hangs, eligible) = if matches!(kind, Kind::EdgeStart | Kind::EdgeEnd) {
                edge_hangs(items, index, tail, len, wrap, &mut gap)
            } else {
                (false, wrap)
            };
            let trail = item.trailing()
                + if width > 0.0 && item.kept_space() >= width {
                    tail
                } else {
                    0.0
                };
            let threshold = used + width
                - (if hangs || kind == Kind::Break {
                    tail
                } else {
                    trail
                })
                .max(item.kept_space())
                + first_indent
                - FIT_SLACK;
            let over = eligible & (threshold > band_width);
            let matters = eligible
                & ((flags & FLAG_SHOWN) != 0)
                & (index > start)
                & (over | (threshold > lo));
            if matters {
                let closes_content = (kind == Kind::EdgeEnd) & ((flags & FLAG_HAS_OPENED) == 0);
                let breaks_at_prev = ((flags & FLAG_PREV_BREAK) != 0) & !closes_content;
                let previous = if closes_content {
                    content_break
                } else {
                    last_break
                };
                if over {
                    if wrap_here(
                        items,
                        index,
                        start,
                        closes_content,
                        breaks_at_prev,
                        plan_height,
                        (flags & FLAG_SHOWN) != 0,
                        threshold,
                        previous,
                        open_at,
                        open_height,
                        state,
                    ) {
                        index = state.wrap_index;
                        plan_height = state.wrap_plan;
                        flags =
                            (flags & !FLAG_SHOWN) | if state.wrap_shown { FLAG_SHOWN } else { 0 };
                        break 'lines;
                    }
                } else if breaks_at_prev || (previous.index() > start && previous.index() <= index)
                {
                    lo = threshold;
                }
            }
            if kind == Kind::EdgeStart {
                flags |= FLAG_HAS_OPENED;
            }
            match kind {
                Kind::EdgeStart if flags & FLAG_PREV_BREAK != 0 => {
                    if flags & FLAG_OPEN_EDGE == 0 {
                        open_at = index + 1;
                        open_height = plan_height;
                        flags |= FLAG_OPEN_EDGE;
                    }
                }
                Kind::EdgeStart | Kind::EdgeEnd => {}
                _ => {
                    if flags & FLAG_OPEN_EDGE != 0 {
                        open_at = 0;
                        flags &= !FLAG_OPEN_EDGE;
                    }
                }
            }
            used += width;
            flags |= u32::from(item.visible());
            if kind == Kind::Atomic {
                plan_height = plan_height.max(item.line_height());
                content_break = last_break;
                flags &= !FLAG_HAS_OPENED;
                tail = trail;
                let break_after = item.break_after()
                    && !(tail > 0.0 && index + 1 < len && index + 1 >= closing_start);
                flags = (flags & !FLAG_PREV_BREAK) | (u32::from(break_after) << 1);
                if break_after {
                    last_break = BreakPos {
                        at: ((index + 1) << 1) | usize::from((flags & FLAG_SHOWN) != 0),
                        height: plan_height,
                    };
                }
            } else if kind == Kind::Break {
                plan_height = plan_height.max(item.line_height());
            }
            index += 1;
            if kind == Kind::Break {
                break 'lines;
            }
        }
    }
    state.lo = lo;
    if flags & FLAG_SHOWN != 0 {
        state.run = LineRun {
            start,
            index,
            block: state.block,
            plan_height,
            first_indent,
            used,
            tail,
            count: state.count,
        };
    }
    (index, flags & FLAG_SHOWN != 0)
}

/// Inline edge state of a plain line: only touched at edges and wraps.
#[derive(Default)]
struct PlainEdges {
    gap: (usize, usize),
    open_at: usize,
    open_height: f32,
}

/// Wrap bit of the flags an edge update carries, free in the line flags (bits 0 to 3).
const FLAG_WRAP: u32 = 1 << 4;

/// What an edge item changed in the plain line breaker, in one word so the call returns it
/// directly: the flags with `FLAG_WRAP` in the low half, the new lower bound in the high half.
#[derive(Clone, Copy)]
struct PlainEdgeUpdate(u64);

impl PlainEdgeUpdate {
    fn new(flags: u32, lo: f32, wrapped: bool) -> Self {
        let flags = flags | u32::from(wrapped) * FLAG_WRAP;
        PlainEdgeUpdate(u64::from(flags) | (u64::from(lo.to_bits()) << 32))
    }

    fn flags(self) -> u32 {
        self.0 as u32
    }

    fn lo(self) -> f32 {
        f32::from_bits((self.0 >> 32) as u32)
    }

    fn wrapped(self) -> bool {
        self.flags() & FLAG_WRAP != 0
    }
}

/// Handle one inline edge item of a plain line, out of the text loop.
#[cold]
#[inline(never)]
fn plain_edge_item(
    items: &ParaView,
    index: usize,
    start: usize,
    len: usize,
    band_width: f32,
    first_indent: f32,
    tail: f32,
    width: f32,
    item_trail: f32,
    kept: f32,
    meta: u8,
    flags: u32,
    used: f32,
    plan_height: f32,
    lo: f32,
    last_break: BreakPos,
    content_break: BreakPos,
    edges: &mut PlainEdges,
    state: &mut LineState,
) -> PlainEdgeUpdate {
    let kind = kind_from_code(meta & 7);
    let (hangs, eligible) = edge_hangs(items, index, tail, len, true, &mut edges.gap);
    let trail = item_trail
        + if width > 0.0 && kept >= width {
            tail
        } else {
            0.0
        };
    let threshold =
        used + width - (if hangs { tail } else { trail }).max(kept) + first_indent - FIT_SLACK;
    let over = eligible & (threshold > band_width);
    let closes_content = (kind == Kind::EdgeEnd) & ((flags & FLAG_HAS_OPENED) == 0);
    let breaks_at_prev = ((flags & FLAG_PREV_BREAK) != 0) & !closes_content;
    let matters =
        eligible & ((flags & FLAG_SHOWN) != 0) & (index > start) & (over | (threshold > lo));
    let mut out_lo = lo;
    if matters {
        let previous = if closes_content {
            content_break
        } else {
            last_break
        };
        if over {
            if wrap_here(
                items,
                index,
                start,
                closes_content,
                breaks_at_prev,
                plan_height,
                (flags & FLAG_SHOWN) != 0,
                threshold,
                previous,
                edges.open_at,
                edges.open_height,
                state,
            ) {
                return PlainEdgeUpdate::new(flags, out_lo, true);
            }
        } else if breaks_at_prev || (previous.index() > start && previous.index() <= index) {
            out_lo = threshold;
        }
    }
    let mut out_flags = flags;
    if kind == Kind::EdgeStart {
        out_flags |= FLAG_HAS_OPENED;
    }
    match kind {
        Kind::EdgeStart if out_flags & FLAG_PREV_BREAK != 0 => {
            if out_flags & FLAG_OPEN_EDGE == 0 {
                edges.open_at = index + 1;
                edges.open_height = plan_height;
                out_flags |= FLAG_OPEN_EDGE;
            }
        }
        Kind::EdgeStart | Kind::EdgeEnd => {}
        _ => {
            if out_flags & FLAG_OPEN_EDGE != 0 {
                edges.open_at = 0;
                out_flags &= !FLAG_OPEN_EDGE;
            }
        }
    }
    PlainEdgeUpdate::new(out_flags, out_lo, false)
}

/// The line breaker of a plain paragraph: text and edge items only, read straight from the chunk.
#[inline(never)]
fn break_line_plain_para(
    items: &ParaView,
    first_indent: f32,
    start: usize,
    len: usize,
    closing_start: usize,
    band_width: f32,
    strut: f32,
    state: &mut LineState,
) -> (usize, bool) {
    let mut edges = PlainEdges::default();
    let mut last_break = BreakPos::default();
    let mut content_break = BreakPos::default();
    let mut lo = state.lo;
    let mut index = start;
    let mut used = 0.0f32;
    let mut tail = 0.0f32;
    let mut flags = 0u32;
    let mut plan_height = strut;
    let variants = items.variants;
    'lines: while index < len {
        let (chunk, _) = items.chunk(index, len - index);
        for item in chunk {
            let item = *item;
            let meta = item.meta();
            let kind = kind_from_code(meta & 7);
            let width = item.width;
            let variant = &variants[usize::from(item.variant()) & PARA_VARIANT_MASK];
            let item_trail = f32::from_bits(variant.trail);
            let kept = if meta & 32 != 0 { item_trail } else { 0.0 };
            if kind == Kind::Text {
                let trail = item_trail
                    + if width > 0.0 && kept >= width {
                        tail
                    } else {
                        0.0
                    };
                let threshold = used + width - trail.max(kept) + first_indent - FIT_SLACK;
                let over = threshold > band_width;
                let matters =
                    ((flags & FLAG_SHOWN) != 0) & (index > start) & (over | (threshold > lo));
                if matters {
                    let breaks_at_prev = (flags & FLAG_PREV_BREAK) != 0;
                    if over {
                        if wrap_here(
                            items,
                            index,
                            start,
                            false,
                            breaks_at_prev,
                            plan_height,
                            (flags & FLAG_SHOWN) != 0,
                            threshold,
                            last_break,
                            edges.open_at,
                            edges.open_height,
                            state,
                        ) {
                            index = state.wrap_index;
                            plan_height = state.wrap_plan;
                            flags = (flags & !FLAG_SHOWN)
                                | if state.wrap_shown { FLAG_SHOWN } else { 0 };
                            break 'lines;
                        }
                    } else if breaks_at_prev
                        || (last_break.index() > start && last_break.index() <= index)
                    {
                        lo = threshold;
                    }
                }
                if flags & FLAG_OPEN_EDGE != 0 {
                    edges.open_at = 0;
                    flags &= !FLAG_OPEN_EDGE;
                }
                used += width;
                flags |= u32::from(meta & 8 != 0);
                plan_height = plan_height.max(f32::from_bits(variant.line_height));
                if !(item_trail > 0.0 && item_trail >= width) {
                    content_break = last_break;
                    flags &= !FLAG_HAS_OPENED;
                }
                tail = trail;
                let break_after = (meta & 16 != 0)
                    && !(tail > 0.0 && index + 1 < len && index + 1 >= closing_start);
                flags = (flags & !FLAG_PREV_BREAK) | (u32::from(break_after) << 1);
                if break_after {
                    last_break = BreakPos {
                        at: ((index + 1) << 1) | usize::from((flags & FLAG_SHOWN) != 0),
                        height: plan_height,
                    };
                }
                index += 1;
                continue;
            }
            let update = plain_edge_item(
                items,
                index,
                start,
                len,
                band_width,
                first_indent,
                tail,
                width,
                item_trail,
                kept,
                meta,
                flags,
                used,
                plan_height,
                lo,
                last_break,
                content_break,
                &mut edges,
                state,
            );
            if update.wrapped() {
                index = state.wrap_index;
                plan_height = state.wrap_plan;
                flags = (flags & !FLAG_SHOWN) | if state.wrap_shown { FLAG_SHOWN } else { 0 };
                break 'lines;
            }
            flags = (update.flags() & !FLAG_WRAP) | u32::from(meta & 8 != 0);
            lo = update.lo();
            used += width;
            index += 1;
        }
    }
    state.lo = lo;
    if flags & FLAG_SHOWN != 0 {
        state.run = LineRun {
            start,
            index,
            block: state.block,
            plan_height,
            first_indent,
            used,
            tail,
            count: state.count,
        };
    }
    (index, flags & FLAG_SHOWN != 0)
}

/// Break the items into lines with the same additions, comparisons and tolerance as `make_plans`.
#[inline(never)]
fn break_lines<I: QItemSource + ?Sized>(
    alignment: &mut Alignment,
    items: &I,
    cfg: &LineCfg<'_>,
    mut floats: Option<FloatBand<'_>>,
    mut atoms: Option<AtomicOut<'_, '_>>,
    state: &mut LineState,
) -> Lines {
    state.reset();
    let len = items.item_count();
    let closing_start = closing_start(items);
    // A quirks-mode line has no strut of its own; its height comes from its visible content.
    let strut = if cfg.quirks {
        0.0
    } else {
        cfg.strut_height.max(0.0)
    };
    let mut index = 0usize;
    while index < len {
        let start = index;
        let band_width = float_line_band(
            &mut floats,
            items,
            index,
            state.block,
            state.count,
            cfg.inline,
            cfg.indent,
            cfg.strut_height,
        );
        if band_width < 0.0 {
            state.block -= band_width;
            continue;
        }
        let first_indent = if state.count == 0 { cfg.indent } else { 0.0 };
        let (next, shown) = break_line(
            items,
            cfg.wrap,
            first_indent,
            start,
            len,
            closing_start,
            band_width,
            strut,
            cfg.quirks,
            state,
        );
        index = next;
        if shown {
            let height = finish_line(alignment, cfg, items, state, &mut floats, &mut atoms);
            if state.record {
                state.ranges.push(LineRange {
                    start: state.run.start as u32,
                    end: state.run.index as u32,
                    block: state.run.block,
                    ascent: state.last.1,
                    height,
                });
            }
            state.count += 1;
            state.block += height.max(FIT_SLACK);
        }
    }
    finish_lines(
        state,
        items,
        state.block.max(0.0),
        state.count,
        cfg,
        cfg.wrap && floats.is_none(),
    )
}

/// Break and finish a plain paragraph without float bands, alignment groups or atomics.
#[inline(never)]
fn break_lines_para_plain(items: &ParaView, cfg: &LineCfg<'_>, state: &mut LineState) -> Lines {
    state.reset();
    let len = items.len;
    let closing_start = closing_start(items);
    let strut = cfg.strut_height.max(0.0);
    let mut index = 0usize;
    while index < len {
        let start = index;
        let first_indent = if state.count == 0 { cfg.indent } else { 0.0 };
        let (next, shown) = break_line_plain_para(
            items,
            first_indent,
            start,
            len,
            closing_start,
            cfg.inline,
            strut,
            state,
        );
        index = next;
        if shown {
            let height = finish_line_plain(cfg, state);
            state.count += 1;
            state.block += height.max(FIT_SLACK);
        }
    }
    finish_lines(
        state,
        items,
        state.block.max(0.0),
        state.count,
        cfg,
        cfg.wrap,
    )
}

/// The lines of the current items at `inline`, without walking the text again.
pub(super) fn line_from_items(
    quick: &mut Quick,
    style: &BoxStyle,
    block_qs: u32,
    inline: f32,
) -> Lines {
    break_para(quick, style, block_qs, inline, None, None, false)
}

/// Break the current items into lines with the block style's metrics.
fn break_para(
    quick: &mut Quick,
    style: &BoxStyle,
    block_qs: u32,
    inline: f32,
    floats: Option<FloatBand<'_>>,
    out: Option<Boxes<'_>>,
    plain: bool,
) -> Lines {
    let cfg = line_cfg(
        style,
        &quick.style_list[block_qs as usize],
        inline,
        quick.quirks,
    );
    if plain
        && !cfg.quirks
        && floats.is_none()
        && out.is_none()
        && quick.atomics.is_empty()
        && quick.alignment.groups().is_empty()
        && cfg.wrap
        && !cfg.break_word
    {
        if let Some(packed) = quick.last_para {
            if let Some(range) = quick.table.para_range(packed) {
                if let Some(view) =
                    ParaView::new(&quick.table.para_items, &quick.table.para_variants, range)
                {
                    return break_lines_para_plain(&view, &cfg, &mut quick.line_state);
                }
            }
        }
    }
    let Quick {
        items,
        atomics,
        alignment,
        line_state,
        ..
    } = quick;
    let atoms = out.map(|out| AtomicOut {
        items: atomics.as_slice(),
        positions: out.positions,
        origin: out.origin,
    });
    break_lines(alignment, items.as_slice(), &cfg, floats, atoms, line_state)
}

#[inline(never)]
fn nodes_key(nodes: &[NodeId]) -> u64 {
    let mut key = mix_key(0xcbf2_9ce4_8422_2325, nodes.len() as u64);
    for node in nodes {
        key = mix_key(key, u64::from(node.raw()));
    }
    key
}

/// Keep the current items for a later width.
pub(super) fn save_items(quick: &mut Quick) -> (u32, u32) {
    let start = quick.saved.len() as u32;
    quick.saved.extend_from_slice(&quick.items);
    (start, quick.items.len() as u32)
}

/// Keep the current items for the line finding of the same cell paragraph.
pub(super) fn save_cell_items(
    quick: &mut Quick,
    style_addr: usize,
    nodes: &[NodeId],
) -> (u32, u32) {
    let range = save_items(quick);
    // The saved items do not carry the rare facts that an overflow check needs.
    if quick.rare.is_empty() {
        quick
            .saved_map
            .insert((style_addr, nodes_key(nodes)), range);
    }
    range
}

/// The lines of the saved items of one paragraph at `inline`.
pub(super) fn saved_lines(
    quick: &mut Quick,
    style: &BoxStyle,
    style_addr: usize,
    start: u32,
    len: u32,
    inline: f32,
) -> Option<Lines> {
    let Quick {
        styles,
        style_list,
        saved,
        alignment,
        line_state,
        quirks,
        ..
    } = quick;
    let block_qs = *styles.get(&style_addr)?;
    if !style_list[block_qs as usize].ok {
        return None;
    }
    let items = saved.get(start as usize..(start + len) as usize)?;
    if *quirks && saved_quirks_refused(items) {
        return None;
    }
    let cfg = line_cfg(style, &style_list[block_qs as usize], inline, *quirks);
    Some(break_lines(alignment, items, &cfg, None, None, line_state))
}

/// Whether an atomic inline box needs the full path, from its style or its inline ancestors.
#[cold]
#[inline(never)]
fn atomics_bad(doc: &Document, atomics: &[AtomicSpec], mut bad: bool) -> bool {
    for spec in atomics {
        let ok = doc
            .with_computed_style(spec.node, crate::style_extract::atomic_quick_ok)
            .unwrap_or(false);
        if !ok {
            bad = true;
            break;
        }
        let mut parent = doc.links(spec.node).and_then(|links| links.parent);
        while let Some(node) = parent {
            let Some((inline, static_pos)) =
                doc.with_computed_style(node, crate::style_extract::inline_position)
            else {
                break;
            };
            if !inline {
                break;
            }
            if !static_pos {
                bad = true;
                break;
            }
            parent = doc.links(node).and_then(|links| links.parent);
        }
        if bad {
            break;
        }
    }
    bad
}

/// Whether the events of a paragraph hold a box that quirks mode lays out differently. `Break`
/// is a `<br>` or a placeholder line, whose break metrics the events do not carry; a newline in
/// the text keeps the event style's extents on its item.
#[inline(never)]
fn events_quirks_refused(events: &[Event]) -> bool {
    events.iter().any(|event| match *event {
        Event::Break | Event::Atomic(_) => true,
        Event::EdgeStart { width, .. } | Event::EdgeEnd { width, .. } => width != 0.0,
        Event::Text { .. } => false,
    })
}

/// Whether saved items hold a box or a break that quirks mode lays out differently. They do not
/// record whether a break came from a `<br>`, so every break item is refused.
#[inline(never)]
fn saved_quirks_refused(items: &[QItem]) -> bool {
    items.iter().any(|item| match item.kind {
        Kind::Break | Kind::Atomic => true,
        Kind::EdgeStart | Kind::EdgeEnd => item.width != 0.0,
        Kind::Text => false,
    })
}

/// Try the quick path. `None` means that the full path must run.
pub(super) fn find(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &mut BoxTree,
    para: Para<'_>,
    mut floats: Option<FloatBand<'_>>,
    out: Option<Boxes<'_>>,
) -> Option<Lines> {
    let Para {
        doc,
        style,
        style_addr,
        text_style,
        nodes,
        inline,
        container,
        pieces,
        buffer,
        atomics,
    } = para;
    let quirks = doc.quirks_mode() != style::context::QuirksMode::NoQuirks;
    quick.quirks = quirks;
    if quirks && !atomics.is_empty() {
        quick.fail(doc, nodes, R_QUIRKS);
        return None;
    }
    if !atomics.is_empty() {
        let align_bad = !matches!(
            style.text_align,
            crate::style_extract::TextAlign::Start | crate::style_extract::TextAlign::Left
        ) || matches!(
            style.text_align_last(),
            Some(
                crate::style_extract::TextAlign::Center
                    | crate::style_extract::TextAlign::Right
                    | crate::style_extract::TextAlign::End
            )
        );
        if atomics_bad(doc, atomics, align_bad) {
            quick.refuse(R_ATOMIC);
            return None;
        }
    }
    let block_qs = match ensure_style(
        quick,
        boxes,
        style_addr,
        |boxes| block_style_id(boxes, style),
        &text.fonts,
        R_BLOCK_STYLE,
    ) {
        Ok(index) => index,
        Err(reason) => {
            quick.fail(doc, nodes, reason);
            return None;
        }
    };
    let saved = (style.display == DisplayMode::TableCell && floats.is_none())
        .then(|| {
            quick
                .saved_map
                .get(&(style_addr, nodes_key(nodes)))
                .copied()
        })
        .flatten();
    if let Some((start, len)) = saved {
        let items = quick.saved.get(start as usize..(start + len) as usize)?;
        if quirks && saved_quirks_refused(items) {
            quick.fail(doc, nodes, R_QUIRKS);
            return None;
        }
        if items_overflow(items, &[], style, inline) {
            quick.fail(doc, nodes, R_OVERFLOW);
            return None;
        }
        let cfg = line_cfg(style, &quick.style_list[block_qs as usize], inline, quirks);
        quick.quick_paragraphs += 1;
        return Some(break_lines(
            &mut quick.alignment,
            items,
            &cfg,
            None,
            None,
            &mut quick.line_state,
        ));
    }
    let cacheable = pieces.is_empty() && atomics.is_empty();
    let dirty = cacheable
        && nodes
            .iter()
            .any(|&node| doc.is_layout_dirty(node) || doc.has_dirty_layout_descendants(node));
    let ident = para_ident(
        doc,
        quick.style_list[block_qs as usize].style_hash,
        nodes,
        &text.fonts,
    );
    if !cacheable || dirty {
        quick.table.para_id.remove(&ident);
    } else if let Some(packed) = quick.table.para_id.get(&ident).copied() {
        let flags = packed.flags();
        let cached = quick.table.para_lines(packed);
        if let Some(range) = quick.table.para_range(packed) {
            if matches!(style.overflow_wrap, OverflowWrap::Normal) {
                if let Some(lines) = cached_lines(
                    quick,
                    ident,
                    range,
                    flags,
                    cached,
                    style,
                    block_qs,
                    inline,
                    quirks,
                    &mut floats,
                ) {
                    set_para_flags(quick, flags);
                    quick.quick_paragraphs += 1;
                    return Some(lines);
                }
                quick.table.para_id.remove(&ident);
            } else if load_para_entry(quick, range, flags) {
                if overflow_refused(quick, style, inline) {
                    quick.fail(doc, nodes, R_OVERFLOW);
                    return None;
                }
                quick.quick_paragraphs += 1;
                return Some(break_para(
                    quick, style, block_qs, inline, floats, None, false,
                ));
            } else {
                quick.table.para_id.remove(&ident);
            }
        } else {
            quick.table.para_id.remove(&ident);
        }
    }
    let text_qs = match ensure_style(
        quick,
        boxes,
        style_addr | 1,
        |_| text_style,
        &text.fonts,
        R_INLINE_STYLE,
    ) {
        Ok(index) => index,
        Err(reason) => {
            quick.fail(doc, nodes, reason);
            return None;
        }
    };
    let mut flow = std::mem::take(&mut quick.flow);
    let mut events = std::mem::take(&mut quick.events);
    let mut breaks = std::mem::take(&mut quick.breaks);
    let walk = Walk {
        doc,
        nodes,
        text_style,
        text_qs,
        inline,
        container,
        pieces,
        buffer,
        atomics,
        base_rtl: style.direction == Direction::Rtl,
    };
    let collected = collect_events(quick, text, boxes, &walk, &mut flow, &mut events);
    let checked = match collected {
        Ok(bytes) if !quirks || !events_quirks_refused(&events) => Ok(bytes),
        Ok(_) => Err(R_QUIRKS),
        Err(reason) => Err(reason),
    };
    let bytes = match checked {
        Ok(bytes) => bytes,
        Err(reason) => {
            quick.flow = flow;
            quick.events = events;
            quick.breaks = breaks;
            quick.table.para_id.remove(&ident);
            quick.fail(doc, nodes, reason);
            return None;
        }
    };
    let base_rtl = style.direction == Direction::Rtl;
    let key = if cacheable {
        None
    } else {
        Some(para_key(quick, text, boxes, &flow, &events, base_rtl))
    };
    if let Err(reason) = segment_events_keyed(
        quick,
        text,
        boxes,
        &flow,
        &events,
        &mut breaks,
        base_rtl,
        key,
    ) {
        quick.flow = flow;
        quick.events = events;
        quick.breaks = breaks;
        quick.table.para_id.remove(&ident);
        quick.fail(doc, nodes, reason);
        return None;
    }
    quick.flow = flow;
    quick.events = events;
    quick.breaks = breaks;
    if overflow_refused(quick, style, inline) {
        quick.fail(doc, nodes, R_OVERFLOW);
        return None;
    }
    quick.quick_paragraphs += 1;
    quick.quick_bytes += bytes;
    let mut plain = false;
    if cacheable {
        match quick.last_para {
            Some(range) => {
                plain = !quirks
                    && plain_para(&quick.items, style, &quick.style_list[block_qs as usize]);
                let flags = u8::from(quick.rare_para) * PARA_RARE
                    | u8::from(quick.punct_para) * PARA_PUNCT
                    | u8::from(quick.cjk_para) * PARA_CJK
                    | u8::from(quick.text_rtl) * PARA_RTL
                    | u8::from(plain) * PARA_PLAIN;
                quick.table.para_id.insert(ident, range.with_flags(flags));
            }
            None => {
                quick.table.para_id.remove(&ident);
            }
        }
    }
    Some(break_para(
        quick, style, block_qs, inline, floats, out, plain,
    ))
}

/// Shaping parameters for a pair check at a text edge, without glyphs.
fn text_params<'a>(
    fonts: &'a FontRegistry,
    boxes: &BoxTree,
    style_id: StyleId,
    font: i32,
    weight: f32,
    source: &'a str,
) -> ShapeRunParams<'a> {
    let style = boxes.style_by_id(style_id);
    let font_id = if font < 0 {
        None
    } else {
        FontId::from_index(font as u32)
    };
    let (bytes, face) = font_id
        .and_then(|id| fonts.font_data(id))
        .unwrap_or((&[], 0));
    let font_blob = font_id
        .and_then(|id| fonts.font_blob(id))
        .map(|(blob, _)| blob);
    ShapeRunParams {
        font_id: font_id.map_or(0, FontId::index),
        font_generation: fonts.generation(),
        font_bytes: bytes,
        font_blob,
        face_index: face,
        font_size_px: style.font_size,
        text: source,
        source_offset: 0,
        is_rtl: false,
        is_vertical: false,
        letter_spacing: style.letter_spacing(),
        word_spacing: style.word_spacing(),
        options: ShapeRunOptions {
            weight,
            optical_size: true,
            kerning: style.font_kerning(),
            ligatures: style.font_ligatures(),
        },
    }
}

/// The last grapheme of the previous piece, when it shapes with the start of this one.
fn join_before<'a>(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &BoxTree,
    flow: &'a str,
    events: &[Event],
    index: usize,
    prev: PrevText,
) -> Option<&'a str> {
    let Event::Text {
        start,
        len,
        style_id,
        qs,
        ..
    } = *events.get(index)?
    else {
        return None;
    };
    let start = start as usize;
    let source = flow.get(start..start + len as usize)?;
    let start = prev.start as usize;
    let prev_source = flow.get(start..start + prev.len as usize)?;
    if !prev_source.chars().next_back().is_some_and(joins_across)
        || !source.chars().next().is_some_and(joins_across)
    {
        return None;
    }
    if quick.style_list[prev.qs as usize].shape_key != quick.style_list[qs as usize].shape_key {
        return None;
    }
    if prev.font < 0 {
        return None;
    }
    let other = edge_grapheme(source, true);
    let first = other.chars().next()?;
    let (font, weight) = resolve_pick(quick, text, boxes, style_id, qs, first);
    if font != prev.font || weight.to_bits() != prev.weight.to_bits() {
        return None;
    }
    let own = edge_grapheme(prev_source, false);
    let params = text_params(
        &text.fonts,
        boxes,
        prev.style_id,
        prev.font,
        prev.weight,
        prev_source,
    );
    text.shaper
        .graphemes_interact(params, own, other)
        .then_some(own)
}

/// The first grapheme of the next piece, when it shapes with the end of this one.
pub(super) fn join_after<'a>(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &BoxTree,
    flow: &'a str,
    events: &[Event],
    index: usize,
    face: (i32, f32),
) -> Option<&'a str> {
    let Event::Text {
        start,
        len,
        style_id,
        qs,
        ..
    } = *events.get(index)?
    else {
        return None;
    };
    let start = start as usize;
    let source = flow.get(start..start + len as usize)?;
    if !source.chars().next_back().is_some_and(joins_across) {
        return None;
    }
    let (font, weight) = face;
    if font < 0 {
        return None;
    }
    let mut next = None;
    for event in &events[index + 1..] {
        match *event {
            Event::EdgeStart { opaque, .. } | Event::EdgeEnd { opaque, .. } => {
                if opaque {
                    return None;
                }
            }
            Event::Text {
                start,
                len,
                style_id,
                qs,
                ..
            } => {
                let start = start as usize;
                let next_source = flow.get(start..start + len as usize)?;
                next = Some((style_id, qs, next_source));
                break;
            }
            Event::Break | Event::Atomic(_) => return None,
        }
    }
    let (next_style, next_qs, next_source) = next?;
    if !next_source.chars().next().is_some_and(joins_across) {
        return None;
    }
    if quick.style_list[qs as usize].shape_key != quick.style_list[next_qs as usize].shape_key {
        return None;
    }
    let other = edge_grapheme(next_source, true);
    let first = other.chars().next()?;
    let (next_font, next_weight) = resolve_pick(quick, text, boxes, next_style, next_qs, first);
    if next_font != font || next_weight.to_bits() != weight.to_bits() {
        return None;
    }
    let own = edge_grapheme(source, false);
    let params = text_params(&text.fonts, boxes, style_id, font, weight, source);
    text.shaper
        .graphemes_interact(params, own, other)
        .then_some(other)
}

#[cfg(test)]
mod tests {
    use super::{fnv_segment, nodes_key, Lines, PhysicalRect, QuickState};
    use wave_dom::NodeId;

    const INIT: u64 = 0xcbf2_9ce4_8422_2325;
    const TEXT: &[u8; 16] = b"the quick brown ";

    /// The old eight-byte step on a 16-byte text: a product leaves a top-byte difference in place,
    /// so the second word can cancel the first.
    fn old_segment(bytes: &[u8; 16]) -> u64 {
        const PRIME: u64 = 0x0000_0100_0000_01b3;
        let mut key = (INIT ^ 16).wrapping_mul(PRIME);
        for chunk in bytes.chunks_exact(8) {
            let word: &[u8; 8] = chunk.try_into().expect("eight bytes");
            key = (key ^ u64::from_le_bytes(*word)).wrapping_mul(PRIME);
        }
        key.wrapping_mul(PRIME)
    }

    fn with_ends(first: u8, last: u8) -> [u8; 16] {
        let mut text = *TEXT;
        text[7] = first;
        text[15] = last;
        text
    }

    #[test]
    fn the_top_byte_of_each_word_keeps_its_own_key() {
        let mut keys = rustc_hash::FxHashSet::default();
        for first in 0x20u8..=0x7e {
            for last in 0x20u8..=0x7e {
                let text = with_ends(first, last);
                assert!(keys.insert(fnv_segment(INIT, &text)), "{first} {last}");
            }
        }
        assert_eq!(keys.len(), 95 * 95);
    }

    #[test]
    fn the_old_step_shares_a_key_where_the_new_one_does_not() {
        let (space_hat, quote_space) = (with_ends(b' ', b'^'), with_ends(b'"', b' '));
        let key = |text: &[u8; 16]| fnv_segment(INIT, text);
        assert_eq!(old_segment(&space_hat), old_segment(&quote_space));
        assert_ne!(key(&space_hat), key(&quote_space));
    }

    #[test]
    fn trailing_nuls_change_the_key_of_a_segment() {
        let keys = [
            fnv_segment(INIT, b"abc"),
            fnv_segment(INIT, b"abc\0"),
            fnv_segment(INIT, b"abc\0\0\0\0\0\0\0"),
            fnv_segment(INIT, b"abcdefgh"),
            fnv_segment(INIT, b"abcdefgh\0\0\0\0\0\0\0\0"),
        ];
        let distinct = keys.iter().collect::<rustc_hash::FxHashSet<_>>();
        assert_eq!(distinct.len(), keys.len());
    }

    #[test]
    fn a_width_inside_the_range_hits_and_outside_misses() {
        let lines = Lines {
            height: 20.0,
            count: 2,
            first: (0.0, 15.0),
            last: (20.0, 15.0),
            widths: [120.0, 300.0],
            scroll: PhysicalRect {
                x: 0.0,
                y: 0.0,
                width: 120.0,
                height: 40.0,
            },
            ink: PhysicalRect::default(),
        };
        let id = crate::BoxId::from_index(1).expect("box id");
        let mut state = QuickState::default();
        state.record(id, &lines);
        assert!(
            state.lines(id, 200.0).is_some(),
            "a resize inside the range hits"
        );
        assert!(
            state.lines(id, 300.0).is_none(),
            "the upper end is outside the range"
        );
        assert!(
            state.lines(id, 119.0).is_none(),
            "the lower end is outside the range"
        );
        state.forget(id);
        assert!(state.lines(id, 200.0).is_none(), "a forgotten range misses");
    }

    #[test]
    fn the_order_of_the_nodes_is_part_of_the_key() {
        let node = |index| NodeId::from_index(index).expect("node id");
        let forward = [node(0), node(1), node(2)];
        let swapped = [forward[0], forward[2], forward[1]];
        let reversed = [forward[2], forward[1], forward[0]];
        assert_ne!(nodes_key(&forward), nodes_key(&swapped));
        assert_ne!(nodes_key(&forward), nodes_key(&reversed));
    }
}
