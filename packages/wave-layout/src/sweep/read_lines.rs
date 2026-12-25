// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The line questions of LayoutView answered from the sweep records and a shaped band.

use std::cell::{OnceCell, RefCell};
use std::mem::size_of;
use std::ops::Range;

use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use wave_dom::{Document, NodeId};
use wave_text::fonts::FontRegistry;
use wave_text::TextContext;

use super::lines::{
    refusal_slot, shape_paragraph, AtomicOut, Band, LineOut, ParagraphShape, Refusal, RunOut,
    REFUSAL_NAMES,
};
use super::read::{RecordPiece, RecordView};
use crate::view::RecordRead;
use super::read_transform::RecordTransform;
use super::record::{RECORD_ATOMIC, RECORD_DEAD, RECORD_ISLAND};
use super::styles::{Styles, StylesCache};
use crate::fc::inline::LineFinder;
use crate::fragment::{FragmentGlyph, LineBox, LineItem};
use crate::geometry::{PhysicalPoint, PhysicalRect};
use crate::query::{self, Run, RunText, ScrollState};
use crate::style_extract::{BorderCollapse, OverflowMode, PositionKind};

const CACHE_BYTES: usize = 256 * 1024;

fn usable(view: &RecordView<'_>, piece: RecordPiece) -> bool {
    view.block(piece)
        .is_some_and(|block| block.flags & (RECORD_DEAD | RECORD_ISLAND) == 0)
        && view
            .style(piece.0)
            .is_none_or(|style| style.border_collapse() != BorderCollapse::Collapse)
}

fn effect(view: &RecordView<'_>, paragraph: u32, piece: RecordPiece) -> bool {
    if view.style(piece.0).is_some_and(|style| {
        matches!(
            style.position,
            PositionKind::Absolute | PositionKind::Fixed | PositionKind::Sticky
        ) || style.has_transform()
            || style.has_perspective()
    }) {
        return true;
    }
    let records = view.records;
    let ranges = &records.atomic_ranges;
    let at = ranges.partition_point(|range| range.paragraph < paragraph);
    if !ranges
        .get(at)
        .is_some_and(|range| range.paragraph == paragraph)
    {
        return false;
    }
    let font = view.style(piece.0).map_or(16.0, |style| style.font_size);
    records
        .paragraphs
        .get(paragraph)
        .is_some_and(|record| record.lines <= 1 && record.height > font * 4.0)
}

/// A line question over the records and one shaped band of paragraphs.
pub(crate) struct LineView<'a> {
    view: RecordView<'a>,
    band: Band,
    transform: RecordTransform<'a>,
    /// Paragraphs of each block record, in record order, for the DOM walk lookup.
    paragraphs: FxHashMap<u32, Vec<u32>>,
    /// Paragraphs of every block record with a node, including anonymous blocks of it.
    by_node: FxHashMap<NodeId, Vec<u32>>,
}

impl<'a> LineView<'a> {
    pub(crate) fn new(view: RecordView<'a>, band: Band) -> Self {
        let records = view.records;
        let mut paragraphs: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
        let mut by_node: FxHashMap<NodeId, Vec<u32>> = FxHashMap::default();
        for index in 0..records.paragraphs.len() {
            if let Some(paragraph) = records.paragraphs.get(index) {
                paragraphs.entry(paragraph.block).or_default().push(index);
                if let Some(block) = records.blocks.get(paragraph.block) {
                    by_node.entry(block.node).or_default().push(index);
                }
            }
        }
        let transform = RecordTransform::new(view.doc, view, records, view.index);
        Self {
            view,
            band,
            transform,
            paragraphs,
            by_node,
        }
    }

    fn block_of(&self, node: NodeId) -> Option<RecordPiece> {
        let doc = self.view.doc;
        let mut current = Some(node);
        while let Some(id) = current {
            if let Some(piece) = self.view.first_piece(id) {
                let block = self.view.block(piece)?;
                if id == node && block.flags & RECORD_ATOMIC != 0 {
                    current = doc.links(id).and_then(|links| links.parent);
                    continue;
                }
                return Some(piece);
            }
            current = doc.links(id).and_then(|links| links.parent);
        }
        None
    }

