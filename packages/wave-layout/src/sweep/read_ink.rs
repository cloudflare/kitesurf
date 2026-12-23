// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Ink rectangles read from the sweep's records: a sure bound on what a box paints.

use wave_dom::Document;

use super::lines::Band;
use super::read::{RecordPiece, RecordView};
use super::record::{BlockRecord, ParagraphRecord, RECORD_DEAD, RECORD_ISLAND, RECORD_POSITIONED};
use super::styles::Styles;
use super::walk::Records;
use crate::fc::inline::LineFinder;
use crate::geometry::{PhysicalEdges, PhysicalRect};
use crate::style_extract::{paint_ink_edges, DisplayMode, LengthPct, OverflowMode};

fn union_rect(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = (a.x + a.width).max(b.x + b.width);
    let y1 = (a.y + a.height).max(b.y + b.height);
    PhysicalRect {
        x: x0,
        y: y0,
        width: (x1 - x0).max(0.0),
        height: (y1 - y0).max(0.0),
    }
}

fn border_rect(block: &BlockRecord) -> PhysicalRect {
    PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: block.width,
        height: block.height,
    }
}

fn same_rect(a: PhysicalRect, b: PhysicalRect) -> bool {
    a.x.to_bits() == b.x.to_bits()
        && a.y.to_bits() == b.y.to_bits()
        && a.width.to_bits() == b.width.to_bits()
        && a.height.to_bits() == b.height.to_bits()
}

fn block_edges(
    view: RecordView<'_>,
    records: &Records,
    block_id: u32,
) -> (PhysicalEdges, PhysicalEdges) {
    if let Some(style) = view.style(block_id) {
        if style
            .padding
            .iter()
            .all(|value| matches!(value, LengthPct::Px(_)))
        {
            let px = |value: LengthPct| match value {
                LengthPct::Px(px) => px,
                _ => 0.0,
            };
            let border = records
                .borders
                .get(block_id)
                .copied()
                .unwrap_or(PhysicalEdges {
                    top: style.border[0],
                    right: style.border[1],
                    bottom: style.border[2],
                    left: style.border[3],
                });
            let padding = PhysicalEdges {
                top: px(style.padding[0]),
                right: px(style.padding[1]),
                bottom: px(style.padding[2]),
                left: px(style.padding[3]),
            };
            return (border, padding);
        }
    }
    match view.edges(RecordPiece(block_id)) {
        Some(edges) => (edges.border, edges.padding),
        None => (Default::default(), Default::default()),
    }
}

fn clips(view: RecordView<'_>, id: u32) -> bool {
    view.style(id).is_some_and(|style| {
        style.overflow_x != OverflowMode::Visible
            || style.overflow_y != OverflowMode::Visible
            || style.clips_paint_contain()
    })
}

fn moved(view: RecordView<'_>, id: u32, child: &BlockRecord, rect: PhysicalRect) -> PhysicalRect {
    if let Some(style) = view.style(id) {
        if style.has_transform() || style.has_perspective() {
            style.resolve_deferred_transform(child.width, child.height);
            if let Some(transform) = style.transform() {
                let origin = style.transform_origin_pct();
                let (ox, oy) = (child.width * origin[0], child.height * origin[1]);
                let local = PhysicalRect {
                    x: rect.x - ox,
                    y: rect.y - oy,
                    width: rect.width,
                    height: rect.height,
                };
                let bbox = crate::query::transform_local_rect(transform, local);
                return PhysicalRect {
                    x: child.x + ox + bbox.x,
                    y: child.y + oy + bbox.y,
                    width: bbox.width,
                    height: bbox.height,
                };
            }
        }
    }
    PhysicalRect {
        x: child.x + rect.x,
        y: child.y + rect.y,
        width: rect.width,
        height: rect.height,
    }
}

/// Ink answers for all records, built once in a backward pass over the record list.
pub(crate) struct InkAnswers<'a> {
    records: &'a Records,
    rects: Vec<PhysicalRect>,
}

struct Build<'a, 's, 't> {
    doc: &'a Document,
    records: &'a Records,
    view: RecordView<'a>,
    styles: &'s mut Styles<'a>,
    finder: &'s mut LineFinder<'t>,
    band: &'s mut Band,
}

