// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Atomic inline boxes in a paragraph: their line items and where the lines put them.

use wave_dom::{Document, NodeId};

use super::*;
use super::plain::{AtomicPos, AtomicSpec};

/// The atomic boxes of a paragraph and where the line breaker puts them.
pub(crate) struct AtomicLayout<'a> {
    pub(crate) specs: &'a [AtomicSpec],
    pub(crate) origin: (f32, f32),
    pub(crate) border_inline: f32,
    pub(crate) positions: &'a mut Vec<AtomicPos>,
    pub(crate) block_basis: Option<f32>,
}

/// Lay out an atomic box as a line of `parent_style` in `space` does. Returns its fragment, its
/// margins and its baseline, or nothing for a box that this cannot answer.
pub(crate) fn live_atomic(
    ctx: &mut LayoutCtx<'_>,
    id: BoxId,
    space: &ConstraintSpace,
    parent_style: &BoxStyle,
) -> Option<(FragmentId, PhysicalEdges, f32)> {
    let mode = WritingMode::HorizontalTb;
    let boxes = ctx.boxes;
    let (node, style) = (boxes.get(id)?, boxes.style(id)?);
    if style.writing_mode != mode || matches!(node.kind, BoxKind::Ruby | BoxKind::Replaced) {
        return None;
    }
    let atom = atomic_dimensions(ctx, id, space, mode, false);
    let edges = phys_extent(atom.padding, atom.border, mode, style.direction);
    let width = (atom.inline - edges.inline_start - edges.inline_end).max(0.0);
    let height = (atom.block - edges.block_start - edges.block_end).max(0.0);
    let basis = if space.quirks_mode {
        space.pct_block.or(space.fixed_block)
    } else {
        space.pct_block
    };
    let auto = style.height.fits_content() || style.height.has_percentage() && basis.is_none();
    let mut inner = if style.direction == space.direction {
        space.clone()
    } else {
        reproject_space(space, mode, style.direction)
    };
    inner.fixed_inline = Some(width);
    inner.used_inline = Some(width);
    inner.fixed_block = None;
    inner.used_block = (!auto).then_some(height);
    inner.available = LogicalSize {
        inline: width,
        block: if auto { 0.0 } else { height },
    };
    inner.definite_block = !auto;
    inner.set_replaced_block(None);
    inner.set_annotation_space(0.0);
    let fragment = ctx.layout_child(id, &inner, &mut ExclusionSpace::new());
    let laid = ctx.fragments.get(fragment)?;
    let laid_block = laid.border_rect.height;
    let looks_inside = laid.baseline_in_children();
    let (first, last) = (laid.first_baseline(), laid.last_baseline());
    let is_control = boxes.meta_of(node).is_form_control
        || node
            .node_id
            .and_then(|node| ctx.doc?.element(node))
            .is_some_and(|el| &*el.local_name == "button");
    let margin_edge = if parent_style.uses_central_baseline() {
        (laid_block + atom.margin_after - atom.margin_before) * 0.5
    } else {
        laid_block + atom.margin_after
    };
    let bottom = if is_control && node.kind != BoxKind::Table {
        laid_block - edges.block_end
    } else {
        margin_edge
    };
    let clips = |mode| !matches!(mode, OverflowMode::Visible | OverflowMode::Clip);
    let baseline = if node.kind != BoxKind::InlineBlock {
        first.or(last).unwrap_or(bottom)
    } else if clips(style.overflow_x) || clips(style.overflow_y) {
        margin_edge
    } else if looks_inside {
        inline_block_baseline(ctx, fragment)
            .or(last.filter(|_| is_control))
            .unwrap_or(bottom)
    } else {
        last.or(first).unwrap_or(bottom)
    };
    Some((fragment, atom.margin, baseline.max(0.0)))
}

