// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Laying out one grid item in its area.

use std::sync::Arc;

use crate::box_tree::BoxKind;
use crate::context::{ConstraintSpace, ExclusionSpace, SubgridGaps, SubgridTracks};
use crate::fc::block::ratio_border_box;
use crate::fc::inline_block_baseline::is_table;
use crate::fc::{physical_edges, relative_offset, LayoutCtx};
use crate::geometry::{Direction, LogicalRect, LogicalSize, PhysicalSize, WritingMode};
use crate::style_extract::{AlignValue, BoxStyle, LengthPctAuto};

use super::{
    add, align_offset, alignment_replaced, area_space, auto_count, auto_margins, axis_max,
    axis_min, axis_value, clamp, content_size, effective_safe, fit_content_inline,
    inline_baseline_group, is_subgrid_in, leave_height_open, lend_names, logical, logical_margins,
    stretches_explicitly, Axis, Item, Laid, Lines, ParentLines, RatioItem,
};

pub(super) struct ItemLayoutInput<'a> {
    pub(super) item: &'a Item,
    pub(super) style: &'a BoxStyle,
    pub(super) parent: &'a ConstraintSpace,
    pub(super) mode: WritingMode,
    pub(super) direction: Direction,
    pub(super) area: LogicalRect,
    pub(super) row_definite: bool,
    pub(super) subgrid_cols: Option<SubgridTracks>,
    pub(super) subgrid_rows: Option<SubgridTracks>,
    pub(super) subgrid_gaps: Option<Arc<SubgridGaps>>,
    pub(super) justify_items: AlignValue,
    pub(super) align_items: AlignValue,
    pub(super) justify_items_safe: bool,
    pub(super) align_items_safe: bool,
    pub(super) central_baseline: bool,
    pub(super) parent_style: &'a BoxStyle,
    pub(super) col_names: &'a [Vec<String>],
    pub(super) row_names: &'a [Vec<String>],
    pub(super) margin_extra_i: [f32; 2],
    pub(super) margin_extra_b: [f32; 2],
    pub(super) dry: bool,
}

