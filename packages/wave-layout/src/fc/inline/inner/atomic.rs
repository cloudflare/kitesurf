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
        let (rx, ry) = relative_inline_offset(&atom_style, inline, block_basis);
        let (rx, ry) = if mode.is_vertical() { (ry, rx) } else { (rx, ry) };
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
            offset_x: offset_x + rx,
            offset_y: offset_y + ry,
            span_owner: None,
            parent,
            base,
            ruby: None,
            over_end: 0.0,
        });
        atomic_nodes.push((index, node));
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