    fn search(&self, list: &[u32], node: NodeId, limit: usize) -> Option<usize> {
        let (doc, records) = (self.view.doc, self.view.records);
        let (mut lo, mut hi) = (0usize, limit.min(list.len()));
        while lo < hi {
            let mid = (lo + hi) / 2;
            let first = records.paragraphs.get(list[mid])?.first;
            if precedes_or_same(doc, first, node) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo.checked_sub(1)
    }

    fn locate(&self, node: NodeId) -> Option<(u32, RecordPiece)> {
        let block = self.block_of(node)?;
        let block_node = self.view.node(block)?;
        let list = self.by_node.get(&block_node)?;
        let mut at = self.search(list, node, list.len())?;
        let records = self.view.records;
        let first = records.paragraphs.get(list[at])?.first;
        // A paragraph that starts at its container is outside the document order of its first.
        if first == block_node && at > 0 {
            if let Some(previous) = self.search(list, node, at) {
                at = previous;
            }
        }
        let paragraph = list[at];
        let block = records.paragraphs.get(paragraph)?.block;
        Some((paragraph, RecordPiece(block)))
    }

    fn lines_of(&self, paragraph: u32) -> Option<&[LineOut]> {
        (self.band.refusal(paragraph) == Some(Refusal::None)).then(|| self.band.lines(paragraph))
    }

    fn offset(&self, paragraph: u32, piece: RecordPiece) -> Option<f32> {
        let record = self.view.records.paragraphs.get(paragraph)?;
        let edges = self.view.edges(piece)?;
        Some(record.y - (edges.border.top + edges.padding.top))
    }

    fn usable(&self, piece: RecordPiece) -> bool {
        usable(&self.view, piece)
    }

    fn effect(&self, paragraph: u32, piece: RecordPiece) -> bool {
        effect(&self.view, paragraph, piece)
    }

    pub(crate) fn refusal(&self, node: NodeId) -> Option<Refusal> {
        let Some((paragraph, piece)) = self.locate(node) else {
            return Some(Refusal::Missing);
        };
        if !self.usable(piece) {
            return Some(Refusal::Missing);
        }
        if self.effect(paragraph, piece) {
            return Some(Refusal::Effect);
        }
        match self.band.refusal(paragraph) {
            Some(Refusal::None) => None,
            Some(refusal) => Some(refusal),
            None => Some(Refusal::Missing),
        }
    }

    fn block_paragraphs(&self, piece: RecordPiece) -> Option<&Vec<u32>> {
        if let Some(list) = self.paragraphs.get(&piece.0) {
            return Some(list);
        }
        let node = self.view.node(piece)?;
        self.by_node.get(&node)
    }

    pub(crate) fn has_lines(&self, piece: RecordPiece) -> Option<bool> {
        if !self.usable(piece) {
            return None;
        }
        let list = self.block_paragraphs(piece)?;
        for &paragraph in list {
            if self.band.refusal(paragraph) != Some(Refusal::None) {
                return None;
            }
        }
        Some(!list.is_empty())
    }

    pub(crate) fn lines(&self, piece: RecordPiece) -> Option<Vec<(PhysicalRect, f32)>> {
        if !self.usable(piece) {
            return None;
        }
        let Some(list) = self.block_paragraphs(piece) else {
            return Some(Vec::new());
        };
        let mut out = Vec::new();
        for &paragraph in list {
            let lines = self.lines_of(paragraph)?;
            let (ox, dy) = paragraph_shift(&self.view, piece, paragraph)?;
            for line in lines {
                let rect = PhysicalRect {
                    x: line.x + ox,
                    y: line.y + dy,
                    width: line.width,
                    height: line.height,
                };
                out.push((rect, line.baseline));
            }
        }
        Some(out)
    }

    pub(crate) fn inline_line_rects(
        &self,
        node: NodeId,
        scroll: &ScrollState,
    ) -> Option<Vec<PhysicalRect>> {
        let (paragraph, piece) = self.locate(node)?;
        if !self.usable(piece) {
            return None;
        }
        let scrolls = self.view.style(piece.0).is_some_and(|style| {
            style.overflow_x != OverflowMode::Visible || style.overflow_y != OverflowMode::Visible
        });
        if scrolls {
            return None;
        }
        let lines = self.lines_of(paragraph)?;
        let dy = self.offset(paragraph, piece)?;
        let matrix = self.transform.viewport_transform(piece, scroll)?;
        let base = self.band.first_line(paragraph);
        let mut out = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            let line_no = base + index as u32;
            let runs = self.band.runs(line_no);
            let boxes = self.band.boxes(line_no);
            let atomics = self.band.atomics(line_no);
            let mut bounds = None;
            let mut decorations: SmallVec<[(f32, f32); 2]> = SmallVec::new();
            for item in boxes {
                if item.node == Some(node) {
                    bounds = union_optional(
                        bounds,
                        query::rect(item.x, item.y + dy, item.width, item.height),
                    );
                    decorations.push((item.x, item.x + item.width));
                }
            }
            for item in atomics {
                if item.node == Some(node) {
                    bounds = union_optional(
                        bounds,
                        query::rect(item.x, item.y + dy, item.width, item.height),
                    );
                }
            }
            for run in runs {
                if run.node == Some(node) {
                    bounds = union_optional(
                        bounds,
                        query::rect(run.x, run.y + dy, run.width, line.height),
                    );
                }
            }
            for run in runs {
                if run.node == Some(node) {
                    continue;
                }
                let overlaps = decorations
                    .iter()
                    .any(|&(x0, x1)| run.x < x1 && run.x + run.width > x0);
                if overlaps {
                    bounds = union_optional(
                        bounds,
                        query::rect(run.x, run.y + dy, run.width, line.height),
                    );
                }
            }
            if let Some(local) = bounds {
                out.push(query::transform_local_rect(matrix, local));
            }
        }
        Some(out)
    }

