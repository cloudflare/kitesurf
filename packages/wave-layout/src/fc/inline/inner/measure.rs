// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Intrinsic inline sizing and item measurement.

use crate::box_tree::{BoxKind, BoxTree};
use crate::BoxId;
use crate::context::ConstraintSpace;
use crate::fc::block::reproject_space;
use crate::fc::LayoutCtx;
use crate::geometry::{ceil_to_layout_unit, Direction, IntrinsicSizes, WritingMode};
use crate::style_extract::{
    BoxSizing, BoxStyle, DisplayMode, extract_box_style, LengthPct, LengthPctAuto, PositionKind,
};
use smallvec::SmallVec;
use style::values::computed::UnicodeBidi;
use super::{Atomic, Edge, ITEM_BIDI, ITEM_EDGE, item_width_soa, Item, Part};
use super::bidi::computed_unicode_bidi;
use super::collect::collect;
use super::first_line_layout::first_line_indent;
use super::geometry::{edges, extents, margins, padding, phys_extent, phys, recompute_logical};
use super::prepared::{ContentKey, prepare};
use super::root_sizing::bound_inline_height;
use super::ruby::{ruby_column_space, ruby_overhang, see_tabs};
use super::scratch::{InlineScratch, new_inline_scratch};
use super::shape::{atomic_dimensions, shape_items};
use super::super::first_line::FirstLineRun;
use wave_text::shape::ShapedGlyph;

/// Measure an inline formatting context's min-content and max-content sizes.
#[cfg_attr(hotpath_wasm, hotpath::measure)]
pub fn measure_inline(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    space: &ConstraintSpace,
) -> IntrinsicSizes {
    measure_beside_floats(ctx, box_id, space, 0.0).0
}

fn style_reads_room(style: &BoxStyle) -> bool {
    let room = |value: LengthPctAuto| {
        value.has_percentage()
            || matches!(
                value,
                LengthPctAuto::Stretch | LengthPctAuto::CalcSize { .. }
            )
    };
    style.writing_mode.is_vertical()
        || matches!(
            style.display,
            DisplayMode::RubyBase
                | DisplayMode::RubyBaseContainer
                | DisplayMode::RubyText
                | DisplayMode::RubyTextContainer
        )
        || !matches!(style.text_indent(), LengthPct::Px(_))
        || style
            .padding()
            .iter()
            .any(|value| !matches!(value, LengthPct::Px(_)))
        || style.margin.iter().any(|value| value.has_percentage())
        || room(style.width)
        || room(style.min_width())
        || room(style.max_width())
        || room(style.height)
        || room(style.min_height())
        || room(style.max_height())
}

fn atomic_reads_room(ctx: &LayoutCtx<'_>, id: BoxId, space: &ConstraintSpace) -> bool {
    let boxes = ctx.boxes;
    let Some(node) = boxes.get(id) else {
        return true;
    };
    let style = boxes.style_by_id(node.style_id);
    matches!(node.kind, BoxKind::Ruby)
        || style_reads_room(style)
        || style.position == PositionKind::Relative
        || (space.quirks_mode && crate::fc::given_height::follows_container(style))
}

/// Whether any box below `id` that the item loop does not visit can read the room.
fn subtree_reads_room(boxes: &BoxTree, id: BoxId) -> bool {
    let mut stack: SmallVec<[BoxId; 16]> = boxes.children(id).collect();
    while let Some(child) = stack.pop() {
        let Some(node) = boxes.get(child) else {
            continue;
        };
        let style = boxes.style_by_id(node.style_id);
        let inline_level = matches!(node.kind, BoxKind::Inline | BoxKind::Text);
        let reads = if inline_level {
            style.writing_mode.is_vertical()
                || matches!(
                    style.display,
                    DisplayMode::RubyBase
                        | DisplayMode::RubyBaseContainer
                        | DisplayMode::RubyText
                        | DisplayMode::RubyTextContainer
                )
                || style.position == PositionKind::Relative
                || style
                    .padding()
                    .iter()
                    .any(|value| !matches!(value, LengthPct::Px(_)))
                || style.margin.iter().any(|value| value.has_percentage())
        } else {
            matches!(node.kind, BoxKind::Ruby) || style_reads_room(style)
        };
        if reads {
            return true;
        }
        stack.extend(boxes.children(child));
    }
    false
}

