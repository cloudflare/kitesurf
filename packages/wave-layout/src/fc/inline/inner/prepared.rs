// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Collected and shaped inline content, shared by the measurements, trial layouts and final
//! layout of a box, and by later passes while the box stays clean.

use std::mem::size_of;

use super::*;

/// How much content outlives a pass. Compact contents hold more boxes per byte, so this keeps
/// about the same number of boxes as the old limit did.
const MAX_KEPT_BYTES: usize = 4 << 20;
/// Content beyond that is dropped as a whole at this size, and at the end of the pass.
const MAX_RECENT_BYTES: usize = 2 << 20;

/// What the content of a box depends on besides the box.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct ContentKey {
    pub(super) mode: WritingMode,
    pub(super) quirks: bool,
    pub(super) plaintext: bool,
    pub(super) base_rtl: bool,
    pub(super) central_baseline: bool,
    /// Bases of percentages and relative offsets. Compared only for content that uses them.
    pub(super) basis: f32,
    pub(super) relative_block: Option<f32>,
    /// Room for the text, which decides where `overflow-wrap` splits words.
    pub(super) available: Option<f32>,
}

/// How far the content in the scratch buffers depends on the room it was given.
#[derive(Clone, Copy, Default)]
pub(super) struct SizeUse {
    pub(super) basis: bool,
    /// A word was split.
    pub(super) split: bool,
    /// The widest word that would be split in less room.
    pub(super) widest_word: f32,
}

const EDGE_BREAK_AFTER: u8 = 1 << 0;
const EDGE_START: u8 = 1 << 1;
const EDGE_RTL: u8 = 1 << 2;
const EDGE_CUT_START: u8 = 1 << 3;
const EDGE_CUT_END: u8 = 1 << 4;
const EDGE_PLAIN: u8 = 1 << 5;
const EDGE_COUNTS_UP: u8 = 1 << 6;
const EDGE_EXTRA: u8 = 1 << 7;

const PART_RTL: u8 = 1 << 0;
const PART_VERTICAL: u8 = 1 << 1;
const PART_SOFT_HYPHEN: u8 = 1 << 2;
const PART_BIDI_ONLY: u8 = 1 << 3;
const PART_HIDDEN: u8 = 1 << 4;

#[derive(Clone, Copy)]
struct StoredEdge {
    node_id: Option<NodeId>,
    generated_by: Option<BoxId>,
    width: f32,
    margin: f32,
    opacity: f32,
    offset_x: f32,
    offset_y: f32,
    border: f32,
    ascent: f32,
    descent: f32,
    extents: BoxExtents,
    level: u8,
    flags: u8,
}

impl StoredEdge {
    fn from_edge(edge: Edge, extra: bool) -> Self {
        let mut flags = 0;
        if edge.break_after {
            flags |= EDGE_BREAK_AFTER;
        }
        if edge.start {
            flags |= EDGE_START;
        }
        if edge.rtl {
            flags |= EDGE_RTL;
        }
        if edge.cut_start {
            flags |= EDGE_CUT_START;
        }
        if edge.cut_end {
            flags |= EDGE_CUT_END;
        }
        if edge.plain {
            flags |= EDGE_PLAIN;
        }
        if edge.counts_up {
            flags |= EDGE_COUNTS_UP;
        }
        if extra {
            flags |= EDGE_EXTRA;
        }
        Self {
            node_id: edge.node_id,
            generated_by: edge.generated_by,
            width: edge.width,
            margin: edge.margin,
            opacity: edge.opacity,
            offset_x: edge.offset_x,
            offset_y: edge.offset_y,
            border: edge.border,
            ascent: edge.ascent,
            descent: edge.descent,
            extents: edge.extents,
            level: edge.level,
            flags,
        }
    }

    fn to_edge(self, base: BaselineShift) -> Edge {
        Edge {
            node_id: self.node_id,
            generated_by: self.generated_by,
            width: self.width,
            margin: self.margin,
            opacity: self.opacity,
            level: self.level,
            break_after: self.flags & EDGE_BREAK_AFTER != 0,
            start: self.flags & EDGE_START != 0,
            rtl: self.flags & EDGE_RTL != 0,
            offset_x: self.offset_x,
            offset_y: self.offset_y,
            border: self.border,
            ascent: self.ascent,
            descent: self.descent,
            extents: self.extents,
            base,
            cut_start: self.flags & EDGE_CUT_START != 0,
            cut_end: self.flags & EDGE_CUT_END != 0,
            plain: self.flags & EDGE_PLAIN != 0,
            counts_up: self.flags & EDGE_COUNTS_UP != 0,
        }
    }
}