    pub(crate) fn text_node_rect(
        &self,
        node: NodeId,
        scroll: &ScrollState,
    ) -> Option<PhysicalRect> {
        let (paragraph, piece) = self.locate(node)?;
        if !self.usable(piece) || self.effect(paragraph, piece) {
            return None;
        }
        let lines = self.lines_of(paragraph)?;
        let dy = self.offset(paragraph, piece)?;
        let matrix = self.transform.viewport_transform(piece, scroll)?;
        let base = self.band.first_line(paragraph);
        let mut rects = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            let line_no = base + index as u32;
            for run in self.band.runs(line_no) {
                if run.node == Some(node) {
                    let local = query::rect(run.x, run.y + dy, run.width, line.height);
                    rects.push(query::transform_local_rect(matrix, local));
                }
            }
        }
        query::union_rects(rects.into_iter())
    }

    /// One entry per box, atomic box or run of node on a line: paragraph, line, item id.
    pub(crate) fn line_pieces(&self, node: NodeId) -> Option<SmallVec<[(u32, u32, u32); 2]>> {
        let (paragraph, piece) = self.locate(node)?;
        if !self.usable(piece) {
            return None;
        }
        let lines = self.lines_of(paragraph)?;
        let base = self.band.first_line(paragraph);
        let mut out = SmallVec::new();
        for (index, line) in lines.iter().enumerate() {
            let line_no = base + index as u32;
            let items = |offset: u32, at: usize| offset + at as u32;
            for (at, item) in self.band.boxes(line_no).iter().enumerate() {
                if item.node == Some(node) {
                    out.push((paragraph, index as u32, items(line.box_start, at)));
                }
            }
            for (at, item) in self.band.runs(line_no).iter().enumerate() {
                if item.node == Some(node) {
                    out.push((paragraph, index as u32, items(line.run_start, at)));
                }
            }
            for (at, item) in self.band.atomics(line_no).iter().enumerate() {
                if item.node == Some(node) {
                    out.push((paragraph, index as u32, items(line.atomic_start, at)));
                }
            }
        }
        Some(out)
    }

    /// Where the letters start..end of a run reach along it, from its left or top.
    pub(crate) fn span_in_run(&self, run: u32, start: usize, end: usize) -> Option<Range<f32>> {
        let out = self.band.run(run)?;
        let node = out.node?;
        let text = RunText::of_node(self.view.doc, node)?;
        let glyphs: SmallVec<[FragmentGlyph; 16]> = self
            .band
            .glyphs(run)
            .iter()
            .map(|glyph| FragmentGlyph {
                glyph_id: glyph.glyph_id,
                cluster: glyph.cluster,
                advance: glyph.advance,
                x_offset: glyph.x_offset,
                y_offset: glyph.y_offset,
            })
            .collect();
        let item = line_item(out, glyphs.len() as u32);
        let run = query::Run::new(&glyphs, &item)?;
        let start = start.max(run.source.start);
        let end = end.min(run.source.end);
        if start >= end {
            return None;
        }
        let (from, length) = run.extent(text.text(), &(start..end));
        Some(from..from + length)
    }
}

/// The offset of a paragraph's lines from the border box of its piece.
fn paragraph_shift(
    view: &RecordView<'_>,
    piece: RecordPiece,
    paragraph: u32,
) -> Option<(f32, f32)> {
    let record = view.records.paragraphs.get(paragraph)?;
    let block = RecordPiece(record.block);
    let (ox, oy) = if block == piece {
        (0.0, 0.0)
    } else {
        if view.block(block)?.parent != piece.0 {
            return None;
        }
        let rect = view.border_box(block)?.0;
        (rect.x, rect.y)
    };
    let edges = view.edges(block)?;
    Some((ox, record.y - (edges.border.top + edges.padding.top) + oy))
}

fn shape_bytes(shape: &ParagraphShape) -> usize {
    shape.lines.capacity() * size_of::<LineBox>()
        + shape.items.capacity() * size_of::<LineItem>()
        + shape.glyphs.capacity() * size_of::<FragmentGlyph>()
        + shape.atomics.capacity() * size_of::<AtomicOut>()
        + shape.line_atomics.capacity() * size_of::<(u32, u32)>()
}

#[derive(Default)]
struct CacheState {
    entries: FxHashMap<u32, ParagraphShape>,
    order: Vec<u32>,
    bytes: usize,
    counts: [u32; REFUSAL_NAMES.len() + 1],
}

#[derive(Default)]
struct ParagraphMaps {
    paragraphs: FxHashMap<u32, Vec<u32>>,
    by_node: FxHashMap<NodeId, Vec<u32>>,
}

enum FontSource<'a> {
    Borrowed(&'a FontRegistry),
    Owned(FontRegistry),
}

impl FontSource<'_> {
    fn registry(&self) -> &FontRegistry {
        match self {
            Self::Borrowed(fonts) => fonts,
            Self::Owned(fonts) => fonts,
        }
    }
}

/// Lines of the paragraphs near the screen, shaped on demand and kept in a bounded LRU cache.
pub struct LineCache<'a> {
    view: RecordView<'a>,
    fonts: FontSource<'a>,
    styles: RefCell<Option<StylesCache>>,
    text: RefCell<Option<TextContext>>,
    state: RefCell<CacheState>,
    maps: OnceCell<ParagraphMaps>,
    transform: OnceCell<RecordTransform<'a>>,
}

impl<'a> LineCache<'a> {
    pub(crate) fn new(view: RecordView<'a>, fonts: &FontRegistry) -> Self {
        Self::build(view, FontSource::Owned(fonts.clone()))
    }

    /// A cache that borrows the engine's fonts, for record reads that outlive one call.
    pub(crate) fn with_fonts(view: RecordView<'a>, fonts: &'a FontRegistry) -> Self {
        Self::build(view, FontSource::Borrowed(fonts))
    }

