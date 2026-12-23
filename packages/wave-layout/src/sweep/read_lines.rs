// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The line questions of LayoutView answered from the sweep records and a shaped band.

use std::ops::Range;

use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use wave_dom::{Document, NodeId};

use super::lines::{Band, LineOut, Refusal, RunOut};
use super::read::{RecordPiece, RecordView};
use super::read_transform::RecordTransform;
use super::record::{RECORD_ATOMIC, RECORD_DEAD, RECORD_ISLAND};
use crate::fragment::{FragmentGlyph, LineItem};
use crate::geometry::PhysicalRect;
use crate::query::{self, RunText, ScrollState};
use crate::style_extract::{BorderCollapse, OverflowMode, PositionKind};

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
        self.view
            .block(piece)
            .is_some_and(|block| block.flags & (RECORD_DEAD | RECORD_ISLAND) == 0)
            && self
                .view
                .style(piece.0)
                .is_none_or(|style| style.border_collapse != BorderCollapse::Collapse)
    }

    fn effect(&self, paragraph: u32, piece: RecordPiece) -> bool {
        if self.view.style(piece.0).is_some_and(|style| {
            matches!(
                style.position,
                PositionKind::Absolute | PositionKind::Fixed | PositionKind::Sticky
            ) || style.has_transform()
                || style.has_perspective()
        }) {
            return true;
        }
        let records = self.view.records;
        let ranges = &records.atomic_ranges;
        let at = ranges.partition_point(|range| range.paragraph < paragraph);
        if !ranges
            .get(at)
            .is_some_and(|range| range.paragraph == paragraph)
        {
            return false;
        }
        let font = self
            .view
            .style(piece.0)
            .map_or(16.0, |style| style.font_size);
        records
            .paragraphs
            .get(paragraph)
            .is_some_and(|record| record.lines <= 1 && record.height > font * 4.0)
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
        let records = self.view.records;
        let mut out = Vec::new();
        for &paragraph in list {
            let lines = self.lines_of(paragraph)?;
            let record = records.paragraphs.get(paragraph)?;
            let block = RecordPiece(record.block);
            let (ox, oy) = if block == piece {
                (0.0, 0.0)
            } else {
                if self.view.block(block)?.parent != piece.0 {
                    return None;
                }
                let rect = self.view.border_box(block)?.0;
                (rect.x, rect.y)
            };
            let edges = self.view.edges(block)?;
            let edge_top = edges.border.top + edges.padding.top;
            let dy = record.y - edge_top + oy;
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
