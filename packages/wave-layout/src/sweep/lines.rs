// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lines on demand. The sweep keeps no glyphs: paint, hit tests, ranges and carets ask for the
//! lines of the paragraphs near the screen, which are shaped and placed now into one buffer for a
//! band and dropped as a whole. Nothing is kept between bands, so nothing can go stale.

use std::mem::size_of;

use smallvec::SmallVec;
use wave_dom::{Document, NodeId, NodeKind};

use super::record::{ParagraphRecord, NO_RECORD};
use super::styles::{Role, Styles};
use super::walk::Records;
use crate::context::ExclusionSpace;
use crate::fc::inline::{LineFinder, Piece};
use crate::fragment::{FragmentGlyph, LineBox, LineItem};
use crate::geometry::{PhysicalRect, PhysicalSize};
use crate::style_extract::DisplayMode;

/// Why a paragraph has no lines in the buffer.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Refusal {
    #[default]
    None,
    /// No style, no text style, or no nodes to shape.
    Missing,
    /// The content has a box of its own, which the sweep leaves to the old engine.
    Content,
    /// The number of lines or the height is not the one in the record.
    Shape,
    /// A positioned, transformed or tall atomic paragraph whose old rects do not follow the block.
    Effect,
    /// The block has a list marker inside its lines.
    ListItem,
    /// A table cell below a caption, whose offset the paragraph does not carry.
    TableCaption,
}

pub(super) const REFUSAL_NAMES: [(Refusal, &str); 6] = [
    (Refusal::Missing, "missing"),
    (Refusal::Content, "content"),
    (Refusal::Shape, "shape"),
    (Refusal::Effect, "effect"),
    (Refusal::ListItem, "listItem"),
    (Refusal::TableCaption, "tableCaption"),
];

/// One atomic inline box on a line, in the border box of the block.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AtomicOut {
    pub(crate) node: Option<NodeId>,
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
}

/// The atomic boxes of one paragraph, in the records' shared list.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct AtomicRange {
    pub(super) paragraph: u32,
    pub(super) start: u32,
    pub(super) len: u32,
    pub(super) block_basis: Option<f32>,
}

/// The float exclusions of one paragraph, in the records' shared list.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ExclusionRange {
    pub(super) paragraph: u32,
    pub(super) start: u32,
    pub(super) len: u32,
}

pub(super) trait ParagraphRange: Copy {
    fn paragraph(self) -> u32;
    fn start(self) -> u32;
    fn len(self) -> u32;
    fn with_place(self, paragraph: u32, start: u32) -> Self;
}

macro_rules! paragraph_range {
    ($name:ident) => {
        impl ParagraphRange for $name {
            fn paragraph(self) -> u32 {
                self.paragraph
            }
            fn start(self) -> u32 {
                self.start
            }
            fn len(self) -> u32 {
                self.len
            }
            fn with_place(self, paragraph: u32, start: u32) -> Self {
                $name {
                    paragraph,
                    start,
                    ..self
                }
            }
        }
    };
}

paragraph_range!(AtomicRange);
paragraph_range!(ExclusionRange);

/// Copy the ranges of one paragraph and their values, moved to the new paragraph and offset.
pub(super) fn copy_ranges<R: ParagraphRange, T: Copy>(
    ranges: &[R],
    shared: &[T],
    out_shared: &mut Vec<T>,
    out_ranges: &mut Vec<R>,
    index: u32,
    paragraph: u32,
    base: u32,
) -> Option<()> {
    let at = ranges.partition_point(|range| range.paragraph() < index);
    for &range in ranges.get(at..).unwrap_or_default() {
        if range.paragraph() != index {
            break;
        }
        let start = range.start() as usize;
        let end = start.saturating_add(range.len() as usize);
        let values = shared.get(start..end)?;
        let new_start = base + out_shared.len() as u32;
        out_shared.extend_from_slice(values);
        out_ranges.push(range.with_place(paragraph, new_start));
    }
    Some(())
}

/// High 3 bits of `lines`: the refusal.
const REFUSAL_SHIFT: u32 = 29;

#[derive(Clone, Copy, Debug, Default)]
struct Entry {
    lines: u32,
    scroll: PhysicalSize,
    ink: PhysicalRect,
}

const _: () = assert!(size_of::<Entry>() == 28);

impl Entry {
    fn new(scroll: PhysicalSize, ink: PhysicalRect) -> Self {
        Self {
            lines: 0,
            scroll,
            ink,
        }
    }

    /// A paragraph that has no lines in this band, and why.
    fn refused(refusal: Refusal) -> Self {
        Self {
            lines: (refusal as u32) << REFUSAL_SHIFT,
            ..Self::default()
        }
    }

    fn refusal(self) -> Refusal {
        match self.lines >> REFUSAL_SHIFT {
            0 => Refusal::None,
            1 => Refusal::Missing,
            2 => Refusal::Content,
            3 => Refusal::Shape,
            4 => Refusal::Effect,
            5 => Refusal::ListItem,
            _ => Refusal::TableCaption,
        }
    }
}