#[derive(Clone, Copy)]
enum StoredItem {
    Text(TextAtom),
    Edge(StoredEdge),
    Pending(BoxId, Option<NodeId>, BaselineShift, u32, (f32, f32)),
    Atomic(u32),
    Oof(BoxId, bool, Option<NodeId>, (f32, f32)),
    OofBlock(BoxId, bool, Option<NodeId>, (f32, f32)),
    PendingFloat(BoxId, f32, f32),
    Float(u32),
}

struct StoredItems {
    items: Box<[StoredItem]>,
    atomics: Box<[Atomic]>,
    edge_bases: Box<[(u32, BaselineShift)]>,
}

impl StoredItems {
    fn new(items: &[Item]) -> Self {
        let mut stored = Vec::with_capacity(items.len());
        let mut atomics = Vec::new();
        let mut edge_bases = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let item = match *item {
                Item::Text(text) => StoredItem::Text(text),
                Item::Edge(edge) => {
                    if edge.base != BaselineShift::default() {
                        edge_bases.push((index as u32, edge.base));
                    }
                    StoredItem::Edge(StoredEdge::from_edge(edge, false))
                }
                Item::Pending(id, owner, base, offset, position) => {
                    StoredItem::Pending(id, owner, base, offset, position)
                }
                Item::Atomic(atom) => {
                    let at = u32::try_from(atomics.len()).unwrap_or(u32::MAX);
                    atomics.push(atom);
                    StoredItem::Atomic(at)
                }
                Item::Oof(id, flag, owner, position) => StoredItem::Oof(id, flag, owner, position),
                Item::OofBlock(id, flag, owner, position) => {
                    StoredItem::OofBlock(id, flag, owner, position)
                }
                Item::PendingFloat(id, x, y) => StoredItem::PendingFloat(id, x, y),
                Item::Float(at) => StoredItem::Float(at),
            };
            stored.push(item);
        }
        Self {
            items: stored.into_boxed_slice(),
            atomics: atomics.into_boxed_slice(),
            edge_bases: edge_bases.into_boxed_slice(),
        }
    }

    fn restore(&self, out: &mut Vec<Item>) {
        out.reserve(self.items.len());
        let mut bases = self.edge_bases.iter();
        let mut next_base = bases.next().copied();
        for (index, item) in self.items.iter().enumerate() {
            let mut base = BaselineShift::default();
            if let Some((at, value)) = next_base {
                if at as usize == index {
                    base = value;
                    next_base = bases.next().copied();
                }
            }
            out.push(match *item {
                StoredItem::Text(text) => Item::Text(text),
                StoredItem::Edge(edge) => Item::Edge(edge.to_edge(base)),
                StoredItem::Pending(id, owner, base, offset, position) => {
                    Item::Pending(id, owner, base, offset, position)
                }
                StoredItem::Atomic(at) => Item::Atomic(self.atomics[at as usize]),
                StoredItem::Oof(id, flag, owner, position) => Item::Oof(id, flag, owner, position),
                StoredItem::OofBlock(id, flag, owner, position) => {
                    Item::OofBlock(id, flag, owner, position)
                }
                StoredItem::PendingFloat(id, x, y) => Item::PendingFloat(id, x, y),
                StoredItem::Float(at) => Item::Float(at),
            });
        }
    }

    fn bytes(&self) -> usize {
        self.items.len() * size_of::<StoredItem>()
            + self.atomics.len() * size_of::<Atomic>()
            + self.edge_bases.len() * size_of::<(u32, BaselineShift)>()
    }
}

#[derive(Clone, Copy)]
enum StoredRaw {
    Text(RawText),
    Bidi {
        start: u32,
        len: u32,
        style_id: StyleId,
    },
    Edge(StoredEdge),
    Atomic(BoxId, Option<NodeId>, BaselineShift, u32, (f32, f32)),
    Ruby(BoxId, Option<NodeId>, BaselineShift, u32),
    Oof(BoxId, bool, Option<NodeId>, (f32, f32)),
    OofBlock(BoxId, bool, Option<NodeId>, (f32, f32)),
    Float(BoxId, f32, f32),
    Break(StyleId, Option<NodeId>),
    FirstLineBreak(StyleId),
}