impl Build<'_, '_, '_> {
    fn paragraph(
        &mut self,
        block_id: u32,
        index: u32,
        paragraph: &ParagraphRecord,
        block: &BlockRecord,
        border: crate::geometry::PhysicalEdges,
        padding: crate::geometry::PhysicalEdges,
    ) -> PhysicalRect {
        let content_x = border.left + padding.left;
        let content_w =
            (block.width - border.left - border.right - padding.left - padding.right).max(0.0);
        let style = self.view.style(block_id);
        let indent = style
            .map(|style| style.text_indent.resolve_or_zero(Some(content_w)))
            .unwrap_or(0.0);
        let left = indent.min(0.0);
        let mut rect = PhysicalRect {
            x: content_x + left,
            y: paragraph.y,
            width: (content_w - left).max(0.0),
            height: paragraph.height,
        };
        let wrap = style.is_some_and(|style| style.white_space.allows_wrap());
        let wide = self.records.paragraph_overflow(index).is_some()
            || paragraph.widths[0] > content_w
            || !wrap;
        if wide {
            self.band.shape(
                self.doc,
                self.styles,
                self.finder,
                self.records,
                index,
                index + 1,
            );
            if let Some((_, band_ink)) = self.band.extent(index) {
                let delta = paragraph.y - (border.top + padding.top);
                rect = union_rect(
                    rect,
                    PhysicalRect {
                        x: band_ink.x,
                        y: band_ink.y + delta,
                        width: band_ink.width,
                        height: band_ink.height,
                    },
                );
            }
        }
        let font_size = style.map_or(0.0, |style| style.font_size.max(0.0));
        PhysicalRect {
            x: rect.x - font_size,
            y: rect.y - font_size,
            width: rect.width + 2.0 * font_size,
            height: rect.height + 2.0 * font_size,
        }
    }

    /// Add a positioned box's ink to its DOM parent record and every record up to its containing
    /// block, stopping at the first clipping box.
    fn add_positioned(&self, rects: &mut [PhysicalRect], block: &BlockRecord, ink: PhysicalRect) {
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
        let mut chain: Vec<u32> = Vec::new();
        let mut current = start;
        let mut reached = false;
        for _ in 0..4096 {
            if current >= len {
                break;
            }
            chain.push(current);
            if current == cb {
                reached = true;
                break;
            }
            let Some(record) = self.records.blocks.get(current) else {
                break;
            };
            current = record.parent;
            if current == super::record::NO_RECORD {
                break;
            }
        }
        if !reached {
            chain.clear();
            chain.push(cb);
        }
        let mut abs = vec![(0.0f32, 0.0f32); chain.len()];
        for index in (0..chain.len()).rev() {
            if index + 1 == chain.len() {
                abs[index] = (0.0, 0.0);
            } else if let Some(record) = self.records.blocks.get(chain[index]) {
                abs[index] = (abs[index + 1].0 + record.x, abs[index + 1].1 + record.y);
            }
        }
        for (index, &ancestor) in chain.iter().enumerate() {
            let Some(record) = self.records.blocks.get(ancestor) else {
                continue;
            };
            if record.flags & RECORD_DEAD != 0 || clips(self.view, ancestor) {
                break;
            }
            let moved = PhysicalRect {
                x: block.x - abs[index].0 + ink.x,
                y: block.y - abs[index].1 + ink.y,
                width: ink.width,
                height: ink.height,
            };
            if let Some(slot) = rects.get_mut(ancestor as usize) {
                *slot = union_rect(*slot, moved);
            }
        }
    }
}