/// The extents of a band of paragraphs. Dropping it drops all of them.
#[derive(Debug, Default)]
pub(crate) struct Band {
    /// One entry per paragraph from `first` on, in paragraph order.
    entries: Vec<Entry>,
    first: u32,
    counts: [u32; REFUSAL_NAMES.len() + 1],
}

#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<Band>() <= 88);

/// The slot of a refusal in the counts. The enum order matches the slots.
pub(super) fn refusal_slot(refusal: Refusal) -> usize {
    refusal as usize
}

/// The raw shaped lines of one paragraph, before the band compacts them.
pub(crate) struct ParagraphShape {
    pub(crate) lines: Vec<LineBox>,
    pub(crate) items: Vec<LineItem>,
    pub(crate) glyphs: Vec<FragmentGlyph>,
    pub(crate) atomics: SmallVec<[AtomicOut; 2]>,
    pub(crate) line_atomics: SmallVec<[(u32, u32); 4]>,
    pub(crate) scroll: PhysicalSize,
    pub(crate) ink: PhysicalRect,
}

impl Band {
    /// Shape and place the lines of the paragraphs `from..to` of `records`. Everything that was in
    /// the buffer goes first: a band is one screen, not a growing list.
    pub(super) fn shape(
        &mut self,
        doc: &Document,
        styles: &mut Styles<'_>,
        finder: &mut LineFinder<'_>,
        records: &Records,
        from: u32,
        to: u32,
    ) {
        self.clear();
        self.first = from;
        let to = to.min(records.paragraphs.len());
        self.entries.reserve(to.saturating_sub(from) as usize);
        for index in from..to {
            let Some(paragraph) = records.paragraphs.get(index).copied() else {
                break;
            };
            let entry = self.shape_one(doc, styles, finder, records, index, &paragraph);
            let refusal = entry.refusal();
            if refusal != Refusal::None {
                self.counts[refusal_slot(refusal)] += 1;
            }
            self.entries.push(entry);
        }
    }

    fn shape_one(
        &mut self,
        doc: &Document,
        styles: &mut Styles<'_>,
        finder: &mut LineFinder<'_>,
        records: &Records,
        index: u32,
        paragraph: &ParagraphRecord,
    ) -> Entry {
        match shape_paragraph(doc, styles, finder, records, index, paragraph) {
            Ok(shape) => Entry::new(shape.scroll, shape.ink),
            Err(refusal) => Entry::refused(refusal),
        }
    }

    /// Drop every line and keep the memory for the next band.
    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.first = 0;
        self.counts = [0; REFUSAL_NAMES.len() + 1];
    }

    fn entry(&self, paragraph: u32) -> Option<&Entry> {
        let index = paragraph.checked_sub(self.first)?;
        self.entries.get(index as usize)
    }

    /// What the lines of one paragraph add to its block's scroll and ink overflow.
    pub(super) fn extent(&self, paragraph: u32) -> Option<(PhysicalSize, PhysicalRect)> {
        let entry = self.entry(paragraph)?;
        (entry.refusal() == Refusal::None).then_some((entry.scroll, entry.ink))
    }
}

