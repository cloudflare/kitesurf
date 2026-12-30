// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline line rendering and ellipsis emission.

use crate::fc::LayoutCtx;
use crate::fragment::{LineBox, LineItem};
use crate::geometry::{ceil_to_layout_unit, Direction, PhysicalSize, WritingMode};
use crate::style_extract::{BoxStyle, DisplayMode};
use super::{
    ATOMIC_PLACEHOLDER, Edges, FIT_SLACK, ITEM_DIRECT, ITEM_EDGE, ITEM_VISIBLE, Item,
    LineRenderInput, Plan, short_paths, Visual, VisualItem,
};
#[cfg(test)]
use super::BIDI_SKIP_HITS;
use super::alignment::align;
use super::bidi::{compute_edge_ranges, reorder_inline_edges_for_bidi};
use super::ellipsis::{Cut, Room, Shown};
use super::emit::{
    apply_line_span_decorations, build_visuals, collect_line_oofs, emit_atomic_visual,
    emit_newline, emit_text_visual, inside_edge_border, record_item_extent,
    record_relative_fragments, record_relative_line_extent, visual_item_extent,
};
use super::fonts::resolve_style_font;
use super::geometry::{
    block_baseline, block_shift, central_split, inline_start_is_high, logical_rect,
    physical_inline_rect,
};
use super::justify;
use super::line_metrics::{line_base, line_metrics};
use super::ruby::align_annotations;
use super::scratch::InlineScratch;
use super::shape::{part_metrics, shape_features_for, shape_options};
use wave_text::bidi_segment::{reset_trailing_line_ws_levels, visual_reorder_levels_into};
use wave_text::fonts::FontId;
use wave_text::shape::ShapeRunParams;

pub(super) fn plan_baseline(style: &BoxStyle, edges: Edges, plan: Plan) -> f32 {
    let (over, under) = (plan.ascent, plan.descent);
    let block_baseline = block_baseline(style.writing_mode, over, under);
    edges.logical.block_start + plan.block + block_baseline
}

#[cfg(test)]
thread_local! { pub(super) static RENDER_LINE_CALLS: std::cell::Cell<u32> = std::cell::Cell::new(0); }
#[cfg(test)]
pub(crate) fn render_line_calls() -> u32 {
    RENDER_LINE_CALLS.with(std::cell::Cell::get)
}
#[cfg(test)]
pub(crate) fn reset_render_line_calls() {
    RENDER_LINE_CALLS.with(|count| count.set(0));
}

pub(super) fn render_line(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    input: LineRenderInput<'_>,
    scroll: &mut PhysicalSize,
) -> Option<LineBox> {
    #[cfg(test)]
    RENDER_LINE_CALLS.with(|count| count.set(count.get() + 1));
    let LineRenderInput {
        plan,
        style,
        edges,
        container,
        height,
        quirks,
        offset,
        ..
    } = input;
    let origin =
        edges.logical.inline_start + plan.band.0 + plan.indent + align(style, plan) + offset.0;
    let line_direction = if plan.base_rtl {
        Direction::Rtl
    } else {
        Direction::Ltr
    };
    let block = edges.logical.block_start + plan.block + offset.1;
    let (ascent, descent) = (plan.ascent, plan.descent);
    let line_height = (ascent + descent).max(height);
    if !plan.hidden {
        extend_scroll_for_plan(scroll, plan, style, edges, container, line_height);
    }
    if !s.alignment.groups().is_empty() {
        let line_quirks = quirks && style.display != DisplayMode::ListItem;
        let base = line_base(&ctx.text.fonts, style, line_quirks);
        line_metrics(
            &s.items,
            &s.parts_pool,
            &s.atomics_pool,
            &s.edges_pool,
            &mut s.alignment,
            plan,
            style,
            base,
            height,
            line_quirks,
        );
        s.alignment.place(ascent, descent);
    }
    if ctx.boxes.has_ruby() {
        align_annotations(
            ctx,
            &s.items[plan.start..plan.end],
            &s.atomics_pool,
            style.writing_mode,
            plan.own_extents,
        );
    }
    // Out-of-flow items carry only ITEM_DIRECT in the cached flags; a plain text item has none.
    let has_oof = s
        .item_flags
        .get(plan.start..plan.end)
        .map_or(true, |flags| {
            flags
                .iter()
                .any(|flag| flag & (ITEM_DIRECT | ITEM_VISIBLE | ITEM_EDGE) == ITEM_DIRECT)
        });
    let (item_start, item_len) = emit_line_items(
        ctx,
        s,
        input,
        origin,
        block,
        has_oof,
        ascent,
        descent,
        line_height,
        scroll,
    );
    if !plan.visible {
        return None;
    }
    let rect = logical_rect(
        edges.logical.inline_start + plan.band.0,
        block,
        plan.band.1 - plan.band.0,
        line_height,
        container,
        style.writing_mode,
        line_direction,
    );
    let baseline = if style.writing_mode.is_vertical() && !style.writing_mode.over_is_right() {
        descent
    } else {
        ascent
    };
    Some(LineBox {
        rect,
        baseline,
        ascent,
        descent,
        item_start,
        item_len,
        truncated_by_line_clamp: plan.truncated,
        central_baseline: style.uses_central_baseline(),
    })
}

