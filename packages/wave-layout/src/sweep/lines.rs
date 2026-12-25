// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lines on demand. The sweep keeps no glyphs: paint, hit tests, ranges and carets ask for the
//! lines of the paragraphs near the screen, which are shaped and placed now into one buffer for a
//! band and dropped as a whole. Nothing is kept between bands, so nothing can go stale.

use std::mem::size_of;

use smallvec::SmallVec;
use thin_vec::ThinVec;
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

/// One line, in the border box of its block.
#[derive(Clone, Copy, Debug)]
pub(super) struct LineOut {
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) width: f32,
    pub(super) height: f32,
    pub(super) baseline: f32,
    pub(super) run_start: u32,
    pub(super) run_len: u32,
    pub(super) box_start: u32,
    pub(super) box_len: u32,
    pub(super) atomic_start: u32,
    pub(super) atomic_len: u32,
}

const _: () = assert!(size_of::<LineOut>() == 44);

/// One text run: a font and size, a node and byte range, and its glyphs.
#[derive(Clone, Copy, Debug)]
pub(super) struct RunOut {
    pub(super) node: Option<NodeId>,
    pub(super) font_id: u32,
    pub(super) font_size: f32,
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) width: f32,
    pub(super) source_start: u32,
    pub(super) source_end: u32,
    pub(super) glyph_start: u32,
    pub(super) glyph_len: u32,
    pub(super) is_rtl: bool,
}

/// One glyph, at its offset from the start of the run that holds it.
#[derive(Clone, Copy, Debug)]
pub(super) struct GlyphOut {
    pub(super) glyph_id: u32,
    pub(super) cluster: u32,
    pub(super) advance: f32,
    pub(super) x_offset: f32,
    pub(super) y_offset: f32,
}

/// One piece of an inline element on a line, in the border box of the block.
#[derive(Clone, Copy, Debug)]
pub(super) struct BoxOut {
    pub(super) node: Option<NodeId>,
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) width: f32,
    pub(super) height: f32,
}

const _: () = assert!(size_of::<BoxOut>() == 20);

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

/// High 3 bits of `lines`: the refusal. Low 29 bits: where the paragraph's lines start.
const REFUSAL_SHIFT: u32 = 29;
const LINE_START_MASK: u32 = (1 << REFUSAL_SHIFT) - 1;

#[derive(Clone, Copy, Debug, Default)]
struct Entry {
    lines: u32,
    line_len: u32,
    scroll: PhysicalSize,
    ink: PhysicalRect,
}

const _: () = assert!(size_of::<Entry>() == 32);