pub(super) fn layout_item(ctx: &mut LayoutCtx<'_>, input: ItemLayoutInput<'_>) -> Option<Laid> {
    let ItemLayoutInput {
        item: i,
        style: s,
        parent,
        mode,
        direction: dir,
        area,
        row_definite,
        subgrid_cols: sub_c,
        subgrid_rows: sub_r,
        subgrid_gaps,
        justify_items: ji,
        align_items: al,
        justify_items_safe: ji_safe,
        align_items_safe: al_safe,
        central_baseline,
        parent_style,
        col_names,
        row_names,
        margin_extra_i,
        margin_extra_b,
        dry,
    } = input;
    // Percentages count from the area without the room a subgrid's own gaps take or give.
    let (ai, ab) = (
        area.size.inline - margin_extra_i[0] - margin_extra_i[1],
        area.size.block - margin_extra_b[0] - margin_extra_b[1],
    );
    let (si, sb) = (area.origin.inline, area.origin.block);
    // The tracks that a subgrid takes over also decide the size of its content.
    let is_subgrid = is_subgrid_in(s, Axis::Columns) || is_subgrid_in(s, Axis::Rows);
    let limited = (!is_subgrid && ctx.has_keyword_limits(i.id, s)).then(|| {
        let space = area_space(parent, mode, dir, (ai, ab));
        let mut own = ctx.with_inline_limits(i.id, s, &space);
        if s.writing_mode.is_vertical() == mode.is_vertical() {
            ctx.set_block_limits(i.id, &mut own, &space);
        }
        own
    });
    let s = limited.as_deref().unwrap_or(s);
    let natural_b = i.contribution.natural_b.unwrap_or(i.contribution.max_b);
    let basis = Some(ai);
    let p = s.padding().map(|v| v.resolve_or_zero(basis).max(0.0));
    let b = s.border.map(|v| v.max(0.0));
    let pb = logical(add(p, b), mode, dir);
    let orthogonal = s.writing_mode.is_vertical() != mode.is_vertical();
    let subgridded_cols = if orthogonal {
        sub_r.is_some()
    } else {
        sub_c.is_some()
    };
    let subgridded_rows = if orthogonal {
        sub_c.is_some()
    } else {
        sub_r.is_some()
    };
    let mut m = logical_margins(s.margin, basis, mode, dir);
    // A subgrid is always stretched in a subgridded axis, so its auto margins are zero there.
    if subgridded_cols {
        m.inline_start = Some(m.inline_start.unwrap_or(0.0));
        m.inline_end = Some(m.inline_end.unwrap_or(0.0));
    }
    if subgridded_rows {
        m.block_start = Some(m.block_start.unwrap_or(0.0));
        m.block_end = Some(m.block_end.unwrap_or(0.0));
    }
    let (ii, ib) = (
        pb.inline_start + pb.inline_end,
        pb.block_start + pb.block_end,
    );
    let (ic, bc) = (
        auto_count(m.inline_start, m.inline_end),
        auto_count(m.block_start, m.block_end),
    );
    let own_i = [m.inline_start.unwrap_or(0.0), m.inline_end.unwrap_or(0.0)];
    let own_b = [m.block_start.unwrap_or(0.0), m.block_end.unwrap_or(0.0)];
    let im = [own_i[0] + margin_extra_i[0], own_i[1] + margin_extra_i[1]];
    let bm = [own_b[0] + margin_extra_b[0], own_b[1] + margin_extra_b[1]];
    let ia = (area.size.inline - ii - im[0] - im[1]).max(0.0);
    let ba = (area.size.block - ib - bm[0] - bm[1]).max(0.0);
    let replaced = alignment_replaced(ctx, i.id);
    let meta = ctx.boxes.meta(i.id);
    let ratio =
        crate::fc::replaced_oof::effective_ratio(s, meta).filter(|v| v.is_finite() && *v > 0.0);
    let has_natural = meta.natural_width.is_some() || meta.natural_height.is_some();
    let (ja, ja_safe) = match s.justify_self() {
        AlignValue::Auto | AlignValue::Normal if replaced && ratio.is_some() && !has_natural => {
            let value = match ji {
                AlignValue::Auto | AlignValue::Normal => AlignValue::Stretch,
                value => value,
            };
            let safe = if s.justify_self() == AlignValue::Auto {
                ji_safe
            } else {
                s.justify_self_safe()
            };
            (value, safe)
        }
        _ => effective_safe(
            s.justify_self(),
            ji,
            replaced,
            s.justify_self_safe(),
            ji_safe,
        ),
    };
    let (aa, aa_safe) = effective_safe(s.align_self(), al, replaced, s.align_self_safe(), al_safe);
    let align_i = ja;
    let (ja, ja_safe) = if orthogonal {
        match ja {
            AlignValue::Baseline => (AlignValue::SelfStart, ja_safe),
            AlignValue::LastBaseline => (AlignValue::SelfEnd, ja_safe),
            _ => (ja, ja_safe),
        }
    } else {
        (ja, ja_safe)
    };
    let pct_block = match axis_value(s, mode, Axis::Rows) {
        LengthPctAuto::Percent(pct) => pct != 0.0,
        LengthPctAuto::Calc { pct, .. } | LengthPctAuto::MinConstPct { pct, .. } => pct != 0.0,
        _ => false,
    };
    let (aa, aa_safe) = if pct_block
        && !row_definite
        && matches!(aa, AlignValue::Baseline | AlignValue::LastBaseline)
    {
        (AlignValue::Start, aa_safe)
    } else {
        (aa, aa_safe)
    };
    let (ja, ja_safe) = if subgridded_cols {
        (AlignValue::Stretch, false)
    } else {
        (ja, ja_safe)
    };
    let align_i = if subgridded_cols {
        AlignValue::Stretch
    } else {
        align_i
    };
    let (aa, aa_safe) = if subgridded_rows {
        (AlignValue::Stretch, false)
    } else {
        (aa, aa_safe)
    };
    let inline_value = axis_value(s, mode, Axis::Columns);
    let block_value = axis_value(s, mode, Axis::Rows);
    let auto_i = subgridded_cols || inline_value.is_auto_sizing();
    let auto_b = subgridded_rows || block_value.is_auto_sizing();
    let inline_min = if subgridded_cols {
        0.0
    } else {
        let value = axis_min(s, mode, Axis::Columns);
        value
            .resolve(Some(ai))
            .map(|v| content_size(s, v.max(0.0), ii))
            .or_else(|| {
                value
                    .is_auto_basis_calc()
                    .then(|| value.calc_size_auto(0.0, ii, s.box_sizing, Some(ai)))
            })
            .or_else(|| value.stretch_size(ia, Some(ai)))
            .unwrap_or(0.0)
    };
    let inline_max = if subgridded_cols {
        f32::INFINITY
    } else {
        let value = axis_max(s, mode, Axis::Columns);
        value
            .resolve(Some(ai))
            .map(|v| content_size(s, v.max(0.0), ii))
            .or_else(|| {
                value
                    .is_auto_basis_calc()
                    .then(|| value.calc_size_auto(f32::INFINITY, ii, s.box_sizing, Some(ai)))
            })
            .or_else(|| value.stretch_size(ia, Some(ai)))
            .unwrap_or(f32::INFINITY)
    };
    let iw = if subgridded_cols {
        None
    } else if inline_value.is_auto_basis_calc() {
        let auto = if ja == AlignValue::Stretch && ic == 0 && auto_i {
            ia
        } else {
            let space = area_space(parent, mode, dir, (ai, ab));
            let sizes = ctx.measure_for_width(i.id, &space, inline_value);
            let min_c = sizes.min_content.max(0.0);
            let max_c = sizes.max_content.max(min_c);
            max_c.min(ia.max(min_c))
        };
        Some(inline_value.calc_size_auto(auto, ii, s.box_sizing, Some(ai)))
    } else if let Some(width) = inline_value.stretch_size(ia, Some(ai)) {
        Some(clamp(width, inline_min, inline_max))
    } else {
        inline_value
            .resolve(Some(ai))
            .filter(|v| v.is_finite())
            .map(|v| content_size(s, v.max(0.0), ii))
            .map(|v| clamp(v, inline_min, inline_max))
    };
    let bh = if subgridded_rows {
        None
    } else {
        let stretched = row_definite
            .then(|| block_value.stretch_size(ba, Some(ab)))
            .flatten();
        stretched.or_else(|| {
            block_value
                .resolve(Some(ab))
                .filter(|v| v.is_finite())
                .map(|v| content_size(s, v.max(0.0), ib))
        })
    };
    let block_limits = if subgridded_rows {
        (0.0, f32::INFINITY)
    } else {
        let limit = |value: LengthPctAuto, auto_content: f32| {
            value
                .resolve(Some(ab))
                .map(|v| content_size(s, v.max(0.0), ib))
                .or_else(|| {
                    value
                        .is_auto_basis_calc()
                        .then(|| value.calc_size_auto(auto_content, ib, s.box_sizing, Some(ab)))
                })
        };
        (
            limit(axis_min(s, mode, Axis::Rows), 0.0).unwrap_or(0.0),
            limit(axis_max(s, mode, Axis::Rows), f32::INFINITY).unwrap_or(f32::INFINITY),
        )
    };
    let ratio_size = ratio.map(|ratio| {
        let input = RatioItem {
            inline: iw,
            block: bh,
            area: (ia, ba),
            stretch: (
                (ja == AlignValue::Stretch && ic == 0 && auto_i)
                    .then(|| subgridded_cols || stretches_explicitly(s.justify_self(), ji)),
                (aa == AlignValue::Stretch && bc == 0 && auto_b)
                    .then(|| subgridded_rows || stretches_explicitly(s.align_self(), al)),
            ),
            content: (
                if replaced && crate::fc::replaced_oof::fills_available(s, ctx.boxes.meta(i.id)) {
                    ia
                } else {
                    fit_content_inline(i, ii, own_i, ia)
                },
                if replaced {
                    0.0
                } else {
                    (natural_b - ib - own_b[0] - own_b[1]).max(0.0)
                },
            ),
            limits: (inline_min, inline_max),
            block_limits: if replaced {
                (0.0, f32::INFINITY)
            } else {
                block_limits
            },
            edges: (ii, ib),
            border_box: ratio_border_box(s),
            vertical: mode.is_vertical(),
            ratio,
        };
        let size = input.size();
        if replaced && size == (0.0, 0.0) {
            // A natural size with a zero axis keeps its other axis.
            return (0.0, (natural_b - ib - own_b[0] - own_b[1]).max(0.0));
        }
        size
    });
    let (mut wi, mut hb) = match (iw, bh, ratio_size) {
        (Some(w), Some(h), _) => (w, h),
        (_, _, Some(size)) => size,
        (Some(w), None, None) => (
            w,
            if aa == AlignValue::Stretch && bc == 0 && auto_b {
                ba
            } else if s.writing_mode.is_vertical() != mode.is_vertical() {
                let min_c = (i.contribution.min_b - ib - own_b[0] - own_b[1]).max(0.0);
                let max_c = (i.contribution.max_b - ib - own_b[0] - own_b[1]).max(0.0);
                match axis_value(s, mode, Axis::Rows) {
                    LengthPctAuto::MaxContent => max_c,
                    LengthPctAuto::MinContent => min_c,
                    _ => max_c.min(ba).max(min_c),
                }
            } else {
                (natural_b - ib - own_b[0] - own_b[1]).max(0.0)
            },
        ),
        (None, Some(h), None) => (
            if ja == AlignValue::Stretch && ic == 0 && auto_i {
                ia
            } else {
                fit_content_inline(i, ii, own_i, ia)
            },
            h,
        ),
        (None, None, None) => (
            if ja == AlignValue::Stretch && ic == 0 && auto_i {
                ia
            } else {
                fit_content_inline(i, ii, own_i, ia)
            },
            if aa == AlignValue::Stretch && bc == 0 && auto_b {
                ba
            } else if s.writing_mode.is_vertical() != mode.is_vertical() {
                let min_c = (i.contribution.min_b - ib - own_b[0] - own_b[1]).max(0.0);
                let max_c = (i.contribution.max_b - ib - own_b[0] - own_b[1]).max(0.0);
                match axis_value(s, mode, Axis::Rows) {
                    LengthPctAuto::MaxContent => max_c,
                    LengthPctAuto::MinContent => min_c,
                    _ => max_c.min(ba).max(min_c),
                }
            } else {
                (natural_b - ib - own_b[0] - own_b[1]).max(0.0)
            },
        ),
    };
    if bh.is_none()
        && aa == AlignValue::Stretch
        && bc == 0
        && auto_b
        && block_value.is_auto_basis_calc()
    {
        hb = block_value.calc_size_auto(hb, ib, s.box_sizing, Some(ab));
    }
    if !subgridded_cols {
        wi = clamp(wi, inline_min, inline_max);
    }
    if !subgridded_rows {
        hb = clamp(hb, block_limits.0, block_limits.1);
    }
    let (mi0, fi) = auto_margins(
        m.inline_start,
        m.inline_end,
        area.size.inline - ii - im[0] - im[1] - wi,
    );
    let mi = [mi0[0] + margin_extra_i[0], mi0[1] + margin_extra_i[1]];
    let (mb0, fb) = auto_margins(
        m.block_start,
        m.block_end,
        area.size.block - ib - bm[0] - bm[1] - hb,
    );
    let mb = [mb0[0] + margin_extra_b[0], mb0[1] + margin_extra_b[1]];
    let x = si
        + mi[0]
        + if ic == 0 && !matches!(ja, AlignValue::Baseline | AlignValue::LastBaseline) {
            align_offset(
                ja,
                fi,
                true,
                ja_safe,
                mode,
                dir,
                s.writing_mode,
                s.direction,
            )
        } else {
            0.0
        };
    let y = sb
        + mb[0]
        + if matches!(aa, AlignValue::Baseline | AlignValue::LastBaseline) || bc > 0 {
            0.0
        } else {
            align_offset(
                aa,
                fb,
                false,
                aa_safe,
                mode,
                dir,
                s.writing_mode,
                s.direction,
            )
        };
    let width_definite = iw.is_some() || (ja == AlignValue::Stretch && ic == 0 && auto_i);
    let stretched_block = bh.is_none() && aa == AlignValue::Stretch && bc == 0 && auto_b;
    let height_definite = bh.is_some() || stretched_block;
    let has_other_edges = i.extra_b != 0.0 || margin_extra_b != [0.0, 0.0];
    let is_subgrid = sub_c.is_some() || sub_r.is_some();
    let keeps_height = auto_b
        && !(has_other_edges
            || is_subgrid
            || ratio.is_some()
            || parent.annotation_space != 0.0
            || parent.trim_start
            || parent.trim_end)
        && i.tried.is_some_and(|tried| {
            (tried.area_inline, tried.inline) == (ai, wi)
                && (!stretched_block
                    || tried.outer == area.size.block
                    || (tried.outer < area.size.block && ctx.stretches_blank(i.id, parent)))
        })
        && !ctx.reads_own_height(i.id, parent);
    let mut cs = parent.clone();
    cs.writing_mode = s.writing_mode;
    cs.direction = s.direction;
    cs.set_trim_start(false);
    cs.set_trim_end(false);
    if orthogonal {
        cs.available = LogicalSize {
            inline: hb,
            block: wi,
        };
        cs.pct_inline = Some(if stretched_block { hb } else { ab });
        cs.pct_block = Some(ai);
        cs.fixed_inline = Some(hb);
        cs.fixed_block = Some(wi);
        cs.used_inline = Some(hb);
        cs.used_block = width_definite.then_some(wi);
        cs.definite_block = width_definite;
        cs.orthogonal = false;
        cs.ignore_preferred_inline = false;
    } else {
        cs.available = LogicalSize {
            inline: wi,
            block: hb,
        };
        cs.pct_inline = Some(ai);
        cs.pct_block = Some(if height_definite { hb } else { ab });
        cs.fixed_inline = Some(wi);
        cs.fixed_block = Some(hb);
        cs.used_inline = Some(wi);
        cs.used_block = height_definite.then_some(hb);
        cs.definite_block = height_definite;
        cs.orthogonal = false;
        cs.ignore_preferred_inline = false;
    }
    cs.is_new_bfc = true;
    cs.set_fragmentainer_offset(0.0);
    cs.bfc_inline_offset = 0.0;
    cs.set_subgrid_cols(sub_c);
    cs.set_subgrid_rows(sub_r);
    cs.set_subgrid_gaps(subgrid_gaps);
    cs.abs_block_y = parent.abs_block_y + y;
    let lines = ParentLines {
        style: parent_style,
        mode,
        dir,
        cols: col_names,
        rows: row_names,
    };
    let covered = Lines {
        col: (i.x, i.col.span),
        row: (i.y, i.row.span),
    };
    let names = lend_names(ctx.boxes.subgrid_names(), i.id, s, lines, covered);
    if keeps_height {
        leave_height_open(&mut cs);
    }
    // Text far from the screen has no lines, so a trial somewhere else can lack some.
    // Its place was only a guess from the rows above it.
    let placed = parent.fragmentainer_block_size.is_some() || parent.keep_inline_extent.is_some();
    let kept = if dry {
        i.tried.and_then(|tried| {
            let is_in_place = !placed || (tried.abs_block_y - cs.abs_block_y).abs() <= 1.0;
            let trial = tried.trial?;
            let can_stay = keeps_height && is_in_place;
            ctx.can_settle(trial, can_stay).then_some(trial.fragment)
        })
    } else {
        // The dry pass accepted these trials, so they stay. Giving one up here would free what
        // was laid out since its mark, which includes later trials and finished items.
        i.tried
            .and_then(|tried| tried.trial.map(|trial| trial.fragment))
    };
    if dry && kept.is_none() {
        return None;
    }
    let frag = kept.unwrap_or_else(|| ctx.layout_child(i.id, &cs, &mut ExclusionSpace::new()));
    // A table is never smaller than its content, whatever size it gets here.
    let is_grid = ctx
        .boxes
        .get(i.id)
        .is_some_and(|node| node.kind == BoxKind::Grid);
    let laid = || {
        let rect = ctx.fragments.get(frag)?.border_rect;
        let (width, height) = (rect.width, rect.height);
        Some(PhysicalSize { width, height }.to_logical(mode))
    };
    let grid_size = if is_grid {
        laid()
    } else if is_table(ctx, i.id) {
        laid().map(|size| LogicalSize {
            inline: size.inline.max(wi + ii),
            block: size.block.max(hb + ib),
        })
    } else {
        None
    };
    drop(names);
    let block = hb + ib;
    let fallback = if central_baseline {
        block * 0.5
    } else if mode.is_vertical() {
        if mode.block_start_is_over() {
            block + bm[1]
        } else {
            -bm[0]
        }
    } else {
        block
    };
    let baseline = if orthogonal {
        fallback
    } else {
        ctx.measure_fragment(frag)
            .block_baseline(mode, false)
            .unwrap_or(fallback)
    };
    let last_baseline = if orthogonal {
        fallback
    } else {
        ctx.measure_fragment(frag)
            .block_baseline(mode, true)
            .unwrap_or(fallback)
    };
    let border_i = wi + ii;
    let inline_last = align_i == AlignValue::LastBaseline;
    let own = if orthogonal {
        ctx.measure_fragment(frag)
            .block_baseline(s.writing_mode, inline_last)
    } else {
        None
    };
    let (inline_end_group, inline_baseline) =
        inline_baseline_group(own, s.writing_mode, mode, dir, border_i, inline_last);
    let (laid_inline, laid_block, laid_x) = match grid_size {
        Some(size) => {
            let content = (size.inline - ii).max(0.0);
            let free = area.size.inline - ii - im[0] - im[1] - content;
            let x = si
                + mi[0]
                + if ic == 0 && !matches!(ja, AlignValue::Baseline | AlignValue::LastBaseline) {
                    align_offset(
                        ja,
                        free,
                        true,
                        ja_safe,
                        mode,
                        dir,
                        s.writing_mode,
                        s.direction,
                    )
                } else {
                    0.0
                };
            (size.inline, size.block, x)
        }
        None => (wi + ii, hb + ib, x),
    };
    let (rel_x, rel_y) = relative_offset(s, Some(ai), Some(ab), s.direction);
    Some(Laid {
        id: frag,
        row: i.y,
        last_row: i.y + i.row.span.max(1) - 1,
        area_end: sb + area.size.block,
        col: i.x,
        last_col: i.x + i.col.span.max(1) - 1,
        area_inline_end: si + area.size.inline,
        mode: s.writing_mode,
        direction: s.direction,
        inline: laid_inline,
        block: laid_block,
        padding: physical_edges(p),
        border: physical_edges(b),
        x: laid_x,
        y,
        im: mi,
        bm: mb,
        align_i,
        align_b: aa,
        baseline,
        last_baseline,
        inline_baseline,
        inline_end_group,
        rel_x,
        rel_y,
        auto_bm: bc > 0,
    })
}