    fn build(view: RecordView<'a>, fonts: FontSource<'a>) -> Self {
        Self {
            view,
            fonts,
            styles: RefCell::new(None),
            text: RefCell::new(None),
            state: RefCell::new(CacheState::default()),
            maps: OnceCell::new(),
            transform: OnceCell::new(),
        }
    }

    /// Drop every cached paragraph and style lookup after a layout or font change.
    pub(crate) fn clear(&self) {
        let mut state = self.state.borrow_mut();
        state.entries.clear();
        state.order.clear();
        state.bytes = 0;
        state.counts = [0; REFUSAL_NAMES.len() + 1];
        *self.styles.borrow_mut() = None;
        *self.text.borrow_mut() = None;
    }

    pub(crate) fn refusal_counts(&self) -> [u32; REFUSAL_NAMES.len() + 1] {
        self.state.borrow().counts
    }

    fn count(&self, refusal: Refusal) {
        self.state.borrow_mut().counts[refusal_slot(refusal)] += 1;
    }

    fn paragraph_maps(&self) -> &ParagraphMaps {
        self.maps.get_or_init(|| {
            let records = self.view.records;
            let mut maps = ParagraphMaps::default();
            for index in 0..records.paragraphs.len() {
                let Some(paragraph) = records.paragraphs.get(index) else {
                    continue;
                };
                maps.paragraphs
                    .entry(paragraph.block)
                    .or_default()
                    .push(index);
                if let Some(block) = records.blocks.get(paragraph.block) {
                    maps.by_node.entry(block.node).or_default().push(index);
                }
            }
            maps
        })
    }

    fn block_paragraphs(&self, piece: RecordPiece) -> Option<&[u32]> {
        let maps = self.paragraph_maps();
        if let Some(list) = maps.paragraphs.get(&piece.0) {
            return Some(list.as_slice());
        }
        let node = self.view.node(piece)?;
        Some(maps.by_node.get(&node).map_or(&[][..], Vec::as_slice))
    }

    fn ensure(&self, index: u32) -> Result<(), Refusal> {
        {
            let mut state = self.state.borrow_mut();
            if state.entries.contains_key(&index) {
                if state.order.last() != Some(&index) {
                    state.order.retain(|&key| key != index);
                    state.order.push(index);
                }
                return Ok(());
            }
        }
        let Some(paragraph) = self.view.records.paragraphs.get(index).copied() else {
            self.count(Refusal::Missing);
            return Err(Refusal::Missing);
        };
        let piece = RecordPiece(paragraph.block);
        if !usable(&self.view, piece) {
            self.count(Refusal::Missing);
            return Err(Refusal::Missing);
        }
        if effect(&self.view, index, piece) {
            self.count(Refusal::Effect);
            return Err(Refusal::Effect);
        }
        let shaped = {
            let mut styles = match self.styles.borrow_mut().take() {
                Some(cache) => Styles::with_cache(self.view.doc, cache),
                None => Styles::new(self.view.doc),
            };
            let mut text = self.text.borrow_mut();
            if text.is_none() {
                let mut context = TextContext::new();
                context.fonts = self.fonts.registry().clone();
                *text = Some(context);
            }
            let shaped = match text.as_mut() {
                Some(context) => {
                    let mut finder = LineFinder::new(context);
                    shape_paragraph(
                        self.view.doc,
                        &mut styles,
                        &mut finder,
                        self.view.records,
                        index,
                        &paragraph,
                    )
                }
                None => Err(Refusal::Missing),
            };
            drop(text);
            *self.styles.borrow_mut() = Some(styles.into_cache());
            shaped
        };
        let entry = match shaped {
            Ok(shape) => shape,
            Err(refusal) => {
                self.count(refusal);
                return Err(refusal);
            }
        };
        let bytes = shape_bytes(&entry);
        let mut state = self.state.borrow_mut();
        if bytes > CACHE_BYTES {
            state.entries.clear();
            state.order.clear();
            state.bytes = 0;
        } else {
            while state.bytes.saturating_add(bytes) > CACHE_BYTES && !state.order.is_empty() {
                let old = state.order.remove(0);
                if let Some(evicted) = state.entries.remove(&old) {
                    state.bytes = state.bytes.saturating_sub(shape_bytes(&evicted));
                }
            }
        }
        state.bytes = state.bytes.saturating_add(bytes);
        state.entries.insert(index, entry);
        state.order.push(index);
        Ok(())
    }

    fn build_lines(&self, piece: RecordPiece, list: &[u32]) -> Option<LinesRef> {
        let state = self.state.borrow();
        let mut capacity = (0usize, 0usize, 0usize, 0usize, 0usize);
        for &paragraph in list {
            let entry = state.entries.get(&paragraph)?;
            capacity.0 += entry.lines.len();
            capacity.1 += entry.items.len();
            capacity.2 += entry.glyphs.len();
            capacity.3 += entry.atomics.len();
            capacity.4 += entry.lines.len();
        }
        let mut out = LinesRef {
            lines: Vec::with_capacity(capacity.0),
            items: Vec::with_capacity(capacity.1),
            glyphs: Vec::with_capacity(capacity.2),
            atomics: Vec::with_capacity(capacity.3),
            line_atomics: Vec::with_capacity(capacity.4),
        };
        for &paragraph in list {
            let entry = state.entries.get(&paragraph)?;
            let (ox, dy) = paragraph_shift(&self.view, piece, paragraph)?;
            let glyph_base = out.glyphs.len() as u32;
            out.glyphs.extend_from_slice(&entry.glyphs);
            let item_base = out.items.len() as u32;
            for item in &entry.items {
                let mut item = item.clone();
                if let LineItem::TextRun { glyph_start, .. } = &mut item {
                    *glyph_start = glyph_base.saturating_add(*glyph_start);
                }
                out.items.push(item);
            }
            let atomic_base = out.atomics.len() as u32;
            for atomic in &entry.atomics {
                let mut atomic = *atomic;
                atomic.x += ox;
                atomic.y += dy;
                out.atomics.push(atomic);
            }
            for (line_index, line) in entry.lines.iter().enumerate() {
                let mut line = *line;
                line.rect.x += ox;
                line.rect.y += dy;
                line.item_start += item_base;
                out.lines.push(line);
                let (from, len) = entry
                    .line_atomics
                    .get(line_index)
                    .copied()
                    .unwrap_or((0, 0));
                out.line_atomics.push((atomic_base + from, len));
            }
        }
        Some(out)
    }