struct StoredRaws {
    raw: Box<[StoredRaw]>,
    edge_bases: Box<[(u32, BaselineShift)]>,
}

impl StoredRaws {
    fn new(raw: &[Raw]) -> Self {
        let mut stored = Vec::with_capacity(raw.len());
        let mut edge_bases = Vec::new();
        for (index, entry) in raw.iter().enumerate() {
            let entry = match *entry {
                Raw::Text(text) => StoredRaw::Text(text),
                Raw::Bidi {
                    start,
                    len,
                    style_id,
                } => StoredRaw::Bidi {
                    start,
                    len,
                    style_id,
                },
                Raw::Edge(edge, extra) => {
                    if edge.base != BaselineShift::default() {
                        edge_bases.push((index as u32, edge.base));
                    }
                    StoredRaw::Edge(StoredEdge::from_edge(edge, extra))
                }
                Raw::Atomic(id, owner, base, offset, position) => {
                    StoredRaw::Atomic(id, owner, base, offset, position)
                }
                Raw::Ruby(id, owner, base, offset) => StoredRaw::Ruby(id, owner, base, offset),
                Raw::Oof(id, flag, owner, position) => StoredRaw::Oof(id, flag, owner, position),
                Raw::OofBlock(id, flag, owner, position) => {
                    StoredRaw::OofBlock(id, flag, owner, position)
                }
                Raw::Float(id, x, y) => StoredRaw::Float(id, x, y),
                Raw::Break(style, owner) => StoredRaw::Break(style, owner),
                Raw::FirstLineBreak(style) => StoredRaw::FirstLineBreak(style),
            };
            stored.push(entry);
        }
        Self {
            raw: stored.into_boxed_slice(),
            edge_bases: edge_bases.into_boxed_slice(),
        }
    }

    fn restore(&self, out: &mut Vec<Raw>) {
        out.reserve(self.raw.len());
        let mut bases = self.edge_bases.iter();
        let mut next_base = bases.next().copied();
        for (index, entry) in self.raw.iter().enumerate() {
            let mut base = BaselineShift::default();
            if let Some((at, value)) = next_base {
                if at as usize == index {
                    base = value;
                    next_base = bases.next().copied();
                }
            }
            out.push(match *entry {
                StoredRaw::Text(text) => Raw::Text(text),
                StoredRaw::Bidi {
                    start,
                    len,
                    style_id,
                } => Raw::Bidi {
                    start,
                    len,
                    style_id,
                },
                StoredRaw::Edge(edge) => {
                    Raw::Edge(edge.to_edge(base), edge.flags & EDGE_EXTRA != 0)
                }
                StoredRaw::Atomic(id, owner, base, offset, position) => {
                    Raw::Atomic(id, owner, base, offset, position)
                }
                StoredRaw::Ruby(id, owner, base, offset) => Raw::Ruby(id, owner, base, offset),
                StoredRaw::Oof(id, flag, owner, position) => Raw::Oof(id, flag, owner, position),
                StoredRaw::OofBlock(id, flag, owner, position) => {
                    Raw::OofBlock(id, flag, owner, position)
                }
                StoredRaw::Float(id, x, y) => Raw::Float(id, x, y),
                StoredRaw::Break(style, owner) => Raw::Break(style, owner),
                StoredRaw::FirstLineBreak(style) => Raw::FirstLineBreak(style),
            });
        }
    }

    fn bytes(&self) -> usize {
        self.raw.len() * size_of::<StoredRaw>()
            + self.edge_bases.len() * size_of::<(u32, BaselineShift)>()
    }
}

#[derive(Clone, Copy, Default)]
struct StoredPartRare {
    base: BaselineShift,
    tab: Option<Tab>,
    span_owner: Option<NodeId>,
    first_line: Option<BoxId>,
}

#[derive(Clone, Copy)]
struct StoredPart {
    font_id: u32,
    font_size_px: f32,
    glyph_start: u32,
    glyph_len: u32,
    source_start: u32,
    source_end: u32,
    advance: f32,
    node_id: Option<NodeId>,
    trailing_width: f32,
    line_height: f32,
    ascent: f32,
    descent: f32,
    offset_x: f32,
    offset_y: f32,
    text_base: u32,
    trailing_start: u16,
    trailing_len: u16,
    level: u8,
    flags: u8,
}