/// Shape the lines of one paragraph, or say why they cannot be answered.
pub(super) fn shape_paragraph(
    doc: &Document,
    styles: &mut Styles<'_>,
    finder: &mut LineFinder<'_>,
    records: &Records,
    index: u32,
    paragraph: &ParagraphRecord,
) -> Result<ParagraphShape, Refusal> {
    let block = records
        .blocks
        .get(paragraph.block)
        .copied()
        .ok_or(Refusal::Missing)?;
    let el = doc.element(block.node).ok_or(Refusal::Missing)?;
    let style_id = styles.of(el).ok_or(Refusal::Missing)?;
    let style = &styles.get(style_id).style;
    if style.display == DisplayMode::ListItem && style.list_style_inside() {
        return Err(Refusal::ListItem);
    }
    if style.display == DisplayMode::TableCell && below_caption(records, paragraph.block) {
        return Err(Refusal::TableCaption);
    }
    let nodes = paragraph_nodes(doc, styles, block.node, paragraph.first);
    if nodes.is_empty() {
        return Err(Refusal::Missing);
    }
    let text_style = {
        let entry = styles.get_mut(style_id);
        match entry.text {
            Some(text) => text,
            None => {
                let text = finder.text_style(&entry.style);
                entry.text = Some(text);
                text
            }
        }
    };
    let range = records
        .atomic_ranges
        .get(
            records
                .atomic_ranges
                .partition_point(|range| range.paragraph < index),
        )
        .filter(|range| range.paragraph == index);
    let specs = range.map_or(&[][..], |range| {
        let start = range.start as usize;
        let end = start.saturating_add(range.len as usize);
        records.atomics.get(start..end).unwrap_or_default()
    });
    let block_basis = range.and_then(|range| range.block_basis);
    let mut exclusions = ExclusionSpace::new();
    let exclusion_range = records
        .exclusion_ranges
        .get(
            records
                .exclusion_ranges
                .partition_point(|range| range.paragraph < index),
        )
        .filter(|range| range.paragraph == index);
    if let Some(range) = exclusion_range {
        let start = range.start as usize;
        let end = start.saturating_add(range.len as usize);
        for exclusion in records.exclusions.get(start..end).unwrap_or_default() {
            exclusions.add_float(*exclusion);
        }
    }
    let mut pieces: SmallVec<[Piece; 2]> = SmallVec::new();
    for &node in &nodes {
        collect_pieces(doc, styles, finder, node, &mut pieces);
    }
    let entry = styles.get(style_id);
    let buffer = styles.generated_buffer();
    let Some(shaped) = finder.shape_lines(
        doc,
        &entry.style,
        text_style,
        &nodes,
        block.width,
        &mut exclusions,
        specs,
        block_basis,
        &pieces,
        buffer,
    ) else {
        return Err(Refusal::Content);
    };
    if shaped.lines.len() as u32 != paragraph.lines
        || (shaped.height + 0.0).to_bits() != (paragraph.height + 0.0).to_bits()
    {
        return Err(Refusal::Shape);
    }
    if shaped
        .items
        .iter()
        .any(|item| matches!(item, LineItem::AtomicBox { .. }))
    {
        return Err(Refusal::Content);
    }
    let mut atomics: SmallVec<[AtomicOut; 2]> = SmallVec::new();
    let mut line_atomics: SmallVec<[(u32, u32); 4]> = SmallVec::with_capacity(shaped.lines.len());
    for line_index in 0..shaped.lines.len() {
        let start = atomics.len() as u32;
        let (from, len) = shaped
            .atomic_ranges
            .get(line_index)
            .copied()
            .unwrap_or((0, 0));
        let to = (from as usize).saturating_add(len as usize);
        for pos in shaped.atomics.get(from as usize..to).unwrap_or_default() {
            let Some(spec) = specs.iter().find(|spec| spec.node == pos.node) else {
                continue;
            };
            atomics.push(AtomicOut {
                node: Some(pos.node),
                x: pos.x,
                y: pos.y,
                width: spec.size.width,
                height: spec.size.height,
            });
        }
        line_atomics.push((start, atomics.len() as u32 - start));
    }
    Ok(ParagraphShape {
        lines: shaped.lines,
        items: shaped.items,
        glyphs: shaped.glyphs,
        atomics,
        line_atomics,
        scroll: shaped.scroll,
        ink: shaped.ink,
    })
}

fn below_caption(records: &Records, mut id: u32) -> bool {
    loop {
        if records.captions.get(id).is_some() {
            return true;
        }
        let Some(block) = records.blocks.get(id) else {
            return false;
        };
        if block.parent == NO_RECORD {
            return false;
        }
        id = block.parent;
    }
}

fn collect_pieces(
    doc: &Document,
    styles: &mut Styles<'_>,
    finder: &mut LineFinder<'_>,
    node: NodeId,
    out: &mut SmallVec<[Piece; 2]>,
) {
    let Some(el) = doc.element(node) else {
        return;
    };
    let Some(style) = styles.of(el) else {
        return;
    };
    let role = styles.get(style).role;
    if role == Role::Inline {
        for before in [true, false] {
            let Some(piece) = styles.piece(style, node, before) else {
                continue;
            };
            let Some(text_style) = styles.generated_style(piece.style) else {
                continue;
            };
            if text_style.display != DisplayMode::Inline {
                continue;
            }
            finder.note_style(piece.address, text_style);
            out.push(Piece {
                node,
                after: !before,
                start: piece.start,
                end: piece.end,
                style: piece.address,
            });
        }
    }
    if !matches!(role, Role::Inline | Role::Contents | Role::None) {
        return;
    }
    let mut child = doc.links(node).and_then(|links| links.first_child());
    while let Some(id) = child {
        if doc.element(id).is_some() {
            collect_pieces(doc, styles, finder, id, out);
        }
        child = doc.links(id).and_then(|links| links.next_sibling);
    }
}

/// The siblings that a paragraph holds: from `first` on, text and inline elements, without the
/// out-of-flow ones. Stops at the first block, as the sweep's own scan does.
fn paragraph_nodes(
    doc: &Document,
    styles: &mut Styles<'_>,
    container: NodeId,
    first: NodeId,
) -> SmallVec<[NodeId; 8]> {
    let mut nodes = SmallVec::new();
    let mut next = Some(first);
    while let Some(node) = next {
        let Some(links) = doc.links(node) else {
            break;
        };
        match links.kind {
            NodeKind::Text => nodes.push(node),
            NodeKind::Element => {
                let role = doc
                    .element(node)
                    .and_then(|el| styles.of(el))
                    .map_or(Role::None, |style| styles.get(style).role);
                match role {
                    Role::Inline | Role::None => nodes.push(node),
                    Role::OutOfFlow => {}
                    _ => break,
                }
            }
            _ => {}
        }
        next = sibling_after(doc, container, node);
    }
    nodes
}

fn sibling_after(doc: &Document, container: NodeId, node: NodeId) -> Option<NodeId> {
    let mut links = doc.links(node)?;
    loop {
        if links.next_sibling.is_some() {
            return links.next_sibling;
        }
        let parent = links.parent.filter(|&parent| parent != container)?;
        links = doc.links(parent)?;
    }
}