/// Measure inline content on the lines of floats that are `float_run` wide. Also returns how wide
/// the floats are that boxes after it share a line with.
pub fn measure_beside_floats(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    space: &ConstraintSpace,
    float_run: f32,
) -> (IntrinsicSizes, f32) {
    let boxes = ctx.boxes;
    let Some(style) = boxes.style(box_id) else {
        return (IntrinsicSizes::default(), 0.0);
    };
    let mut reads_room = style_reads_room(style)
        || ctx.first_line_sources.contains_key(&box_id)
        || (space.quirks_mode && crate::fc::given_height::follows_container(style))
        || subtree_reads_room(boxes, box_id);
    let root_node = boxes.get(box_id).and_then(|b| b.node_id);
    let root_plaintext = matches!(
        computed_unicode_bidi(ctx.doc, root_node),
        UnicodeBidi::Plaintext
    );
    let (mode, direction) = (style.writing_mode, style.direction);
    let indent = first_line_indent(boxes, box_id, style, space.pct_inline);
    let allow_wrap = style.white_space.allows_wrap();
    let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
    // Percentages inside refer to the size that is being measured here.
    let inner_basis = 0.0;
    let mut root_edges = edges(style, basis, mode, direction);
    if let (Some(border), Some(BoxKind::TableCell)) =
        (space.border_override, boxes.get(box_id).map(|n| n.kind))
    {
        root_edges.border = phys(border);
        recompute_logical(&mut root_edges, mode, direction);
    }
    let (pb_inline, pb_block) = extents(root_edges.logical);
    let sizing = style.box_sizing;
    let (inline_value, min_inline_value, max_inline_value) = if mode.is_vertical() {
        (style.height, style.min_height(), style.max_height())
    } else {
        (style.width, style.min_width(), style.max_width())
    };
    let mut s = ctx.inline_scratch.take().unwrap_or_else(new_inline_scratch);
    s.clear_for_pass();
    s.central_baseline = style.uses_central_baseline();
    let first_line = ctx.first_line_sources.get(&box_id).cloned();
    if first_line.is_none() {
        let key = ContentKey {
            mode: space.writing_mode,
            quirks: space.quirks_mode,
            plaintext: root_plaintext,
            base_rtl: direction == Direction::Rtl,
            central_baseline: s.central_baseline,
            ruby_keeps_space: space.ruby_keeps_space,
            ruby_ends_line: space.ruby_ends_line,
            basis: inner_basis,
            relative_block: None,
            available: None,
        };
        prepare(ctx, box_id, space, key, &mut s, false);
    }
    let mut atomic_space = space.clone();
    atomic_space.ignore_preferred_inline = false;
    let mut root_style_id = None;
    if let Some(node) = boxes.get(box_id) {
        root_style_id = Some(node.style_id);
        atomic_space.pct_block =
            crate::fc::block::intrinsic_block_basis(node.kind, style, space, pb_block, mode);
        atomic_space.definite_block = false;
    }
    let (mut result, float_run) = match (first_line, root_style_id) {
        (Some(source), Some(root_style_id)) => {
            // As in Chrome, all of the text has the first-line style here, also after a break.
            let pseudo_style = s.push_dom_style(ctx.boxes, extract_box_style(&source.style));
            s.first_line = Some(FirstLineRun::new(
                source.origin,
                source.target,
                source.style.clone(),
                pseudo_style,
                source.pseudo_box,
                root_style_id,
            ));
            collect(ctx, box_id, &atomic_space, None, &mut s);
            shape_items(
                ctx,
                &mut s,
                false,
                Some(f32::INFINITY),
                root_plaintext,
                direction == Direction::Rtl,
            );
            measure_items_pass(
                ctx,
                &mut s,
                style,
                space,
                &atomic_space,
                mode,
                indent,
                allow_wrap,
                float_run,
                &mut reads_room,
            )
        }
        _ => measure_items_pass(
            ctx,
            &mut s,
            style,
            space,
            &atomic_space,
            mode,
            indent,
            allow_wrap,
            float_run,
            &mut reads_room,
        ),
    };
    result.min_content = ceil_to_layout_unit(result.min_content);
    result.max_content = ceil_to_layout_unit(result.max_content);
    if style.has_inline_size_containment() {
        let intrinsic = style.contain_intrinsic_inline(mode);
        result.min_content = intrinsic;
        result.max_content = intrinsic;
    }
    // A percentage of the size that is being measured counts as `auto`.
    let bound = |value: LengthPctAuto| {
        if value.has_percentage() {
            None
        } else {
            bound_inline_height(value, space.pct_inline, pb_inline, sizing)
        }
    };
    let auto_limit = |value: LengthPctAuto, auto_content: f32| {
        if value.is_auto_basis_calc() {
            Some(value.calc_size_auto(auto_content, pb_inline, sizing, space.pct_inline))
        } else {
            bound(value)
        }
    };
    let min_w = auto_limit(min_inline_value, 0.0).unwrap_or(0.0).max(0.0);
    let max_w = auto_limit(max_inline_value, f32::INFINITY)
        .unwrap_or(f32::INFINITY)
        .max(min_w);
    let to_content = |value: f32| match sizing {
        BoxSizing::BorderBox => (value.max(0.0) - pb_inline).max(0.0),
        BoxSizing::ContentBox => value.max(0.0),
    };
    let calc_bounds = (!space.ignore_preferred_inline
        && matches!(inline_value, LengthPctAuto::CalcSize { .. }))
    .then(|| {
        let max_content = result.max_content.max(result.min_content);
        if inline_value.is_auto_basis_calc() {
            return Some((
                inline_value.calc_size_auto(
                    result.min_content,
                    pb_inline,
                    sizing,
                    space.pct_inline,
                ),
                inline_value.calc_size_auto(max_content, pb_inline, sizing, space.pct_inline),
            ));
        }
        let lo = inline_value.calc_size_basis(
            result.min_content,
            result.min_content,
            result.min_content,
            space.pct_inline,
        )?;
        let hi = inline_value.calc_size_basis(
            result.min_content,
            max_content,
            max_content,
            space.pct_inline,
        )?;
        Some((to_content(lo), to_content(hi)))
    })
    .flatten();
    let preferred = (!space.ignore_preferred_inline)
        .then(|| bound(inline_value))
        .flatten();
    let (mut min, mut max) = match calc_bounds {
        Some((lo, hi)) => (lo, hi),
        None => match preferred {
            Some(width) => (width, width),
            None => (
                result.min_content,
                result.max_content.max(result.min_content),
            ),
        },
    };
    min = min.max(min_w).min(max_w).max(0.0);
    max = max.max(min).max(min_w).min(max_w).max(min);
    result.min_content = min;
    result.max_content = max;
    if reads_room {
        ctx.reads_room = true;
    }
    s.trim_large();
    ctx.inline_scratch = Some(s);
    (result, float_run)
}
/// Convert the pending items of one measuring pass into atomics and measure its content.
#[inline(never)]
fn measure_items_pass(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    style: &BoxStyle,
    space: &ConstraintSpace,
    atomic_space: &ConstraintSpace,
    mode: WritingMode,
    indent: f32,
    allow_wrap: bool,
    float_run: f32,
    reads_room: &mut bool,
) -> (IntrinsicSizes, f32) {
    *reads_room |= s.size_use.basis || s.size_use.split;
    *reads_room |= s.dom_styles.iter().any(style_reads_room);
    let (mut advance, mut seen) = (0.0f32, 0usize);
    for idx in 0..s.items.len() {
        let (id, owner, base, bidi_offset) = match s.items[idx] {
            Item::Pending(id, owner, base, bidi_offset, ..) => {
                *reads_room |= atomic_reads_room(ctx, id, space);
                (id, owner, base, bidi_offset)
            }
            Item::PendingFloat(id, ..) => {
                *reads_room |= atomic_reads_room(ctx, id, space);
                let sizes = if matches!(
                    style.display,
                    DisplayMode::RubyBase
                        | DisplayMode::RubyBaseContainer
                        | DisplayMode::RubyText
                        | DisplayMode::RubyTextContainer
                ) {
                    IntrinsicSizes::default()
                } else {
                    float_contribution(ctx, id, atomic_space, mode)
                };
                s.float_sizes.push(sizes);
                s.items[idx] =
                    Item::Float(u32::try_from(s.float_sizes.len() - 1).unwrap_or(u32::MAX));
                s.refresh_item(idx);
                continue;
            }
            _ => continue,
        };
        advance = see_tabs(s, seen..idx, advance);
        seen = idx;
        let ruby = ruby_column_space(ctx, s, id, bidi_offset, advance, atomic_space);
        let measure_space = ruby.as_deref().unwrap_or(atomic_space);
        let mut atom = Atomic {
            span_owner: owner,
            base,
            ..atomic_dimensions(ctx, id, measure_space, mode, true)
        };
        if ruby.is_some() {
            let (start, end) = ruby_overhang(ctx, s, idx, id, measure_space, advance + atom.inline);
            atom.over_end = end;
            atom.inline = (atom.inline - start - end).max(0.0);
        }
        let at = s.push_atomic(atom);
        s.items[idx] = Item::Atomic(at);
        s.refresh_item(idx);
    }
    measure_items(
        &s.items,
        &s.parts_pool,
        &s.atomics_pool,
        &s.edges_pool,
        &s.item_advances,
        &s.item_flags,
        &s.clone_start,
        &s.clone_end,
        &s.float_sizes,
        &s.breakable,
        indent,
        allow_wrap,
        float_run,
    )
}
/// Widths of the glyph clusters of a word: the pieces it can break into.
#[derive(Clone, Copy, Default)]
pub(super) struct Clusters {
    first: f32,
    last: f32,
    widest: f32,
}
impl Clusters {
    pub(super) fn of(parts: &[Part], glyphs: &[ShapedGlyph]) -> Self {
        let mut found: Option<Self> = None;
        for part in parts {
            let start = part.run.glyph_start as usize;
            let run = glyphs
                .get(start..start + part.run.glyph_len as usize)
                .unwrap_or(&[]);
            for cluster in run.chunk_by(|a, b| a.cluster == b.cluster) {
                let width = cluster
                    .iter()
                    .map(|glyph| {
                        if part.run.is_vertical {
                            glyph.y_advance
                        } else {
                            glyph.x_advance
                        }
                    })
                    .sum::<f32>();
                let clusters = found.get_or_insert(Self {
                    first: width,
                    last: width,
                    widest: width,
                });
                clusters.last = width;
                clusters.widest = clusters.widest.max(width);
            }
        }
        found.unwrap_or_default()
    }
}
#[allow(clippy::too_many_arguments)]
fn measure_items(
    items: &[Item],
    pool: &[Part],
    atomics: &[Atomic],
    edges: &[Edge],
    advances: &[f32],
    flags: &[u8],
    clone_start: &[f32],
    clone_end: &[f32],
    floats: &[IntrinsicSizes],
    breakable: &[(u32, Clusters)],
    indent: f32,
    wrap: bool,
    mut float_run: f32,
) -> (IntrinsicSizes, f32) {
    let mut breakable = breakable.iter().peekable();
    let (mut min, mut max, mut segment, mut line, mut trailing, mut kept) =
        (0.0f32, 0.0f32, 0.0f32, indent, 0.0f32, 0.0f32);
    let mut first = true;
    for (index, item) in items.iter().enumerate() {
        if let Item::Float(index) = item {
            let Some(sizes) = floats.get(*index as usize) else {
                continue;
            };
            min = min.max(sizes.min_content);
            float_run += sizes.max_content;
            continue;
        }
        let width = item_width_soa(item, line, pool, atomics, edges, index, advances, flags);
        line += width;
        if let Some((_, clusters)) = breakable.next_if(|(at, _)| *at as usize == index) {
            min = min
                .max(segment + clusters.first + (if first { indent } else { 0.0 }))
                .max(clusters.widest);
            segment = clusters.last;
            first = false;
        } else {
            segment += width
                - if let Item::Atomic(index) = item {
                    atomics.get(*index as usize).map_or(0.0, |atom| atom.saved)
                } else {
                    0.0
                };
        }
        let flag = flags.get(index).copied().unwrap_or(0);
        if flag & ITEM_EDGE == 0 && flag & ITEM_BIDI == 0 {
            if !matches!(item, Item::Oof(..) | Item::OofBlock(..)) && !item.keeps_trailing(width) {
                trailing = item.trailing();
                // Kept spaces of one element go on in the next one.
                let before = if width > 0.0 && item.kept_space() >= width {
                    kept
                } else {
                    0.0
                };
                kept = before + item.kept_space();
                trailing = if kept > 0.0 { 0.0 } else { trailing };
            }
        }
        if (item.break_after(wrap, atomics, edges) && !meets_ruby_edge(items, edges, pool, index))
            || item.mandatory()
        {
            let hyphen = item.hyphen_width(line, pool);
            min = min.max(
                (segment + hyphen + (if first { indent } else { 0.0 }) - trailing - kept
                    + clone_end.get(index + 1).copied().unwrap_or(0.0))
                .max(0.0),
            );
            (segment, kept) = (clone_start.get(index + 1).copied().unwrap_or(0.0), 0.0);
            if item.mandatory() {
                max = max.max((line - trailing).max(0.0) + float_run);
                line = 0.0;
                float_run = 0.0;
                trailing = 0.0;
            }
            first = false;
        }
    }
    min = min.max((segment + (if first { indent } else { 0.0 }) - trailing - kept).max(0.0));
    let line = (line - trailing).max(0.0);
    let sizes = IntrinsicSizes {
        min_content: min,
        max_content: max.max(line + float_run).max(min),
    };
    (sizes, if line > 0.0 { 0.0 } else { float_run })
}
/// Whether the text at `index` ends at an edge of a ruby. The min-content size keeps the text on
/// both sides together there, unless a space ends it.
fn meets_ruby_edge(items: &[Item], edges: &[Edge], pool: &[Part], index: usize) -> bool {
    matches!(items[index], Item::Text(_)) && items[index].trailing() <= 0.0
        && items[index + 1..]
            .iter()
            .take_while(|item| matches!(item, Item::Edge(_)) || item.is_bidi_marker(pool))
            .any(|item| matches!(item, Item::Edge(index) if edges.get(*index as usize).is_some_and(|edge| edge.is_ruby)))
}
/// The min-content and max-content size of the margin box of a float.
fn float_contribution(
    ctx: &mut LayoutCtx<'_>,
    id: BoxId,
    space: &ConstraintSpace,
    mode: WritingMode,
) -> IntrinsicSizes {
    let boxes = ctx.boxes;
    let Some(style) = boxes.style(id) else {
        return IntrinsicSizes::default();
    };
    let basis = Some(space.pct_inline.unwrap_or(space.available.inline).max(0.0));
    let margin = margins(style, basis).to_logical(mode, style.direction);
    let outer_m = margin.inline_start + margin.inline_end;
    if style.writing_mode.is_vertical() != mode.is_vertical() {
        let child_space = reproject_space(space, style.writing_mode, style.direction);
        let block =
            crate::fc::block::measure_orthogonal_block(ctx, id, style, &child_space) + outer_m;
        return IntrinsicSizes {
            min_content: block,
            max_content: block,
        };
    }
    let (inner, _) = extents(phys_extent(
        padding(style, basis),
        phys(style.border),
        mode,
        style.direction,
    ));
    let outer = inner + outer_m;
    let sizes = ctx.measure_intrinsic(id, space);
    let min = sizes.min_content.max(0.0);
    IntrinsicSizes {
        min_content: min + outer,
        max_content: sizes.max_content.max(min) + outer,
    }
}