impl StoredPart {
    fn from_part(part: Part) -> Self {
        let mut flags = 0;
        if part.run.is_rtl {
            flags |= PART_RTL;
        }
        if part.run.is_vertical {
            flags |= PART_VERTICAL;
        }
        if part.soft_hyphen {
            flags |= PART_SOFT_HYPHEN;
        }
        if part.bidi_only {
            flags |= PART_BIDI_ONLY;
        }
        if part.hidden {
            flags |= PART_HIDDEN;
        }
        Self {
            font_id: part.run.font_id,
            font_size_px: part.run.font_size_px,
            glyph_start: part.run.glyph_start,
            glyph_len: part.run.glyph_len,
            source_start: part.run.source_start,
            source_end: part.run.source_end,
            advance: part.run.advance,
            node_id: part.node_id,
            trailing_width: part.trailing_width,
            line_height: part.line_height,
            ascent: part.ascent,
            descent: part.descent,
            offset_x: part.offset_x,
            offset_y: part.offset_y,
            text_base: part.text_base,
            trailing_start: part.trailing_start,
            trailing_len: part.trailing_len,
            level: part.level,
            flags,
        }
    }

    fn to_part(self, rare: StoredPartRare) -> Part {
        Part {
            run: ShapedRun {
                font_id: self.font_id,
                font_size_px: self.font_size_px,
                glyph_start: self.glyph_start,
                glyph_len: self.glyph_len,
                source_start: self.source_start,
                source_end: self.source_end,
                advance: self.advance,
                is_rtl: self.flags & PART_RTL != 0,
                is_vertical: self.flags & PART_VERTICAL != 0,
            },
            node_id: self.node_id,
            level: self.level,
            tab: rare.tab,
            trailing_start: self.trailing_start,
            trailing_len: self.trailing_len,
            trailing_width: self.trailing_width,
            line_height: self.line_height,
            ascent: self.ascent,
            descent: self.descent,
            base: rare.base,
            offset_x: self.offset_x,
            offset_y: self.offset_y,
            soft_hyphen: self.flags & PART_SOFT_HYPHEN != 0,
            text_base: self.text_base,
            span_owner: rare.span_owner,
            bidi_only: self.flags & PART_BIDI_ONLY != 0,
            hidden: self.flags & PART_HIDDEN != 0,
            first_line: rare.first_line,
        }
    }

    fn has_rare(part: &Part) -> bool {
        part.base != BaselineShift::default()
            || part.tab.is_some()
            || part.span_owner.is_some()
            || part.first_line.is_some()
    }
}

struct StoredParts {
    parts: Box<[StoredPart]>,
    rare: Box<[(u32, StoredPartRare)]>,
}

impl StoredParts {
    fn new(parts: &[Part]) -> Self {
        let mut stored = Vec::with_capacity(parts.len());
        let mut rare = Vec::new();
        for (index, part) in parts.iter().enumerate() {
            let part = *part;
            if StoredPart::has_rare(&part) {
                rare.push((
                    index as u32,
                    StoredPartRare {
                        base: part.base,
                        tab: part.tab,
                        span_owner: part.span_owner,
                        first_line: part.first_line,
                    },
                ));
            }
            stored.push(StoredPart::from_part(part));
        }
        Self {
            parts: stored.into_boxed_slice(),
            rare: rare.into_boxed_slice(),
        }
    }

    fn restore(&self, out: &mut Vec<Part>) {
        out.reserve(self.parts.len());
        let mut rares = self.rare.iter();
        let mut next_rare = rares.next();
        for (index, part) in self.parts.iter().enumerate() {
            let rare = if let Some((at, value)) = next_rare {
                if *at as usize == index {
                    next_rare = rares.next();
                    *value
                } else {
                    StoredPartRare::default()
                }
            } else {
                StoredPartRare::default()
            };
            out.push(part.to_part(rare));
        }
    }

    fn bytes(&self) -> usize {
        self.parts.len() * size_of::<StoredPart>()
            + self.rare.len() * size_of::<(u32, StoredPartRare)>()
    }
}

#[derive(Clone, Copy)]
struct CompactGlyph {
    glyph_id: u16,
    cluster_flags: u16,
    x_advance: f32,
    y_offset: f32,
}

#[derive(Clone, Copy)]
struct ShortGlyph {
    glyph_id: u16,
    cluster_flags: u16,
    x_advance: f32,
}

