// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Ink rectangles read from the sweep's records: a sure bound on what a box paints.

use std::cell::OnceCell;

use wave_dom::{Document, NodeId};

use super::read::{RecordPiece, RecordView};
use super::read_transform::content_of;
use super::record::{BlockRecord, ParagraphRecord, RECORD_DEAD, RECORD_ISLAND, RECORD_POSITIONED};
use super::walk::Records;
use crate::geometry::{PhysicalEdges, PhysicalRect};
use crate::query;
use crate::style_extract::{
    paint_ink_edges, text_ink_edges, BoxStyle, DisplayMode, LengthPct, OverflowMode,
};

fn union_rect(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = (a.x + a.width).max(b.x + b.width);
    let y1 = (a.y + a.height).max(b.y + b.height);
    query::rect(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

/// The ink facts of a style id, when it has any.
fn style_ink_at(style_inks: &[Option<StyleInk>], index: u32) -> Option<&StyleInk> {
    style_inks
        .get(index as usize)
        .and_then(|entry| entry.as_ref())
}

/// Whether a style clips its content, so ink does not pass through the record.
fn clips_at(style_inks: &[Option<StyleInk>], style_index: u32) -> bool {
    style_index != u32::MAX && style_ink_at(style_inks, style_index).is_some_and(|ink| ink.clips)
}

/// The old engine's ink for a record, when it still has a live fragment of the same node.
fn old_ink(view: RecordView<'_>, id: u32, block: &BlockRecord) -> Option<PhysicalRect> {
    let tree = view.old_fragments()?;
    let fid = view.old_fragment(RecordPiece(id))?;
    let fragment = tree.get(fid)?;
    (fragment.node_id == Some(block.node)).then(|| fragment.ink_overflow(tree))
}

/// Advance the cursor back past the paragraphs of records that skip accepts.
fn skip_paragraphs(
    order: &[u32],
    records: &Records,
    cursor: &mut usize,
    skip: impl Fn(u32) -> bool,
) {
    while *cursor > 0 {
        let Some(index) = order.get(*cursor - 1).copied() else {
            break;
        };
        if let Some(paragraph) = records.paragraphs.get(index) {
            if !skip(paragraph.block) {
                break;
            }
        }
        *cursor -= 1;
    }
}

pub(super) fn border_rect(block: &BlockRecord) -> PhysicalRect {
    query::rect(0.0, 0.0, block.width, block.height)
}

fn same_rect(a: PhysicalRect, b: PhysicalRect) -> bool {
    a.x.to_bits() == b.x.to_bits()
        && a.y.to_bits() == b.y.to_bits()
        && a.width.to_bits() == b.width.to_bits()
        && a.height.to_bits() == b.height.to_bits()
}

/// Ink outsets and facts for one style id, computed once per pass.
#[derive(Clone, Copy, Default)]
struct StyleInk {
    left: f32,
    right: f32,
    top: f32,
    bottom: f32,
    /// Outline and box shadow extents: top, right, bottom, left.
    box_edges: [f32; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
    clips: bool,
    marker: bool,
    marker_reach: f32,
    transformed: bool,
    percent_padding: bool,
}

fn compute_style_ink(doc: &Document, node: NodeId, style: &BoxStyle) -> StyleInk {
    let font_size = style.font_size.max(0.0);
    let mut left = font_size;
    let mut right = font_size;
    let mut top = font_size;
    let mut bottom = font_size;
    if style.letter_spacing() < 0.0 {
        let spacing = -style.letter_spacing();
        left = left.max(spacing);
        right = right.max(spacing);
    }
    let (box_edges, text_edges) = doc
        .with_computed_style(node, |cv| {
            (
                paint_ink_edges(cv),
                text_ink_edges(cv, font_size, -font_size * 0.1, font_size * 0.05),
            )
        })
        .unwrap_or(([0.0; 4], [0.0; 4]));
    left = left.max(text_edges[0]);
    right = right.max(text_edges[1]);
    top = top.max(text_edges[2]);
    bottom = bottom.max(text_edges[3]);
    let marker = matches!(style.display, DisplayMode::ListItem) && !style.list_style_inside();
    let px = |value: LengthPct| match value {
        LengthPct::Px(px) => px,
        _ => 0.0,
    };
    let percent_padding = style
        .padding()
        .iter()
        .any(|value| !matches!(value, LengthPct::Px(_)));
    StyleInk {
        left,
        right,
        top,
        bottom,
        box_edges,
        border: PhysicalEdges {
            top: style.border[0],
            right: style.border[1],
            bottom: style.border[2],
            left: style.border[3],
        },
        padding: PhysicalEdges {
            top: px(style.padding()[0]),
            right: px(style.padding()[1]),
            bottom: px(style.padding()[2]),
            left: px(style.padding()[3]),
        },
        clips: style.overflow_x != OverflowMode::Visible
            || style.overflow_y != OverflowMode::Visible
            || style.clips_paint_contain(),
        marker,
        marker_reach: if marker {
            (font_size * 2.0).min(30.0)
        } else {
            0.0
        },
        transformed: style.has_transform() || style.has_perspective(),
        percent_padding,
    }
}

fn block_edges(
    view: RecordView<'_>,
    records: &Records,
    block_id: u32,
    ink: &StyleInk,
) -> (PhysicalEdges, PhysicalEdges) {
    if !ink.percent_padding {
        let border = records.borders.get(block_id).copied().unwrap_or(ink.border);
        return (border, ink.padding);
    }
    match view.edges(RecordPiece(block_id)) {
        Some(edges) => (edges.border, edges.padding),
        None => (ink.border, ink.padding),
    }
}

fn moved(view: RecordView<'_>, id: u32, child: &BlockRecord, rect: PhysicalRect) -> PhysicalRect {
    if let Some(style) = view.style(id) {
        style.resolve_deferred_transform(child.width, child.height);
        if let Some(transform) = style.transform() {
            let origin = style.transform_origin_pct();
            let (ox, oy) = (child.width * origin[0], child.height * origin[1]);
            let local = query::rect(rect.x - ox, rect.y - oy, rect.width, rect.height);
            let bbox = query::transform_local_rect(transform, local);
            return query::rect(
                child.x + ox + bbox.x,
                child.y + oy + bbox.y,
                bbox.width,
                bbox.height,
            );
        }
    }
    query::rect(child.x + rect.x, child.y + rect.y, rect.width, rect.height)
}

/// Ink answers for all records, built once lazily in a backward pass over the record list.
pub(crate) struct InkAnswers<'a> {
    doc: &'a Document,
    records: &'a Records,
    view: RecordView<'a>,
    rects: OnceCell<Vec<PhysicalRect>>,
}

struct Build<'a> {
    doc: &'a Document,
    records: &'a Records,
    view: RecordView<'a>,
}

impl Build<'_> {
    /// Add a positioned box's ink to its DOM parent record and every record up to its containing
    /// block, stopping at the first clipping box.
    fn add_positioned(
        &self,
        rects: &mut [PhysicalRect],
        style_inks: &[Option<StyleInk>],
        record_styles: &[u32],
        block: &BlockRecord,
        ink: PhysicalRect,
    ) {
        let len = rects.len() as u32;
        let cb = block.parent;
        if cb == super::record::NO_RECORD || cb >= len {
            return;
        }
        let mut parent_node = self.doc.links(block.node).and_then(|links| links.parent);
        let mut start = cb;
        while let Some(node) = parent_node {
            if let Some(piece) = self.view.first_piece(node) {
                start = piece.0;
                break;
            }
            parent_node = self.doc.links(node).and_then(|links| links.parent);
        }
        let mut chain: smallvec::SmallVec<[u32; 16]> =
            std::iter::successors(Some(start), |&current| {
                self.records.blocks.get(current).map(|record| record.parent)
            })
            .take(4096)
            .take_while(|&current| current < len)
            .collect();
        match chain.iter().position(|&current| current == cb) {
            Some(at) => chain.truncate(at + 1),
            None => {
                chain.clear();
                chain.push(cb);
            }
        }
        let mut abs: smallvec::SmallVec<[(f32, f32); 16]> =
            smallvec::SmallVec::from_elem((0.0, 0.0), chain.len());
        for index in (0..chain.len().saturating_sub(1)).rev() {
            if let Some(record) = self.records.blocks.get(chain[index]) {
                abs[index] = (abs[index + 1].0 + record.x, abs[index + 1].1 + record.y);
            }
        }
        for (index, &ancestor) in chain.iter().enumerate() {
            let Some(record) = self.records.blocks.get(ancestor) else {
                continue;
            };
            let style_index = record_styles
                .get(ancestor as usize)
                .copied()
                .unwrap_or(u32::MAX);
            if record.flags & RECORD_DEAD != 0 || clips_at(style_inks, style_index) {
                break;
            }
            let moved = query::rect(
                block.x - abs[index].0 + ink.x,
                block.y - abs[index].1 + ink.y,
                ink.width,
                ink.height,
            );
            if let Some(slot) = rects.get_mut(ancestor as usize) {
                *slot = union_rect(*slot, moved);
            }
        }
    }
}

