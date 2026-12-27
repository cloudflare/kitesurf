// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Heights and baselines of lines that hold only text and inline elements, straight from the DOM.
//! It makes no boxes, no fragments and no glyphs.

use rustc_hash::FxHashMap;
use wave_dom::Document;
use wave_text::TextContext;

use super::*;
use crate::fragment::{FragmentTree, LayoutCache};
use crate::sort::{reverse_u32, sort_keyed};
use std::fmt::Write as _;

pub(crate) use super::atomic::AtomicLayout;
pub(crate) use super::quick::WordWidths;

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

/// A paragraph that has generated text beside its nodes.
pub(crate) struct Pieces<'a> {
    pub(crate) doc: &'a Document,
    pub(crate) style: &'a BoxStyle,
    pub(crate) style_addr: usize,
    pub(crate) text_style: StyleId,
    pub(crate) nodes: &'a [NodeId],
    pub(crate) inline: f32,
    pub(crate) container: Option<NodeId>,
    pub(crate) pieces: &'a [Piece],
    pub(crate) buffer: &'a str,
}

/// One atomic box of a paragraph, already laid out by the sweep.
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

/// Where the line breaker put an out-of-flow box of a paragraph, in the border box of its block.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LineOof {
    pub(crate) node: NodeId,
    pub(crate) line: u32,
    pub(crate) offset: f32,
    pub(crate) position: crate::context::OofStaticPosition,
}

/// Finds lines, and keeps what they share: styles, which stay valid as long as the document does
/// not change, and buffers.
pub(crate) struct LineFinder<'t> {
    pub(crate) text: &'t mut TextContext,
    /// Holds styles only.
    boxes: BoxTree,
    fragments: FragmentTree,
    cache: LayoutCache,
    scratch: Option<Box<InlineScratch>>,
    quick: quick::Quick,
    last_saved: (u32, u32),
    shaper_hits: u64,
    shaper_misses: u64,
    /// How often each paragraph was prepared for its lines and for its widths, by its first node.
    /// Only a counted run has them.
    prepared: Option<Box<FxHashMap<NodeId, [u32; 2]>>>,
    /// Paragraphs that never got to the quick path: with an out-of-flow box or an atomic.
    guards: [u32; 2],
}

const FOR_LINES: usize = 0;
const FOR_WIDTHS: usize = 1;

impl<'t> LineFinder<'t> {
    pub(crate) fn new(text: &'t mut TextContext) -> Self {
        Self::with_widths(text, WordWidths::default())
    }

    /// A finder that starts with the word widths of an earlier layout.
    pub(crate) fn with_widths(text: &'t mut TextContext, widths: WordWidths) -> Self {
        Self {
            text,
            boxes: BoxTree::new(),
            fragments: FragmentTree::new(),
            cache: LayoutCache::default(),
            scratch: None,
            quick: quick::Quick::new(widths),
            last_saved: (0, 0),
            shaper_hits: 0,
            shaper_misses: 0,
            prepared: None,
            guards: [0; 2],
        }
    }

    pub(crate) fn count_work(&mut self) {
        self.prepared = Some(Box::default());
        self.quick.table.evicted = 0;
    }

    fn note_prepared(&mut self, nodes: &[NodeId], container: Option<NodeId>, purpose: usize) {
        let Some(prepared) = self.prepared.as_deref_mut() else {
            return;
        };
        let Some(first) = nodes.first().copied().or(container) else {
            return;
        };
        prepared.entry(first).or_default()[purpose] += 1;
    }

    /// The word widths, for the next layout.
    pub(crate) fn into_widths(self) -> WordWidths {
        self.quick.table
    }