enum StoredGlyphs {
    Full(Box<[ShapedGlyph]>),
    Compact(Box<[CompactGlyph]>),
    SharedY {
        glyphs: Box<[ShortGlyph]>,
        y_offset: f32,
    },
}

impl StoredGlyphs {
    fn new(glyphs: &[ShapedGlyph]) -> Self {
        let compact = glyphs.iter().all(|glyph| {
            glyph.y_advance.to_bits() == 0
                && glyph.x_offset.to_bits() == 0
                && glyph.glyph_id <= u16::MAX as u32
                && glyph.cluster <= 0x7fff
                && glyph.flags <= 1
        });
        if !compact {
            return Self::Full(glyphs.into());
        }
        let shared_y = glyphs
            .first()
            .filter(|first| {
                glyphs
                    .iter()
                    .all(|glyph| glyph.y_offset.to_bits() == first.y_offset.to_bits())
            })
            .map(|glyph| glyph.y_offset);
        if let Some(y_offset) = shared_y {
            let mut out = Vec::with_capacity(glyphs.len());
            for glyph in glyphs {
                let cluster_flags = (glyph.cluster as u16) | ((glyph.flags as u16) << 15);
                out.push(ShortGlyph {
                    glyph_id: glyph.glyph_id as u16,
                    cluster_flags,
                    x_advance: glyph.x_advance,
                });
            }
            return Self::SharedY {
                glyphs: out.into_boxed_slice(),
                y_offset,
            };
        }
        let mut out = Vec::with_capacity(glyphs.len());
        for glyph in glyphs {
            let cluster_flags = (glyph.cluster as u16) | ((glyph.flags as u16) << 15);
            out.push(CompactGlyph {
                glyph_id: glyph.glyph_id as u16,
                cluster_flags,
                x_advance: glyph.x_advance,
                y_offset: glyph.y_offset,
            });
        }
        Self::Compact(out.into_boxed_slice())
    }

    fn restore(&self, out: &mut Vec<ShapedGlyph>) {
        match self {
            Self::Full(glyphs) => out.extend_from_slice(glyphs),
            Self::Compact(glyphs) => {
                out.reserve(glyphs.len());
                for glyph in glyphs.iter() {
                    out.push(ShapedGlyph {
                        glyph_id: glyph.glyph_id as u32,
                        cluster: (glyph.cluster_flags & 0x7fff) as u32,
                        x_advance: glyph.x_advance,
                        y_advance: 0.0,
                        x_offset: 0.0,
                        y_offset: glyph.y_offset,
                        flags: (glyph.cluster_flags >> 15) as u8,
                    });
                }
            }
            Self::SharedY { glyphs, y_offset } => {
                out.reserve(glyphs.len());
                for glyph in glyphs.iter() {
                    out.push(ShapedGlyph {
                        glyph_id: glyph.glyph_id as u32,
                        cluster: (glyph.cluster_flags & 0x7fff) as u32,
                        x_advance: glyph.x_advance,
                        y_advance: 0.0,
                        x_offset: 0.0,
                        y_offset: *y_offset,
                        flags: (glyph.cluster_flags >> 15) as u8,
                    });
                }
            }
        }
    }

    fn bytes(&self) -> usize {
        match self {
            Self::Full(glyphs) => glyphs.len() * size_of::<ShapedGlyph>(),
            Self::Compact(glyphs) => glyphs.len() * size_of::<CompactGlyph>(),
            Self::SharedY { glyphs, .. } => glyphs.len() * size_of::<ShortGlyph>(),
        }
    }
}

struct ContentData {
    text: Box<str>,
    generated: Box<[(u32, BoxId)]>,
    pieces: Box<[TextPiece]>,
    source_offsets: Box<[(u32, u32)]>,
    raw: StoredRaws,
    items: StoredItems,
    parts: StoredParts,
    glyphs: StoredGlyphs,
    para_bidi: Box<[BidiRun]>,
    para_base: Box<[(u32, bool)]>,
    owners: Box<[(NodeId, RelativeOwner)]>,
    breakable: Box<[(u32, Clusters)]>,
}