    /// The lines of one block piece, owned by the caller.
    pub(crate) fn lines_ref(&self, piece: RecordPiece) -> Option<LinesRef> {
        if !usable(&self.view, piece) {
            return None;
        }
        let list = self.block_paragraphs(piece)?;
        for &paragraph in list {
            self.ensure(paragraph).ok()?;
        }
        self.build_lines(piece, list)
    }

    fn block_of(&self, node: NodeId) -> Option<RecordPiece> {
        let doc = self.view.doc;
        let mut current = Some(node);
        while let Some(id) = current {
            if let Some(piece) = self.view.first_piece(id) {
                let block = self.view.block(piece)?;
                if id == node && block.flags & RECORD_ATOMIC != 0 {
                    current = doc.links(id).and_then(|links| links.parent);
                    continue;
                }
                return Some(piece);
            }
            current = doc.links(id).and_then(|links| links.parent);
        }
        None
    }

    fn search(&self, list: &[u32], node: NodeId, limit: usize) -> Option<usize> {
        let (doc, records) = (self.view.doc, self.view.records);
        let (mut lo, mut hi) = (0usize, limit.min(list.len()));
        while lo < hi {
            let mid = (lo + hi) / 2;
            let first = records.paragraphs.get(list[mid])?.first;
            if precedes_or_same(doc, first, node) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo.checked_sub(1)
    }

    fn locate(&self, node: NodeId) -> Option<(u32, RecordPiece)> {
        let block = self.block_of(node)?;
        let block_node = self.view.node(block)?;
        let list = self.paragraph_maps().by_node.get(&block_node)?;
        let mut at = self.search(list, node, list.len())?;
        let records = self.view.records;
        let first = records.paragraphs.get(list[at])?.first;
        // A paragraph that starts at its container is outside the document order of its first.
        if first == block_node && at > 0 {
            if let Some(previous) = self.search(list, node, at) {
                at = previous;
            }
        }
        let paragraph = list[at];
        let block = records.paragraphs.get(paragraph)?.block;
        Some((paragraph, RecordPiece(block)))
    }

    fn offset(&self, paragraph: u32, piece: RecordPiece) -> Option<f32> {
        let record = self.view.records.paragraphs.get(paragraph)?;
        let edges = self.view.edges(piece)?;
        Some(record.y - (edges.border.top + edges.padding.top))
    }

    fn with_shape<R>(&self, paragraph: u32, f: impl FnOnce(&ParagraphShape) -> R) -> Option<R> {
        self.ensure(paragraph).ok()?;
        let state = self.state.borrow();
        let shape = state.entries.get(&paragraph)?;
        Some(f(shape))
    }

    fn transform(&self) -> &RecordTransform<'a> {
        self.transform.get_or_init(|| {
            RecordTransform::new(self.view.doc, self.view, self.view.records, self.view.index)
        })
    }

    /// The record piece whose lines hold the node, when its paragraph has lines.
    pub(crate) fn line_piece(&self, node: NodeId) -> Option<RecordPiece> {
        let (paragraph, piece) = self.locate(node)?;
        if !usable(&self.view, piece) {
            return None;
        }
        let has_lines = self.with_shape(paragraph, |shape| !shape.lines.is_empty())?;
        has_lines.then_some(piece)
    }

