// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Collected and shaped inline content, shared by the measurements, trial layouts and final
//! layout of a box, and by later passes while the box stays clean.

use std::mem::size_of;

use super::*;
use crate::fc::inline::baseline::AlignGroup;

/// How much content outlives a pass. Compact contents hold more boxes per byte, so this keeps
/// at least the number of boxes the old limit did.
const MAX_KEPT_BYTES: usize = 6 << 20;
/// Content beyond that is dropped as a whole at this size, and at the end of the pass.
const MAX_RECENT_BYTES: usize = 1 << 20;
/// A single paragraph whose prepared form is larger than this is not cached.
const MAX_PARAGRAPH_BYTES: usize = 256 << 10;

/// What the content of a box depends on besides the box.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct ContentKey {
    pub(super) mode: WritingMode,
    pub(super) quirks: bool,
    pub(super) plaintext: bool,
    pub(super) base_rtl: bool,
    pub(super) central_baseline: bool,
    /// What the space at the two ends of a ruby base depends on.
    pub(super) ruby_keeps_space: bool,
    pub(super) ruby_ends_line: bool,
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

const EDGE_BREAK_AFTER: u16 = 1 << 0;
const EDGE_START: u16 = 1 << 1;
const EDGE_RTL: u16 = 1 << 2;
const EDGE_CUT_START: u16 = 1 << 3;
const EDGE_CUT_END: u16 = 1 << 4;
const EDGE_PLAIN: u16 = 1 << 5;
const EDGE_COUNTS_UP: u16 = 1 << 6;
const EDGE_IS_RUBY: u16 = 1 << 7;
const EDGE_CLONE: u16 = 1 << 8;
const EDGE_HAS_MARGIN: u16 = 1 << 9;
const EDGE_STAND_IN: u16 = 1 << 10;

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
    other_width: f32,
    ascent: f32,
    descent: f32,
    extents: BoxExtents,
    level: u8,
    flags: u16,
}

impl StoredEdge {
    fn from_edge(edge: Edge) -> Self {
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
        if edge.is_ruby {
            flags |= EDGE_IS_RUBY;
        }
        if edge.clone {
            flags |= EDGE_CLONE;
        }
        if edge.has_margin {
            flags |= EDGE_HAS_MARGIN;
        }
        if edge.stand_in {
            flags |= EDGE_STAND_IN;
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
            other_width: edge.other_width,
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
            clone: self.flags & EDGE_CLONE != 0,
            other_width: self.other_width,
            ascent: self.ascent,
            descent: self.descent,
            extents: self.extents,
            base,
            cut_start: self.flags & EDGE_CUT_START != 0,
            cut_end: self.flags & EDGE_CUT_END != 0,
            plain: self.flags & EDGE_PLAIN != 0,
            counts_up: self.flags & EDGE_COUNTS_UP != 0,
            is_ruby: self.flags & EDGE_IS_RUBY != 0,
            has_margin: self.flags & EDGE_HAS_MARGIN != 0,
            stand_in: self.flags & EDGE_STAND_IN != 0,
        }
    }
}

const TEXT_VISIBLE: u16 = 1 << 0;
const TEXT_BREAK_AFTER: u16 = 1 << 1;
const TEXT_MANDATORY: u16 = 1 << 2;
const TEXT_FORCED_BREAK: u16 = 1 << 3;
const TEXT_CONDITIONAL: u16 = 1 << 4;
const TEXT_CLEAR_SHIFT: u16 = 5;
const TEXT_IS_CUT: u16 = 1 << 7;
/// The space at the end hangs, or stays in the line. It has one width, whichever of them it does.
const TEXT_HANGS: u16 = 1 << 8;
const TEXT_KEEPS_SPACE: u16 = 1 << 9;
const TEXT_STARTS_SPACE: u16 = 1 << 10;

#[derive(Clone, Copy)]
struct StoredText {
    part_start: u32,
    space: f32,
    break_metrics: (f32, f32),
    part_len: u16,
    flags: u16,
}

fn clear_code(clear: ClearSide) -> u16 {
    match clear {
        ClearSide::None => 0,
        ClearSide::Left => 1,
        ClearSide::Right => 2,
        ClearSide::Both => 3,
    }
}

fn clear_from_code(code: u16) -> ClearSide {
    match code & 3 {
        1 => ClearSide::Left,
        2 => ClearSide::Right,
        3 => ClearSide::Both,
        _ => ClearSide::None,
    }
}