fn paragraph_ink(
    overflow: Option<&super::record::ParagraphOverflow>,
    paragraph: &ParagraphRecord,
    block: &BlockRecord,
    border: PhysicalEdges,
    padding: PhysicalEdges,
    style: Option<&BoxStyle>,
    ink: &StyleInk,
) -> (PhysicalRect, bool) {
    let content = content_of(border_rect(block), border, padding);
    let indent = style
        .map(|style| style.text_indent().resolve_or_zero(Some(content.width)))
        .unwrap_or(0.0);
    let left = indent.min(0.0);
    let mut rect = query::rect(
        content.x + left,
        paragraph.y,
        (content.width - left).max(0.0),
        paragraph.height,
    );
    let wrap = style.is_some_and(|style| style.white_space.allows_wrap());
    let wide = overflow.is_some() || paragraph.widths[0] > content.width || !wrap;
    let mut refused = false;
    if wide {
        if let Some(overflow) = overflow {
            let delta = paragraph.y - content.y;
            for one in [overflow.scroll, overflow.ink] {
                rect = union_rect(
                    rect,
                    query::rect(content.x + one.x, delta + one.y, one.width, one.height),
                );
            }
        } else {
            refused = true;
        }
    }
    let rect = query::rect(
        rect.x - ink.left,
        rect.y - ink.top,
        rect.width + ink.left + ink.right,
        rect.height + ink.top + ink.bottom,
    );
    (rect, refused)
}