    pub(crate) fn inline_line_rects(
        &self,
        node: NodeId,
        scroll: &ScrollState,
    ) -> Option<Vec<PhysicalRect>> {
        let (paragraph, piece) = self.locate(node)?;
        if !usable(&self.view, piece) {
            return None;
        }
        let scrolls = self.view.style(piece.0).is_some_and(|style| {
            style.overflow_x != OverflowMode::Visible || style.overflow_y != OverflowMode::Visible
        });
        if scrolls {
            return None;
        }
        let dy = self.offset(paragraph, piece)?;
        let matrix = self.transform().viewport_transform(piece, scroll)?;
        let mut out = Vec::new();
        self.with_shape(paragraph, |shape| {
            for (index, line) in shape.lines.iter().enumerate() {
                let items = line_items(shape, index);
                let mut bounds = None;
                let mut decorations: SmallVec<[(f32, f32); 2]> = SmallVec::new();
                for item in items {
                    match item {
                        LineItem::InlineBoxDecoration {
                            node_id: Some(nid),
                            rect: local,
                            ..
                        } if *nid == node => {
                            bounds = union_optional(
                                bounds,
                                query::rect(local.x, local.y + dy, local.width, local.height),
                            );
                            decorations.push((local.x, local.x + local.width));
                        }
                        LineItem::TextRun {
                            node_id: Some(nid),
                            x,
                            y,
                            width,
                            ..
                        } if *nid == node => {
                            bounds = union_optional(
                                bounds,
                                query::rect(*x, *y + dy, *width, line.rect.height),
                            );
                        }
                        _ => {}
                    }
                }
                for atomic in line_atomics(shape, index) {
                    if atomic.node == Some(node) {
                        bounds = union_optional(
                            bounds,
                            query::rect(atomic.x, atomic.y + dy, atomic.width, atomic.height),
                        );
                    }
                }
                for item in items {
                    if let LineItem::TextRun {
                        node_id: Some(nid),
                        x,
                        y,
                        width,
                        ..
                    } = item
                    {
                        if *nid == node {
                            continue;
                        }
                        let overlaps = decorations
                            .iter()
                            .any(|&(x0, x1)| *x < x1 && *x + *width > x0);
                        if overlaps {
                            bounds = union_optional(
                                bounds,
                                query::rect(*x, *y + dy, *width, line.rect.height),
                            );
                        }
                    }
                }
                if let Some(local) = bounds {
                    out.push(query::transform_local_rect(matrix, local));
                }
            }
        });
        Some(out)
    }

    pub(crate) fn text_node_rect(
        &self,
        node: NodeId,
        scroll: &ScrollState,
    ) -> Option<PhysicalRect> {
        let (paragraph, piece) = self.locate(node)?;
        if !usable(&self.view, piece) || effect(&self.view, paragraph, piece) {
            return None;
        }
        let dy = self.offset(paragraph, piece)?;
        let matrix = self.transform().viewport_transform(piece, scroll)?;
        let mut rects = Vec::new();
        self.with_shape(paragraph, |shape| {
            for (index, line) in shape.lines.iter().enumerate() {
                for item in line_items(shape, index) {
                    if let LineItem::TextRun {
                        node_id: Some(nid),
                        x,
                        y,
                        width,
                        ..
                    } = item
                    {
                        if *nid == node {
                            let local = query::rect(*x, *y + dy, *width, line.rect.height);
                            rects.push(query::transform_local_rect(matrix, local));
                        }
                    }
                }
            }
        });
        query::union_rects(rects.into_iter())
    }

    /// The first inline hit in the lines of a block piece, at a point in its border box.
    pub(crate) fn inline_hit(
        &self,
        piece: RecordPiece,
        point: PhysicalPoint,
    ) -> Option<(NodeId, Option<RecordPiece>)> {
        let list = self.block_paragraphs(piece)?;
        let mut text_hit = None;
        let mut box_hit = None;
        for &paragraph in list {
            if self.ensure(paragraph).is_err() {
                continue;
            }
            let Some((ox, dy)) = paragraph_shift(&self.view, piece, paragraph) else {
                continue;
            };
            let state = self.state.borrow();
            let Some(shape) = state.entries.get(&paragraph) else {
                continue;
            };
            for (index, line) in shape.lines.iter().enumerate() {
                for item in line_items(shape, index) {
                    match item {
                        LineItem::TextRun {
                            node_id: Some(node),
                            x,
                            y,
                            width,
                            ..
                        } if query::rect_contains(
                            query::rect(*x + ox, *y + dy, *width, line.rect.height),
                            point,
                        ) =>
                        {
                            text_hit = Some((*node, None));
                        }
                        LineItem::InlineBoxDecoration {
                            node_id: Some(node),
                            rect,
                            ..
                        } if query::rect_contains(
                            query::rect(rect.x + ox, rect.y + dy, rect.width, rect.height),
                            point,
                        ) =>
                        {
                            box_hit = Some((*node, None));
                        }
                        _ => {}
                    }
                }
                for atomic in line_atomics(shape, index) {
                    let Some(node) = atomic.node else {
                        continue;
                    };
                    let rect =
                        query::rect(atomic.x + ox, atomic.y + dy, atomic.width, atomic.height);
                    if query::rect_contains(rect, point) {
                        box_hit = Some((node, self.view.first_piece(node)));
                    }
                }
            }
        }
        text_hit.or(box_hit)
    }

    /// The caret in a block piece nearest to a point in its border box.
    pub(crate) fn caret_in_piece(
        &self,
        piece: RecordPiece,
        point: PhysicalPoint,
        doc: &Document,
    ) -> Option<(f32, (NodeId, usize))> {
        let list = self.block_paragraphs(piece)?;
        let mut nearest: Option<(f32, (NodeId, usize))> = None;
        for &paragraph in list {
            if self.ensure(paragraph).is_err() {
                continue;
            }
            let Some(record) = self.view.records.paragraphs.get(paragraph) else {
                continue;
            };
            let block = RecordPiece(record.block);
            let Some(edges) = self.view.edges(block) else {
                continue;
            };
            let Some(data) = self.view.block(block) else {
                continue;
            };
            let (bx, by) = if block == piece {
                (0.0, 0.0)
            } else {
                match self.view.border_box(block) {
                    Some(rounded) => (rounded.0.x, rounded.0.y),
                    None => continue,
                }
            };
            let content_x = edges.border.left + edges.padding.left;
            let content_y = edges.border.top + edges.padding.top;
            let width =
                (data.width - content_x - edges.border.right - edges.padding.right).max(0.0);
            let local = query::point(point.x - bx - content_x, point.y - by - record.y);
            let state = self.state.borrow();
            let Some(shape) = state.entries.get(&paragraph) else {
                continue;
            };
            let shift = (-content_x, -content_y);
            if let Some((away, caret)) =
                caret_in_shape(shape, local, (width, record.height), shift, doc)
            {
                if nearest.is_none_or(|(least, _)| away < least) {
                    nearest = Some((away, caret));
                }
            }
        }
        nearest
    }