impl StoredText {
    fn from_text(text: TextAtom) -> Self {
        let mut flags = clear_code(text.clear) << TEXT_CLEAR_SHIFT;
        if text.visible {
            flags |= TEXT_VISIBLE;
        }
        if text.break_after {
            flags |= TEXT_BREAK_AFTER;
        }
        if text.mandatory {
            flags |= TEXT_MANDATORY;
        }
        if text.forced_break {
            flags |= TEXT_FORCED_BREAK;
        }
        if text.conditional_hyphen {
            flags |= TEXT_CONDITIONAL;
        }
        if text.is_cut {
            flags |= TEXT_IS_CUT;
        }
        if text.trailing_width != 0.0 {
            flags |= TEXT_HANGS;
        }
        if text.kept_space != 0.0 {
            flags |= TEXT_KEEPS_SPACE;
        }
        if text.starts_space {
            flags |= TEXT_STARTS_SPACE;
        }
        let space = text.trailing_space;
        debug_assert!([0.0, space].contains(&text.trailing_width));
        debug_assert!([0.0, space].contains(&text.kept_space));
        Self {
            part_start: text.part_start,
            space,
            break_metrics: text.break_metrics,
            part_len: text.part_len,
            flags,
        }
    }

    fn to_text(self, newline: Option<(NodeId, u32)>) -> TextAtom {
        let f = self.flags;
        let space_if = |flag: u16| if f & flag != 0 { self.space } else { 0.0 };
        TextAtom {
            part_start: self.part_start,
            part_len: self.part_len,
            trailing_width: space_if(TEXT_HANGS),
            trailing_space: self.space,
            starts_space: f & TEXT_STARTS_SPACE != 0,
            kept_space: space_if(TEXT_KEEPS_SPACE),
            is_cut: f & TEXT_IS_CUT != 0,
            visible: f & TEXT_VISIBLE != 0,
            break_after: f & TEXT_BREAK_AFTER != 0,
            mandatory: f & TEXT_MANDATORY != 0,
            forced_break: f & TEXT_FORCED_BREAK != 0,
            conditional_hyphen: f & TEXT_CONDITIONAL != 0,
            clear: clear_from_code(f >> TEXT_CLEAR_SHIFT),
            break_metrics: self.break_metrics,
            newline,
        }
    }
}

#[derive(Clone, Copy)]
enum StoredItem {
    Text(StoredText),
    Edge(u32),
    Pending(BoxId, Option<NodeId>, BaselineShift, u32, (f32, f32)),
    Atomic(u32),
    Oof(BoxId, bool, Option<NodeId>, (f32, f32)),
    OofBlock(BoxId, bool, Option<NodeId>, (f32, f32)),
    PendingFloat(BoxId, f32, f32),
    Float(u32),
}

struct StoredItemsRare {
    atomics: Box<[Atomic]>,
    edges: Box<[StoredEdge]>,
    edge_bases: Box<[(u32, BaselineShift)]>,
    newlines: Box<[(u32, NodeId, u32)]>,
}

struct StoredItems {
    items: Box<[StoredItem]>,
    rare: Option<Box<StoredItemsRare>>,
}

