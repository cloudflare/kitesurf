// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Ink rectangles read from the sweep's records: a sure bound on what a box paints.

use wave_dom::Document;

use super::lines::Band;
use super::read::{RecordPiece, RecordView};
use super::record::{BlockRecord, ParagraphRecord, RECORD_DEAD, RECORD_ISLAND};
use super::styles::Styles;
use super::walk::Records;
use crate::fc::inline::LineFinder;
use crate::geometry::PhysicalRect;
use crate::style_extract::{paint_ink_edges, DisplayMode, OverflowMode};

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

/// Ink answers for all records, built once in a backward pass over the record list.
pub(crate) struct InkAnswers<'a> {
    records: &'a Records,
    /// Records whose ink differs from their border box, in record order.
    extra: Vec<(u32, PhysicalRect)>,
}

fn descending(extra: &[(u32, PhysicalRect)], id: u32) -> Option<PhysicalRect> {
    let at = extra.partition_point(|(key, _)| *key > id);
    extra
        .get(at)
        .filter(|(key, _)| *key == id)
        .map(|(_, rect)| *rect)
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
    ) -> PhysicalRect {
        let edges = self.view.edges(RecordPiece(block_id));
        let (border, padding) = match edges {
            Some(edges) => (edges.border, edges.padding),
            None => (Default::default(), Default::default()),
        };
        let content_x = border.left + padding.left;
        let content_w = (block.width - border.left - border.right - padding.left - padding.right)
            .max(0.0);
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
        let mut extra: Vec<(u32, PhysicalRect)> = Vec::new();
        let mut paragraph_inks: Vec<(u32, PhysicalRect)> = Vec::new();
        for index in 0..records.paragraphs.len() {
            let Some(paragraph) = records.paragraphs.get(index).copied() else {
                break;
            };
            let Some(block) = records.blocks.get(paragraph.block) else {
                continue;
            };
            let rect = build.paragraph(paragraph.block, index, &paragraph, block);
            paragraph_inks.push((paragraph.block, rect));
        }
        paragraph_inks.sort_unstable_by_key(|(block, _)| *block);
        for id in (0..len).rev() {
            let Some(block) = records.blocks.get(id).copied() else {
                continue;
            };
            if block.flags & RECORD_DEAD != 0 {
                continue;
            }
            let border = border_rect(&block);
            let mut ink = border;
            if block.flags & RECORD_ISLAND != 0 {
                if let Some(tree) = view.old_fragments() {
                    if let Some(fid) = view.old_fragment(RecordPiece(id)) {
                        if let Some(fragment) = tree.get(fid) {
                            if fragment.node_id == Some(block.node) {
                                ink = fragment.ink_overflow(tree);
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
                let style = view.style(id);
                let clips = style.is_some_and(|style| {
                    style.overflow_x != OverflowMode::Visible
                        || style.overflow_y != OverflowMode::Visible
                        || style.clips_paint_contain()
                });
                if !clips {
                    let mut at = paragraph_inks.partition_point(|(block, _)| *block < id);
                    while let Some(&(block_id, rect)) = paragraph_inks.get(at) {
                        if block_id != id {
                            break;
                        }
                        ink = union_rect(ink, rect);
                        at += 1;
                    }
                    let mut next = id.saturating_add(1);
                    while next < block.end {
                        let Some(child) = records.blocks.get(next) else {
                            break;
                        };
                        if child.flags & RECORD_DEAD != 0 {
                            next = child.end.max(next + 1);
                            continue;
                        }
                        if child.parent == id {
                            let child_ink = descending(&extra, next).unwrap_or(border_rect(child));
                            ink = union_rect(ink, moved(view, next, child, child_ink));
                        }
                        next = child.end.max(next + 1);
                    }
                }
            }
            let marker = view.style(id).is_some_and(|style| {
                matches!(style.display, DisplayMode::ListItem) && !style.list_style_inside
            });
            if marker {
                let reach = (view
                    .style(id)
                    .map_or(0.0, |style| style.font_size)
                    * 2.0)
                    .min(30.0);
                let right = ink.x + ink.width;
                let left = ink.x.min(-reach);
                ink.x = left;
                ink.width = (right - left).max(0.0);
            }
            if block.flags & RECORD_ISLAND == 0 && !same_rect(ink, border) {
                ink = PhysicalRect {
                    x: ink.x - 2.0,
                    y: ink.y - 2.0,
                    width: ink.width + 4.0,
                    height: ink.height + 4.0,
                };
            }
            if !same_rect(ink, border) {
                extra.push((id, ink));
            }
        }
        extra.reverse();
        Self { records, extra }
    }

    pub(crate) fn ink(&self, piece: RecordPiece) -> Option<PhysicalRect> {
        let block = self.records.blocks.get(piece.0)?;
        if block.flags & RECORD_DEAD != 0 {
            return None;
        }
        let border = border_rect(block);
        let ink = self
            .extra
            .binary_search_by_key(&piece.0, |(key, _)| *key)
            .ok()
            .map_or(border, |at| self.extra[at].1);
        Some(ink)
    }

    pub(crate) fn bytes(&self) -> usize {
        self.extra.capacity() * std::mem::size_of::<(u32, PhysicalRect)>()
    }
}
