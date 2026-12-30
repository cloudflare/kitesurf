// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What the lines around ruby columns change in them once the line breaks are known.

use super::*;

/// Lay out the ruby columns again whose base loses its last space at the end of a line, or takes
/// a share of the space that justifies the line.
#[inline(never)]
pub(super) fn finish_ruby_lines(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    style: &BoxStyle,
    space: &ConstraintSpace,
) {
    let (mut advance, mut seen) = (0.0f32, 0usize);
    for index in 0..s.plans.len() {
        let plan = s.plans[index];
        let trimmed = trimmed_column(s, plan);
        let share = justified_share(ctx, s, style, space, plan, trimmed);
        if trimmed.is_none() && share <= 0.0 {
            continue;
        }
        for at in plan.start..plan.end {
            let Item::Atomic(atom_index) = s.items[at] else {
                continue;
            };
            let Some(atom) = s.atomics_pool.get(atom_index as usize).copied() else {
                continue;
            };
            let is_trimmed = trimmed == Some(at);
            let inner = if share > 0.0 {
                column_gaps(ctx, s, &atom, space, is_trimmed)
            } else {
                None
            };
            let ends = inner.map_or((false, false), |_| justify::column_ends(&s.gaps, at));
            let gaps = inner.unwrap_or(0) + usize::from(ends.0) + usize::from(ends.1);
            if !is_trimmed && gaps == 0 {
                continue;
            }
            advance = see_tabs(s, seen..at, advance);
            seen = at;
            let extra = share * gaps as f32;
            let Some(column) = lay_out_again(ctx, s, at, advance, space, (is_trimmed, extra, ends))
            else {
                continue;
            };
            s.plans[index].used += column.inline - atom.inline;
            if let Some(slot) = s.atomics_pool.get_mut(atom_index as usize) {
                *slot = column;
            }
            s.refresh_item(at);
        }
    }
}

/// The column at the end of a wrapped line whose base ends in a space that collapses. The line
/// was broken with that space in it.
fn trimmed_column(s: &InlineScratch, plan: Plan) -> Option<usize> {
    if !plan.wrapped {
        return None;
    }
    let is_content = |at: &usize| {
        !matches!(s.items[*at], Item::Edge(_)) && !s.items[*at].is_bidi_marker(&s.parts_pool)
    };
    let at = (plan.start..plan.end).rev().find(is_content)?;
    let Item::Atomic(index) = s.items[at] else {
        return None;
    };
    let atom = s.atomics_pool.get(index as usize)?;
    atom.ruby?;
    let mark = ruby_mark(s, atom.bidi_offset)?;
    let base = s
        .collapsed_buf
        .get(mark.start as usize..(mark.start + mark.len) as usize)?;
    (!mark.ends_line && mark.content == BaseContent::Visible && base.ends_with(' ')).then_some(at)
}

/// The space that each gap of a justified line takes, when some of its gaps are in ruby bases.
fn justified_share(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    style: &BoxStyle,
    space: &ConstraintSpace,
    plan: Plan,
    trimmed: Option<usize>,
) -> f32 {
    if !justify::is_justified(style, plan) {
        return 0.0;
    }
    let mut inner = 0usize;
    for at in plan.start..plan.end {
        let Item::Atomic(index) = s.items[at] else {
            continue;
        };
        let Some(mut atom) = s.atomics_pool.get(index as usize).copied() else {
            continue;
        };
        let gaps = column_gaps(ctx, s, &atom, space, trimmed == Some(at));
        atom.grows = gaps.is_some();
        if let Some(slot) = s.atomics_pool.get_mut(index as usize) {
            *slot = atom;
        }
        inner += gaps.unwrap_or(0);
    }
    justify::find_gaps(s, plan);
    if inner == 0 && s.gaps.iter().all(justify::Gap::is_in_text) {
        return 0.0;
    }
    justify::free_space(style, plan) / (inner + s.gaps.len()) as f32
}

/// The number of gaps inside the base of a ruby column, or none where the base cannot grow.
fn column_gaps(
    ctx: &mut LayoutCtx<'_>,
    s: &InlineScratch,
    atom: &Atomic,
    space: &ConstraintSpace,
    is_trimmed: bool,
) -> Option<usize> {
    atom.ruby?;
    let id = ctx.fragments.get(atom.fragment?)?.box_id;
    let mark = ruby_mark(s, atom.bidi_offset)?;
    let mut space = Box::new(space.clone());
    space.set_ruby_keeps_space(mark.keeps_space);
    space.set_ruby_ends_line(mark.ends_line || is_trimmed);
    crate::fc::ruby::justified_gaps(ctx, id, &space)
}

fn lay_out_again(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    at: usize,
    start: f32,
    space: &ConstraintSpace,
    (is_trimmed, extra, ends): (bool, f32, (bool, bool)),
) -> Option<Atomic> {
    let Item::Atomic(index) = s.items[at] else {
        return None;
    };
    let mut atom = s.atomics_pool.get(index as usize).copied()?;
    let before = atom.fragment?;
    let id = ctx.fragments.get(before)?.box_id;
    let mode = space.writing_mode;
    let mut column = ruby_column_space(ctx, s, id, atom.bidi_offset, start, space)?;
    column.direction = ctx.boxes.style(id)?.direction;
    column.set_ruby_ends_line(column.ruby_ends_line || is_trimmed);
    column.set_ruby_extra(extra);
    column.set_ruby_grows(ends);
    let width = ctx.measure_intrinsic(id, &column).max_content + extra;
    column.available = LogicalSize {
        inline: width,
        block: 0.0,
    };
    column.pct_inline = Some(width);
    column.fixed_inline = Some(width);
    column.used_inline = Some(width);
    column.fixed_block = None;
    column.used_block = None;
    column.definite_block = false;
    column.set_annotation_space(0.0);
    column.set_trim_start(false);
    column.set_trim_end(false);
    let fragment = ctx.layout_child(id, &column, &mut ExclusionSpace::new());
    // A lookup of a box in the base would still find it where it was first.
    ctx.fragments.drop_subtree(before);
    ctx.fragments.set_inline_level(fragment, true);
    let rect = ctx.fragments.get(fragment)?.border_rect;
    atom.fragment = Some(fragment);
    atom.size = PhysicalSize {
        width: rect.width,
        height: rect.height,
    };
    atom.inline = atom.size.to_logical(mode).inline;
    let (before, after) = ruby_overhang(ctx, s, at, id, &column, start + atom.inline);
    atom.over_end = after;
    apply_ruby_overhang(ctx, fragment, &mut atom, before, after, mode.is_vertical());
    atom.ruby = ctx.fragments.ruby_extents(fragment);
    Some(atom)
}
