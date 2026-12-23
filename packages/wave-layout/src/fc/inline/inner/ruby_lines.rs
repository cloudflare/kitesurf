// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What the lines around ruby columns change in them once the line breaks are known.

use super::*;

/// Lay out the ruby columns again whose base loses its last space at the end of a line, or takes
/// a share of the space that justifies the line.
#[inline(never)]
pub(super) fn finish_ruby_lines(ctx: &mut LayoutCtx<'_>, s: &mut InlineScratch, style: &BoxStyle, space: &ConstraintSpace) {
    let (mut advance, mut seen) = (0.0f32, 0usize);
    for index in 0..s.plans.len() {
        let plan = s.plans[index];
        let trimmed = trimmed_column(s, plan);
        let share = justified_share(ctx, s, style, space, plan, trimmed);
        if trimmed.is_none() && share <= 0.0 {
            continue;
        }
        for at in plan.start..plan.end {
            let Item::Atomic(atom) = s.items[at] else {
                continue;
            };
            let gaps = if share > 0.0 { column_gaps(ctx, s, &atom, space, trimmed == Some(at)) } else { 0 };
            if trimmed != Some(at) && gaps == 0 {
                continue;
            }
            advance = see_tabs(s, seen..at, advance);
            seen = at;
            let extra = share * gaps as f32;
            let Some(column) = lay_out_again(ctx, s, at, advance, space, (trimmed == Some(at), extra)) else {
                continue;
            };
            s.plans[index].used += column.inline - atom.inline;
            s.items[at] = Item::Atomic(column);
        }
    }
}

/// The column at the end of a wrapped line whose base ends in a space that collapses. The line
/// was broken with that space in it.
fn trimmed_column(s: &InlineScratch, plan: Plan) -> Option<usize> {
    if !plan.wrapped {
        return None;
    }
    let is_content = |at: &usize| !matches!(s.items[*at], Item::Edge(_)) && !s.items[*at].is_bidi_marker(&s.parts_pool);
    let at = (plan.start..plan.end).rev().find(is_content)?;
    let Item::Atomic(atom) = s.items[at] else {
        return None;
    };
    atom.ruby?;
    let mark = ruby_mark(s, atom.bidi_offset)?;
    let base = s.collapsed_buf.get(mark.start as usize..(mark.start + mark.len) as usize)?;
    (!mark.ends_line && mark.content == BaseContent::Visible && base.ends_with(' ')).then_some(at)
}

/// The space that each gap of a justified line takes, when some of its gaps are in ruby bases.
fn justified_share(ctx: &mut LayoutCtx<'_>, s: &InlineScratch, style: &BoxStyle, space: &ConstraintSpace, plan: Plan, trimmed: Option<usize>) -> f32 {
    let is_justified = plan.wrapped || style.text_align_last == Some(TextAlign::Justify);
    if !is_justified || line_align(style, plan) != TextAlign::Justify {
        return 0.0;
    }
    let (mut in_bases, mut around) = (0usize, 0usize);
    for at in plan.start..plan.end {
        if let Item::Atomic(atom) = &s.items[at] {
            in_bases += column_gaps(ctx, s, atom, space, trimmed == Some(at));
        } else if is_justified_gap(&s.items, &s.parts_pool, plan, at) {
            around += 1;
        }
    }
    if in_bases == 0 {
        return 0.0;
    }
    let used = (plan.used - plan.trailing).max(0.0);
    let free = (plan.band.1 - plan.band.0 - plan.indent - used).max(0.0);
    free / (in_bases + around) as f32
}

fn column_gaps(ctx: &mut LayoutCtx<'_>, s: &InlineScratch, atom: &Atomic, space: &ConstraintSpace, is_trimmed: bool) -> usize {
    let Some(column) = atom.fragment.filter(|_| atom.ruby.is_some()).and_then(|id| ctx.fragments.get(id)) else {
        return 0;
    };
    let id = column.box_id;
    let Some(mark) = ruby_mark(s, atom.bidi_offset) else {
        return 0;
    };
    let mut space = Box::new(space.clone());
    space.ruby_keeps_space = mark.keeps_space;
    space.ruby_ends_line = mark.ends_line || is_trimmed;
    crate::fc::ruby::justified_gaps(ctx, id, &space)
}

fn lay_out_again(ctx: &mut LayoutCtx<'_>, s: &mut InlineScratch, at: usize, start: f32, space: &ConstraintSpace, (is_trimmed, extra): (bool, f32)) -> Option<Atomic> {
    let Item::Atomic(mut atom) = s.items[at] else {
        return None;
    };
    let before = atom.fragment?;
    let id = ctx.fragments.get(before)?.box_id;
    let mode = space.writing_mode;
    let mut column = ruby_column_space(ctx, s, id, atom.bidi_offset, start, space)?;
    column.direction = ctx.boxes.style(id)?.direction;
    column.ruby_ends_line |= is_trimmed;
    column.ruby_extra = extra;
    let width = ctx.measure_intrinsic(id, &column).max_content + extra;
    column.available = LogicalSize { inline: width, block: 0.0 };
    column.pct_inline = Some(width);
    column.fixed_inline = Some(width);
    column.used_inline = Some(width);
    column.fixed_block = None;
    column.used_block = None;
    column.definite_block = false;
    column.annotation_space = 0.0;
    let fragment = ctx.layout_child(id, &column, &mut ExclusionSpace::new());
    // A lookup of a box in the base would still find it where it was first.
    ctx.fragments.drop_subtree(before);
    ctx.fragments.set_inline_level(fragment, true);
    let rect = ctx.fragments.get(fragment)?.border_rect;
    atom.fragment = Some(fragment);
    atom.size = PhysicalSize { width: rect.width, height: rect.height };
    atom.inline = atom.size.to_logical(mode).inline;
    let (before, after) = ruby_overhang(ctx, s, at, id, &column, start + atom.inline);
    atom.over_end = after;
    apply_ruby_overhang(ctx, fragment, &mut atom, before, after, mode.is_vertical());
    atom.ruby = ctx.fragments.ruby_extents(fragment);
    Some(atom)
}