pub(super) fn extend_scroll_for_plan(
    scroll: &mut PhysicalSize,
    plan: Plan,
    style: &BoxStyle,
    edges: Edges,
    container: PhysicalSize,
    line_height: f32,
) {
    let origin = edges.logical.inline_start + plan.band.0 + plan.indent + align(style, plan);
    let block = edges.logical.block_start + plan.block;
    let used = (plan.used - plan.trailing).max(0.0);
    let line_direction = if plan.base_rtl {
        Direction::Rtl
    } else {
        Direction::Ltr
    };
    let rect = logical_rect(
        origin,
        block,
        used,
        line_height,
        container,
        style.writing_mode,
        line_direction,
    );
    scroll.width = scroll.width.max(rect.x + rect.width);
    scroll.height = scroll.height.max(rect.y + rect.height);
}

#[derive(Clone, Copy)]
struct EllipsisShape {
    glyph_start: u32,
    glyph_len: u32,
    advance: f32,
    font_id: u32,
    ascent: f32,
    descent: f32,
    is_vertical: bool,
}
#[cold]
#[inline(never)]
fn shape_ellipsis(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    style: &BoxStyle,
) -> Option<EllipsisShape> {
    let fonts = &ctx.text.fonts;
    let resolved = resolve_style_font(fonts, style, Some('\u{2026}'));
    let font = resolved.map(|value| value.id);
    let weight = resolved.map_or(style.font_weight, |value| value.weight);
    let (ascent, descent, _) = part_metrics(fonts, font, style);
    let font_blob = font
        .and_then(|id| fonts.font_blob(id))
        .map(|(blob, _)| blob);
    let (font_id, bytes, face) = if fonts.is_empty() {
        (0, &[][..], 0)
    } else {
        let fid = font.map_or(0, FontId::index);
        let (bytes, face) = font.and_then(|id| fonts.font_data(id)).unwrap_or((&[], 0));
        (fid, bytes, face)
    };
    let is_vertical = style.writing_mode.is_vertical();
    let params = ShapeRunParams {
        font_id,
        font_generation: fonts.generation(),
        font_bytes: bytes,
        font_blob,
        face_index: face,
        font_size_px: style.font_size,
        text: "\u{2026}",
        source_offset: 0,
        is_rtl: false,
        is_vertical,
        letter_spacing: style.letter_spacing(),
        word_spacing: style.word_spacing(),
        options: shape_options(style, weight),
    };
    let glyph_start = u32::try_from(s.shaped.glyphs.len()).unwrap_or(u32::MAX);
    let run_index = s.shaped.runs.len();
    let features = shape_features_for(style);
    ctx.text
        .shaper
        .shape_run_with_features(params, &features, &mut s.shaped);
    let advance = s.shaped.runs[run_index..]
        .iter()
        .map(|run| run.advance)
        .sum::<f32>();
    let glyph_len = u32::try_from(s.shaped.glyphs.len())
        .unwrap_or(0)
        .saturating_sub(glyph_start);
    Some(EllipsisShape {
        glyph_start,
        glyph_len,
        advance,
        font_id,
        ascent,
        descent,
        is_vertical,
    })
}
#[allow(clippy::too_many_arguments)]
fn emit_ellipsis_visual(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    shape: &EllipsisShape,
    cursor: f32,
    block: f32,
    container: PhysicalSize,
    style: &BoxStyle,
    line_ascent: f32,
    line_descent: f32,
    line_height: f32,
) {
    let start = shape.glyph_start as usize;
    let end = start.saturating_add(shape.glyph_len as usize);
    let src = s.shaped.glyphs.get(start..end).unwrap_or(&[]);
    let (glyph_start, glyph_len) = ctx.fragments.push_shaped_glyphs(src, shape.is_vertical);
    let line_block_baseline = block_baseline(style.writing_mode, line_ascent, line_descent);
    let (over, under) = if style.uses_central_baseline() {
        central_split(shape.ascent, shape.descent)
    } else {
        (shape.ascent, shape.descent)
    };
    let block_edge = block_baseline(style.writing_mode, over, under);
    let item_block = block + line_block_baseline - block_edge;
    let rect = physical_inline_rect(
        cursor,
        item_block,
        shape.advance,
        line_height,
        container,
        style.writing_mode,
        style.direction,
    );
    s.line_items.push(LineItem::TextRun {
        node_id: None,
        generated_by: None,
        font_id: shape.font_id,
        font_size_px: style.font_size,
        glyph_start,
        glyph_len,
        source_start: 0,
        source_end: 0,
        x: rect.x,
        y: rect.y,
        width: shape.advance,
        is_rtl: false,
        is_vertical: shape.is_vertical,
    });
}
#[allow(clippy::too_many_arguments)]
fn emit_line_items(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    input: LineRenderInput<'_>,
    origin: f32,
    block: f32,
    has_oof: bool,
    line_ascent: f32,
    line_descent: f32,
    line_height: f32,
    scroll: &mut PhysicalSize,
) -> (u32, u32) {
    let LineRenderInput {
        plan,
        style,
        edges,
        container,
        retain_lines,
        ..
    } = input;
    let line_block_baseline = block_baseline(style.writing_mode, line_ascent, line_descent);
    s.line_items.clear();
    let trims = style.white_space.collapses_spaces();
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
    let available = (plan.band.1 - plan.band.0 - plan.indent).max(0.0);
    let ellipsis_needed = (plan.truncated
        || (style.text_overflow_ellipsis() && plan.used - plan.trailing > available + FIT_SLACK))
        && !s.visuals.is_empty();
    let ellipsis = if ellipsis_needed {
        shape_ellipsis(ctx, s, style)
    } else {
        None
    };
    let simple = !plan.base_rtl
        && !s.has_bidi
        && style.writing_mode != WritingMode::SidewaysLr
        && (!s.has_inline_edges || short_paths());
    #[cfg(test)]
    if simple && s.has_inline_edges {
        BIDI_SKIP_HITS.with(|count| count.set(count.get() + 1));
    }
    if simple {
        s.order.clear();
    } else {
        s.levels.clear();
        s.levels.extend(s.visuals.iter().map(|e| e.level));
        s.line_ranges.clear();
        for visual in &s.visuals {
            match visual.item {
                Visual::Text(item, part_idx) => {
                    let Some(Item::Text(text)) = s.items.get(item) else {
                        s.line_ranges.push((0, 0));
                        continue;
                    };
                    let Some(part) = text.parts(&s.parts_pool).get(part_idx) else {
                        s.line_ranges.push((0, 0));
                        continue;
                    };
                    if part.bidi_only {
                        s.line_ranges.push((0, 0));
                        continue;
                    }
                    let base = part.text_base as usize;
                    let start = base
                        .saturating_add(part.run.source_start as usize)
                        .min(s.collapsed_buf.len());
                    let end = base
                        .saturating_add(part.run.source_end as usize)
                        .min(s.collapsed_buf.len());
                    s.line_ranges.push((start, end.max(start)));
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
    // Spans and their extents matter only on lines with an edge or an open span, so a plain
    // text line skips both buffers.
    let has_spans = !s.active_spans.is_empty()
        || (!s.edges_pool.is_empty()
            && s.item_flags
                .get(plan.start..plan.end)
                .map_or(true, |flags| flags.iter().any(|flag| flag & ITEM_EDGE != 0)));
    let needs_extents = has_spans || !s.relative_owners.is_empty();
    if has_spans {
        for span in s.active_spans.iter_mut() {
            span.min_x = f32::INFINITY;
            span.max_x = f32::NEG_INFINITY;
        }
        s.item_extents.clear();
        s.item_extents.resize(
            plan.end.saturating_sub(plan.start),
            (f32::INFINITY, f32::NEG_INFINITY),
        );
    }
    let line_used = ceil_to_layout_unit(s.visuals.iter().map(|entry| entry.width).sum());
    let container_inline = if style.writing_mode.is_vertical() {
        container.height
    } else {
        container.width
    };
    let high_start = inline_start_is_high(style.writing_mode, style.direction);
    let start_pad = plan.start_pad;
    let mut cursor = if high_start {
        container_inline - origin - start_pad - line_used
    } else {
        origin + start_pad
    };
    if simple && ellipsis.is_some() {
        s.order.clear();
        s.order.extend(0..s.visuals.len());
    }
    let cut = ellipsis.as_ref().map(|shape| {
        let room = (available - shape.advance).max(0.0);
        let edge = if high_start {
            container_inline - origin - room
        } else {
            origin + room
        };
        Cut::new(
            s,
            Room {
                line_start: cursor,
                edge,
                is_right_to_left: high_start,
            },
            shape.advance,
        )
    });
    let left_edge = cursor;
    let mut previous_extra = 0.0f32;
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
        let Some(&entry) = s.visuals.get(visual_index) else {
            continue;
        };
        let shown = cut.as_ref().map_or(Shown::All, |cut| {
            cut.shown.get(visual_index).copied().unwrap_or(Shown::All)
        });
        match entry.item {
            Visual::Text(item, part_idx) if retain_lines => {
                let (x, entry, glyphs) = match shown {
                    Shown::Glyphs(part) => (
                        cursor + part.offset,
                        VisualItem {
                            width: part.width,
                            extra: 0.0,
                            trim_trailing: false,
                            ..entry
                        },
                        Some(part),
                    ),
                    _ => (cursor, entry, None),
                };
                if shown != Shown::Nothing {
                    emit_text_visual(
                        ctx,
                        s,
                        item,
                        part_idx,
                        entry,
                        x,
                        block,
                        container,
                        style,
                        entry.extra == 0.0 && previous_extra == 0.0,
                        line_ascent,
                        line_descent,
                        line_height,
                        glyphs,
                    );
                }
            }
            Visual::Atomic(item) => {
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
                    emit_atomic_visual(
                        ctx,
                        s,
                        item,
                        cursor_x,
                        block_y,
                        container,
                        style,
                        retain_lines,
                        scroll,
                    );
                    if let Some(fragment) = atom.fragment.and_then(|id| ctx.fragments.get_mut(id)) {
                        fragment.set_cut_off(shown == Shown::Nothing);
                    }
                }
            }
            _ => {}
        }
        if needs_extents {
            if let Some((owner, offset, x0, x1)) =
                visual_item_extent(s, entry, cursor, style.writing_mode)
            {
                // Relative offsets move a box without making the boxes around it any wider.
                if has_spans {
                    record_item_extent(s, plan, entry, x0 - offset, x1 - offset);
                }
                if let Some(owner) = owner {
                    let (x0, x1) = inside_edge_border(s, entry, x0, x1);
                    record_relative_line_extent(s, owner, x0, x1);
                }
            }
        }
        previous_extra = entry.extra;
        cursor += entry.width;
    }
    if retain_lines {
        let direction = if plan.base_rtl {
            Direction::Rtl
        } else {
            Direction::Ltr
        };
        let end = if inline_start_is_high(style.writing_mode, direction) {
            left_edge
        } else {
            cursor
        };
        emit_newline(
            s,
            plan,
            end,
            block,
            container,
            style,
            line_ascent,
            line_descent,
            line_height,
        );
    }
    let tail_ellipsis = ellipsis
        .as_ref()
        .map(|shape| (shape.advance, cut.as_ref().map_or(f32::NAN, |cut| cut.at)));
    if let Some((shape, cut)) = ellipsis.as_ref().zip(cut) {
        emit_ellipsis_visual(
            ctx,
            s,
            shape,
            cut.at,
            block,
            container,
            style,
            line_ascent,
            line_descent,
            line_height,
        );
    }
    if !s.relative_line_owners.is_empty() {
        record_relative_fragments(
            s,
            ctx.boxes,
            &ctx.text.fonts,
            block,
            line_ascent,
            line_descent,
            container,
            style,
        );
    }
    if has_spans {
        apply_line_span_decorations(
            s,
            plan,
            block,
            line_ascent,
            line_descent,
            container,
            style,
            tail_ellipsis,
        );
    }
    if has_oof {
        collect_line_oofs(
            s,
            ctx.boxes,
            plan,
            origin,
            block,
            line_height,
            edges,
            container,
            style.writing_mode,
            style.direction,
            (trims, share),
        );
    }
    if retain_lines {
        ctx.fragments.push_line_items(&s.line_items)
    } else {
        (0, 0)
    }
}