    /// One viewport rect per line item of the node, for client rects.
    pub(crate) fn node_line_rects(
        &self,
        node: NodeId,
        scroll: &ScrollState,
    ) -> Option<Vec<PhysicalRect>> {
        let (paragraph, piece) = self.locate(node)?;
        if !usable(&self.view, piece) {
            return None;
        }
        let dy = self.offset(paragraph, piece)?;
        let matrix = self.transform().viewport_transform(piece, scroll)?;
        let mut out = Vec::new();
        self.with_shape(paragraph, |shape| {
            for (index, line) in shape.lines.iter().enumerate() {
                for item in line_items(shape, index) {
                    let local = match item {
                        LineItem::TextRun {
                            node_id: Some(nid),
                            x,
                            y,
                            width,
                            ..
                        } if *nid == node => query::rect(*x, *y + dy, *width, line.rect.height),
                        LineItem::InlineBoxDecoration {
                            node_id: Some(nid),
                            rect,
                            ..
                        } if *nid == node => {
                            query::rect(rect.x, rect.y + dy, rect.width, rect.height)
                        }
                        _ => continue,
                    };
                    out.push(query::transform_local_rect(matrix, local));
                }
            }
        });
        Some(out)
    }

    fn for_each_line(&self, piece: RecordPiece, mut f: impl FnMut(PhysicalRect)) -> Option<()> {
        if !usable(&self.view, piece) {
            return None;
        }
        let list = self.block_paragraphs(piece)?;
        for &paragraph in list {
            self.ensure(paragraph).ok()?;
            let (ox, dy) = paragraph_shift(&self.view, piece, paragraph)?;
            let state = self.state.borrow();
            let shape = state.entries.get(&paragraph)?;
            for line in &shape.lines {
                f(PhysicalRect {
                    x: line.rect.x + ox,
                    y: line.rect.y + dy,
                    width: line.rect.width,
                    height: line.rect.height,
                });
            }
        }
        Some(())
    }

    pub(crate) fn node_y_ranges(&self) -> Vec<(NodeId, f32, f32)> {
        let view = self.view;
        let mut out = Vec::new();
        for (id, _) in view.records.blocks.live() {
            let piece = RecordPiece(id);
            let Some(node) = view.style_node(piece) else {
                continue;
            };
            let Some(rect) = view.absolute_layout_rect(piece) else {
                continue;
            };
            if !rect.y.is_finite() || !rect.height.is_finite() || rect.height <= 0.0 {
                continue;
            }
            out.push((node, rect.y, rect.y + rect.height));
            let _ = self.for_each_line(piece, |line| {
                let top = rect.y + line.y;
                let bottom = top + line.height;
                if line.height > 0.0 && top.is_finite() && bottom.is_finite() {
                    out.push((node, top, bottom));
                }
            });
        }
        out
    }
}

fn caret_in_shape(
    shape: &ParagraphShape,
    point: PhysicalPoint,
    size: (f32, f32),
    shift: (f32, f32),
    doc: &Document,
) -> Option<(f32, (NodeId, usize))> {
    let is_vertical = shape.lines.iter().enumerate().any(|(index, _)| {
        line_items(shape, index).iter().find_map(|item| match item {
            LineItem::TextRun { is_vertical, .. } => Some(*is_vertical),
            _ => None,
        }) == Some(true)
    });
    let (width, height) = size;
    let is_inside = query::rect_contains(query::rect(0.0, 0.0, width, height), point);
    let (along, box_length, across) = if is_vertical {
        (point.y, height, point.x)
    } else {
        (point.x, width, point.y)
    };
    let rows = |line: &LineBox| {
        let x = line.rect.x + shift.0;
        let y = line.rect.y + shift.1;
        if is_vertical {
            x..x + line.rect.width
        } else {
            y..y + line.rect.height
        }
    };
    let gap = |line: &LineBox| {
        let rows = rows(line);
        (rows.start - across).max(across - rows.end)
    };
    let index = shape
        .lines
        .iter()
        .position(|line| rows(line).contains(&across))
        .or_else(|| {
            shape
                .lines
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| gap(a).total_cmp(&gap(b)))
                .filter(|_| is_inside)
                .map(|(index, _)| index)
        })?;
    let mut best: Option<(f32, (NodeId, usize))> = None;
    for item in line_items(shape, index) {
        let LineItem::TextRun {
            node_id: Some(node),
            ..
        } = item
        else {
            continue;
        };
        if doc.text(*node).is_none() {
            continue;
        }
        let Some(mut run) = Run::new(&shape.glyphs, item) else {
            continue;
        };
        run.x += shift.0;
        run.y += shift.1;
        let place = along - if is_vertical { run.y } else { run.x };
        let distance = run.distance_to(place);
        if best.is_some_and(|(least, _)| least <= distance) {
            continue;
        }
        let text = RunText::of_node(doc, *node)?;
        let caret = text.caret_offset(run.caret_near(text.text(), place).first);
        best = Some((distance, (*node, caret)));
    }
    let (from_text, caret) = best?;
    let from_box = (along - along.clamp(0.0, box_length.max(0.0))).abs();
    Some((from_text.min(from_box), caret))
}