impl<'a> InkAnswers<'a> {
    pub(crate) fn new(
        doc: &'a Document,
        records: &'a Records,
        view: RecordView<'a>,
        styles: &mut Styles<'a>,
        finder: &mut LineFinder<'_>,
        band: &mut Band,
    ) -> Self {
        let mut build = Build {
            doc,
            records,
            view,
            styles,
            finder,
            band,
        };
        let len = records.blocks.len();
        let mut rects = vec![PhysicalRect::default(); len as usize];
        for (id, block) in records.blocks.live() {
            rects[id as usize] = border_rect(block);
        }
        let mut paragraph_inks: Vec<(u32, PhysicalRect)> = Vec::new();
        let mut pending: Vec<(u32, u32)> = Vec::new();
        for index in 0..records.paragraphs.len() {
            if let Some(paragraph) = records.paragraphs.get(index) {
                pending.push((paragraph.block, index));
            }
        }
        pending.sort_unstable_by_key(|(block, _)| *block);
        let mut at = 0;
        while at < pending.len() {
            let block_id = pending[at].0;
            let Some(block) = records.blocks.get(block_id) else {
                at += 1;
                continue;
            };
            let (border, padding) = block_edges(view, records, block_id);
            while at < pending.len() && pending[at].0 == block_id {
                let index = pending[at].1;
                if let Some(paragraph) = records.paragraphs.get(index).copied() {
                    let rect = build.paragraph(block_id, index, &paragraph, block, border, padding);
                    paragraph_inks.push((block_id, rect));
                }
                at += 1;
            }
        }
        for id in (0..len).rev() {
            let Some(block) = records.blocks.get(id).copied() else {
                continue;
            };
            if block.flags & RECORD_DEAD != 0 {
                continue;
            }
            let border = border_rect(&block);
            let mut ink = rects[id as usize];
            if block.flags & RECORD_ISLAND != 0 {
                if let Some(tree) = view.old_fragments() {
                    if let Some(fid) = view.old_fragment(RecordPiece(id)) {
                        if let Some(fragment) = tree.get(fid) {
                            if fragment.node_id == Some(block.node) {
                                ink = union_rect(ink, fragment.ink_overflow(tree));
                            }
                        }
                    }
                }
            } else {
                if let Some(edges) = doc.with_computed_style(block.node, paint_ink_edges) {
                    ink = union_rect(
                        ink,
                        PhysicalRect {
                            x: -edges[3],
                            y: -edges[0],
                            width: block.width + edges[3] + edges[1],
                            height: block.height + edges[0] + edges[2],
                        },
                    );
                }
                if !clips(view, id) {
                    let mut at = paragraph_inks.partition_point(|(block, _)| *block < id);
                    while let Some(&(block_id, rect)) = paragraph_inks.get(at) {
                        if block_id != id {
                            break;
                        }
                        ink = union_rect(ink, rect);
                        at += 1;
                    }
                    let end = if block.parent == super::record::NO_RECORD || id == 0 {
                        len
                    } else {
                        block.end
                    };
                    let mut next = id.saturating_add(1);
                    while next < end {
                        let Some(child) = records.blocks.get(next) else {
                            break;
                        };
                        if child.flags & RECORD_DEAD != 0 {
                            next = child.end.max(next + 1);
                            continue;
                        }
                        if child.flags & RECORD_POSITIONED == 0 {
                            ink = union_rect(ink, moved(view, next, child, rects[next as usize]));
                        }
                        next = child.end.max(next + 1);
                    }
                }
            }
            let marker = view.style(id).is_some_and(|style| {
                matches!(style.display, DisplayMode::ListItem) && !style.list_style_inside
            });
            if marker {
                let reach = (view.style(id).map_or(0.0, |style| style.font_size) * 2.0).min(30.0);
                let right = ink.x + ink.width;
                let left = ink.x.min(-reach);
                ink.x = left;
                ink.width = (right - left).max(0.0);
            }
            if block.flags & (RECORD_ISLAND | RECORD_POSITIONED) == 0 && !same_rect(ink, border) {
                ink = PhysicalRect {
                    x: ink.x - 2.0,
                    y: ink.y - 2.0,
                    width: ink.width + 4.0,
                    height: ink.height + 4.0,
                };
            }
            rects[id as usize] = ink;
            if block.flags & RECORD_POSITIONED != 0 {
                build.add_positioned(&mut rects, &block, ink);
            }
        }
        Self { records, rects }
    }

    pub(crate) fn ink(&self, piece: RecordPiece) -> Option<PhysicalRect> {
        let block = self.records.blocks.get(piece.0)?;
        if block.flags & RECORD_DEAD != 0 {
            return None;
        }
        self.rects
            .get(piece.0 as usize)
            .copied()
            .or_else(|| Some(border_rect(block)))
    }

    pub(crate) fn bytes(&self) -> usize {
        self.rects.capacity() * std::mem::size_of::<PhysicalRect>()
    }
}