    /// The lines of a paragraph that has generated text, from the quick path only. `None` when
    /// the quick path refuses it and the caller leaves the paragraph to the old engine.
    pub(crate) fn find_pieces(&mut self, para: Pieces<'_>) -> Option<Lines> {
        self.note_prepared(para.nodes, para.container, FOR_LINES);
        let (hits, misses) = (
            self.text.shaper.cache_hits(),
            self.text.shaper.cache_misses(),
        );
        let result = quick::find(
            &mut self.quick,
            self.text,
            &mut self.boxes,
            quick::Para {
                doc: para.doc,
                style: para.style,
                style_addr: para.style_addr,
                text_style: para.text_style,
                nodes: para.nodes,
                inline: para.inline,
                container: para.container,
                pieces: para.pieces,
                buffer: para.buffer,
                atomics: &[],
            },
            None,
            None,
        );
        self.shaper_hits += self.text.shaper.cache_hits().saturating_sub(hits);
        self.shaper_misses += self.text.shaper.cache_misses().saturating_sub(misses);
        result
    }

    /// Quick path shares, word table size and fallback reasons as JSON fields.
    pub(crate) fn stats_json(&self) -> String {
        let quick = &self.quick;
        let mut out = String::new();
        let _ = write!(
            out,
            ",\"quickParagraphs\":{},\"fallbackParagraphs\":{},\"quickBytes\":{},\"fallbackBytes\":{},\"tableHits\":{},\"tableMisses\":{},\"tableSlots\":{},\"tableBytes\":{},\"shaperHits\":{},\"shaperMisses\":{}",
            quick.quick_paragraphs,
            quick.fallback_paragraphs,
            quick.quick_bytes,
            quick.fallback_bytes,
            quick.table_hits,
            quick.table_misses,
            quick.table_slots(),
            quick.table_bytes(),
            self.shaper_hits,
            self.shaper_misses,
        );
        let mut order: Vec<usize> = (0..quick::REASON_COUNT).collect();
        sort_keyed(&mut order, &mut |&index| {
            (reverse_u32(quick.reasons[index]), 0)
        });
        out.push_str(",\"reasons\":[");
        let mut position = 0usize;
        for index in order {
            if quick.reasons[index] == 0 {
                continue;
            }
            if position > 0 {
                out.push(',');
            }
            let _ = write!(
                out,
                "[\"{}\",{}]",
                quick::REASON_NAMES[index],
                quick.reasons[index]
            );
            position += 1;
        }
        out.push(']');
        out.push_str(",\"styleFails\":[");
        for (index, name) in quick::STYLE_CHECK_NAMES.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            let _ = write!(out, "[\"{}\",{}]", name, quick.style_fails[index]);
        }
        out.push(']');
        out.push_str(",\"spanCauses\":[");
        for (index, name) in quick::SPAN_CAUSE_NAMES.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            let _ = write!(out, "[\"{}\",{}]", name, quick.span_causes[index]);
        }
        out.push(']');
        let prepared = self.prepared.iter().flat_map(|counts| counts.values());
        let (mut paragraphs, mut purposes) = (0, [0; 2]);
        for counts in prepared {
            paragraphs += 1;
            purposes[FOR_LINES] += counts[FOR_LINES];
            purposes[FOR_WIDTHS] += counts[FOR_WIDTHS];
        }
        let _ = write!(
            out,
            ",\"evicted\":{},\"guards\":{:?},\"paragraphs\":{paragraphs},\"prepared\":{purposes:?}",
            quick.table.evicted, self.guards,
        );
        out
    }

    /// Make the style of an inline element known by the address of its computed style.
    pub(crate) fn note_style(&mut self, address: usize, style: &BoxStyle) {
        if self.boxes.style_id_for_computed(address).is_none() {
            let id = self.boxes.push_style(style.clone());
            self.boxes.cache_computed_style(address, id);
        }
    }

    /// The style of text right in a block with the style `block`.
    pub(crate) fn text_style(&mut self, block: &BoxStyle) -> StyleId {
        let mut style = block.clone();
        style.display = DisplayMode::Inline;
        style.position = PositionKind::Static;
        style.float = FloatSide::None;
        style.vertical_align = VerticalAlign::Baseline;
        style.keep_inherited_rare();
        self.boxes.push_style(style)
    }

    /// The lines of one paragraph with their line items and glyphs, for the sweep. `None` when
    /// the content needs a box that the sweep does not lay out.
    pub(crate) fn shape_lines(
        &mut self,
        doc: &Document,
        style: &BoxStyle,
        text_style: StyleId,
        nodes: &[NodeId],
        border_inline: f32,
        exclusions: &mut crate::context::ExclusionSpace,
        atomics: &[AtomicSpec],
        block_basis: Option<f32>,
        pieces: &[Piece],
        buffer: &str,
    ) -> Option<super::lines::ShapedLines> {
        let out = super::lines::shape(
            super::lines::Pass {
                text: &mut *self.text,
                boxes: &mut self.boxes,
                fragments: &mut self.fragments,
                cache: &mut self.cache,
                scratch: &mut self.scratch,
            },
            doc,
            style,
            text_style,
            nodes,
            border_inline,
            exclusions,
            atomics,
            block_basis,
            pieces,
            buffer,
        )?;
        // Glyphs and items of this paragraph are in the caller's buffer now.
        self.fragments = FragmentTree::new();
        Some(out)
    }

    /// Lay out `nodes`, siblings in a horizontal left-to-right block with the style `style`.
    /// Nothing but text and `display: inline` may be in them, and no float beside them.
    /// `edges` is the inline start and block start of the border box and its inline size.
    pub(crate) fn find(
        &mut self,
        doc: &Document,
        style: &BoxStyle,
        style_addr: usize,
        text_style: StyleId,
        nodes: &[NodeId],
        inline: f32,
        mut exclusions: Option<(&mut crate::context::ExclusionSpace, f32, f32)>,
        mut atomics: Option<AtomicLayout<'_>>,
        positioned: &[NodeId],
        edges: (f32, f32, f32),
        oofs: &mut Vec<LineOof>,
        container: Option<NodeId>,
        pieces: &[Piece],
        buffer: &str,
    ) -> Lines {
        let (hits, misses) = (
            self.text.shaper.cache_hits(),
            self.text.shaper.cache_misses(),
        );
        self.note_prepared(nodes, container, FOR_LINES);
        let guards = [!positioned.is_empty(), atomics.is_some()];
        if let Some(guard) = guards.iter().position(|&guard| guard) {
            self.guards[guard] += 1;
        }
        let quick = if positioned.is_empty() {
            let floats = exclusions
                .as_mut()
                .map(|(space, origin, block)| quick::FloatBand {
                    space,
                    origin: *origin,
                    block_origin: *block,
                });
            let (specs, out) = match atomics.as_mut() {
                Some(layout) => {
                    let specs = layout.specs;
                    let out = quick::Boxes {
                        positions: &mut *layout.positions,
                        origin: layout.origin,
                    };
                    (specs, Some(out))
                }
                None => (&[][..], None),
            };
            quick::find(
                &mut self.quick,
                self.text,
                &mut self.boxes,
                quick::Para {
                    doc,
                    style,
                    style_addr,
                    text_style,
                    nodes,
                    inline,
                    container,
                    pieces,
                    buffer,
                    atomics: specs,
                },
                floats,
                out,
            )
        } else {
            None
        };
        self.shaper_hits += self.text.shaper.cache_hits().saturating_sub(hits);
        self.shaper_misses += self.text.shaper.cache_misses().saturating_sub(misses);
        if let Some(lines) = quick {
            return lines;
        }
        self.find_full(
            doc, style, text_style, nodes, inline, exclusions, atomics, edges, oofs, container,
            pieces, buffer,
        )
    }

    /// The full inline layout of a paragraph that the quick path refused.
    #[inline(never)]
    fn find_full(
        &mut self,
        doc: &Document,
        style: &BoxStyle,
        text_style: StyleId,
        nodes: &[NodeId],
        inline: f32,
        exclusions: Option<(&mut crate::context::ExclusionSpace, f32, f32)>,
        atomics: Option<AtomicLayout<'_>>,
        edges: (f32, f32, f32),
        oofs: &mut Vec<LineOof>,
        container: Option<NodeId>,
        pieces: &[Piece],
        buffer: &str,
    ) -> Lines {
        let quirks = doc.quirks_mode() != style::context::QuirksMode::NoQuirks;
        let mut s = self.scratch.take().unwrap_or_else(new_inline_scratch);
        s.clear_for_pass();
        s.central_baseline = style.uses_central_baseline();
        let mut ctx = LayoutCtx::new(
            Some(doc),
            &self.boxes,
            self.text,
            &mut self.fragments,
            &mut self.cache,
        );
        let piece_visit = |after: bool| {
            pieces
                .iter()
                .position(|p| Some(p.node) == container && p.after == after)
                .and_then(|index| {
                    let sid = self.boxes.style_id_for_computed(pieces[index].style)?;
                    Some(DomVisit::Piece(index as u32, sid))
                })
        };
        if let Some(visit) = piece_visit(true) {
            s.dom_stack.push(visit);
        }
        s.dom_stack.extend(
            nodes
                .iter()
                .rev()
                .map(|&node| DomVisit::Enter(node, text_style, 0.0, 0.0, BaselineShift::default())),
        );
        if let Some(visit) = piece_visit(false) {
            s.dom_stack.push(visit);
        }
        let mode = WritingMode::HorizontalTb;
        let specs: &[AtomicSpec] = atomics.as_ref().map_or(&[], |layout| layout.specs);
        let mut is_atomic = |node: NodeId, _: &BoxStyle| specs.iter().any(|a| a.node == node);
        let block_basis = atomics.as_ref().and_then(|layout| layout.block_basis);
        collect_direct_dom(
            &mut ctx,
            doc,
            inline,
            block_basis,
            mode,
            quirks,
            true,
            &mut is_atomic,
            pieces,
            buffer,
            &mut s,
        );
        shape_items(
            &mut ctx,
            &mut s,
            false,
            Some(inline),
            false,
            style.direction == Direction::Rtl,
        );
        let atomic_nodes = atomics.as_ref().map_or_else(Vec::new, |layout| {
            atomic::make_atomics(
                &mut ctx,
                &mut s,
                doc,
                style,
                inline,
                layout.specs,
                layout.block_basis,
            )
        });
        let mut local_exclusions = None;
        let (space, exclusion_inline_origin, block_origin) = match exclusions {
            Some((space, inline_origin, block_origin)) => (space, inline_origin, block_origin),
            None => (
                local_exclusions.get_or_insert_with(crate::context::ExclusionSpace::new),
                0.0,
                0.0,
            ),
        };
        let end = make_plans(
            PlanInput {
                items: &s.items,
                parts_pool: &s.parts_pool,
                atomics: &s.atomics_pool,
                edges: &s.edges_pool,
                advances: &s.item_advances,
                flags: &s.item_flags,
                clone_start: &s.clone_start,
                clone_end: &s.clone_end,
                fonts: &ctx.text.fonts,
                style,
                inline,
                block_origin,
                exclusion_inline_origin,
                indent: style.text_indent().resolve_or_zero(Some(inline)),
                strut_height: strut_line_height(style, &ctx.text.fonts),
                first_line_style: None,
                wrap: style.white_space.allows_wrap(),
                quirks,
                para_base: &s.para_base,
                annotation_space: 0.0,
                track_ruby: false,
                holds_annotations: false,
                line_ends: &[],
                trim_start: false,
            },
            &mut s.alignment,
            &mut s.floats,
            space,
            &mut s.plans,
        );
        let clamped = clamp(&mut s.plans, style.line_clamp());
        if !s.dom_oof_nodes.is_empty() {
            let (inline_start, block_start, border_inline) = edges;
            let container = PhysicalSize {
                width: border_inline,
                height: 0.0,
            };
            let box_edges = Edges {
                padding: PhysicalEdges::default(),
                border: PhysicalEdges::default(),
                margin: PhysicalEdges::default(),
                logical: LogicalEdges {
                    inline_start,
                    block_start,
                    ..LogicalEdges::default()
                },
                border_logical: LogicalEdges::default(),
                margin_logical: LogicalEdges::default(),
            };
            let trims = style.white_space.collapses_spaces();
            let (mut seen, mut visible_line) = (0usize, 0u32);
            for index in 0..s.plans.len() {
                let plan = s.plans[index];
                let show = plan.visible && !plan.hidden;
                let origin = inline_start + plan.band.0 + plan.indent + align(style, plan);
                let block = block_start + plan.block;
                let line_height = (plan.ascent + plan.descent).max(plan.height);
                let before = s.oofs.len();
                let share = justify::share_of_gaps(&mut s, style, plan);
                collect_line_oofs(
                    &mut s,
                    &self.boxes,
                    plan,
                    origin,
                    block,
                    line_height,
                    box_edges,
                    container,
                    WritingMode::HorizontalTb,
                    style.direction,
                    (trims, share),
                );
                for entry in &s.oofs[before..] {
                    let Some(&node) = s.dom_oof_nodes.get(seen) else {
                        break;
                    };
                    seen += 1;
                    if show {
                        oofs.push(LineOof {
                            node,
                            line: visible_line,
                            offset: entry.1.x,
                            position: entry.1,
                        });
                    }
                }
                if show {
                    visible_line += 1;
                }
            }
        }
        let mut lines = Lines {
            height: if clamped { 0.0 } else { end.max(0.0) },
            count: 0,
            first: (f32::NAN, f32::NAN),
            last: (f32::NAN, f32::NAN),
            widths: [inline, inline],
            scroll: PhysicalRect::default(),
            ink: PhysicalRect::default(),
        };
        for plan in s.plans.iter().filter(|plan| plan.visible && !plan.hidden) {
            lines.height = lines.height.max(plan.block + plan.height);
            lines.last = (plan.block, plan.ascent);
            if lines.count == 0 {
                lines.first = lines.last;
            }
            lines.count += 1;
        }
        if let Some(layout) = atomics {
            atomic::place_atomics(&mut ctx, &mut s, style, layout, &atomic_nodes);
        }
        let overflow = lines_overflow(&s.plans, style, inline);
        lines.scroll = overflow.scroll;
        lines.ink = overflow.ink;
        self.scratch = Some(s);
        lines
    }

    /// The min-content and max-content widths of the paragraph `find` lays out. `None` means
    /// that the quick path refused it.
    #[inline(never)]
    pub(crate) fn widths(
        &mut self,
        request: super::widths::Request<'_, '_>,
    ) -> Option<(IntrinsicSizes, Option<Lines>)> {
        let super::widths::Request {
            doc,
            style,
            style_addr,
            text_style,
            nodes,
            container,
            pieces,
            buffer,
            space,
            answer,
            is_atomic,
        } = request;
        let (hits, misses) = (
            self.text.shaper.cache_hits(),
            self.text.shaper.cache_misses(),
        );
        self.note_prepared(nodes, container, FOR_WIDTHS);
        self.quick.quirks = doc.quirks_mode() != style::context::QuirksMode::NoQuirks;
        let inline = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
        let result = super::widths::widths(
            &mut self.quick,
            self.text,
            &mut self.boxes,
            quick::Para {
                doc,
                style,
                style_addr,
                text_style,
                nodes,
                inline,
                container,
                pieces,
                buffer,
                atomics: &[],
            },
            super::widths::Full {
                scratch: &mut self.scratch,
                fragments: &mut self.fragments,
                cache: &mut self.cache,
                space,
                answer,
                is_atomic,
            },
        );
        self.shaper_hits += self.text.shaper.cache_hits().saturating_sub(hits);
        self.shaper_misses += self.text.shaper.cache_misses().saturating_sub(misses);
        if style.display == DisplayMode::TableCell && result.as_ref().is_some_and(|r| r.1.is_some())
        {
            self.last_saved = quick::save_cell_items(&mut self.quick, style_addr, nodes);
        }
        result
    }

    /// Keep the quick items of the last widths paragraph for its layout at another width.
    pub(crate) fn save_cell_items(&mut self) -> (u32, u32) {
        self.last_saved
    }

    /// The lines of saved items of a paragraph at `inline`.
    pub(crate) fn saved_lines(
        &mut self,
        style: &BoxStyle,
        style_addr: usize,
        start: u32,
        len: u32,
        inline: f32,
    ) -> Option<Lines> {
        quick::saved_lines(&mut self.quick, style, style_addr, start, len, inline)
    }
}
