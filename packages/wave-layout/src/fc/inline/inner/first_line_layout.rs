// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! First-line indentation and preparation for inline layout.

use crate::box_tree::{BoxKind, BoxTree, StyleId};
use crate::BoxId;
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::fc::LayoutCtx;
use crate::geometry::{Direction, LogicalEdges, LogicalSize, WritingMode};
use crate::style_extract::{BoxStyle, DisplayMode, extract_box_style, FloatSide, PositionKind};
use super::{style_by_id, Atomic, Item, PlanInput};
use super::bidi::bidi_level_at;
use super::line_break::make_plans;
use super::collect::collect;
use super::line_metrics::strut_line_height;
use super::scratch::InlineScratch;
use super::shape::{atomic_dimensions, shape_items};
use super::super::first_line::{first_line_cutoff, FirstLineRun};
use super::super::floats::LineFloat;

/// The indent of the first line in a box. Only the first line of a block has it, so text that comes
/// after another block in there has none.
pub(super) fn first_line_indent(
    boxes: &BoxTree,
    id: BoxId,
    style: &BoxStyle,
    basis: Option<f32>,
) -> f32 {
    let indent = style.text_indent().resolve_or_zero(basis);
    let is_ruby = matches!(
        style.display,
        DisplayMode::RubyBase
            | DisplayMode::RubyBaseContainer
            | DisplayMode::RubyText
            | DisplayMode::RubyTextContainer
    );
    if is_ruby || indent == 0.0 {
        return 0.0;
    }
    let anonymous = boxes
        .get(id)
        .filter(|node| node.kind == BoxKind::AnonymousBlock);
    let Some(parent) = anonymous.and_then(|node| node.parent) else {
        return indent;
    };
    let mut before = boxes.children(parent).take_while(|&sibling| sibling != id);
    let is_block = |sibling: BoxId| {
        let style = boxes.style(sibling);
        style.is_some_and(|style| {
            style.float == FloatSide::None
                && !matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
        })
    };
    if before.any(is_block) {
        0.0
    } else {
        indent
    }
}
#[cold]
#[inline(never)]
pub(super) fn prepare_first_line(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    root_style_id: StyleId,
    style: &BoxStyle,
    child_space: &ConstraintSpace,
    source: &super::super::first_line::FirstLineSource,
    s: &mut InlineScratch,
    inline: f32,
    mode: WritingMode,
    direction: Direction,
    root_plaintext: bool,
    relative_block: Option<f32>,
    strut_quirks: bool,
    exclusions: &ExclusionSpace,
    block_origin: f32,
    exclusion_inline_origin: f32,
) {
    let pseudo_style = s.push_dom_style(ctx.boxes, extract_box_style(&source.style));
    let base_line = FirstLineRun::new(
        source.origin,
        source.target,
        source.style.clone(),
        pseudo_style,
        source.pseudo_box,
        root_style_id,
    );
    s.first_line = Some(base_line.measuring(inline));
    collect(ctx, box_id, child_space, relative_block, s);
    shape_items(
        ctx,
        s,
        false,
        Some(inline),
        root_plaintext,
        direction == Direction::Rtl,
    );
    for idx in 0..s.items.len() {
        match s.items[idx] {
            Item::Pending(id, owner, base, bidi_offset, (offset_x, offset_y)) => {
                let mut atom = Atomic {
                    span_owner: owner,
                    base,
                    bidi_offset,
                    level: bidi_level_at(&s.para_bidi, bidi_offset),
                    ..atomic_dimensions(ctx, id, child_space, mode, false)
                };
                atom.offset_x += offset_x;
                atom.offset_y += offset_y;
                let at = s.push_atomic(atom);
                s.items[idx] = Item::Atomic(at);
                s.refresh_item(idx);
            }
            Item::PendingFloat(id, offset_x, offset_y) => {
                let mut atom = atomic_dimensions(ctx, id, child_space, mode, false);
                atom.offset_x += offset_x;
                atom.offset_y += offset_y;
                let float_style = ctx.boxes.style(id).unwrap_or(style);
                let size = LogicalSize {
                    inline: atom.inline,
                    block: atom.block,
                };
                let margin = LogicalEdges {
                    inline_start: atom.margin_start,
                    inline_end: atom.margin_end,
                    block_start: atom.margin_before,
                    block_end: atom.margin_after,
                };
                s.items[idx] = Item::Float(u32::try_from(s.floats.len()).unwrap_or(u32::MAX));
                s.floats
                    .push(LineFloat::new(size, margin, float_style, direction));
                s.float_atoms.push(atom);
                s.refresh_item(idx);
            }
            _ => {}
        }
    }
    let indent = first_line_indent(ctx.boxes, box_id, style, Some(inline));
    let strut_height = strut_line_height(style, &ctx.text.fonts);
    let line_style = style_by_id(ctx.boxes, &s.dom_styles, pseudo_style).clone();
    let mut measuring_exclusions = exclusions.clone();
    make_plans(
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
            indent,
            strut_height,
            first_line_style: Some(&line_style),
            wrap: style.white_space.allows_wrap(),
            quirks: strut_quirks,
            para_base: &s.para_base,
            annotation_space: 0.0,
            track_ruby: false,
            holds_annotations: false,
            line_ends: &[],
            trim_start: false,
        },
        &mut s.alignment,
        &mut s.floats,
        &mut measuring_exclusions,
        &mut s.plans,
    );
    let cutoff = s
        .plans
        .iter()
        .find(|plan| plan.visible && !plan.hidden)
        .map_or(0, |plan| first_line_cutoff(s, plan.start, plan.end));
    let cutoff = if cutoff == 0 {
        0
    } else if cutoff < s.collapsed_buf.len() as u32 {
        cutoff
    } else {
        u32::MAX
    };
    s.clear_for_pass();
    s.first_line_break_inserted = cutoff == 0;
    let pseudo_style = s.push_dom_style(ctx.boxes, extract_box_style(&source.style));
    s.first_line = Some(FirstLineRun {
        pseudo_style,
        cutoff,
        ..base_line
    });
    collect(ctx, box_id, child_space, relative_block, s);
    shape_items(
        ctx,
        s,
        false,
        Some(inline),
        root_plaintext,
        direction == Direction::Rtl,
    );
}