impl ContentData {
    fn bytes(&self) -> usize {
        size_of::<Self>()
            + self.text.len()
            + self.generated.len() * size_of::<(u32, BoxId)>()
            + self.pieces.len() * size_of::<TextPiece>()
            + self.source_offsets.len() * size_of::<(u32, u32)>()
            + self.raw.bytes()
            + self.items.bytes()
            + self.parts.bytes()
            + self.glyphs.bytes()
            + self.para_bidi.len() * size_of::<BidiRun>()
            + self.para_base.len() * size_of::<(u32, bool)>()
            + self.owners.len() * size_of::<(NodeId, RelativeOwner)>()
            + self.breakable.len() * size_of::<(u32, Clusters)>()
    }
}

struct Content {
    key: ContentKey,
    /// The pass that prepared it.
    prepared: u32,
    size_use: SizeUse,
    style_count: usize,
    /// Index in the store's style pool, or 0 for none.
    styles: u32,
    data: Option<Box<ContentData>>,
}

impl Content {
    fn fits(&self, key: &ContentKey, style_count: usize) -> bool {
        let own = &self.key;
        let same_room = own.available == key.available
            || (!self.size_use.split
                && key
                    .available
                    .is_none_or(|room| room >= self.size_use.widest_word));
        let same_basis = !self.size_use.basis
            || (own.basis == key.basis && own.relative_block == key.relative_block);
        same_room
            && same_basis
            && own.mode == key.mode
            && own.quirks == key.quirks
            && own.plaintext == key.plaintext
            && own.base_rtl == key.base_rtl
            && own.central_baseline == key.central_baseline
            // Ids of styles outside the box tree count on from those in it.
            && (self.styles == 0 || self.style_count == style_count)
    }

    fn bytes(&self) -> usize {
        size_of::<Self>() + self.data.as_deref().map_or(0, ContentData::bytes)
    }
}

fn mix(hash: &mut u64, value: u64) {
    *hash = (*hash ^ value).wrapping_mul(0x517c_c1b7_2722_0a95);
}

fn style_hash(style: &BoxStyle) -> u64 {
    let mut hash = 0u64;
    mix(&mut hash, style.font_size.to_bits() as u64);
    mix(&mut hash, style.font_weight.to_bits() as u64);
    mix(
        &mut hash,
        style
            .line_height
            .map_or(u32::MAX as u64, |value| value.to_bits() as u64),
    );
    mix(&mut hash, style.display as u8 as u64);
    mix(&mut hash, style.position as u8 as u64);
    mix(&mut hash, style.writing_mode as u8 as u64);
    mix(&mut hash, style.flags as u64);
    mix(&mut hash, style.letter_spacing.to_bits() as u64);
    hash
}

fn styles_hash(styles: &[BoxStyle]) -> u64 {
    let mut hash = 0u64;
    mix(&mut hash, styles.len() as u64);
    for style in styles {
        mix(&mut hash, style_hash(style));
    }
    hash
}

struct StyleSlot {
    list: Box<[BoxStyle]>,
    uses: u32,
    hash: u64,
}

#[derive(Default)]
struct Store {
    contents: FxHashMap<BoxId, Content>,
    styles: Vec<Option<StyleSlot>>,
    style_buckets: FxHashMap<u64, Vec<u32>>,
    free_styles: Vec<u32>,
    bytes: usize,
}

impl Store {
    fn style_added_bytes(&self, styles: &[BoxStyle]) -> usize {
        if styles.is_empty() {
            return 0;
        }
        let hash = styles_hash(styles);
        if let Some(ids) = self.style_buckets.get(&hash) {
            for &id in ids {
                if let Some(slot) = &self.styles[(id - 1) as usize] {
                    if slot.list.as_ref() == styles {
                        return 0;
                    }
                }
            }
        }
        std::mem::size_of_val(styles)
    }

    fn intern_styles(&mut self, styles: &[BoxStyle]) -> u32 {
        if styles.is_empty() {
            return 0;
        }
        let hash = styles_hash(styles);
        if let Some(ids) = self.style_buckets.get(&hash) {
            for &id in ids {
                if let Some(slot) = &mut self.styles[(id - 1) as usize] {
                    if slot.list.as_ref() == styles {
                        slot.uses += 1;
                        return id;
                    }
                }
            }
        }
        let boxed: Box<[BoxStyle]> = styles.into();
        self.bytes += std::mem::size_of_val(boxed.as_ref());
        let id = if let Some(id) = self.free_styles.pop() {
            self.styles[(id - 1) as usize] = Some(StyleSlot {
                list: boxed,
                uses: 1,
                hash,
            });
            id
        } else {
            self.styles.push(Some(StyleSlot {
                list: boxed,
                uses: 1,
                hash,
            }));
            self.styles.len() as u32
        };
        self.style_buckets.entry(hash).or_default().push(id);
        id
    }