/// Turn the pending atomic boxes of `s` into line items. Returns item index and node.
pub(super) fn make_atomics(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    doc: &Document,
    style: &BoxStyle,
    inline: f32,
    specs: &[AtomicSpec],
    block_basis: Option<f32>,
) -> Vec<(usize, NodeId)> {
    let mode = WritingMode::HorizontalTb;
    let mut atomic_nodes = Vec::new();
    for index in 0..s.items.len() {
        let Item::Pending(_, owner, base, bidi_offset, (offset_x, offset_y)) = s.items[index]
        else {
            continue;
        };
        let Some(node) = owner else { continue };
        let Some(spec) = specs.iter().find(|a| a.node == node) else {
            continue;
        };
        let Some(style_id) = resolve_dom_style(ctx, s, node) else {
            continue;
        };
        let atom_style = style_by_id(ctx.boxes, &s.dom_styles, style_id);
        let parent_style = doc
            .links(node)
            .and_then(|links| links.parent)
            .and_then(|parent| doc.with_computed_style(parent, extract_box_style));
        let parent_ref = parent_style.as_ref().unwrap_or(style);
        let parent = parent_metrics(&ctx.text.fonts, parent_ref);
        let margin_logical = spec.margins.to_logical(mode, style.direction);
        let line_height = atom_style
            .line_height
            .unwrap_or_else(|| style_metrics(&ctx.text.fonts, atom_style).2);
        let break_after = parent_ref.white_space.allows_wrap();
        let (rx, ry) = relative_inline_offset(atom_style, inline, block_basis);
        let padding_edges = padding(atom_style, Some(inline));
        let border_edges = phys(atom_style.border);
        let valign = atom_style.vertical_align;
        let at = s.push_atomic(Atomic {
            saved: 0.0,
            fragment: None,
            size: spec.size,
            padding: padding_edges,
            border: border_edges,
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
            valign,
            line_height,
            offset_x: offset_x + rx,
            offset_y: offset_y + ry,
            span_owner: None,
            parent,
            base,
            ruby: None,
            over_end: 0.0,
            grows: false,
        });
        s.items[index] = Item::Atomic(at);
        s.refresh_item(index);
        atomic_nodes.push((index, node));
    }
    if s.atomics_pool.iter().any(|atom| atom.level != 0) {
        s.has_bidi = true;
    }
    atomic_nodes
}

/// Find where the line breaker put each atomic box of the paragraph.
pub(super) fn place_atomics(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    style: &BoxStyle,
    layout: AtomicLayout<'_>,
    atomic_nodes: &[(usize, NodeId)],
) {
    layout.positions.clear();
    let container = PhysicalSize {
        width: layout.border_inline,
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
                &s.atomics_pool,
                &s.edges_pool,
                &mut s.alignment,
                plan,
                style,
                style,
                plan.height,
                false,
            );
            s.alignment.place(ascent, descent);
        }
        let share = justify::share_of_gaps(s, style, plan);
        build_visuals(
            &s.items,
            &s.parts_pool,
            &s.atomics_pool,
            &s.edges_pool,
            plan,
            (&s.gaps, share),
            trims,
            &mut s.visuals,
        );
        let simple = !plan.base_rtl
            && !s.has_bidi
            && !s.has_inline_edges
            && style.writing_mode != WritingMode::SidewaysLr;
        if simple {
            s.order.clear();
        } else {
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
                        let start = if let Some(Item::Atomic(index)) = s.items.get(item) {
                            s.atomics_pool
                                .get(*index as usize)
                                .map_or(0, |atom| atom.bidi_offset as usize)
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
            if s.edge_ranges.len() != s.items.len() {
                compute_edge_ranges(&s.items, &s.edges_pool, &mut s.edge_ranges);
            }
            reorder_inline_edges_for_bidi(
                &s.items,
                &s.parts_pool,
                &s.edges_pool,
                &s.visuals,
                &mut s.order,
                (plan.start, plan.end),
                &s.edge_ranges,
            );
            if style.writing_mode == WritingMode::SidewaysLr {
                s.order.reverse();
            }
        }
        let line_used = ceil_to_layout_unit(s.visuals.iter().map(|entry| entry.width).sum());
        let container_inline = if style.writing_mode.is_vertical() {
            container.height
        } else {
            container.width
        };
        let high_start = inline_start_is_high(style.writing_mode, style.direction);
        let line_origin = layout.origin.0 + plan.band.0 + plan.indent + align(style, plan);
        let block = layout.origin.1 + plan.block;
        let mut cursor = if high_start {
            container_inline - line_origin - plan.start_pad - line_used
        } else {
            line_origin + plan.start_pad
        };
        let line_block_baseline = block_baseline(style.writing_mode, ascent, descent);
        let order_len = if simple {
            s.visuals.len()
        } else {
            s.order.len()
        };
        for order_index in 0..order_len {
            let visual_index = if simple {
                order_index
            } else {
                match s.order.get(order_index) {
                    Some(&visual_index) => visual_index,
                    None => continue,
                }
            };
            let entry = s.visuals[visual_index];
            if let Visual::Atomic(item) = entry.item {
                let atom = match s.items.get(item) {
                    Some(Item::Atomic(index)) => s.atomics_pool.get(*index as usize).copied(),
                    _ => None,
                };
                if let Some(atom) = atom {
                    let shift = s.alignment.resolve(atom.shift(style.writing_mode));
                    let cursor_x = cursor + atom.cursor_margin(style.writing_mode) + atom.offset_x;
                    let block_y =
                        block + line_block_baseline + block_shift(style.writing_mode, shift)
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
                    if let Some(&(_, node)) = atomic_nodes.iter().find(|&&(i, _)| i == item) {
                        layout.positions.push(AtomicPos {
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
