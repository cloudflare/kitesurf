// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Heights and baselines of lines that hold only text and inline elements, straight from the DOM.
//! It makes no boxes, no fragments and no glyphs.

use wave_dom::Document;
use wave_text::TextContext;

use super::*;
use crate::fragment::{FragmentTree, LayoutCache};
use std::fmt::Write as _;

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
    shaper_hits: u64,
    shaper_misses: u64,
}

impl<'t> LineFinder<'t> {
    pub(crate) fn new(text: &'t mut TextContext) -> Self {
        Self {
            text,
            boxes: BoxTree::new(),
            fragments: FragmentTree::new(),
            cache: LayoutCache::default(),
            scratch: None,
            quick: quick::Quick::new(),
            shaper_hits: 0,
            shaper_misses: 0,
        }
    }

    /// The lines of a paragraph that has generated text, from the quick path only. `None` when
    /// the quick path refuses it and the caller leaves the paragraph to the old engine.
    pub(crate) fn find_pieces(&mut self, para: Pieces<'_>) -> Option<Lines> {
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
            },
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
        order.sort_by_key(|&index| std::cmp::Reverse(quick.reasons[index]));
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
        style.rare = None;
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
        )?;
        // Glyphs and items of this paragraph are in the caller's buffer now.
        self.fragments = FragmentTree::new();
        Some(out)
    }

    /// Lay out `nodes`, siblings in a horizontal left-to-right block with the style `style`.
    /// Nothing but text and `display: inline` may be in them, and no float beside them.
    pub(crate) fn find(
        &mut self,
        doc: &Document,
        style: &BoxStyle,
        style_addr: usize,
        text_style: StyleId,
        nodes: &[NodeId],
        inline: f32,
        exclusions: Option<(&mut crate::context::ExclusionSpace, f32, f32)>,
        atomics: &[AtomicSpec],
        edges: (f32, f32),
        border_inline: f32,
        positions: &mut Vec<AtomicPos>,
    ) -> Lines {
        let (hits, misses) = (
            self.text.shaper.cache_hits(),
            self.text.shaper.cache_misses(),
        );
        let quirks = doc.quirks_mode() != style::context::QuirksMode::NoQuirks;
        let quick = if exclusions.is_none() && atomics.is_empty() && !quirks {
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
                    container: None,
                    pieces: &[],
                    buffer: "",
                },
            )
        } else {
            None
        };
        self.shaper_hits += self.text.shaper.cache_hits().saturating_sub(hits);
        self.shaper_misses += self.text.shaper.cache_misses().saturating_sub(misses);
        if let Some(lines) = quick {
            return lines;
        }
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
        s.dom_stack.extend(
            nodes
                .iter()
                .rev()
                .map(|&node| DomVisit::Enter(node, text_style, 0.0, 0.0, BaselineShift::default())),
        );
        let mode = WritingMode::HorizontalTb;
        let mut is_atomic = |node: NodeId, _: &BoxStyle| atomics.iter().any(|a| a.node == node);
        collect_direct_dom(
            &mut ctx,
            doc,
            inline,
            None,
            mode,
            quirks,
            &mut is_atomic,
            &mut s,
        );
        shape_items(
            &mut ctx,
            &mut s,
            atomics.is_empty(),
            Some(inline),
            false,
            style.direction == Direction::Rtl,
        );
        let mut atomic_nodes: Vec<(usize, NodeId)> = Vec::new();
        for index in 0..s.items.len() {
            let Item::Pending(_, owner, base, bidi_offset, (offset_x, offset_y)) = s.items[index]
            else {
                continue;
            };
            let Some(node) = owner else { continue };
            let Some(spec) = atomics.iter().find(|a| a.node == node) else {
                continue;
            };
            let Some(style_id) = resolve_dom_style(&mut ctx, &mut s, node) else {
                continue;
            };
            let atom_style = style_by_id(ctx.boxes, &s.dom_styles, style_id).clone();
            let parent_style = doc
                .links(node)
                .and_then(|links| links.parent)
                .and_then(|parent| doc.with_computed_style(parent, extract_box_style));
            let parent = parent_metrics(&ctx.text.fonts, parent_style.as_ref().unwrap_or(style));
            let margin_logical = spec.margins.to_logical(mode, style.direction);
            let line_height = atom_style
                .line_height
                .unwrap_or_else(|| style_metrics(&ctx.text.fonts, &atom_style).2);
            let break_after = parent_style
                .as_ref()
                .unwrap_or(style)
                .white_space
                .allows_wrap();
            s.items[index] = Item::Atomic(Atomic {
                saved: 0.0,
                fragment: None,
                size: spec.size,
                padding: padding(&atom_style, Some(inline)),
                border: phys(atom_style.border),
                margin: spec.margins,
                inline: spec.size.width,
                block: spec.size.height,
                margin_start: margin_logical.inline_start,
                margin_end: margin_logical.inline_end,
                margin_before: margin_logical.block_start,
                margin_after: margin_logical.block_end,
                baseline: spec.baseline,
                level: bidi_level_at(&s.para_bidi, bidi_offset),
                bidi_offset,
                break_after,
                valign: atom_style.vertical_align,
                line_height,
                offset_x,
                offset_y,
                span_owner: None,
                parent,
                base,
                ruby: None,
                over_end: 0.0,
            });
            atomic_nodes.push((index, node));
        }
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
                fonts: &ctx.text.fonts,
                style,
                inline,
                block_origin,
                exclusion_inline_origin,
                indent: style.text_indent.resolve_or_zero(Some(inline)),
                strut_height: strut_line_height(style, &ctx.text.fonts),
                first_line_style: None,
                wrap: style.white_space.allows_wrap(),
                quirks,
                para_base: &s.para_base,
                annotation_space: 0.0,
                track_ruby: false,
                line_ends: &[],
            },
            &mut s.alignment,
            &mut s.floats,
            space,
            &mut s.plans,
        );
        let clamped = clamp(&mut s.plans, style.line_clamp);
        let mut lines = Lines {
            height: if clamped { 0.0 } else { end.max(0.0) },
            count: 0,
            first: (f32::NAN, f32::NAN),
            last: (f32::NAN, f32::NAN),
            widths: [inline, inline],
        };
        for plan in s.plans.iter().filter(|plan| plan.visible && !plan.hidden) {
            lines.height = lines.height.max(plan.block + plan.height);
            lines.last = (plan.block, plan.ascent);
            if lines.count == 0 {
                lines.first = lines.last;
            }
            lines.count += 1;
        }
        if !atomic_nodes.is_empty() {
            positions.clear();
            let container = PhysicalSize {
                width: border_inline,
                height: 0.0,
            };
            let trims = style.white_space.collapses_spaces();
            for index in 0..s.plans.len() {
                let plan = s.plans[index];
                let (ascent, descent) = (plan.ascent, plan.descent);
                if !s.alignment.groups().is_empty() {
                    line_metrics(
                        &ctx.text.fonts,
                        &s.items,
                        &s.parts_pool,
                        &mut s.alignment,
                        plan,
                        style,
                        style,
                        plan.height,
                        false,
                    );
                    s.alignment.place(ascent, descent);
                }
                build_visuals(
                    &s.items,
                    &s.parts_pool,
                    plan,
                    (
                        line_align(style, plan),
                        style.text_align_last == Some(TextAlign::Justify),
                    ),
                    trims,
                    &mut s.extras,
                    &mut s.visuals,
                );
                s.levels.clear();
                s.levels.extend(s.visuals.iter().map(|entry| entry.level));
                s.line_ranges.clear();
                for visual in &s.visuals {
                    match visual.item {
                        Visual::Text(item, part_idx) => {
                            if let Some(Item::Text(text)) = s.items.get(item) {
                                let part = text.parts(&s.parts_pool)[part_idx];
                                if part.bidi_only {
                                    s.line_ranges.push((0, 0));
                                } else {
                                    let base = part.text_base as usize;
                                    let start = base
                                        .saturating_add(part.run.source_start as usize)
                                        .min(s.collapsed_buf.len());
                                    let end = base
                                        .saturating_add(part.run.source_end as usize)
                                        .min(s.collapsed_buf.len());
                                    s.line_ranges.push((start, end.max(start)));
                                }
                            } else {
                                s.line_ranges.push((0, 0));
                            }
                        }
                        Visual::Atomic(item) => {
                            let start = if let Some(Item::Atomic(atom)) = s.items.get(item) {
                                atom.bidi_offset as usize
                            } else {
                                0
                            };
                            s.line_ranges
                                .push((start, start + ATOMIC_PLACEHOLDER.len_utf8()));
                        }
                        Visual::Edge(_) => s.line_ranges.push((0, 0)),
                    }
                }
                reset_trailing_line_ws_levels(
                    &s.collapsed_buf,
                    style.direction == Direction::Rtl,
                    &s.line_ranges,
                    &mut s.levels,
                );
                visual_reorder_levels_into(&s.levels, &mut s.order);
                reorder_inline_edges_for_bidi(&s.items, &s.parts_pool, &s.visuals, &mut s.order);
                if style.writing_mode == WritingMode::SidewaysLr {
                    s.order.reverse();
                }
                let line_used =
                    ceil_to_layout_unit(s.visuals.iter().map(|entry| entry.width).sum());
                let container_inline = if style.writing_mode.is_vertical() {
                    container.height
                } else {
                    container.width
                };
                let high_start = inline_start_is_high(style.writing_mode, style.direction);
                let origin = edges.0 + plan.band.0 + plan.indent + align(style, plan);
                let block = edges.1 + plan.block;
                let mut cursor = if high_start {
                    container_inline - origin - plan.start_pad - line_used
                } else {
                    origin + plan.start_pad
                };
                let line_block_baseline = block_baseline(style.writing_mode, ascent, descent);
                for &visual_index in &s.order {
                    let entry = s.visuals[visual_index];
                    if let Visual::Atomic(item) = entry.item {
                        if let Some(Item::Atomic(atom)) = s.items.get(item).copied() {
                            let shift = s.alignment.resolve(atom.shift(style.writing_mode));
                            let cursor_x =
                                cursor + atom.cursor_margin(style.writing_mode) + atom.offset_x;
                            let block_y = block
                                + line_block_baseline
                                + block_shift(style.writing_mode, shift)
                                - atom.baseline
                                + atom.offset_y;
                            let rect = physical_inline_rect(
                                cursor_x,
                                block_y,
                                atom.inline,
                                atom.block,
                                container,
                                style.writing_mode,
                                style.direction,
                            );
                            if let Some(&(_, node)) = atomic_nodes.iter().find(|&&(i, _)| i == item)
                            {
                                positions.push(AtomicPos {
                                    node,
                                    x: rect.x,
                                    y: rect.y,
                                });
                            }
                        }
                    }
                    cursor += entry.width;
                }
            }
        }
        self.scratch = Some(s);
        lines
    }

    /// The min-content and max-content widths of the paragraph `find` lays out. `None` means
    /// that the quick path refused it.
    pub(crate) fn widths(
        &mut self,
        request: super::widths::Request<'_, '_>,
    ) -> Option<IntrinsicSizes> {
        let super::widths::Request {
            doc,
            style,
            style_addr,
            text_style,
            nodes,
            space,
            answer,
            is_atomic,
        } = request;
        let (hits, misses) = (
            self.text.shaper.cache_hits(),
            self.text.shaper.cache_misses(),
        );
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
                container: None,
                pieces: &[],
                buffer: "",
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
        result
    }
}