impl<'a> InkAnswers<'a> {
    pub(crate) fn new(doc: &'a Document, records: &'a Records, view: RecordView<'a>) -> Self {
        Self {
            doc,
            records,
            view,
            rects: OnceCell::new(),
        }
    }

    fn build_rects(&self) -> Vec<PhysicalRect> {
        let (doc, records, view) = (self.doc, self.records, self.view);
        let build = Build { doc, records, view };
        let style_count = view.style_count();
        let mut style_inks: Vec<Option<StyleInk>> = vec![None; style_count];
        let len = records.blocks.len();
        let mut rects = vec![PhysicalRect::default(); len as usize];
        let mut record_styles = vec![u32::MAX; len as usize];
        for (index, block) in records.blocks.iter().enumerate() {
            if block.flags & RECORD_DEAD != 0 {
                continue;
            }
            let Some(style_index) = view.style_index(index as u32) else {
                continue;
            };
            record_styles[index] = style_index as u32;
            let Some(style) = view.style_at(style_index) else {
                continue;
            };
            let Some(slot) = style_inks.get_mut(style_index) else {
                continue;
            };
            if slot.is_none() {
                *slot = Some(compute_style_ink(doc, block.node, style));
            }
        }
        let mut refuse = vec![false; len as usize];
        let mut counts = vec![0u32; len as usize + 1];
        for paragraph in records.paragraphs.iter() {
            let block = paragraph.block as usize;
            if block < len as usize {
                counts[block + 1] += 1;
            }
        }
        for index in 0..len as usize {
            counts[index + 1] += counts[index];
        }
        let mut order = vec![0u32; records.paragraphs.len() as usize];
        for (index, paragraph) in records.paragraphs.iter().enumerate() {
            let block = paragraph.block as usize;
            if block < len as usize {
                let slot = counts[block] as usize;
                order[slot] = index as u32;
                counts[block] += 1;
            }
        }
        let mut paragraph_cursor = order.len();
        let mut overflow_cursor = records.paragraph_overflows.len();
        let no_style = StyleInk::default();
        for id in (0..len).rev() {
            let Some(block) = records.blocks.get(id).copied() else {
                continue;
            };
            if block.flags & RECORD_DEAD != 0 {
                continue;
            }
            skip_paragraphs(&order, records, &mut paragraph_cursor, |block| block > id);
            let style_index = record_styles[id as usize];
            let style_ink = style_ink_at(&style_inks, style_index).unwrap_or(&no_style);
            let border = border_rect(&block);
            let mut ink = union_rect(border, rects[id as usize]);
            if block.flags & RECORD_ISLAND != 0 {
                skip_paragraphs(&order, records, &mut paragraph_cursor, |block| block == id);
                if let Some(old) = old_ink(view, id, &block) {
                    ink = union_rect(ink, old);
                }
            } else {
                let edges = style_ink.box_edges;
                if edges != [0.0; 4] {
                    ink = union_rect(
                        ink,
                        query::rect(
                            -edges[3],
                            -edges[0],
                            block.width + edges[3] + edges[1],
                            block.height + edges[0] + edges[2],
                        ),
                    );
                }
                if !style_ink.clips {
                    let mut edges: Option<(PhysicalEdges, PhysicalEdges)> = None;
                    let mut para_style: Option<&BoxStyle> = None;
                    while paragraph_cursor > 0 {
                        let Some(index) = order.get(paragraph_cursor - 1).copied() else {
                            break;
                        };
                        let Some(paragraph) = records.paragraphs.get(index) else {
                            paragraph_cursor -= 1;
                            continue;
                        };
                        if paragraph.block != id {
                            break;
                        }
                        let paragraph = *paragraph;
                        paragraph_cursor -= 1;
                        let (border, padding) = match edges {
                            Some(edges) => edges,
                            None => {
                                para_style = if style_index == u32::MAX {
                                    None
                                } else {
                                    view.style_at(style_index as usize)
                                };
                                let value = block_edges(view, records, id, style_ink);
                                edges = Some(value);
                                value
                            }
                        };
                        while overflow_cursor > 0
                            && records.paragraph_overflows[overflow_cursor - 1].paragraph > index
                        {
                            overflow_cursor -= 1;
                        }
                        let overflow = records
                            .paragraph_overflows
                            .get(overflow_cursor.wrapping_sub(1))
                            .filter(|overflow| overflow.paragraph == index);
                        let (rect, block_refused) = paragraph_ink(
                            overflow, &paragraph, &block, border, padding, para_style, style_ink,
                        );
                        ink = union_rect(ink, rect);
                        if block_refused {
                            refuse[id as usize] = true;
                        }
                    }
                } else {
                    skip_paragraphs(&order, records, &mut paragraph_cursor, |block| block == id);
                }
            }
            if refuse[id as usize] {
                ink = old_ink(view, id, &block).map_or(ink, |old| union_rect(ink, old));
            }
            if style_ink.marker {
                let right = ink.x + ink.width;
                let left = ink.x.min(-style_ink.marker_reach);
                ink.x = left;
                ink.width = (right - left).max(0.0);
            }
            if block.flags & (RECORD_ISLAND | RECORD_POSITIONED) == 0 && !same_rect(ink, border) {
                ink = query::rect(ink.x - 2.0, ink.y - 2.0, ink.width + 4.0, ink.height + 4.0);
            }
            rects[id as usize] = ink;
            if block.flags & RECORD_POSITIONED != 0 {
                build.add_positioned(&mut rects, &style_inks, &record_styles, &block, ink);
            } else if block.parent != super::record::NO_RECORD {
                let parent = block.parent as usize;
                let parent_style = record_styles.get(parent).copied().unwrap_or(u32::MAX);
                if !clips_at(&style_inks, parent_style) && parent < rects.len() {
                    let contribution = if style_ink.transformed {
                        moved(view, id, &block, ink)
                    } else {
                        query::rect(block.x + ink.x, block.y + ink.y, ink.width, ink.height)
                    };
                    rects[parent] = union_rect(rects[parent], contribution);
                }
            }
        }
        rects
    }

    pub(crate) fn ink(&self, piece: RecordPiece) -> Option<PhysicalRect> {
        let block = self.records.blocks.get(piece.0)?;
        if block.flags & RECORD_DEAD != 0 {
            return None;
        }
        let rects = self.rects.get_or_init(|| self.build_rects());
        rects
            .get(piece.0 as usize)
            .copied()
            .or_else(|| Some(border_rect(block)))
    }
}