#[inline]
fn rare_at<T: Copy>(list: &[(u32, T)], at: &mut usize, index: usize) -> Option<T> {
    let &(position, value) = list.get(*at)?;
    if position as usize != index {
        return None;
    }
    *at += 1;
    Some(value)
}
#[inline]
fn rare_pair(list: &[(u32, f32, f32)], at: &mut usize, index: usize) -> (f32, f32) {
    let Some(&(position, first, second)) = list.get(*at) else {
        return (0.0, 0.0);
    };
    if position as usize != index {
        return (0.0, 0.0);
    }
    *at += 1;
    (first, second)
}
#[inline]
fn rare_triple(list: &[(u32, NodeId, u32)], at: &mut usize, index: usize) -> Option<(NodeId, u32)> {
    let &(position, node, offset) = list.get(*at)?;
    if position as usize != index {
        return None;
    }
    *at += 1;
    Some((node, offset))
}
impl StoredItems {
    fn new(items: &[Item], atomics_pool: &[Atomic], edges_pool: &[Edge]) -> Self {
        let mut stored = Vec::with_capacity(items.len());
        let mut atomics = Vec::new();
        let mut edges = Vec::new();
        let mut edge_bases = Vec::new();
        let mut newlines = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let item = match *item {
                Item::Text(text) => {
                    if let Some((node, offset)) = text.newline {
                        newlines.push((index as u32, node, offset));
                    }
                    StoredItem::Text(StoredText::from_text(text))
                }
                Item::Edge(edge_index) => match edges_pool.get(edge_index as usize) {
                    Some(edge) => {
                        if edge.base != BaselineShift::default() {
                            edge_bases.push((index as u32, edge.base));
                        }
                        let at = u32::try_from(edges.len()).unwrap_or(u32::MAX);
                        edges.push(StoredEdge::from_edge(*edge));
                        StoredItem::Edge(at)
                    }
                    None => StoredItem::Edge(u32::MAX),
                },
                Item::Pending(id, owner, base, offset, position) => {
                    StoredItem::Pending(id, owner, base, offset, position)
                }
                Item::Atomic(index) => match atomics_pool.get(index as usize) {
                    Some(atom) => {
                        let at = u32::try_from(atomics.len()).unwrap_or(u32::MAX);
                        atomics.push(*atom);
                        StoredItem::Atomic(at)
                    }
                    None => StoredItem::Atomic(u32::MAX),
                },
                Item::Oof(id, flag, owner, position) => StoredItem::Oof(id, flag, owner, position),
                Item::OofBlock(id, flag, owner, position) => {
                    StoredItem::OofBlock(id, flag, owner, position)
                }
                Item::PendingFloat(id, x, y) => StoredItem::PendingFloat(id, x, y),
                Item::Float(at) => StoredItem::Float(at),
            };
            stored.push(item);
        }
        let has_rare = !atomics.is_empty()
            || !edges.is_empty()
            || !edge_bases.is_empty()
            || !newlines.is_empty();
        let rare = has_rare.then(|| {
            Box::new(StoredItemsRare {
                atomics: atomics.into_boxed_slice(),
                edges: edges.into_boxed_slice(),
                edge_bases: edge_bases.into_boxed_slice(),
                newlines: newlines.into_boxed_slice(),
            })
        });
        Self {
            items: stored.into_boxed_slice(),
            rare,
        }
    }

    fn restore(
        &self,
        out: &mut Vec<Item>,
        atomics_pool: &mut Vec<Atomic>,
        edges_pool: &mut Vec<Edge>,
    ) {
        out.reserve(self.items.len());
        let rare = self.rare.as_deref();
        let has_rare = rare.is_some();
        let atomics = rare.map_or(&[][..], |rare| rare.atomics.as_ref());
        let edges = rare.map_or(&[][..], |rare| rare.edges.as_ref());
        let bases = rare.map_or(&[][..], |rare| rare.edge_bases.as_ref());
        let newlines = rare.map_or(&[][..], |rare| rare.newlines.as_ref());
        let (mut base_at, mut newline_at) = (0usize, 0usize);
        for (index, item) in self.items.iter().enumerate() {
            let (base, newline) = if has_rare {
                (
                    rare_at(bases, &mut base_at, index).unwrap_or_default(),
                    rare_triple(newlines, &mut newline_at, index),
                )
            } else {
                (BaselineShift::default(), None)
            };
            out.push(match *item {
                StoredItem::Text(text) => Item::Text(text.to_text(newline)),
                StoredItem::Edge(at) => match edges.get(at as usize) {
                    Some(edge) => {
                        let index = u32::try_from(edges_pool.len()).unwrap_or(u32::MAX);
                        edges_pool.push(edge.to_edge(base));
                        Item::Edge(index)
                    }
                    None => continue,
                },
                StoredItem::Pending(id, owner, base, offset, position) => {
                    Item::Pending(id, owner, base, offset, position)
                }
                StoredItem::Atomic(at) => match atomics.get(at as usize) {
                    Some(atom) => {
                        let index = u32::try_from(atomics_pool.len()).unwrap_or(u32::MAX);
                        atomics_pool.push(*atom);
                        Item::Atomic(index)
                    }
                    None => continue,
                },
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
            + self.rare.as_deref().map_or(0, |rare| {
                size_of::<StoredItemsRare>()
                    + rare.atomics.len() * size_of::<Atomic>()
                    + rare.edges.len() * size_of::<StoredEdge>()
                    + rare.edge_bases.len() * size_of::<(u32, BaselineShift)>()
                    + rare.newlines.len() * size_of::<(u32, NodeId, u32)>()
            })
    }
}

const PART_SOFT_HYPHEN: u8 = 1 << 0;
const PART_BIDI_ONLY: u8 = 1 << 1;
const PART_HIDDEN: u8 = 1 << 2;
const PART_SPACING_TRIM: u8 = 1 << 3;

#[derive(Clone, Copy)]
struct StoredPart {
    run: ShapedRun,
    node_id: Option<NodeId>,
    span_owner: Option<NodeId>,
    text_base: u32,
    trailing_width: f32,
    trailing_start: u16,
    trailing_len: u16,
    metrics: u16,
    level: u8,
    flags: u8,
}

struct StoredPartsRare {
    tabs: Box<[(u32, Tab)]>,
    bases: Box<[(u32, BaselineShift)]>,
    offsets: Box<[(u32, f32, f32)]>,
    first_lines: Box<[(u32, BoxId)]>,
    trims: Box<[(u32, f32, f32)]>,
}

struct StoredParts {
    parts: Box<[StoredPart]>,
    /// Distinct `(line_height, ascent, descent)` triples the parts use.
    metrics: Box<[(f32, f32, f32)]>,
    rare: Option<Box<StoredPartsRare>>,
}

fn same_metrics(a: (f32, f32, f32), b: (f32, f32, f32)) -> bool {
    a.0.to_bits() == b.0.to_bits()
        && a.1.to_bits() == b.1.to_bits()
        && a.2.to_bits() == b.2.to_bits()
}

impl StoredParts {
    fn new(parts: &[Part]) -> Self {
        let mut stored = Vec::with_capacity(parts.len());
        let mut metrics: Vec<(f32, f32, f32)> = Vec::new();
        let mut tabs = Vec::new();
        let mut bases = Vec::new();
        let mut offsets = Vec::new();
        let mut first_lines = Vec::new();
        let mut trims = Vec::new();
        for (index, part) in parts.iter().enumerate() {
            let index = index as u32;
            if let Some(tab) = part.tab {
                tabs.push((index, tab));
            }
            if part.base != BaselineShift::default() {
                bases.push((index, part.base));
            }
            if part.offset_x != 0.0 || part.offset_y != 0.0 {
                offsets.push((index, part.offset_x, part.offset_y));
            }
            if let Some(first_line) = part.first_line {
                first_lines.push((index, first_line));
            }
            if part.trim_leading != 0.0 || part.trim_trailing != 0.0 {
                trims.push((index, part.trim_leading, part.trim_trailing));
            }
            let own = (part.line_height, part.ascent, part.descent);
            let at = match metrics.iter().position(|&known| same_metrics(known, own)) {
                Some(at) => at,
                None => {
                    let at = metrics.len();
                    metrics.push(own);
                    at
                }
            };
            let mut flags = 0u8;
            if part.soft_hyphen {
                flags |= PART_SOFT_HYPHEN;
            }
            if part.bidi_only {
                flags |= PART_BIDI_ONLY;
            }
            if part.hidden {
                flags |= PART_HIDDEN;
            }
            if part.spacing_trim {
                flags |= PART_SPACING_TRIM;
            }
            stored.push(StoredPart {
                run: part.run,
                node_id: part.node_id,
                span_owner: part.span_owner,
                text_base: part.text_base,
                trailing_width: part.trailing_width,
                trailing_start: part.trailing_start,
                trailing_len: part.trailing_len,
                metrics: u16::try_from(at).unwrap_or(u16::MAX),
                level: part.level,
                flags,
            });
        }
        let has_rare = !tabs.is_empty()
            || !bases.is_empty()
            || !offsets.is_empty()
            || !first_lines.is_empty()
            || !trims.is_empty();
        let rare = has_rare.then(|| {
            Box::new(StoredPartsRare {
                tabs: tabs.into_boxed_slice(),
                bases: bases.into_boxed_slice(),
                offsets: offsets.into_boxed_slice(),
                first_lines: first_lines.into_boxed_slice(),
                trims: trims.into_boxed_slice(),
            })
        });
        Self {
            parts: stored.into_boxed_slice(),
            metrics: metrics.into_boxed_slice(),
            rare,
        }
    }

    fn restore(&self, out: &mut Vec<Part>) {
        out.reserve(self.parts.len());
        let rare = self.rare.as_deref();
        let tabs = rare.map_or(&[][..], |rare| rare.tabs.as_ref());
        let bases = rare.map_or(&[][..], |rare| rare.bases.as_ref());
        let offsets = rare.map_or(&[][..], |rare| rare.offsets.as_ref());
        let first_lines = rare.map_or(&[][..], |rare| rare.first_lines.as_ref());
        let trims = rare.map_or(&[][..], |rare| rare.trims.as_ref());
        let has_rare = rare.is_some();
        let (mut tab_at, mut base_at, mut offset_at, mut first_at) = (0, 0, 0, 0);
        let mut trim_at = 0;
        for (index, part) in self.parts.iter().enumerate() {
            let (tab, base, offset, first_line, trim) = if has_rare {
                (
                    rare_at(tabs, &mut tab_at, index),
                    rare_at(bases, &mut base_at, index).unwrap_or_default(),
                    rare_pair(offsets, &mut offset_at, index),
                    rare_at(first_lines, &mut first_at, index),
                    rare_pair(trims, &mut trim_at, index),
                )
            } else {
                (None, BaselineShift::default(), (0.0, 0.0), None, (0.0, 0.0))
            };
            let (line_height, ascent, descent) = self
                .metrics
                .get(part.metrics as usize)
                .copied()
                .unwrap_or_default();
            let f = part.flags;
            out.push(Part {
                run: part.run,
                node_id: part.node_id,
                level: part.level,
                tab,
                trailing_start: part.trailing_start,
                trailing_len: part.trailing_len,
                trailing_width: part.trailing_width,
                line_height,
                ascent,
                descent,
                base,
                offset_x: offset.0,
                offset_y: offset.1,
                soft_hyphen: f & PART_SOFT_HYPHEN != 0,
                text_base: part.text_base,
                span_owner: part.span_owner,
                bidi_only: f & PART_BIDI_ONLY != 0,
                hidden: f & PART_HIDDEN != 0,
                first_line,
                spacing_trim: f & PART_SPACING_TRIM != 0,
                trim_leading: trim.0,
                trim_trailing: trim.1,
            });
        }
    }

    fn bytes(&self) -> usize {
        self.parts.len() * size_of::<StoredPart>()
            + self.metrics.len() * size_of::<(f32, f32, f32)>()
            + self.rare.as_deref().map_or(0, |rare| {
                size_of::<StoredPartsRare>()
                    + rare.tabs.len() * size_of::<(u32, Tab)>()
                    + rare.bases.len() * size_of::<(u32, BaselineShift)>()
                    + rare.offsets.len() * size_of::<(u32, f32, f32)>()
                    + rare.first_lines.len() * size_of::<(u32, BoxId)>()
                    + rare.trims.len() * size_of::<(u32, f32, f32)>()
            })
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
        let mut shared = glyphs.first().map(|glyph| glyph.y_offset);
        for glyph in glyphs {
            let compact = glyph.y_advance.to_bits() == 0
                && glyph.x_offset.to_bits() == 0
                && glyph.glyph_id <= u16::MAX as u32
                && glyph.cluster <= 0x7fff
                && glyph.flags <= 1;
            if !compact {
                return Self::Full(glyphs.into());
            }
            if shared.is_some_and(|y| y.to_bits() != glyph.y_offset.to_bits()) {
                shared = None;
            }
        }
        if let Some(y_offset) = shared {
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

struct ContentRare {
    raw: Box<[Raw]>,
    generated: Box<[(u32, BoxId)]>,
    pieces: Box<[TextPiece]>,
    source_offsets: Box<[(u32, u32)]>,
    owners: Box<[(NodeId, RelativeOwner)]>,
    breakable: Box<[(u32, Clusters)]>,
    align_groups: Box<[AlignGroup]>,
    rubies: Box<[RubyMark]>,
}

impl ContentRare {
    fn bytes(&self) -> usize {
        size_of::<Self>()
            + self.raw.len() * size_of::<Raw>()
            + self.generated.len() * size_of::<(u32, BoxId)>()
            + self.pieces.len() * size_of::<TextPiece>()
            + self.source_offsets.len() * size_of::<(u32, u32)>()
            + self.owners.len() * size_of::<(NodeId, RelativeOwner)>()
            + self.breakable.len() * size_of::<(u32, Clusters)>()
            + self.align_groups.len() * size_of::<AlignGroup>()
            + self.rubies.len() * size_of::<RubyMark>()
    }
}

struct ContentData {
    text: Box<str>,
    items: StoredItems,
    parts: StoredParts,
    glyphs: StoredGlyphs,
    para_bidi: Box<[BidiRun]>,
    para_base: Box<[(u32, bool)]>,
    rare: Option<Box<ContentRare>>,
}

impl ContentData {
    fn bytes(&self) -> usize {
        size_of::<Self>()
            + self.text.len()
            + self.items.bytes()
            + self.parts.bytes()
            + self.glyphs.bytes()
            + self.para_bidi.len() * size_of::<BidiRun>()
            + self.para_base.len() * size_of::<(u32, bool)>()
            + self.rare.as_deref().map_or(0, ContentRare::bytes)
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
    /// Measured content that only the layout after it may read.
    one_shot: bool,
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
            && own.ruby_keeps_space == key.ruby_keeps_space
            && own.ruby_ends_line == key.ruby_ends_line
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
    mix(&mut hash, style.letter_spacing().to_bits() as u64);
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
    fn style_probe(&self, styles: &[BoxStyle], hash: u64) -> (Option<u32>, usize) {
        if styles.is_empty() {
            return (None, 0);
        }
        if let Some(ids) = self.style_buckets.get(&hash) {
            for &id in ids {
                if let Some(slot) = &self.styles[(id - 1) as usize] {
                    if slot.list.as_ref() == styles {
                        return (Some(id), 0);
                    }
                }
            }
        }
        (None, std::mem::size_of_val(styles))
    }

    fn create_styles(&mut self, styles: &[BoxStyle], hash: u64) -> u32 {
        if styles.is_empty() {
            return 0;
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

    fn insert(&mut self, root: BoxId, content: Content, styles: &[BoxStyle]) {
        let hash = styles_hash(styles);
        let (existing, _) = self.style_probe(styles, hash);
        self.insert_probed(root, content, styles, hash, existing);
    }

    fn insert_probed(
        &mut self,
        root: BoxId,
        mut content: Content,
        styles: &[BoxStyle],
        hash: u64,
        existing: Option<u32>,
    ) {
        content.styles = match existing {
            Some(id) => {
                if let Some(slot) = self
                    .styles
                    .get_mut((id - 1) as usize)
                    .and_then(|slot| slot.as_mut())
                {
                    slot.uses += 1;
                }
                id
            }
            None => self.create_styles(styles, hash),
        };
        self.bytes += content.bytes();
        if let Some(old) = self.contents.insert(root, content) {
            self.bytes -= old.bytes();
            self.release_styles(old.styles);
        }
    }

    fn remove(&mut self, root: BoxId) {
        if let Some(old) = self.contents.remove(&root) {
            self.bytes -= old.bytes();
            self.release_styles(old.styles);
        }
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

/// One remembered style id by the address of its computed style.
#[derive(Clone, Copy, Default)]
struct ComputedStyleSlot {
    address: usize,
    id: StyleId,
}

const STYLE_SLOTS: usize = 64;
const REPEAT_SLOTS: usize = 64;

/// The prepared contents of a box tree. Style ids in them hold for as long as it does.
pub(crate) struct PreparedInlines {
    kept: Store,
    recent: Store,
    /// Style ids by the address of the computed style, cleared at every pass boundary because a
    /// restyle can free a style and give its address to another one.
    computed_styles: [ComputedStyleSlot; STYLE_SLOTS],
    /// Whether a box can repeat, by box, cleared at every pass boundary because the box tree
    /// and its styles can change between passes.
    repeat_slots: [(Option<BoxId>, bool); REPEAT_SLOTS],
}

impl Default for PreparedInlines {
    fn default() -> Self {
        Self {
            kept: Store::default(),
            recent: Store::default(),
            computed_styles: [ComputedStyleSlot::default(); STYLE_SLOTS],
            repeat_slots: [(None, false); REPEAT_SLOTS],
        }
    }
}

fn style_slot(key: usize) -> usize {
    (key.wrapping_mul(0x9E37_79B9) >> 2) & (STYLE_SLOTS - 1)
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
        self.computed_styles = [ComputedStyleSlot::default(); STYLE_SLOTS];
        self.repeat_slots = [(None, false); REPEAT_SLOTS];
    }

    pub(crate) fn computed_style(&self, key: usize) -> Option<StyleId> {
        let slot = self.computed_styles[style_slot(key)];
        (slot.address == key).then_some(slot.id)
    }

    pub(crate) fn remember_computed_style(&mut self, key: usize, id: StyleId) {
        self.computed_styles[style_slot(key)] = ComputedStyleSlot { address: key, id };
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
    #[cfg(test)]
    pub(crate) fn has_box(&self, root: BoxId) -> bool {
        self.kept.contents.contains_key(&root) || self.recent.contents.contains_key(&root)
    }

    pub(crate) fn end_pass(&mut self) {
        self.computed_styles = [ComputedStyleSlot::default(); STYLE_SLOTS];
        self.recent = Store::default();
        debug_assert_eq!(self.kept.bytes, self.kept.held_bytes());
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
        if content.bytes() > MAX_PARAGRAPH_BYTES {
            self.recent.remove(root);
            return;
        }
        if can_outlive_pass {
            let hash = styles_hash(styles);
            let (existing, style_bytes) = self.kept.style_probe(styles, hash);
            if self.kept.bytes + content.bytes() + style_bytes <= MAX_KEPT_BYTES {
                self.recent.remove(root);
                self.kept
                    .insert_probed(root, content, styles, hash, existing);
                return;
            }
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
    record: bool,
) {
    let style_count = ctx.boxes.style_count();
    if let Some((content, styles)) = ctx.cache.prepared.get(root) {
        if content.fits(&key, style_count) && ctx.cache.measures.holds(root, content.prepared) {
            let used = content.one_shot && key.available.is_some();
            restore(content, styles, s);
            if used {
                ctx.cache.prepared.recent.remove(root);
            }
            return;
        }
        if content.one_shot && key.available.is_some() {
            ctx.cache.prepared.recent.remove(root);
        }
    }
    let space = ConstraintSpace {
        pct_inline: Some(key.basis),
        ..space.clone()
    };
    collect(ctx, root, &space, key.relative_block, s);
    shape_items(ctx, s, false, key.available, key.plaintext, key.base_rtl);
    if record {
        ctx.cache.line_records.record(root, &key, s);
    }
    // The first line gets its style from sources that every pass collects again.
    let can_outlive_pass =
        ctx.first_line_sources.is_empty() || !ctx.first_line_sources.contains_key(&root);
    // A box that cannot repeat keeps measured content only until the layout that follows uses it.
    let measured = key.available.is_none();
    let repeat = if can_outlive_pass {
        let repeat = may_repeat(ctx.boxes, ctx.doc, root, &mut ctx.cache.prepared);
        if !repeat && !measured {
            return;
        }
        repeat
    } else {
        true
    };
    let one_shot = measured && can_outlive_pass && !repeat;
    // Ruby overhang reads the raw items after a restore; nothing else does.
    let keep_raw = s.raw.iter().any(|raw| matches!(raw, Raw::Ruby(..)));
    let has_data = !s.collapsed_buf.is_empty()
        || !s.generated_texts.is_empty()
        || !s.text_pieces.is_empty()
        || !s.source_offsets.is_empty()
        || (keep_raw && !s.raw.is_empty())
        || !s.items.is_empty()
        || !s.parts_pool.is_empty()
        || !s.shaped.glyphs.is_empty()
        || !s.para_bidi.is_empty()
        || !s.para_base.is_empty()
        || !s.relative_owners.is_empty()
        || !s.breakable.is_empty()
        || !s.alignment.groups().is_empty();
    let data = has_data.then(|| {
        let keep_raw = keep_raw && !s.raw.is_empty();
        let has_rare = keep_raw
            || !s.generated_texts.is_empty()
            || !s.text_pieces.is_empty()
            || !s.source_offsets.is_empty()
            || !s.relative_owners.is_empty()
            || !s.breakable.is_empty()
            || !s.alignment.groups().is_empty()
            || !s.rubies.is_empty();
        let rare = has_rare.then(|| {
            Box::new(ContentRare {
                raw: if keep_raw {
                    s.raw.as_slice().into()
                } else {
                    Box::default()
                },
                generated: s.generated_texts.as_slice().into(),
                pieces: s.text_pieces.as_slice().into(),
                source_offsets: s.source_offsets.as_slice().into(),
                owners: {
                    let mut owners = Vec::with_capacity(s.relative_owners.len());
                    owners.extend(
                        s.relative_owners
                            .iter()
                            .map(|(node, owner)| (*node, owner.clone())),
                    );
                    owners.into_boxed_slice()
                },
                breakable: s.breakable.as_slice().into(),
                align_groups: s.alignment.groups().into(),
                rubies: s.rubies.as_slice().into(),
            })
        });
        let para_bidi: Box<[BidiRun]> = if key.plaintext || s.collapsed_buf.is_empty() {
            s.para_bidi.as_slice().into()
        } else if !key.base_rtl && s.collapsed_buf.is_ascii() {
            // Restore rebuilds the single level-0 run of ASCII left-to-right text.
            Box::default()
        } else {
            s.para_bidi.as_slice().into()
        };
        let para_base: Box<[(u32, bool)]> = if key.plaintext {
            s.para_base.as_slice().into()
        } else {
            Box::default()
        };
        Box::new(ContentData {
            text: s.collapsed_buf.as_str().into(),
            items: StoredItems::new(&s.items, &s.atomics_pool, &s.edges_pool),
            parts: StoredParts::new(&s.parts_pool),
            glyphs: StoredGlyphs::new(&s.shaped.glyphs),
            para_bidi,
            para_base,
            rare,
        })
    });
    let content = Content {
        key,
        prepared: ctx.cache.measures.pass(),
        size_use: s.size_use,
        style_count,
        styles: 0,
        one_shot,
        data,
    };
    // A large page drops them all at the end of the pass, so there they only have to last from the
    // measuring of a box to its layout.
    let keep = can_outlive_pass && repeat && ctx.boxes.len() <= crate::PREPARED_CACHE_BOXES;
    ctx.cache
        .prepared
        .insert(root, content, &s.dom_styles, keep);
}

/// Whether a box can be measured or laid out again in this pass: a flex, grid, table,
/// shrink-to-fit or multi-column ancestor, or a shrink-to-fit box of its own. Answers are
/// kept by box for the pass, so a paragraph pays for the walk up its ancestors once.
fn may_repeat(
    boxes: &BoxTree,
    doc: Option<&wave_dom::Document>,
    root: BoxId,
    cache: &mut PreparedInlines,
) -> bool {
    let mut current = Some(root);
    let mut walked = [None; 16];
    let mut count = 0usize;
    let answer = loop {
        let Some(id) = current else { break false };
        let slot = cache.repeat_slots[id.index() as usize & (REPEAT_SLOTS - 1)];
        if let (Some(cached), repeat) = slot {
            if cached == id {
                break repeat;
            }
        }
        let Some(node) = boxes.get(id) else {
            break false;
        };
        if let Some(slot) = walked.get_mut(count) {
            *slot = Some(id);
            count += 1;
        }
        if repeats_itself(boxes, doc, node) {
            break true;
        }
        current = node.parent;
    };
    for id in walked.iter().take(count).flatten() {
        cache.repeat_slots[id.index() as usize & (REPEAT_SLOTS - 1)] = (Some(*id), answer);
    }
    answer
}

fn repeats_itself(boxes: &BoxTree, doc: Option<&wave_dom::Document>, node: &BoxNode) -> bool {
    let style = boxes.style_by_id(node.style_id);
    let is_button = node.node_id.is_some_and(|n| {
        doc.is_some_and(|d| {
            d.element(n)
                .is_some_and(|el| el.ns().is_html() && &**d.tag_name(el) == "button")
        })
    });
    is_button
        || matches!(
            node.kind,
            BoxKind::InlineBlock
                | BoxKind::Flex
                | BoxKind::Grid
                | BoxKind::Table
                | BoxKind::AnonymousTableWrapper
                | BoxKind::TableRowGroup
                | BoxKind::TableHeaderGroup
                | BoxKind::TableFooterGroup
                | BoxKind::TableRow
                | BoxKind::TableCell
                | BoxKind::TableCaption
                | BoxKind::Ruby
        )
        || style.float != FloatSide::None
        || matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
        || style.width.is_intrinsic_size()
        || style.height.is_intrinsic_size()
        || style.width.is_auto_basis_calc()
        || style.height.is_auto_basis_calc()
        || style.column_count() > 0
        || style.column_width().is_some()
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
    data.items
        .restore(&mut s.items, &mut s.atomics_pool, &mut s.edges_pool);
    data.parts.restore(&mut s.parts_pool);
    data.glyphs.restore(&mut s.shaped.glyphs);
    s.sync_item_soa();
    s.refresh_pass_flags(content.key.base_rtl);
    if s.has_clone {
        s.refresh_clone_widths();
    }
    if data.para_bidi.is_empty() {
        if !data.text.is_empty() {
            s.para_bidi.push(BidiRun {
                start: 0,
                end: u32::try_from(data.text.len()).unwrap_or(u32::MAX),
                level: 0,
            });
        }
    } else {
        s.para_bidi.extend_from_slice(&data.para_bidi);
    }
    if content.key.plaintext {
        s.para_base.extend_from_slice(&data.para_base);
    } else if !data.text.is_empty() {
        s.para_base.push((0, content.key.base_rtl));
    }
    if let Some(rare) = data.rare.as_deref() {
        s.raw.extend_from_slice(&rare.raw);
        s.generated_texts.extend_from_slice(&rare.generated);
        s.text_pieces.extend_from_slice(&rare.pieces);
        s.source_offsets.extend_from_slice(&rare.source_offsets);
        s.relative_owners.reserve(rare.owners.len());
        s.relative_owners.extend(
            rare.owners
                .iter()
                .map(|(node, owner)| (*node, owner.clone())),
        );
        s.breakable.extend_from_slice(&rare.breakable);
        s.alignment.restore(&rare.align_groups);
        s.rubies.extend_from_slice(&rare.rubies);
    }
}

#[cfg(test)]
mod tests;