    fn release_styles(&mut self, id: u32) {
        if id == 0 {
            return;
        }
        let index = (id - 1) as usize;
        let Some(slot) = self.styles[index].as_mut() else {
            return;
        };
        debug_assert!(slot.uses > 0);
        slot.uses -= 1;
        if slot.uses > 0 {
            return;
        }
        let Some(slot) = self.styles[index].take() else {
            return;
        };
        let released = std::mem::size_of_val(slot.list.as_ref());
        debug_assert!(self.bytes >= released);
        self.bytes -= released;
        let mut empty = false;
        if let Some(ids) = self.style_buckets.get_mut(&slot.hash) {
            if let Some(at) = ids.iter().position(|&other| other == id) {
                ids.swap_remove(at);
            }
            empty = ids.is_empty();
        }
        if empty {
            self.style_buckets.remove(&slot.hash);
        }
        self.free_styles.push(id);
    }

    fn styles_of(&self, id: u32) -> &[BoxStyle] {
        if id == 0 {
            return &[];
        }
        self.styles
            .get((id - 1) as usize)
            .and_then(|slot| slot.as_ref())
            .map_or(&[], |slot| slot.list.as_ref())
    }

    fn insert(&mut self, root: BoxId, mut content: Content, styles: &[BoxStyle]) {
        content.styles = self.intern_styles(styles);
        self.bytes += content.bytes();
        if let Some(old) = self.contents.insert(root, content) {
            self.bytes -= old.bytes();
            self.release_styles(old.styles);
        }
        debug_assert_eq!(self.bytes, self.held_bytes());
    }

    fn remove(&mut self, root: BoxId) {
        if let Some(old) = self.contents.remove(&root) {
            self.bytes -= old.bytes();
            self.release_styles(old.styles);
        }
        debug_assert_eq!(self.bytes, self.held_bytes());
    }

    fn held_bytes(&self) -> usize {
        self.contents.values().map(Content::bytes).sum::<usize>()
            + self
                .styles
                .iter()
                .flatten()
                .map(|slot| std::mem::size_of_val(slot.list.as_ref()))
                .sum::<usize>()
    }
}

/// The prepared contents of a box tree. Style ids in them hold for as long as it does.
#[derive(Default)]
pub(crate) struct PreparedInlines {
    kept: Store,
    recent: Store,
    /// Style ids in the box tree by the address of the computed style. Only a layout pass has it:
    /// a restyle after the pass can free a style and give its address to another one.
    computed_styles: Option<FxHashMap<usize, StyleId>>,
}

impl std::fmt::Debug for PreparedInlines {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedInlines")
            .field("bytes", &self.kept.bytes)
            .finish_non_exhaustive()
    }
}

impl PreparedInlines {
    pub(crate) fn begin_pass(&mut self) {
        self.computed_styles = Some(FxHashMap::default());
    }

    pub(crate) fn computed_style(&self, key: usize) -> Option<StyleId> {
        self.computed_styles.as_ref()?.get(&key).copied()
    }