fn line_items(shape: &ParagraphShape, index: usize) -> &[LineItem] {
    let Some(line) = shape.lines.get(index) else {
        return &[];
    };
    let start = line.item_start as usize;
    let end = start.saturating_add(line.item_len as usize);
    shape.items.get(start..end).unwrap_or_default()
}

fn line_atomics(shape: &ParagraphShape, index: usize) -> &[AtomicOut] {
    let Some((start, len)) = shape.line_atomics.get(index).copied() else {
        return &[];
    };
    let start = start as usize;
    shape
        .atomics
        .get(start..start.saturating_add(len as usize))
        .unwrap_or_default()
}

impl<'a> RecordRead<'a> {
    /// Client rects of a node: its own box and one rect per line item it owns.
    pub(crate) fn client_rects(
        &self,
        node: NodeId,
        scroll: &ScrollState,
    ) -> Option<Vec<PhysicalRect>> {
        let view = self.view();
        let cache = self.record_line_cache();
        let mut rects = Vec::new();
        let element_piece = self.doc.element(node).and_then(|_| {
            let piece = view.first_piece(node)?;
            view.style_node(piece)
                .is_some_and(|id| id == node)
                .then_some(piece)
        });
        if let Some(piece) = element_piece {
            let rect = match cache {
                Some(cache) => cache.transform().absolute_border_rect(piece, scroll),
                None => self.transform(view).absolute_border_rect(piece, scroll),
            };
            if let Some(rect) = rect {
                rects.push(rect);
            }
        }
        if let Some(cache) = cache {
            if let Some(lines) = cache.node_line_rects(node, scroll) {
                rects.extend(lines);
            }
        }
        Some(rects)
    }

    /// The line cache of these records, shaped on demand, when the layout kept its fonts.
    pub(crate) fn record_line_cache(&self) -> Option<&LineCache<'a>> {
        self.line_cache.as_ref()
    }

    /// The lines of one record piece, kept for a borrowed read of this view.
    pub(crate) fn borrowed_lines(&'a self, id: u32) -> Option<&'a LinesRef> {
        let cache = self.record_line_cache()?;
        let cells = self.borrowed_lines.get_or_init(|| {
            let mut cells = Vec::with_capacity(self.records.blocks.len() as usize);
            cells.resize_with(self.records.blocks.len() as usize, OnceCell::new);
            cells
        });
        cells
            .get(id as usize)?
            .get_or_init(|| cache.lines_ref(RecordPiece(id)))
            .as_ref()
    }
}

/// The lines of one block piece, with glyph and item indices local to this reference.
pub(crate) struct LinesRef {
    pub(crate) lines: Vec<LineBox>,
    pub(crate) items: Vec<LineItem>,
    pub(crate) glyphs: Vec<FragmentGlyph>,
    pub(crate) atomics: Vec<AtomicOut>,
    pub(crate) line_atomics: Vec<(u32, u32)>,
}

fn line_item(run: &RunOut, glyph_len: u32) -> LineItem {
    LineItem::TextRun {
        node_id: run.node,
        generated_by: None,
        font_id: run.font_id,
        font_size_px: run.font_size,
        glyph_start: 0,
        glyph_len,
        source_start: run.source_start,
        source_end: run.source_end,
        x: run.x,
        y: run.y,
        width: run.width,
        is_rtl: run.is_rtl,
        is_vertical: false,
    }
}

fn union_optional(current: Option<PhysicalRect>, next: PhysicalRect) -> Option<PhysicalRect> {
    let Some(bounds) = current else {
        return Some(next);
    };
    let x0 = bounds.x.min(next.x);
    let y0 = bounds.y.min(next.y);
    let x1 = (bounds.x + bounds.width).max(next.x + next.width);
    let y1 = (bounds.y + bounds.height).max(next.y + next.height);
    Some(query::rect(x0, y0, x1 - x0, y1 - y0))
}

fn ancestor_path(doc: &Document, node: NodeId) -> SmallVec<[NodeId; 16]> {
    let mut path = SmallVec::new();
    let mut current = Some(node);
    while let Some(id) = current {
        path.push(id);
        current = doc.links(id).and_then(|links| links.parent);
    }
    path.reverse();
    path
}

/// Whether first is node or comes before it in document order.
fn precedes_or_same(doc: &Document, first: NodeId, node: NodeId) -> bool {
    if first == node {
        return true;
    }
    let (a, b) = (ancestor_path(doc, first), ancestor_path(doc, node));
    let common = a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count();
    if common == 0 {
        return false;
    }
    if common == a.len() {
        return true;
    }
    if common == b.len() {
        return false;
    }
    let parent = a[common - 1];
    let (left, right) = (a[common], b[common]);
    let mut child = doc.links(parent).and_then(|links| links.first_child());
    while let Some(id) = child {
        if id == left {
            return true;
        }
        if id == right {
            return false;
        }
        child = doc.links(id).and_then(|links| links.next_sibling);
    }
    false
}