impl Entry {
    fn new(line_start: u32, line_len: u32, scroll: PhysicalSize, ink: PhysicalRect) -> Self {
        Self {
            lines: line_start & LINE_START_MASK,
            line_len,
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

    fn line_start(self) -> u32 {
        self.lines & LINE_START_MASK
    }
}

/// The lines of a band of paragraphs, in one buffer. Dropping it drops all of them.
#[derive(Debug, Default)]
pub(crate) struct Band {
    lines: Vec<LineOut>,
    runs: Vec<RunOut>,
    glyphs: Vec<GlyphOut>,
    boxes: ThinVec<BoxOut>,
    atomics: ThinVec<AtomicOut>,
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

/// A slice of `items` from `start` for `len` entries, or empty when it is out of range.
fn span<T>(items: &[T], start: u32, len: u32) -> &[T] {
    let start = start as usize;
    items
        .get(start..start.saturating_add(len as usize))
        .unwrap_or_default()
}

/// The raw shaped lines of one paragraph, before the band compacts them.
pub(crate) struct ParagraphShape {
    pub(crate) lines: Vec<LineBox>,
    pub(crate) items: Vec<LineItem>,
    pub(crate) glyphs: Vec<FragmentGlyph>,
    pub(crate) atomics: SmallVec<[AtomicOut; 2]>,
    pub(crate) line_atomics: SmallVec<[(u32, u32); 4]>,
    pub(crate) height: f32,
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
        let shape = match shape_paragraph(doc, styles, finder, records, index, paragraph) {
            Ok(shape) => shape,
            Err(refusal) => return Entry::refused(refusal),
        };
        let line_start = self.lines.len() as u32;
        for (line_index, line) in shape.lines.iter().enumerate() {
            let run_start = self.runs.len() as u32;
            let box_start = self.boxes.len() as u32;
            let atomic_start = self.atomics.len() as u32;
            let from = line.item_start as usize;
            let to = from.saturating_add(line.item_len as usize);
            for item in shape.items.get(from..to).unwrap_or_default() {
                match item {
                    LineItem::TextRun {
                        node_id,
                        font_id,
                        font_size_px,
                        glyph_start,
                        glyph_len,
                        source_start,
                        source_end,
                        x,
                        y,
                        width,
                        is_rtl,
                        ..
                    } => self.runs.push(RunOut {
                        node: *node_id,
                        font_id: *font_id,
                        font_size: *font_size_px,
                        x: *x,
                        y: *y,
                        width: *width,
                        source_start: *source_start,
                        source_end: *source_end,
                        glyph_start: *glyph_start,
                        glyph_len: *glyph_len,
                        is_rtl: *is_rtl,
                    }),
                    LineItem::InlineBoxDecoration { node_id, rect, .. } => {
                        self.boxes.push(BoxOut {
                            node: *node_id,
                            x: rect.x,
                            y: rect.y,
                            width: rect.width,
                            height: rect.height,
                        });
                    }
                    LineItem::AtomicBox { .. } => {}
                }
            }
            let run_end = self.runs.len() as u32;
            for index in run_start..run_end {
                let (from, len) = match self.runs.get(index as usize) {
                    Some(run) => (run.glyph_start as usize, run.glyph_len as usize),
                    None => continue,
                };
                let glyphs: &[FragmentGlyph] = shape
                    .glyphs
                    .get(from..from.saturating_add(len))
                    .unwrap_or_default();
                let start = self.glyphs.len() as u32;
                self.glyphs.extend(glyphs.iter().map(|glyph| GlyphOut {
                    glyph_id: glyph.glyph_id,
                    cluster: glyph.cluster,
                    advance: glyph.advance,
                    x_offset: glyph.x_offset,
                    y_offset: glyph.y_offset,
                }));
                // A glyph range is the run's place in the buffer from here on.
                if let Some(run) = self.runs.get_mut(index as usize) {
                    run.glyph_start = start;
                }
            }
            let box_end = self.boxes.len() as u32;
            let (atomic_from, atomic_len) = shape
                .line_atomics
                .get(line_index)
                .copied()
                .unwrap_or((0, 0));
            let atomic_to = (atomic_from as usize).saturating_add(atomic_len as usize);
            for atomic in shape
                .atomics
                .get(atomic_from as usize..atomic_to)
                .unwrap_or_default()
            {
                self.atomics.push(*atomic);
            }
            let atomic_end = self.atomics.len() as u32;
            self.lines.push(LineOut {
                x: line.rect.x,
                y: line.rect.y,
                width: line.rect.width,
                height: line.rect.height,
                baseline: line.baseline,
                run_start,
                run_len: run_end - run_start,
                box_start,
                box_len: box_end - box_start,
                atomic_start,
                atomic_len: atomic_end - atomic_start,
            });
        }
        Entry::new(
            line_start,
            shape.lines.len() as u32,
            shape.scroll,
            shape.ink,
        )
    }

    /// Drop every line and keep the memory for the next band.
    pub(super) fn clear(&mut self) {
        self.lines.clear();
        self.runs.clear();
        self.glyphs.clear();
        self.boxes.clear();
        self.atomics.clear();
        self.entries.clear();
        self.first = 0;
        self.counts = [0; REFUSAL_NAMES.len() + 1];
    }

    fn entry(&self, paragraph: u32) -> Option<&Entry> {
        let index = paragraph.checked_sub(self.first)?;
        self.entries.get(index as usize)
    }

    /// Why a paragraph has no lines, or `None` when it has them.
    pub(super) fn refusal(&self, paragraph: u32) -> Option<Refusal> {
        Some(self.entry(paragraph)?.refusal())
    }

    /// Where the lines of one paragraph start in the buffer.
    pub(super) fn first_line(&self, paragraph: u32) -> u32 {
        self.entry(paragraph).map_or(0, |entry| entry.line_start())
    }

    /// What the lines of one paragraph add to its block's scroll and ink overflow.
    pub(super) fn extent(&self, paragraph: u32) -> Option<(PhysicalSize, PhysicalRect)> {
        let entry = self.entry(paragraph)?;
        (entry.refusal() == Refusal::None).then_some((entry.scroll, entry.ink))
    }

    /// The lines of one paragraph, empty when it is not in this band or was refused.
    pub(super) fn lines(&self, paragraph: u32) -> &[LineOut] {
        let Some(entry) = self.entry(paragraph) else {
            return &[];
        };
        span(&self.lines, entry.line_start(), entry.line_len)
    }

    pub(super) fn run(&self, run: u32) -> Option<&RunOut> {
        self.runs.get(run as usize)
    }

    /// The text runs of one line of the buffer.
    pub(super) fn runs(&self, line: u32) -> &[RunOut] {
        let Some(line) = self.lines.get(line as usize) else {
            return &[];
        };
        span(&self.runs, line.run_start, line.run_len)
    }

    /// The inline boxes of one line of the buffer.
    pub(super) fn boxes(&self, line: u32) -> &[BoxOut] {
        let Some(line) = self.lines.get(line as usize) else {
            return &[];
        };
        span(&self.boxes, line.box_start, line.box_len)
    }

    /// The atomic boxes of one line of the buffer.
    pub(super) fn atomics(&self, line: u32) -> &[AtomicOut] {
        let Some(line) = self.lines.get(line as usize) else {
            return &[];
        };
        span(&self.atomics, line.atomic_start, line.atomic_len)
    }

    /// The glyphs of one run of the buffer.
    pub(super) fn glyphs(&self, run: u32) -> &[GlyphOut] {
        let Some(run) = self.runs.get(run as usize) else {
            return &[];
        };
        span(&self.glyphs, run.glyph_start, run.glyph_len)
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
        height: shaped.height,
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