    pub(crate) fn remember_computed_style(&mut self, key: usize, id: StyleId) {
        if let Some(styles) = &mut self.computed_styles {
            styles.insert(key, id);
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.kept.contents.is_empty()
    }

    /// Forget contents that can hold the old style of `box_id`: its own and those of its ancestors.
    pub(crate) fn forget_around(&mut self, boxes: &BoxTree, box_id: BoxId) {
        let mut current = Some(box_id).filter(|_| !self.is_empty());
        while let Some(id) = current {
            self.kept.remove(id);
            current = boxes.get(id).and_then(|node| node.parent);
        }
    }

    /// Forget the content of a box whose text changed since. Those around it have none of it, so
    /// theirs can stay.
    pub(crate) fn forget(&mut self, root: BoxId) {
        self.kept.remove(root);
        self.recent.remove(root);
    }

    pub(crate) fn end_pass(&mut self) {
        self.computed_styles = None;
        self.recent = Store::default();
    }

    fn get(&self, root: BoxId) -> Option<(&Content, &[BoxStyle])> {
        if let Some(content) = self.kept.contents.get(&root) {
            return Some((content, self.kept.styles_of(content.styles)));
        }
        let content = self.recent.contents.get(&root)?;
        Some((content, self.recent.styles_of(content.styles)))
    }

    fn insert(
        &mut self,
        root: BoxId,
        content: Content,
        styles: &[BoxStyle],
        can_outlive_pass: bool,
    ) {
        self.kept.remove(root);
        let style_bytes = self.kept.style_added_bytes(styles);
        if can_outlive_pass && self.kept.bytes + content.bytes() + style_bytes <= MAX_KEPT_BYTES {
            self.recent.remove(root);
            self.kept.insert(root, content, styles);
            return;
        }
        if self.recent.bytes > MAX_RECENT_BYTES {
            self.recent = Store::default();
        }
        self.recent.insert(root, content, styles);
    }
}

/// Fill `s` with the shaped content of `root`, from an earlier use if one fits.
pub(super) fn prepare(
    ctx: &mut LayoutCtx<'_>,
    root: BoxId,
    space: &ConstraintSpace,
    key: ContentKey,
    s: &mut InlineScratch,
) {
    let style_count = ctx.boxes.style_count();
    if let Some((content, styles)) = ctx.cache.prepared.get(root) {
        if content.fits(&key, style_count) && ctx.cache.measures.holds(root, content.prepared) {
            restore(content, styles, s);
            return;
        }
    }
    collect(ctx, root, space, key.relative_block, s);
    shape_items(ctx, s, false, key.available, key.plaintext, key.base_rtl);
    let has_data = !s.collapsed_buf.is_empty()
        || !s.generated_texts.is_empty()
        || !s.text_pieces.is_empty()
        || !s.source_offsets.is_empty()
        || !s.raw.is_empty()
        || !s.items.is_empty()
        || !s.parts_pool.is_empty()
        || !s.shaped.glyphs.is_empty()
        || !s.para_bidi.is_empty()
        || !s.para_base.is_empty()
        || !s.relative_owners.is_empty()
        || !s.breakable.is_empty();
    let data = has_data.then(|| {
        Box::new(ContentData {
            text: s.collapsed_buf.as_str().into(),
            generated: s.generated_texts.as_slice().into(),
            pieces: s.text_pieces.as_slice().into(),
            source_offsets: s.source_offsets.as_slice().into(),
            raw: StoredRaws::new(&s.raw),
            items: StoredItems::new(&s.items),
            parts: StoredParts::new(&s.parts_pool),
            glyphs: StoredGlyphs::new(&s.shaped.glyphs),
            para_bidi: s.para_bidi.as_slice().into(),
            para_base: s.para_base.as_slice().into(),
            owners: s
                .relative_owners
                .iter()
                .map(|(node, owner)| (*node, owner.clone()))
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            breakable: s.breakable.as_slice().into(),
        })
    });
    let content = Content {
        key,
        prepared: ctx.cache.measures.pass(),
        size_use: s.size_use,
        style_count,
        styles: 0,
        data,
    };
    // The first line gets its style from sources that every pass collects again.
    let can_outlive_pass = !ctx.first_line_sources.contains_key(&root);
    ctx.cache
        .prepared
        .insert(root, content, &s.dom_styles, can_outlive_pass);
}

fn restore(content: &Content, styles: &[BoxStyle], s: &mut InlineScratch) {
    if !styles.is_empty() {
        s.dom_styles.extend_from_slice(styles);
    }
    s.size_use = content.size_use;
    let Some(data) = content.data.as_deref() else {
        return;
    };
    s.collapsed_buf.push_str(&data.text);
    s.generated_texts.extend_from_slice(&data.generated);
    s.text_pieces.extend_from_slice(&data.pieces);
    s.source_offsets.extend_from_slice(&data.source_offsets);
    data.raw.restore(&mut s.raw);
    data.items.restore(&mut s.items);
    data.parts.restore(&mut s.parts_pool);
    data.glyphs.restore(&mut s.shaped.glyphs);
    s.para_bidi.extend_from_slice(&data.para_bidi);
    s.para_base.extend_from_slice(&data.para_base);
    s.relative_owners.reserve(data.owners.len());
    s.relative_owners.extend(
        data.owners
            .iter()
            .map(|(node, owner)| (*node, owner.clone())),
    );
    s.breakable.extend_from_slice(&data.breakable);
}
