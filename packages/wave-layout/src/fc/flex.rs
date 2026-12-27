// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Flexbox sizing, wrapping, alignment, and fragment placement.

use crate::box_tree::BoxKind;
use crate::context::{ConstraintSpace, ExclusionSpace, OofCandidate, OofStaticPosition};
use crate::fc::block::{intrinsic_block_basis, orthogonal_fit, solve_auto_margins};
use crate::fc::probe::Trial;
use crate::fc::replaced_oof::compressed_control;
use crate::fc::LayoutCtx;
use crate::fragment::FragmentInit;
use crate::geometry::{
    Direction, IntrinsicSizes, LogicalEdges, LogicalPoint, LogicalRect, LogicalSize, PhysicalEdges,
    PhysicalRect, PhysicalSize, WritingMode,
};
use crate::sort::{ordered_i32, sort_keyed};
use crate::style_extract::{
    AlignValue, BoxSizing, BoxStyle, FlexDirection, FlexWrap, FloatSide, LengthPctAuto,
    OverflowMode, PositionKind,
};
use crate::{BoxId, FragmentId};

type Ctx<'a> = LayoutCtx<'a>;
type E4 = [f32; 4];
pub(crate) const EPS: f32 = 1e-4;

#[rustfmt::skip]
#[derive(Clone, Copy, Debug)]
pub(crate) struct Item {
    pub(crate) box_id: BoxId, pub(crate) pad: E4, pub(crate) border: E4, pub(crate) main_pb: f32, pub(crate) cross_pb: f32,
    pub(crate) main_margin: [Option<f32>; 2], pub(crate) cross_margin: [Option<f32>; 2],
    pub(crate) base: f32, pub(crate) hyp: f32, pub(crate) min_main: f32, pub(crate) max_main: f32, pub(crate) min_cross: f32, pub(crate) max_cross: f32,
    pub(crate) grow: f32, pub(crate) shrink: f32, pub(crate) target: f32, pub(crate) cross: f32, pub(crate) cross_prop: Option<f32>, pub(crate) ratio: Option<f32>,
    pub(crate) frag: Option<FragmentId>, pub(crate) frozen: bool, pub(crate) violation: f32, pub(crate) align_self: AlignValue,
    pub(crate) border_main: f32, pub(crate) border_cross: f32, pub(crate) baseline: f32, pub(crate) last_baseline: f32, pub(crate) cross_pre: f32,
    pub(crate) block_offset: f32, pub(crate) cross_auto: bool, pub(crate) main_definite: bool, pub(crate) ortho_cross: Option<f32>,
    pub(crate) tried: Tried, pub(crate) keeps_own: bool, pub(crate) waiting: (usize, usize),
}

/// What a trial layout at the height of the content found: the height of the border box, and where
/// it was. A trial that is still there can become the layout of the item.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Tried {
    own: Option<f32>,
    abs_block_y: f32,
    trial: Option<Trial>,
}

#[rustfmt::skip]
#[derive(Clone, Debug, Default)]
pub(crate) struct Line {
    pub(crate) start: usize, pub(crate) end: usize, pub(crate) cross: f32, pub(crate) origin: f32, pub(crate) baseline: f32, pub(crate) has_baseline: bool,
    pub(crate) last_baseline: f32, pub(crate) has_last_baseline: bool, pub(crate) main_size: f32, pub(crate) max_cross: f32,
}

/// Reusable per-container flex scratch buffers pooled on [`LayoutCtx`].
#[derive(Default)]
pub(crate) struct FlexScratch {
    child_ids: Vec<BoxId>,
    items: Vec<Item>,
    lines: Vec<Line>,
}

impl FlexScratch {
    /// Clear retained contents before reuse while keeping allocated capacity.
    pub(crate) fn clear(&mut self) {
        self.child_ids.clear();
        self.items.clear();
        self.lines.clear();
    }
}

#[rustfmt::skip]
pub(crate) struct Cfg<'a> {
    pub(crate) style: &'a BoxStyle, pub(crate) space: &'a ConstraintSpace, pub(crate) is_row: bool, pub(crate) main_reverse: bool,
    pub(crate) cross_reverse: bool, pub(crate) content_inline: f32, pub(crate) content_block: Option<f32>,
    pub(crate) content_origin_block: f32, pub(crate) main_gap: f32,
    /// The container itself is only grown, so percentages of its items have no height to refer to.
    pub(crate) is_grown: bool,
    /// The most the content box can be high, `INFINITY` without a limit.
    pub(crate) max_block: f32,
    /// A column trial stays put and as high as its content in a single-line column.
    pub(crate) column_trials: bool,
}

fn measure_space(
    space: &ConstraintSpace,
    pct_inline: f32,
    available_inline: f32,
) -> ConstraintSpace {
    let mut child = space.clone();
    child.pct_inline = Some(pct_inline);
    child.fixed_inline = Some(available_inline);
    child.available.inline = available_inline;
    child.orthogonal = false;
    child.ignore_preferred_inline = false;
    child.set_trim_start(false);
    child.set_trim_end(false);
    child
}

/// Measure the flex container's content-box min-content and max-content inline sizes.
#[rustfmt::skip]
pub fn measure_flex(ctx: &mut Ctx<'_>, box_id: BoxId, space: &ConstraintSpace) -> IntrinsicSizes {
    let boxes = ctx.boxes;
    let Some(container) = boxes.get(box_id) else { return IntrinsicSizes::default() };
    let style = boxes.style_by_id(container.style_id);
    let is_row = matches!(style.flex_direction(), FlexDirection::Row | FlexDirection::RowReverse);
    let vertical = style.writing_mode.is_vertical();
    let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
    let gap = if is_row { style.column_gap().resolve(basis) } else { style.row_gap().resolve(basis) }.max(0.0);
    let block_style = if vertical { style.width } else { style.height };
    let block_basis = block_style.resolve(space.pct_block).or_else(|| space.used_block);
    let (cpad, cborder) = (
        style.padding().map(|v| v.resolve(basis).max(0.0)),
        style.border.map(|v| v.max(0.0)),
    );
    let block_sides = if vertical { [1, 3] } else { [0, 2] };
    let own_block = if space.writing_mode.is_vertical() == vertical {
        let block_pb = block_sides.map(|side| cpad[side] + cborder[side]).iter().sum();
        intrinsic_block_basis(container.kind, style, space, block_pb, style.writing_mode)
    } else { None };
    let (mut min, mut max, mut count) = (0.0f32, 0.0f32, 0usize);
    let (mut line_used, mut line_min, mut line_max, mut has_line) = (0.0f32, 0.0f32, 0.0f32, false);
    for child in boxes.children(box_id) {
        let Some(node) = boxes.get(child) else { continue };
        let s = boxes.style_by_id(node.style_id);
        if is_oof(s) { continue; }
        let (pad, border) = (s.padding().map(|v| v.resolve(basis).max(0.0)), s.border.map(|v| v.max(0.0)));
        let margin = s.margin.map(|v| resolve_len(v, Some(basis)).unwrap_or(0.0));
        let (inline_pb, inline_m) = (pad[1] + pad[3] + border[1] + border[3], margin[1] + margin[3]);
        let mut child_space = space.clone();
        child_space.pct_inline = None;
        child_space.orthogonal = false;
        child_space.ignore_preferred_inline = false;
        child_space.set_trim_start(false);
        child_space.set_trim_end(false);
        let stretched = if is_row {
            let cross_pb = block_sides.map(|side| pad[side] + border[side]).iter().sum();
            let cross_margin = block_sides.map(|side| resolve_len(s.margin[side], Some(basis)));
            stretched_row_cross(style, s, own_block, cross_pb, cross_margin)
        } else { None };
        set_item_block_basis(&mut child_space, node.kind, s, own_block, stretched);
        let intrinsic = ctx.measure_intrinsic(child, &child_space);
        let (child_inline, child_min, child_max) = if vertical {
            (s.height, s.min_height(), s.max_height())
        } else {
            (s.width, s.min_width(), s.max_width())
        };
        let min_w = resolve_box(child_min, Some(basis), inline_pb, s.box_sizing)
            .or_else(|| child_min.is_auto_basis_calc().then(|| child_min.calc_size_auto(0.0, inline_pb, s.box_sizing, Some(basis))));
        // A percentage maximum has nothing to refer to while the container is measured.
        let max_w = (if node.kind == BoxKind::Replaced && boxes.meta_of(node).is_form_control {
            non_pct_box(child_max, Some(basis), inline_pb, s.box_sizing)
        } else {
            resolve_box(child_max, Some(basis), inline_pb, s.box_sizing)
        })
            .or_else(|| child_max.is_auto_basis_calc().then(|| child_max.calc_size_auto(f32::INFINITY, inline_pb, s.box_sizing, Some(basis))));
        let explicit = non_pct_box(child_inline, Some(basis), inline_pb, s.box_sizing);
        let flex_basis = if is_row && s.flex_basis().is_auto_basis_calc() {
            let own = non_pct_box(child_inline, Some(basis), inline_pb, s.box_sizing);
            let auto = own.unwrap_or(intrinsic.max_content.max(0.0));
            Some(s.flex_basis().calc_size_auto(auto, inline_pb, s.box_sizing, Some(basis)))
        } else if is_row && s.flex_shrink() == 0.0 {
            non_pct_box(s.flex_basis(), Some(basis), inline_pb, s.box_sizing)
        } else { None };
        let preferred = flex_basis.or(explicit);
        let is_table = matches!(node.kind, BoxKind::Table | BoxKind::AnonymousTableWrapper);
        let table_floor = if is_table { intrinsic.min_content.max(0.0) } else { 0.0 };
        let lo_min = min_w.unwrap_or(0.0).max(table_floor);
        let hi_max = max_w.unwrap_or(f32::INFINITY).max(lo_min);
        let compressed = compressed_control(boxes, node, child_inline, inline_pb, s.box_sizing);
        let content_lo = compressed.unwrap_or(intrinsic.min_content.max(0.0));
        let content_hi = if boxes.meta_of(node).is_color_input {
            compressed.unwrap_or(intrinsic.max_content.max(0.0))
        } else {
            intrinsic.max_content.max(0.0)
        };
        let lo = preferred.unwrap_or(content_lo).max(lo_min).min(hi_max);
        let hi = preferred.unwrap_or(content_hi).max(lo).max(lo_min).min(hi_max);
        let (outer_lo, outer_hi) = (lo + inline_pb + inline_m, hi + inline_pb + inline_m);
        if is_row {
            min = if style.flex_wrap() == FlexWrap::NoWrap { min + outer_lo } else { min.max(outer_lo) };
            max += outer_hi;
        } else if style.flex_wrap() != FlexWrap::NoWrap && block_basis.is_some() {
            let block_pb = pad[0] + pad[2] + border[0] + border[2];
            let block_m = margin[0] + margin[2];
            let main_prop = non_pct_box(s.height, block_basis, block_pb, s.box_sizing);
            let main_basis = non_pct_box(s.flex_basis(), block_basis, block_pb, s.box_sizing).or(main_prop).unwrap_or(0.0);
            let main_outer = (main_basis + block_pb + block_m).max(0.0);
            let limit = block_basis.map_or(0.0, |v| (box_border_size(style, v.max(0.0), block_pb) - block_pb).max(0.0));
            if has_line && line_used + gap + main_outer > limit + EPS {
                min += line_min;
                max += line_max;
                line_min = 0.0;
                line_max = 0.0;
                line_used = 0.0;
            }
            if has_line { line_used += gap; }
            line_used += main_outer;
            line_min = line_min.max(outer_lo);
            line_max = line_max.max(outer_hi);
            has_line = true;
        } else {
            min = min.max(outer_lo);
            max = max.max(outer_hi);
        }
        count += 1;
    }
    if !is_row && has_line {
        min += line_min;
        max += line_max;
    }
    if is_row && count > 1 {
        if style.flex_wrap() == FlexWrap::NoWrap { min += gap * (count - 1) as f32; }
        max += gap * (count - 1) as f32;
    }
    if style.has_inline_size_containment() {
        let intrinsic = style.contain_intrinsic_inline(style.writing_mode);
        min = intrinsic;
        max = intrinsic;
    }
    let inline_pb = cpad[1] + cpad[3] + cborder[1] + cborder[3];
    let (inline_style, min_inline, max_inline) = if style.writing_mode.is_vertical() {
        (style.height, style.min_height(), style.max_height())
    } else {
        (style.width, style.min_width(), style.max_width())
    };
    let explicit = if space.ignore_preferred_inline || (inline_style.has_percentage() && !inline_style.is_auto_basis_calc()) {
        None
    } else {
        resolve_box(inline_style, Some(basis), inline_pb, style.box_sizing)
    };
    let auto_limit = |value: LengthPctAuto, auto_content: f32| {
        resolve_box(value, Some(basis), inline_pb, style.box_sizing)
            .or_else(|| value.is_auto_basis_calc().then(|| value.calc_size_auto(auto_content, inline_pb, style.box_sizing, Some(basis))))
    };
    let min_w = if min_inline.has_percentage() && !min_inline.is_auto_basis_calc() {
        0.0
    } else {
        auto_limit(min_inline, 0.0).unwrap_or(0.0).max(0.0)
    };
    let max_w = if max_inline.has_percentage() && !max_inline.is_auto_basis_calc() {
        f32::INFINITY
    } else {
        auto_limit(max_inline, f32::INFINITY).unwrap_or(f32::INFINITY)
    }
    .max(min_w);
    let (mut min, mut max) = match explicit {
        Some(width) => (width, width),
        None if !space.ignore_preferred_inline && inline_style.is_auto_basis_calc() => {
            let min_content = min.max(0.0);
            let max_content = max.max(min);
            (
                inline_style.calc_size_auto(min_content, inline_pb, style.box_sizing, Some(basis)),
                inline_style.calc_size_auto(max_content, inline_pb, style.box_sizing, Some(basis)),
            )
        }
        None => (min.max(0.0), max.max(min).max(0.0)),
    };
    min = min.max(min_w).min(max_w).max(0.0);
    max = max.max(min).max(min_w).min(max_w).max(min);
    IntrinsicSizes { min_content: min, max_content: max }
}

#[rustfmt::skip]
pub(crate) fn non_pct_box(value: LengthPctAuto, basis: Option<f32>, pb: f32, sizing: BoxSizing) -> Option<f32> {
    if matches!(value, LengthPctAuto::Percent(_)) || matches!(value, LengthPctAuto::Calc { pct, .. } if pct != 0.0) {
        return None;
    }
    resolve_box(value, basis, pb, sizing)
}

/// The container's own `aspect-ratio`, between its content box sizes.
#[rustfmt::skip]
struct OwnRatio { ratio: f32, edges: (f32, f32), vertical: bool, border_box: bool }

#[rustfmt::skip]
impl OwnRatio {
    fn inline_of(&self, block: f32) -> f32 {
        super::block::ratio_inline_from_block(self.ratio, block, self.edges.0, self.edges.1, self.vertical, self.border_box)
    }

    fn block_of(&self, inline: f32) -> f32 {
        super::block::ratio_block_from_inline(self.ratio, inline, self.edges.0, self.edges.1, self.vertical, self.border_box)
    }
}

fn own_ratio(style: &BoxStyle, edges: (f32, f32)) -> Option<OwnRatio> {
    let ratio = style.aspect_ratio().filter(|r| r.is_finite() && *r > 0.0)?;
    let (vertical, border_box) = (
        style.writing_mode.is_vertical(),
        super::block::ratio_border_box(style),
    );
    Some(OwnRatio {
        ratio,
        edges,
        vertical,
        border_box,
    })
}

/// Lay out a flex container and its in-flow children into fragments.
#[rustfmt::skip]
#[cfg_attr(hotpath_wasm, hotpath::measure)]
pub fn layout_flex(ctx: &mut Ctx<'_>, box_id: BoxId, space: &ConstraintSpace) -> FragmentId {
    let boxes = ctx.boxes;
    let Some(container) = boxes.get(box_id) else { return ctx.layout_child(box_id, space, &mut ExclusionSpace::new()) };
    let style = boxes.style_by_id(container.style_id);
    let content_sized = space.content_sized_box(box_id, style);
    let (style, space) = content_sized.as_deref().map_or((style, space), |own| (&own.0, &own.1));
    let limited = ctx.own_limits(box_id, style, space);
    let style = limited.as_deref().unwrap_or(style);
    let oof_mark = ctx.oof_candidates.len();
    let (is_row, main_reverse) = (
        matches!(style.flex_direction(), FlexDirection::Row | FlexDirection::RowReverse),
        matches!(style.flex_direction(), FlexDirection::RowReverse | FlexDirection::ColumnReverse),
    );
    let (cross_reverse, (mode, dir)) = (
        style.flex_wrap() == FlexWrap::WrapReverse,
        super::block::root_effective_mode_dir(ctx, box_id, style),
    );
    // The root takes its writing mode from the body, so every read below must see that one.
    let effective_style;
    let style = if mode != style.writing_mode || dir != style.direction {
        effective_style = { let mut own = style.clone(); own.writing_mode = mode; own.direction = dir; own };
        &effective_style
    } else { style };
    let local_space;
    let space = if space.writing_mode != mode || space.direction != dir {
        local_space = super::block::reproject_space(space, mode, dir);
        &local_space
    } else { space };
    let vertical = mode.is_vertical();
    let inline_style = if vertical { style.height } else { style.width };
    let block_style = if vertical { style.width } else { style.height };
    let min_inline_style = if vertical { style.min_height() } else { style.min_width() };
    let max_inline_style = if vertical { style.max_height() } else { style.max_width() };
    let min_block_style = if vertical { style.min_width() } else { style.min_height() };
    let max_block_style = if vertical { style.max_width() } else { style.max_height() };
    let inline_basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
    let (padding, border) = (style.padding().map(|v| v.resolve(inline_basis).max(0.0)), style.border.map(|v| v.max(0.0)));
    let margin_raw = style.margin.map(|v| resolve_len(v, Some(inline_basis)));
    let mut margin = margin_raw.map(|v| v.unwrap_or(0.0));
    let (pad_log, border_log) = (logical_f32(padding, mode, dir), logical_f32(border, mode, dir));
    let (pb_inline, pb_block) = (padding[1] + padding[3] + border[1] + border[3], padding[0] + padding[2] + border[0] + border[2]);
    // A parent that fixes the inline size has applied the width and its limits already. Only a grid
    // that measures its rows skips the limits, so those without a percentage still count here.
    let own_limit = |value: LengthPctAuto, auto_content: f32| {
        let applied = space.used_inline.is_some() && value.has_percentage();
        if applied {
            None
        } else {
            value.resolve(Some(inline_basis))
                .or_else(|| value.is_auto_basis_calc().then(|| value.calc_size_auto(auto_content, pb_inline, style.box_sizing, Some(inline_basis))))
        }
    };
    let (min_inline, max_inline) = (
        own_limit(min_inline_style, 0.0).map(|v| box_border_size(style, v.max(0.0), pb_inline)),
        own_limit(max_inline_style, f32::INFINITY).map(|v| box_border_size(style, v.max(0.0), pb_inline)),
    );
    let intrinsic_inline = inline_style.is_intrinsic_size()
        || (inline_style.is_auto_sizing() && (space.orthogonal || super::block::fits_content(ctx, box_id, space)));
    let measured_inline = (intrinsic_inline && space.used_inline.is_none())
        .then(|| ctx.measure_for_width(box_id, space, inline_style));
    // A parent that fixes the block size has applied the height and its limits already. It may pass
    // that size as `pct_block` too, so percentages resolved here would count twice.
    let own_block = |value: LengthPctAuto, auto_content: f32| {
        if space.used_block.is_some() {
            None
        } else {
            value.resolve(space.pct_block)
                .or_else(|| value.is_auto_basis_calc().then(|| value.calc_size_auto(auto_content, pb_block, style.box_sizing, space.pct_block)))
        }
    };
    let (min_block, max_block) = (
        own_block(min_block_style, 0.0).map(|v| box_border_size(style, v.max(0.0), pb_block)),
        own_block(max_block_style, f32::INFINITY).map(|v| box_border_size(style, v.max(0.0), pb_block)),
    );
    let style_content_block = if block_style.is_auto_basis_calc() {
        None
    } else {
        own_block(block_style, 0.0).map(|v| {
            let border = box_border_size(style, v.max(0.0), pb_block);
            (clamp_border(border, min_block, max_block, pb_block) - pb_block).max(0.0)
        })
    };
    let definite_from_space = if space.definite_block { space.pct_block.or(space.fixed_block) } else { None };
    let given_block = style_content_block
        .or_else(|| space.used_block.map(|v| v.max(0.0)))
        .or_else(|| definite_from_space.map(|v| v.max(0.0)));
    let (min_block_content, max_block_content) = (
        min_block.map(|v| (v - pb_block).max(0.0)).unwrap_or(0.0),
        max_block.map(|v| (v - pb_block).max(0.0)).unwrap_or(f32::INFINITY),
    );
    let ratio = if content_sized.is_none() { own_ratio(style, (pb_inline, pb_block)) } else { None };
    let auto_content_inline = (inline_basis - margin[1] - margin[3] - pb_inline).max(0.0);
    let content_inline_pre = if let Some(used) = space.used_inline {
        used.max(0.0)
    } else if let Some(value) = inline_style.resolve(Some(inline_basis)) {
        box_border_size(style, value.max(0.0), pb_inline) - pb_inline
    } else if let Some(sizes) = measured_inline {
        if inline_style.is_auto_basis_calc() {
            let auto = sizes.max_content.min(auto_content_inline).max(sizes.min_content);
            inline_style.calc_size_auto(auto, pb_inline, style.box_sizing, Some(inline_basis))
        } else {
            match inline_style {
                LengthPctAuto::MinContent => sizes.min_content,
                LengthPctAuto::MaxContent => sizes.max_content,
                LengthPctAuto::CalcSize { .. } => inline_style.calc_size_basis(sizes.min_content, sizes.max_content, auto_content_inline, Some(inline_basis)).unwrap_or(auto_content_inline),
                _ => sizes.max_content.min(auto_content_inline).max(sizes.min_content),
            }
        }.max(0.0)
    } else {
        inline_style.calc_size_auto(auto_content_inline, pb_inline, style.box_sizing, Some(inline_basis))
    };
    let content_inline_pre = match (&ratio, given_block) {
        (Some(_), _) if space.used_inline.is_some() || !inline_style.is_auto_sizing() => content_inline_pre,
        (Some(ratio), Some(block)) => {
            let shows_overflow = matches!(if vertical { style.overflow_y } else { style.overflow_x }, OverflowMode::Visible | OverflowMode::Clip);
            let least = if shows_overflow && min_inline_style.is_auto_sizing() { measure_flex(ctx, box_id, space).min_content } else { 0.0 };
            ratio.inline_of(block).max(least)
        }
        (Some(ratio), None) => {
            let least = if min_block_content > 0.0 { ratio.inline_of(min_block_content) } else { 0.0 };
            let most = if max_block_content.is_finite() { ratio.inline_of(max_block_content) } else { f32::INFINITY };
            content_inline_pre.min(most).max(least)
        }
        (None, _) => content_inline_pre,
    };
    let border_inline = clamp_border(content_inline_pre + pb_inline, min_inline, max_inline, pb_inline);
    if space.used_inline.is_none() {
        let margin_log = logical_margins(margin_raw, mode, dir);
        if margin_log[0].is_none() || margin_log[1].is_none() {
            let free = inline_basis - border_inline - margin_log[0].unwrap_or(0.0) - margin_log[1].unwrap_or(0.0);
            let (start, end) = solve_auto_margins(margin_log[0], margin_log[1], free, dir);
            let phys = LogicalEdges { inline_start: start, inline_end: end, block_start: margin_log[2].unwrap_or(0.0), block_end: margin_log[3].unwrap_or(0.0) }.to_physical(mode, dir);
            margin = [phys.top, phys.right, phys.bottom, phys.left];
        }
    }
    let content_inline = (border_inline - pb_inline).max(0.0);
    let content_block_explicit = given_block.or_else(|| {
        let mut block = ratio.as_ref()?.block_of(content_inline);
        let shows_overflow = matches!(if vertical { style.overflow_x } else { style.overflow_y }, OverflowMode::Visible | OverflowMode::Clip);
        if shows_overflow && min_block_style.is_auto_sizing() {
            let mut space = ConstraintSpace { used_inline: Some(content_inline), ..space.clone() };
            space.set_content_sized(Some(box_id));
            block = block.max(ctx.probe(box_id, &space).block_size(mode) - pb_block);
        }
        Some(block.min(max_block_content).max(min_block_content))
    });
    let block_avail = content_block_explicit.unwrap_or(0.0);
    let main_gap = if is_row { style.column_gap().resolve(content_inline) } else { style.row_gap().resolve(block_avail) }.max(0.0);
    let cross_gap = if is_row { style.row_gap().resolve(block_avail) } else { style.column_gap().resolve(content_inline) }.max(0.0);
    let (content_origin_inline, content_origin_block) = (border_log[0] + pad_log[0], border_log[2] + pad_log[2]);
    let cfg = Cfg {
        style, space, is_row, main_reverse, cross_reverse, content_inline,
        content_block: content_block_explicit, content_origin_block, main_gap,
        is_grown: space.grown_box == Some(box_id), max_block: max_block_content,
        column_trials: !is_row && !main_reverse && style.flex_wrap() == FlexWrap::NoWrap
            && !block_style.is_auto_basis_calc(),
    };
    let mut scratch = ctx.take_flex_scratch();
    let FlexScratch { child_ids, items, lines } = &mut scratch;
    let mut oof_entries: Vec<(usize, BoxId)> = Vec::new();
    for child in boxes.children(box_id) {
        let Some(node) = boxes.get(child) else { continue };
        let child_style = boxes.style_by_id(node.style_id);
        if is_oof(child_style) {
            let index = ctx.oof_candidates.len();
            ctx.oof_candidates.push(OofCandidate::new(child, OofStaticPosition::default(), child_style.position == PositionKind::Fixed));
            oof_entries.push((index, child));
        } else { child_ids.push(child); }
    }
    sort_keyed(child_ids, &mut |&id| {
        (ordered_i32(boxes.style(id).map_or(0, |s| s.order())), 0)
    });
    items.reserve(child_ids.len());
    let mut running_col_y = 0.0f32;
    for child in child_ids.iter().copied() { resolve_item(ctx, child, &cfg, &mut running_col_y, items); }
    let (container_main_definite, container_main) = (is_row || content_block_explicit.is_some(), if is_row { content_inline } else { content_block_explicit.unwrap_or(0.0) });
    let wrap_limit = if container_main_definite { container_main } else { max_block_content };
    build_lines(&items[..], style.flex_wrap(), wrap_limit.is_finite(), wrap_limit, main_gap, lines);
    // Every line of an auto-height column flexes to the container's height, set by the longest.
    let line_main = if container_main_definite { container_main } else {
        let longest = lines.iter().map(|l| line_hyp_extent(&items[..], l.start, l.end, main_gap)).fold(0.0, f32::max);
        let longest = block_style.calc_size_auto(longest, pb_block, style.box_sizing, space.pct_block);
        clamp_size(longest, min_block_content, max_block_content)
    };
    for line in lines.iter_mut() {
        line.main_size = line_main;
        flex_line(items, line.start, line.end, line_main, main_gap);
    }
    if !is_row {
        for item in items.iter_mut() { keep_column_height(ctx, &cfg, item); }
    }
    let column_block = if is_row { 0.0 } else {
        let auto_block = lines.iter().map(|l| line_extent(&items[..], l.start, l.end, main_gap)).fold(0.0, f32::max);
        let auto_block = block_style.calc_size_auto(auto_block, pb_block, style.box_sizing, space.pct_block);
        clamp_size(content_block_explicit.unwrap_or(auto_block), min_block_content, max_block_content)
    };
    if !container_main_definite { for line in lines.iter_mut() { line.main_size = column_block; } }
    if !is_row {
        assign_column_offsets(items, &lines[..], (style.justify_content(), style.justify_content_safe()), column_block, main_gap, main_reverse, style.writing_mode, style.direction);
    }
    let mut waiting = if is_row { Vec::new() } else { settle_trials(ctx, &cfg, items) };
    // The only line of a row with a height is as high as the row. How high a stretched item would
    // like to be changes nothing then, and a trial layout for that would do all of it twice.
    let has_one_line = is_row && style.flex_wrap() == FlexWrap::NoWrap;
    let row_height = content_block_explicit.filter(|_| has_one_line);
    let tried_last = if has_one_line && row_height.is_none() { largest_stretched_item(ctx, &cfg, items) } else { None };
    let mut exclusions = ExclusionSpace::new();
    let row_advance = is_row && !cross_reverse && row_line_advance_safe(style.align_content(), content_block_explicit, max_block_content, style.writing_mode, style.direction);
    let mut line_cursor = 0.0f32;
    for line in lines.iter_mut() {
        let line_y = if is_row && row_advance { line_cursor } else { 0.0 };
        // Nothing may be laid out after a trial that is to stay. So the item that would cost most
        // to lay out again comes last.
        let others = (line.start..line.end).filter(|&index| Some(index) != tried_last);
        for index in others.chain(tried_last) {
            let item = &mut items[index];
            let base_abs = space.abs_block_y + content_origin_block + if is_row {
                line_y + item.cross_margin[0].unwrap_or(0.0).min(0.0)
            } else {
                item.block_offset
            };
            let mut deferred_stretch = false;
            let align = effective_align(item.align_self, style.align_items());
            let stretchable = align == AlignValue::Stretch && item.cross_auto
                && item.cross_margin[0].is_some() && item.cross_margin[1].is_some();
            if is_row {
                floor_table_cross(ctx, &cfg, item, stretchable, base_abs);
                limit_row_cross(ctx, &cfg, item, base_abs);
            }
            let cross = if let Some(value) = item.cross_prop { value }
            else if let Some(value) = item.ortho_cross {
                if stretchable { deferred_stretch = true; }
                value
            } else if let Some(ratio) = item.ratio {
                if stretchable { deferred_stretch = true; }
                if is_row { item.target / ratio } else { item.target * ratio }
            } else if is_row {
                let mut cs = item_child_space(ctx, &cfg, item.box_id, item.target, 0.0, false);
                cs.abs_block_y = base_abs;
                apply_cross_percentages(ctx, &cfg, item, &mut cs);
                if let Some(height) = row_height.filter(|_| stretchable) {
                    deferred_stretch = true;
                    (height - item.cross_pb - margin_sum(item.cross_margin)).max(0.0)
                } else if stretchable {
                    deferred_stretch = true;
                    item.tried = try_item(ctx, item.box_id, &cs, Some(index) == tried_last);
                    (item.tried.own.unwrap_or(0.0) - item.cross_pb).max(0.0)
                } else {
                    let frag = ensure_frag(ctx, item, &cs, &mut exclusions);
                    let cross_border = ctx.fragments.get(frag).map_or(0.0, |f| {
                        if mode.is_vertical() { f.border_rect.width } else { f.border_rect.height }
                    });
                    (cross_border - item.cross_pb).max(0.0)
                }
            } else {
                if stretchable { deferred_stretch = true; }
                item.cross_pre
            };
            item.cross = clamp_size(cross, item.min_cross, item.max_cross);
            item.border_cross = item.cross + item.cross_pb;
            if let Some(own) = item.tried.own.filter(|_| is_row && item.cross == cross) { item.border_cross = own; }
            if !deferred_stretch { wait_again(ctx, &waiting, item); }
            if item.frag.is_none() && !deferred_stretch {
                let known = if is_row { true } else { content_block_explicit.is_some() || item.main_definite || (item.target - item.base).abs() > EPS };
                let (inline, block) = if is_row { (item.target, item.cross) } else { (item.cross, item.target) };
                let mut cs = final_space(ctx, &cfg, item, inline, block, known);
                cs.abs_block_y = base_abs;
                if !is_row && known && !item.keeps_own { cs.definite_block = cs.grown_box.is_none(); }
                ensure_frag(ctx, item, &cs, &mut exclusions);
            }
            let raw = item.frag.and_then(|frag| ctx.measure_fragment(frag).block_baseline(mode, false)).unwrap_or(item.border_cross);
            item.baseline = (if is_row && cross_reverse { item.border_cross - raw } else { raw }).max(0.0);
            let raw_last = item.frag.and_then(|frag| ctx.measure_fragment(frag).block_baseline(mode, true)).unwrap_or(item.border_cross);
            item.last_baseline = (if is_row && cross_reverse { item.border_cross - raw_last } else { raw_last }).max(0.0);
        }
        let (mut outer, mut baseline, mut descent, mut has_baseline) = (0.0f32, 0.0f32, f32::NEG_INFINITY, false);
        let (mut last_baseline, mut last_descent, mut has_last_baseline) = (0.0f32, f32::NEG_INFINITY, false);
        for item in &items[line.start..line.end] {
            let total = item.border_cross + margin_sum(item.cross_margin);
            outer = outer.max(total);
            let align = effective_align(item.align_self, style.align_items());
            if !is_row || !aligns_by_baseline(item, align) { continue; }
            let margin_start = item.cross_margin[0].unwrap_or(0.0);
            if align == AlignValue::Baseline {
                has_baseline = true;
                let base = margin_start + item.baseline;
                baseline = baseline.max(base);
                descent = descent.max(total - base);
            } else {
                has_last_baseline = true;
                let base = margin_start + item.last_baseline;
                last_baseline = last_baseline.max(base);
                last_descent = last_descent.max(total - base);
            }
        }
        line.max_cross = outer;
        let mut line_cross = outer;
        if has_baseline { line_cross = line_cross.max(baseline + descent); }
        if has_last_baseline { line_cross = line_cross.max(last_baseline + last_descent); }
        line.cross = line_cross;
        (line.baseline, line.has_baseline) = (baseline, has_baseline);
        (line.last_baseline, line.has_last_baseline) = (last_baseline, has_last_baseline);
        if is_row { line_cursor += line.cross + cross_gap; }
    }
    let content_block = if is_row {
        let auto_block = lines.iter().map(|l| l.cross).sum::<f32>() + cross_gap * lines.len().saturating_sub(1) as f32;
        let auto_block = block_style.calc_size_auto(auto_block, pb_block, style.box_sizing, space.pct_block);
        clamp_size(content_block_explicit.unwrap_or(auto_block), min_block_content, max_block_content)
    } else { column_block };
    if lines.len() == 1 && style.flex_wrap() == FlexWrap::NoWrap {
        lines[0].cross = if is_row { content_block } else { content_inline };
    }
    let container_cross = if is_row { content_block } else { content_inline };
    let cross_ctx = AxisCtx { is_inline: !is_row, reverse: cross_reverse, mode: style.writing_mode, dir: style.direction, item_mode: style.writing_mode, item_dir: style.direction };
    align_lines(lines, (style.align_content(), style.align_content_safe()), container_cross, cross_gap, style.flex_wrap(), cross_ctx);
    for line in lines.iter() {
        for item in &mut items[line.start..line.end] {
            let align = effective_align(item.align_self, style.align_items());
            let has_auto = item.cross_margin[0].is_none() || item.cross_margin[1].is_none();
            if align == AlignValue::Stretch && item.cross_auto && !has_auto {
                if is_row { item.keeps_own = keeps_row_height(ctx, &cfg, item, line.cross); }
                if is_row && item.keeps_own { continue; }
                let content = (line.cross - item.cross_pb - margin_sum(item.cross_margin)).max(0.0);
                let content = ctx.boxes.style(item.box_id).map_or(content, |s| {
                    let cross_style = if is_row != vertical { s.height } else { s.width };
                    let cross_basis = if is_row { cfg.content_block } else { Some(cfg.content_inline) };
                    cross_style.calc_size_auto(content, item.cross_pb, s.box_sizing, cross_basis)
                });
                item.cross = clamp_size(content, item.min_cross, item.max_cross);
                item.border_cross = item.cross + item.cross_pb;
            }
        }
    }
    if is_row { waiting = settle_trials(ctx, &cfg, items); }
    for line in lines.iter() {
        for item in &mut items[line.start..line.end] {
            wait_again(ctx, &waiting, item);
            if item.frag.is_some() { continue; }
            let base_abs = space.abs_block_y + content_origin_block + if is_row {
                line.origin + item.cross_margin[0].unwrap_or(0.0).min(0.0)
            } else {
                item.block_offset
            };
            let known = if is_row { true } else { content_block_explicit.is_some() || item.main_definite || (item.target - item.base).abs() > EPS };
            let (inline, block) = if is_row { (item.target, item.cross) } else { (item.cross, item.target) };
            let mut cs = final_space(ctx, &cfg, item, inline, block, known);
            cs.definite_block = known && !item.keeps_own && cs.grown_box.is_none();
            cs.abs_block_y = base_abs;
            let frag = ctx.layout_child(item.box_id, &cs, &mut exclusions);
            item.frag = Some(frag);
        }
    }
    let container_main_size = if is_row { content_inline } else { content_block };
    let border_block = if style.has_size_containment() && block_style.is_auto_sizing() {
        pb_block + style.contain_intrinsic_block(style.writing_mode)
    } else {
        content_block + pb_block
    };
    let container_phys = LogicalSize { inline: border_inline, block: border_block }.to_physical(mode);
    let border_rect = rect(0.0, 0.0, container_phys.width, container_phys.height);
    let container_frag = ctx.fragments.alloc_fragment(
        FragmentInit::new(box_id, container.node_id, border_rect)
            .padding(pe(padding))
            .border(pe(border))
            .margin(pe(margin))
            .z_index(style.z_index())
            .stacking_context(ctx.creates_stacking_context(box_id))
            .positioned(style.position != PositionKind::Static)
            .float(matches!(style.float, FloatSide::Left | FloatSide::Right) && !is_oof(style))
            .clips_overflow(!matches!(style.overflow_x, OverflowMode::Visible) || !matches!(style.overflow_y, OverflowMode::Visible) || style.clips_paint_contain()),
    );
    let scroll_end = crate::fc::ScrollEnd::new(style, padding[1], padding[2]);
    let (mut ink, mut max_x, mut max_y) = (border_rect, 0.0f32, 0.0f32);
    let (mut min_x, mut min_y) = (0.0f32, 0.0f32);
    let (mut first_baseline, mut last_baseline): (Option<f32>, Option<f32>) = (None, None);
    let mut fallback_baseline: Option<f32> = None;
    for (line_index, line) in lines.iter().enumerate() {
        let gaps = main_gap * (line.end - line.start).saturating_sub(1) as f32;
        let used_main = (line.start..line.end).map(|i| items[i].border_main + margin_sum(items[i].main_margin)).sum::<f32>() + gaps;
        let mut free_main = line.main_size - used_main;
        let auto_main: usize = (line.start..line.end).map(|i| items[i].main_margin.iter().filter(|m| m.is_none()).count()).sum();
        let share_main = if auto_main > 0 && free_main > 0.0 { free_main / auto_main as f32 } else { 0.0 };
        if auto_main > 0 && free_main > 0.0 { free_main = 0.0; }
        let main_ctx = AxisCtx { is_inline: is_row, reverse: main_reverse, mode: style.writing_mode, dir: style.direction, item_mode: style.writing_mode, item_dir: style.direction };
        let (justify_offset, justify_extra) = justify((style.justify_content(), style.justify_content_safe()), free_main, line.end - line.start, main_ctx);
        let mut cursor = justify_offset;
        for item in &mut items[line.start..line.end] {
            let (main_start, main_end) = (item.main_margin[0].unwrap_or(share_main), item.main_margin[1].unwrap_or(share_main));
            cursor += main_start;
            let main_coord = cursor;
            cursor += item.border_main + main_end + main_gap + justify_extra;
            let align = effective_align(item.align_self, style.align_items());
            let free_cross = line.cross - (item.border_cross + margin_sum(item.cross_margin));
            let auto_cross = item.cross_margin.iter().filter(|m| m.is_none()).count();
            let share_cross = if auto_cross > 0 && free_cross > 0.0 { free_cross / auto_cross as f32 } else { 0.0 };
            let (cross_start, cross_end) = (item.cross_margin[0].unwrap_or(share_cross), item.cross_margin[1].unwrap_or(share_cross));
            let (item_mode, item_dir) = ctx.boxes.style(item.box_id).map_or((style.writing_mode, style.direction), |s| (s.writing_mode, s.direction));
            let cross_ctx = AxisCtx { is_inline: !is_row, reverse: cross_reverse, mode: style.writing_mode, dir: style.direction, item_mode, item_dir };
            let (line_base, item_base, has_base) = match align {
                AlignValue::Baseline if is_row => (line.baseline, item.baseline, line.has_baseline),
                AlignValue::LastBaseline if is_row => (line.last_baseline, item.last_baseline, line.has_last_baseline),
                AlignValue::Baseline | AlignValue::LastBaseline => {
                    let outer = item.border_cross + margin_sum(item.cross_margin);
                    let widest = line.cross - line.max_cross;
                    let rtl = (dir == Direction::Rtl) != cross_reverse;
                    let offset = match (align == AlignValue::LastBaseline, rtl) {
                        (false, false) => 0.0,
                        (false, true) => line.max_cross - outer,
                        (true, false) => widest,
                        (true, true) => line.cross - outer,
                    };
                    (offset, 0.0, true)
                }
                _ => (0.0, 0.0, false),
            };
            let local = if auto_cross > 0 { 0.0 } else {
                let is_safe = ctx.boxes.style(item.box_id).is_some_and(|own| aligns_safely(own, style));
                align_offset((align, is_safe), free_cross, line_base, cross_start, item_base, has_base, cross_ctx)
            };
            let cross_coord = line.origin + local + cross_start;
            let main_logical = if main_reverse { container_main_size - (main_coord + item.border_main) } else { main_coord };
            let cross_logical = if cross_reverse { container_cross - (cross_coord + item.border_cross) } else { cross_coord };
            let (inline_pos, block_pos, inline_size, block_size) = if is_row {
                (main_logical, cross_logical, item.border_main, item.border_cross)
            } else { (cross_logical, main_logical, item.border_cross, item.border_main) };
            let logical = LogicalRect {
                origin: LogicalPoint { inline: content_origin_inline + inline_pos, block: content_origin_block + block_pos },
                size: LogicalSize { inline: inline_size, block: block_size },
            };
            let target = logical.to_physical(container_phys, mode, dir);
            let (rel_x, rel_y) = ctx.boxes.style(item.box_id).map_or((0.0, 0.0), |s| {
                relative_offset(s, content_inline, content_block_explicit)
            });
            let target = PhysicalRect { x: target.x + rel_x, y: target.y + rel_y, ..target };
            let main_l = if main_reverse { [main_end, main_start] } else { [main_start, main_end] };
            let cross_l = if cross_reverse { [cross_end, cross_start] } else { [cross_start, cross_end] };
            let (inline_m, block_m) = if is_row { (main_l, cross_l) } else { (cross_l, main_l) };
            let margins = LogicalEdges { inline_start: inline_m[0], inline_end: inline_m[1], block_start: block_m[0], block_end: block_m[1] }.to_physical(mode, dir);
            let Some(frag) = item.frag else { continue };
            place_fragment(ctx, frag, target, pe(item.pad), pe(item.border), margins);
            ctx.fragments.append_child(container_frag, frag);
            if ctx
                .boxes
                .style(item.box_id)
                .is_some_and(|style| style.position == PositionKind::Sticky)
            {
                crate::fc::replaced_oof::refresh_sticky_constraint(ctx, frag, container_frag);
            }
            let probed = ctx.measure_fragment(frag);
            let Some(fragment) = ctx.fragments.get(frag) else { continue };
            let ink_overflow = fragment.ink_overflow(ctx.fragments);
            let margin = fragment.margin(ctx.fragments);
            let size = scroll_end.child_size(fragment, ctx.fragments, margin.right, margin.bottom, (rel_x, rel_y));
            let ink_parent = PhysicalRect {
                x: fragment.border_rect.x + ink_overflow.x,
                y: fragment.border_rect.y + ink_overflow.y,
                width: ink_overflow.width,
                height: ink_overflow.height,
            };
            ink = union_rect(ink, ink_parent);
            max_x = max_x.max(fragment.border_rect.x + size.width);
            max_y = max_y.max(fragment.border_rect.y + size.height);
            (min_x, min_y) = (min_x.min(ink_parent.x).min(fragment.border_rect.x), min_y.min(ink_parent.y).min(fragment.border_rect.y));
            let offset = if mode.is_vertical() {
                let border = fragment.border_rect;
                if mode.starts_right() {
                    container_phys.width - (border.x + border.width)
                } else {
                    border.x
                }
            } else {
                fragment.border_rect.y
            };
            let raw = probed.block_baseline(mode, false);
            let base = offset + raw.unwrap_or(if mode.is_vertical() { fragment.border_rect.width } else { fragment.border_rect.height });
            fallback_baseline.get_or_insert(base);
            if is_row && line_index == 0 && align == AlignValue::Baseline
                && aligns_by_baseline(item, align) && first_baseline.is_none()
            {
                first_baseline = Some(base);
            }
            last_baseline = Some(base);
        }
    }
    for &(index, child) in &oof_entries {
        let pos = oof_static_position(ctx, child, &cfg, content_block, [content_origin_inline, content_origin_block], container_phys);
        if let Some(candidate) = ctx.oof_candidates.get_mut(index) { candidate.static_pos = pos; }
    }
    let oof_before = ctx.fragments.children(container_frag).count();
    let laid_oof = take_flex_oof(ctx, box_id, style, oof_mark, container_frag, container_phys, border, space);
    if laid_oof {
        let oof_children: Vec<FragmentId> = ctx.fragments.children(container_frag).skip(oof_before).collect();
        for frag in oof_children {
            let Some(fragment) = ctx.fragments.get(frag) else { continue };
            let margin = fragment.margin(ctx.fragments);
            let r = fragment.border_rect;
            max_x = max_x.max(r.x + r.width + margin.right);
            max_y = max_y.max(r.y + r.height + margin.bottom);
            (min_x, min_y) = (min_x.min(r.x), min_y.min(r.y));
        }
    }
    if let Some(fragment) = ctx.fragments.get_mut(container_frag) {
        fragment.set_first_baseline(if is_row { first_baseline.or(fallback_baseline) } else { fallback_baseline });
        fragment.set_last_baseline(last_baseline);
    }
    ctx.fragments.set_ink_overflow(container_frag, ink);
    let scroll = scroll_size(border_rect, padding, mode, dir, (is_row, cross_reverse), (max_x, max_y, min_x, min_y));
    ctx.fragments.set_scroll_overflow(container_frag, scroll);
    if style.position == PositionKind::Sticky {
        let cb_frag = ctx.ancestor_fragment(box_id);
        let cb_rect = cb_frag.and_then(|id| ctx.fragments.get(id).map(|f| { let b = f.border(ctx.fragments); let p = f.padding_rect(ctx.fragments); PhysicalRect { x: b.left, y: b.top, width: p.width, height: p.height } })).unwrap_or(border_rect);
        let scroll = ctx.scroll_container_fragment(box_id);
        crate::fc::replaced_oof::record_sticky_constraint_in(ctx, container_frag, style, cb_rect, cb_frag, scroll);
    }
    ctx.return_flex_scratch(scratch);
    container_frag
}

#[rustfmt::skip]
pub(crate) mod helpers {
    use super::*;

    pub(super) fn resolve_item(ctx: &mut Ctx<'_>, child: BoxId, cfg: &Cfg<'_>, running_col_y: &mut f32, items: &mut Vec<Item>) {
        let boxes = ctx.boxes;
        let Some(node) = boxes.get(child) else { return };
        let style = boxes.style_by_id(node.style_id);
        let limited = ctx.has_keyword_limits(child, style).then(|| ctx.with_inline_limits(child, style, &measure_space_cfg(cfg)));
        let style = limited.as_deref().unwrap_or(style);
        let (mode, dir) = (cfg.style.writing_mode, cfg.style.direction);
        let pad_basis = cfg.content_inline;
        let (pad, border) = (style.padding().map(|v| v.resolve(pad_basis).max(0.0)), style.border.map(|v| v.max(0.0)));
        let margin_phys = style.margin.map(|v| resolve_len(v, Some(pad_basis)));
        let pb_phys: E4 = std::array::from_fn(|i| pad[i] + border[i]);
        let (pb_log, margin_log) = (logical_f32(pb_phys, mode, dir), logical_margins(margin_phys, mode, dir));
        let (main_pb, cross_pb) = if cfg.is_row { (pb_log[0] + pb_log[1], pb_log[2] + pb_log[3]) } else { (pb_log[2] + pb_log[3], pb_log[0] + pb_log[1]) };
        let mut main_margin = if cfg.is_row { [margin_log[0], margin_log[1]] } else { [margin_log[2], margin_log[3]] };
        let mut cross_margin = if cfg.is_row { [margin_log[2], margin_log[3]] } else { [margin_log[0], margin_log[1]] };
        if cfg.main_reverse { main_margin.swap(0, 1); }
        if cfg.cross_reverse { cross_margin.swap(0, 1); }
        let sizing = style.box_sizing;
        let is_table = matches!(node.kind, BoxKind::Table | BoxKind::AnonymousTableWrapper);
        let orthogonal = style.writing_mode.is_vertical() != mode.is_vertical();
        let mut measure = measure_space_cfg(cfg);
        if is_table {
            measure.pct_inline = None;
            measure.fixed_inline = None;
        }
        let percent_block = cfg.content_block.filter(|_| !cfg.is_grown);
        let (main_basis, cross_basis) = if cfg.is_row { (Some(cfg.content_inline), percent_block) } else { (percent_block, Some(cfg.content_inline)) };
        let vertical = mode.is_vertical();
        let (inline_style, block_style) = if vertical { (style.height, style.width) } else { (style.width, style.height) };
        let (min_inline_style, max_inline_style) = if vertical { (style.min_height(), style.max_height()) } else { (style.min_width(), style.max_width()) };
        let (min_block_style, max_block_style) = if vertical { (style.min_width(), style.max_width()) } else { (style.min_height(), style.max_height()) };
        let (main_style, cross_style, min_main_style, max_main_style, min_cross_style, max_cross_style) = if cfg.is_row {
            (inline_style, block_style, min_inline_style, max_inline_style, min_block_style, max_block_style)
        } else {
            (block_style, inline_style, min_block_style, max_block_style, min_inline_style, max_inline_style)
        };
        let stretch_box = |value: LengthPctAuto, basis: Option<f32>, pb: f32, margins: [Option<f32>; 2]| {
            let room = (basis? - pb - margin_sum(margins)).max(0.0);
            value.stretch_size(room, basis)
        };
        let main_prop = stretch_box(main_style, main_basis, main_pb, main_margin)
            .or_else(|| resolve_box(main_style, main_basis, main_pb, sizing));
        let basis_prop = stretch_box(style.flex_basis(), main_basis, main_pb, main_margin)
            .or_else(|| resolve_box(style.flex_basis(), main_basis, main_pb, sizing));
        let cross_prop = stretch_box(cross_style, cross_basis, cross_pb, cross_margin)
            .or_else(|| resolve_box(cross_style, cross_basis, cross_pb, sizing));
        let mut min_main = stretch_box(min_main_style, main_basis, main_pb, main_margin)
            .or_else(|| resolve_box(min_main_style, main_basis, main_pb, sizing))
            .unwrap_or(0.0);
        let max_main = stretch_box(max_main_style, main_basis, main_pb, main_margin)
            .or_else(|| resolve_box(max_main_style, main_basis, main_pb, sizing))
            .unwrap_or(f32::INFINITY).max(min_main);
        let mut min_cross = stretch_box(min_cross_style, cross_basis, cross_pb, cross_margin)
            .or_else(|| resolve_box(min_cross_style, cross_basis, cross_pb, sizing))
            .or_else(|| min_cross_style.is_auto_basis_calc().then(|| min_cross_style.calc_size_auto(0.0, cross_pb, sizing, cross_basis)))
            .unwrap_or(0.0);
        let max_cross = stretch_box(max_cross_style, cross_basis, cross_pb, cross_margin)
            .or_else(|| resolve_box(max_cross_style, cross_basis, cross_pb, sizing))
            .or_else(|| max_cross_style.is_auto_basis_calc().then(|| max_cross_style.calc_size_auto(f32::INFINITY, cross_pb, sizing, cross_basis)))
            .unwrap_or(f32::INFINITY).max(min_cross);
        let ratio = style.aspect_ratio().or(boxes.meta_of(node).aspect_ratio).filter(|v| v.is_finite() && *v > 0.0);
        let cross_auto = cross_style.is_auto_sizing();
        let align = effective_align(style.align_self(), cfg.style.align_items());
        let has_auto_cross = cross_margin[0].is_none() || cross_margin[1].is_none();
        let stretched_cross = if cfg.is_row { stretched_row_cross(cfg.style, style, cfg.content_block, cross_pb, cross_margin) } else { None };
        if let Some(cross) = stretched_cross {
            measure.pct_block = Some(cross);
            measure.fixed_block = Some(cross);
            measure.available.block = cross;
        }
        if cfg.is_row {
            set_item_block_basis(&mut measure, node.kind, style, cross_basis, stretched_cross);
        }
        let (ortho, ortho_main, ortho_cross) = if orthogonal {
            let sizes = ctx.measure_intrinsic(child, &measure);
            let inline_phys = if style.writing_mode.is_vertical() { (0usize, 2usize) } else { (3usize, 1usize) };
            let outer = pad[inline_phys.0] + pad[inline_phys.1] + border[inline_phys.0] + border[inline_phys.1]
                + margin_phys[inline_phys.0].unwrap_or(0.0) + margin_phys[inline_phys.1].unwrap_or(0.0);
            let room = if cfg.is_row { cross_basis } else { main_basis };
            // The screen still limits a line in a row whose maximum height is larger.
            let room = room.or_else(|| {
                let screen = crate::fc::block::screen_extent(ctx, style.writing_mode.is_vertical());
                Some(cfg.max_block.min(screen)).filter(|_| cfg.is_row && cfg.max_block.is_finite())
            });
            let inline_size = orthogonal_fit(ctx, sizes, style.writing_mode.is_vertical(), room, outer);
            let size = probe_orthogonal_size(ctx, child, cfg, inline_size);
            let main_axis_is_inline = cfg.is_row != mode.is_vertical();
            let (main, cross) = if main_axis_is_inline { (size.width, size.height) } else { (size.height, size.width) };
            (true, (main - main_pb).max(0.0), (cross - cross_pb).max(0.0))
        } else { (false, 0.0, 0.0) };
        let main_overflow_visible = if cfg.is_row {
            matches!(style.overflow_x, OverflowMode::Visible | OverflowMode::Clip)
        } else {
            matches!(style.overflow_y, OverflowMode::Visible | OverflowMode::Clip)
        };
        let main_axis = usize::from(!cfg.is_row);
        let min_auto_calc = min_main_style.is_auto_basis_calc();
        let main_auto_calc = main_style.is_auto_basis_calc();
        let basis_auto_calc = style.flex_basis().is_auto_basis_calc();
        let auto_min_main = (min_main_style.is_auto_sizing() || style.keeps_auto_min(main_axis)) && main_overflow_visible;
        if auto_min_main && cfg.is_row {
            let has_content = node.kind == BoxKind::Replaced || ctx.has_only_inline_children(child) || ctx.boxes.children(child).next().is_some();
            let has_pct = |size: LengthPctAuto| matches!(size, LengthPctAuto::Percent(_)) || matches!(size, LengthPctAuto::Calc { pct, .. } if pct != 0.0);
            let pct_main = has_pct(main_style);
            let is_natural = (pct_main || has_pct(max_main_style)) && !boxes.meta_of(node).is_form_control;
            let mut content_space = measure.clone();
            content_space.ignore_preferred_inline = true;
            let intrinsic_min = if ortho { ortho_main.max(0.0) } else if has_content {
                if node.kind == BoxKind::Replaced && is_natural {
                    // A cyclic percentage leaves the content size suggestion at the natural size.
                    let size = crate::fc::replaced_oof::natural_size_in(style, boxes.meta_of(node), &content_space);
                    let main = if mode.is_vertical() { size.height } else { size.width };
                    (main - main_pb).max(0.0)
                } else if let Some(least) = compressed_control(boxes, node, main_style, main_pb, sizing) {
                    least
                } else {
                    ctx.measure_intrinsic(child, &content_space).min_content.max(0.0)
                }
            } else { 0.0 };
            let specified = main_prop.unwrap_or(f32::INFINITY);
            let clamped = intrinsic_min.min(max_main).min(specified);
            min_main = min_main.max(clamped);
        }
        // Such a box is as wide as the container lets it, before it shrinks.
        let fills_available = node.kind == BoxKind::Replaced && crate::fc::replaced_oof::fills_available(style, boxes.meta_of(node));
        let cross_pre = if cfg.is_row { 0.0 } else {
            let auto_cross = if let Some(value) = cross_prop { value }
            else if align == AlignValue::Stretch && cross_auto && !has_auto_cross && cfg.style.flex_wrap() == FlexWrap::NoWrap {
                (cfg.content_inline - cross_pb - margin_sum(cross_margin)).max(0.0)
            } else if ortho {
                ortho_cross
            } else if fills_available && cross_auto {
                (cfg.content_inline - cross_pb - margin_sum(cross_margin)).max(0.0)
            } else {
                let intrinsic = ctx.measure_for_width(child, &measure, cross_style);
                let widest = if is_table && cross_auto { crate::fc::table::widest_item(ctx, child, &measure) } else { intrinsic.max_content };
                let fit = widest.max(0.0).min(cfg.content_inline.max(intrinsic.min_content.max(0.0)));
                if cross_style.is_auto_basis_calc() {
                    fit
                } else {
                    match cross_style {
                        LengthPctAuto::MinContent => intrinsic.min_content,
                        LengthPctAuto::MaxContent => intrinsic.max_content,
                        LengthPctAuto::CalcSize { .. } => cross_style.calc_size_basis(intrinsic.min_content, intrinsic.max_content, cfg.content_inline, Some(cfg.content_inline)).unwrap_or(fit),
                        _ => fit,
                    }
                }
            };
            let auto_cross = if cross_prop.is_some() { auto_cross } else { auto_cross.max(0.0) };
            let auto_cross = cross_style.calc_size_auto(auto_cross, cross_pb, sizing, cross_basis);
            clamp_size(auto_cross, min_cross, max_cross)
        };
        let mut tried = Tried::default();
        let has_own_height = has_block_size(ctx, child);
        let column_trial = cfg.column_trials && !has_own_height
            && (ratio.is_none() || cross_prop.is_some())
            && min_main <= 0.0 && !max_main.is_finite()
            && !notices_height(ctx, cfg, child, basis_prop.is_some() || main_prop.is_some());
        let own_y = cfg.space.abs_block_y + if cfg.main_reverse { 0.0 } else {
            cfg.content_origin_block + *running_col_y + main_margin[0].unwrap_or(0.0)
        };
        let base = if let Some(value) = basis_prop { value }
        else if basis_auto_calc {
            let own = if let Some(value) = main_prop { Some(value) }
            else if main_auto_calc {
                let auto = if cfg.is_row {
                    let sizes = ctx.measure_for_width(child, &measure, main_style);
                    main_style.calc_size_auto(sizes.max_content.max(0.0), main_pb, sizing, main_basis)
                } else {
                    let content = column_content_height(ctx, child, cfg, cross_pre, own_y, main_pb, &mut tried, column_trial, has_own_height);
                    main_style.calc_size_auto(content, main_pb, sizing, main_basis)
                };
                Some(auto)
            } else { None };
            let auto_basis = match own {
                Some(value) => value,
                None if cfg.is_row => {
                    let sizes = ctx.measure_for_width(child, &measure, main_style);
                    sizes.max_content.max(0.0)
                }
                None => column_content_height(ctx, child, cfg, cross_pre, own_y, main_pb, &mut tried, column_trial, has_own_height),
            };
            style.flex_basis().calc_size_auto(auto_basis, main_pb, sizing, main_basis)
        }
        else if let Some(value) = main_prop { value }
        else if let (Some(ratio), Some(cross)) = (ratio, cross_prop.or(stretched_cross)) {
            let cross = clamp_size(cross, min_cross, max_cross);
            if cfg.is_row { cross * ratio } else { cross / ratio }
        }
        else if ortho { ortho_main.max(0.0) }
        else if cfg.is_row && fills_available && main_style.is_auto_sizing() {
            let auto = (cfg.content_inline - main_pb - margin_sum(main_margin)).max(0.0);
            main_style.calc_size_auto(auto, main_pb, sizing, main_basis)
        }
        else if cfg.is_row {
            let sizes = if main_auto_calc { ctx.measure_for_width(child, &measure, main_style) } else { ctx.measure_intrinsic(child, &measure) };
            if main_auto_calc {
                main_style.calc_size_auto(sizes.max_content.max(0.0), main_pb, sizing, main_basis)
            } else {
                let has_keyword = style.flex_basis().is_intrinsic_size();
                let keyword = if has_keyword { style.flex_basis() } else { main_style };
                match keyword {
                    LengthPctAuto::MinContent => sizes.min_content,
                    LengthPctAuto::MaxContent => sizes.max_content,
                    LengthPctAuto::FitContent => sizes.max_content.min(cfg.content_inline).max(sizes.min_content),
                    LengthPctAuto::CalcSize { .. } => keyword.calc_size_basis(sizes.min_content, sizes.max_content, cfg.content_inline, Some(cfg.content_inline)).unwrap_or(sizes.max_content),
                    _ => sizes.max_content,
                }.max(0.0)
            }
        }
        else {
            let content = column_content_height(ctx, child, cfg, cross_pre, own_y, main_pb, &mut tried, column_trial, has_own_height);
            if main_auto_calc { main_style.calc_size_auto(content, main_pb, sizing, main_basis) } else { content }
        };
        let min_intrinsic = min_main_style.is_intrinsic_size();
        if min_intrinsic && cfg.is_row {
            if ortho {
                min_main = min_main.max(ortho_main.max(0.0));
            } else {
                let sizes = ctx.measure_intrinsic(child, &measure);
                let value = match min_main_style {
                    LengthPctAuto::MinContent => sizes.min_content,
                    LengthPctAuto::MaxContent => sizes.max_content,
                    LengthPctAuto::CalcSize { .. } => min_main_style.calc_size_basis(sizes.min_content, sizes.max_content, cfg.content_inline, Some(cfg.content_inline)).unwrap_or(sizes.max_content),
                    _ => sizes.max_content.min(cfg.content_inline).max(sizes.min_content),
                };
                min_main = min_main.max(value.max(0.0));
            }
        }
        if auto_min_main && !cfg.is_row {
            let is_replaced = node.kind == BoxKind::Replaced;
            let has_content = is_replaced || ctx.has_only_inline_children(child) || ctx.boxes.children(child).next().is_some();
            let content_h = if ortho { ortho_main.max(0.0) } else if has_content {
                column_content_height(ctx, child, cfg, cross_pre, own_y, main_pb, &mut tried, column_trial, has_own_height)
            } else { 0.0 };
            let transferred = ratio
                .zip(cross_prop.or(stretched_cross))
                .map(|(ratio, cross)| clamp_size(cross, min_cross, max_cross) / ratio)
                .unwrap_or(f32::INFINITY);
            let content_h = content_h
                .min(max_main)
                .min(main_prop.unwrap_or(f32::INFINITY))
                .min(transferred);
            min_main = min_main.max(content_h);
        }
        if min_intrinsic && !cfg.is_row {
            let content_h = if ortho { ortho_main.max(0.0) } else {
                column_content_height(ctx, child, cfg, cross_pre, own_y, main_pb, &mut tried, column_trial, has_own_height)
            };
            min_main = min_main.max(content_h);
        }
        if min_auto_calc {
            min_main = min_main_style.calc_size_auto(min_main, main_pb, sizing, main_basis);
        }
        let max_main = if !cfg.is_row && !ortho && crate::fc::keyword_limits::is_content_size(max_main_style) {
            column_content_height(ctx, child, cfg, cross_pre, own_y, main_pb, &mut tried, column_trial, has_own_height).max(min_main)
        } else { max_main };
        // No limit or shrinking makes a table shorter than its content.
        if is_table && !cfg.is_row && !ortho && ratio.is_none() {
            let content = column_content_height(ctx, child, cfg, cross_pre, own_y, main_pb, &mut tried, column_trial, has_own_height);
            min_main = min_main.max(content);
        }
        // Nor does any of them make a table narrower than its columns.
        if is_table && !ortho {
            let content = ctx.measure_intrinsic(child, &measure_space_cfg(cfg)).min_content.max(0.0);
            if cfg.is_row {
                min_main = min_main.max(content);
            } else {
                min_cross = min_cross.max(content);
            }
        }
        let hyp = clamp_size(base, min_main, max_main);
        if !cfg.is_row { *running_col_y += hyp + main_pb + margin_sum(main_margin) + cfg.main_gap; }
        let ortho_cross_value = if ortho && cross_prop.is_none() { Some(clamp_size(ortho_cross, min_cross, max_cross)) } else { None };
        let main_definite = basis_prop.is_some() || main_prop.is_some();
        items.push(Item {
            box_id: child, pad, border, main_pb, cross_pb, main_margin, cross_margin, base, hyp,
            min_main, max_main, min_cross, max_cross, grow: style.flex_grow().max(0.0), shrink: style.flex_shrink().max(0.0),
            target: hyp, cross: 0.0, cross_prop, ratio, frag: None, frozen: false, violation: 0.0,
            align_self: style.align_self(), border_main: hyp + main_pb, border_cross: cross_pb, baseline: 0.0,
            last_baseline: 0.0, cross_pre, block_offset: 0.0, cross_auto, main_definite, ortho_cross: ortho_cross_value,
            tried, keeps_own: false, waiting: (0, 0),
        });
    }

    /// The content size of an item that stretches to the definite cross size of a row. Only a
    /// container with a single line knows that size before its lines are laid out.
    pub(crate) fn stretched_row_cross(container: &BoxStyle, item: &BoxStyle, content_block: Option<f32>, cross_pb: f32, cross_margin: [Option<f32>; 2]) -> Option<f32> {
        let content = (content_block? - cross_pb - margin_sum(cross_margin)).max(0.0);
        let (size, min_style, max_style) = if container.writing_mode.is_vertical() {
            (item.width, item.min_width(), item.max_width())
        } else {
            (item.height, item.min_height(), item.max_height())
        };
        let fills_line = size.is_auto_sizing()
            && container.flex_wrap() == FlexWrap::NoWrap
            && effective_align(item.align_self(), container.align_items()) == AlignValue::Stretch
            && cross_margin.iter().all(Option::is_some);
        if size != LengthPctAuto::Stretch && !fills_line { return None; }
        let min = resolve_box(min_style, content_block, cross_pb, item.box_sizing)
            .or_else(|| min_style.is_auto_basis_calc().then(|| min_style.calc_size_auto(0.0, cross_pb, item.box_sizing, content_block)))
            .unwrap_or(0.0);
        let max = resolve_box(max_style, content_block, cross_pb, item.box_sizing)
            .or_else(|| max_style.is_auto_basis_calc().then(|| max_style.calc_size_auto(f32::INFINITY, cross_pb, item.box_sizing, content_block)))
            .unwrap_or(f32::INFINITY);
        Some(clamp_size(content, min, max))
    }

    /// Percentages below a flex item need its own height while its width is measured. Grids and
    /// tables would hand that height on to items of any height, so their space stays as it is.
    pub(crate) fn set_item_block_basis(space: &mut ConstraintSpace, kind: BoxKind, item: &BoxStyle, content_block: Option<f32>, stretched: Option<f32>) {
        let vertical = space.writing_mode.is_vertical();
        let block_style = if vertical { item.width } else { item.height };
        let container_block = content_block.or(space.pct_block);
        space.pct_block = match kind {
            BoxKind::Grid | BoxKind::Table | BoxKind::AnonymousTableWrapper => return,
            BoxKind::Replaced => container_block,
            BoxKind::Flex if block_style.is_auto_sizing() => stretched,
            _ => stretched.or(container_block),
        };
        space.definite_block = stretched.is_some() && item.writing_mode.is_vertical() == vertical;
    }

    /// Let an item of unknown cross size resolve its own percentages against the row. Blocks need
    /// none: a limit that only changes their own box does not move their content.
    pub(super) fn apply_cross_percentages(ctx: &Ctx<'_>, cfg: &Cfg<'_>, item: &Item, cs: &mut ConstraintSpace) {
        let boxes = ctx.boxes;
        let Some(node) = boxes.get(item.box_id) else { return };
        let style = boxes.style_by_id(node.style_id);
        if !is_table(node.kind) && !matches!(node.kind, BoxKind::Grid | BoxKind::Flex) { return; }
        let (size, min, max) = if cfg.style.writing_mode.is_vertical() {
            (style.width, style.min_width(), style.max_width())
        } else {
            (style.height, style.min_height(), style.max_height())
        };
        if [size, min, max].iter().any(|value| value.has_percentage()) { cs.pct_block = cfg.content_block; }
    }

    pub(crate) fn is_table(kind: BoxKind) -> bool { matches!(kind, BoxKind::Table | BoxKind::AnonymousTableWrapper) }

    /// Make the content of a table in a row its minimum cross size, which no height, limit or
    /// stretching goes below. A table that has none of these ends up at that size anyway.
    pub(super) fn floor_table_cross(ctx: &mut Ctx<'_>, cfg: &Cfg<'_>, item: &mut Item, stretchable: bool, abs_block_y: f32) {
        let boxes = ctx.boxes;
        let Some(node) = boxes.get(item.box_id).filter(|node| is_table(node.kind)) else { return };
        let style = boxes.style_by_id(node.style_id);
        let vertical = cfg.style.writing_mode.is_vertical();
        let (size, max) = if vertical { (style.width, style.max_width()) } else { (style.height, style.max_height()) };
        let grows_to_content = !stretchable && size.is_auto_sizing() && max.is_auto_sizing();
        if grows_to_content || item.ratio.is_some() || style.writing_mode.is_vertical() != vertical { return; }
        let mut cs = item_child_space(ctx, cfg, item.box_id, item.target, 0.0, false);
        cs.abs_block_y = abs_block_y;
        item.min_cross = item.min_cross.max(probe_border_height(ctx, item.box_id, &cs) - item.cross_pb);
    }

    /// Cross size limits of an item in a row that name the height of its content. That height
    /// is known once the item has its width.
    #[inline(never)]
    pub(super) fn limit_row_cross(ctx: &mut Ctx<'_>, cfg: &Cfg<'_>, item: &mut Item, abs_block_y: f32) {
        use crate::fc::keyword_limits::{has_block_limits, is_content_size};
        let boxes = ctx.boxes;
        let Some(node) = boxes.get(item.box_id).filter(|node| !is_table(node.kind)) else { return };
        let style = boxes.style_by_id(node.style_id);
        let vertical = cfg.style.writing_mode.is_vertical();
        if !has_block_limits(style) || !ctx.has_keyword_limits(item.box_id, style) || style.writing_mode.is_vertical() != vertical { return; }
        let (min, max) = if vertical { (style.min_width(), style.max_width()) } else { (style.min_height(), style.max_height()) };
        let mut cs = item_child_space(ctx, cfg, item.box_id, item.target, 0.0, false);
        cs.abs_block_y = abs_block_y;
        let content = (ctx.content_height(item.box_id, style, &cs) - item.cross_pb).max(0.0);
        if is_content_size(min) { item.min_cross = content; }
        if is_content_size(max) { item.max_cross = content; }
        item.max_cross = item.max_cross.max(item.min_cross);
    }

    /// The height of the content, which the item's own preferred height does not change. The trial
    /// can only become the layout of an item without one.
    pub(super) fn column_content_height(ctx: &mut Ctx<'_>, child: BoxId, cfg: &Cfg<'_>, cross_pre: f32, abs_block_y: f32, main_pb: f32, tried: &mut Tried, may_stay: bool, has_own_height: bool) -> f32 {
        if tried.own.is_none() {
            let mut cs = item_child_space(ctx, cfg, child, cross_pre, 0.0, false);
            cs.abs_block_y = abs_block_y;
            if has_own_height { cs.set_content_sized(Some(child)); }
            *tried = try_item(ctx, child, &cs, may_stay && !has_own_height);
        }
        (tried.own.unwrap_or(0.0) - main_pb).max(0.0)
    }

    fn has_block_size(ctx: &Ctx<'_>, id: BoxId) -> bool {
        let Some(node) = ctx.boxes.get(id) else { return false };
        let style = ctx.boxes.style_by_id(node.style_id);
        let size = if style.writing_mode.is_vertical() { style.width } else { style.height };
        !size.is_auto_sizing() || style.aspect_ratio().is_some() || is_table(node.kind)
    }

    pub(super) fn try_item(ctx: &mut Ctx<'_>, id: BoxId, cs: &ConstraintSpace, may_stay: bool) -> Tried {
        let (probed, trial) = if may_stay { ctx.try_out(id, cs) } else { (ctx.probe(id, cs), None) };
        let own = if cs.writing_mode.is_vertical() { probed.size.width } else { probed.size.height };
        Tried { own: Some(own), abs_block_y: cs.abs_block_y, trial }
    }

    /// The stretched item with the most boxes in it. Another choice costs time and nothing else.
    /// This one costs the most if it has to be laid out again.
    pub(super) fn largest_stretched_item(ctx: &Ctx<'_>, cfg: &Cfg<'_>, items: &[Item]) -> Option<usize> {
        let boxes = ctx.boxes;
        let is_stretched = |item: &Item| {
            let align = effective_align(item.align_self, cfg.style.align_items());
            align == AlignValue::Stretch && item.cross_auto
                && item.cross_margin.iter().all(Option::is_some)
                && item.cross_prop.is_none() && item.ortho_cross.is_none() && item.ratio.is_none()
                && boxes.get(item.box_id).is_some_and(|node| !is_table(node.kind))
        };
        let stretched = items.iter().enumerate().filter(|(_, item)| is_stretched(item));
        stretched.max_by_key(|(_, item)| ctx.boxes_inside(item.box_id)).map(|(index, _)| index)
    }

    /// Whether the item notices the difference between its trial layout and the one that it would
    /// get. The first has no height, and the second has the same one if `is_given` says so.
    pub(crate) fn notices_height(ctx: &Ctx<'_>, cfg: &Cfg<'_>, id: BoxId, is_given: bool) -> bool {
        #[cfg(test)]
        {
            if crate::fc::given_height::ALWAYS_NOTICED.get() { return true; }
        }
        if is_given { ctx.reads_own_height(id, cfg.space) } else { ctx.reads_free_height(cfg.space) }
    }

    /// Whether the item of a row is the one that makes its line as high as it is, so that it
    /// stretches to the height that it has.
    pub(super) fn keeps_row_height(ctx: &Ctx<'_>, cfg: &Cfg<'_>, item: &Item, line_cross: f32) -> bool {
        item.tried.own == Some(item.border_cross)
            && item.border_cross + margin_sum(item.cross_margin) == line_cross
            && !notices_height(ctx, cfg, item.box_id, true)
    }

    /// Find out whether an item of a column stays as high as its content. Its width is the one of
    /// the trial if there is only one line.
    pub(super) fn keep_column_height(ctx: &Ctx<'_>, cfg: &Cfg<'_>, item: &mut Item) {
        let Some(own) = item.tried.own else { return };
        let is_given = cfg.content_block.is_some() || item.main_definite || (item.target - item.base).abs() > EPS;
        let has_same_width = cfg.style.flex_wrap() == FlexWrap::NoWrap && (item.ratio.is_none() || item.cross_prop.is_some());
        item.keeps_own = has_same_width && item.target == (own - item.main_pb).max(0.0)
            && !notices_height(ctx, cfg, item.box_id, is_given);
        if item.keeps_own { item.border_main = own; }
    }

    /// Keep the trials that turned out to be the layouts of their items, up to the first one that
    /// did not. Returns the positioned boxes that they left to wait.
    pub(super) fn settle_trials(ctx: &mut Ctx<'_>, cfg: &Cfg<'_>, items: &mut [Item]) -> Vec<OofCandidate> {
        let origin = cfg.space.abs_block_y + cfg.content_origin_block;
        // Text far from the screen has no lines. A trial that took place somewhere else can lack
        // the ones that its item needs.
        let is_in_place = |item: &Item| cfg.is_row || (item.tried.abs_block_y - origin - item.block_offset).abs() <= 1.0;
        let is_lost = |item: &Item| item.tried.trial.is_some() && !(item.keeps_own && is_in_place(item));
        if let Some(first) = items.iter().position(is_lost) {
            if let Some(trial) = items[first].tried.trial { ctx.give_up(trial); }
            for item in &mut items[first..] { item.tried.trial = None; }
        }
        let first = items.iter().find_map(|item| item.tried.trial);
        let first_left = first.map_or(ctx.oof_candidates.len(), |trial| trial.first_left);
        for item in items.iter_mut() {
            let Some(trial) = item.tried.trial else { continue };
            let start = trial.first_left - first_left;
            item.frag = Some(trial.fragment);
            item.waiting = (start, start + trial.left);
        }
        ctx.oof_candidates.split_off(first_left)
    }

    /// Queue the positioned boxes of a kept trial where a layout of the item would have. Anchors
    /// have to be there before the boxes that refer to them.
    pub(super) fn wait_again(ctx: &mut Ctx<'_>, waiting: &[OofCandidate], item: &mut Item) {
        let (start, end) = std::mem::take(&mut item.waiting);
        ctx.oof_candidates.extend_from_slice(waiting.get(start..end).unwrap_or(&[]));
    }

    pub(super) fn final_space(ctx: &Ctx<'_>, cfg: &Cfg<'_>, item: &Item, inline: f32, block: f32, known: bool) -> ConstraintSpace {
        let (block, known) = if item.keeps_own { (0.0, false) } else { (block, known) };
        let mut space = item_child_space(ctx, cfg, item.box_id, inline, block, known);
        // An item that grows only because of `min-height` on the container has no definite height.
        // A flex basis in percent has nothing to refer to there either.
        let has_basis = item.main_definite && ctx.boxes.style(item.box_id).is_some_and(|style| !style.flex_basis().has_percentage());
        let is_grown = known && !cfg.is_row && (cfg.content_block.is_none() || cfg.is_grown) && !has_basis;
        space.set_grown_box(is_grown.then_some(item.box_id));
        space
    }

    pub(crate) fn build_lines(items: &[Item], wrap: FlexWrap, definite: bool, container_main: f32, gap: f32, lines: &mut Vec<Line>) {
        if items.is_empty() { return; }
        if !definite || wrap == FlexWrap::NoWrap {
            lines.push(Line { start: 0, end: items.len(), ..Line::default() });
            return;
        }
        let (mut start, mut used) = (0usize, 0.0f32);
        for (index, item) in items.iter().enumerate() {
            let outer = item.hyp + item.main_pb + margin_sum(item.main_margin);
            if index > start && used + gap + outer > container_main + EPS {
                lines.push(Line { start, end: index, ..Line::default() });
                start = index;
                used = 0.0;
            }
            if index > start { used += gap; }
            used += outer;
        }
        if start < items.len() { lines.push(Line { start, end: items.len(), ..Line::default() }); }
    }

    pub(crate) fn flex_line(items: &mut [Item], start: usize, end: usize, container_main: f32, gap: f32) {
        let count = end - start;
        let gaps = gap * count.saturating_sub(1) as f32;
        let sum_hyp = (start..end).map(|i| outer_main(&items[i], items[i].hyp)).sum::<f32>() + gaps;
        // A container that is as long as this line has no space to give or take. What adding up the
        // gaps leaves of it is a rounding error, and would make an item look flexed.
        if sum_hyp == container_main {
            for item in &mut items[start..end] {
                (item.target, item.frozen) = (item.hyp, true);
                item.border_main = item.target + item.main_pb;
            }
            return;
        }
        let grow = sum_hyp < container_main;
        for item in &mut items[start..end] {
            let factor = if grow { item.grow } else { item.shrink };
            let freeze = factor <= 0.0 || (grow && item.base > item.hyp) || (!grow && item.base < item.hyp);
            item.frozen = freeze;
            item.target = if freeze { item.hyp } else { item.base };
        }
        let used_sum = |items: &[Item]| -> f32 {
            (start..end).map(|i| { let item = &items[i]; outer_main(item, if item.frozen { item.target } else { item.base }) }).sum()
        };
        let initial_free = container_main - gaps - used_sum(items);
        for _ in 0..count + 2 {
            if (start..end).all(|i| items[i].frozen) { break; }
            let remaining = container_main - gaps - used_sum(items);
            let sum_factor = (start..end).filter(|&i| !items[i].frozen).map(|i| if grow { items[i].grow } else { items[i].shrink }).sum::<f32>();
            if sum_factor <= 0.0 { freeze_all(items, start, end); break; }
            let mut free = remaining;
            if sum_factor < 1.0 { let scaled = initial_free * sum_factor; if scaled.abs() < free.abs() { free = scaled; } }
            let weights = (start..end).filter(|&i| !items[i].frozen)
                .map(|i| { let item = &items[i]; if grow { item.grow } else { item.shrink * item.base.max(0.0) } }).sum::<f32>();
            if weights <= 0.0 { freeze_all(items, start, end); break; }
            for item in &mut items[start..end] {
                if item.frozen { continue; }
                let weight = if grow { item.grow } else { item.shrink * item.base.max(0.0) };
                item.target = item.base + free * (weight / weights);
            }
            let (mut total_violation, mut violations) = (0.0f32, 0usize);
            for item in &mut items[start..end] {
                if item.frozen { continue; }
                let clamped = clamp_size(item.target, item.min_main, item.max_main);
                item.violation = clamped - item.target;
                item.target = clamped;
                total_violation += item.violation;
                if item.violation.abs() > EPS { violations += 1; }
            }
            if total_violation.abs() <= EPS || violations == 0 { freeze_all(items, start, end); break; }
            let freeze_max = total_violation > 0.0;
            let mut froze = false;
            for item in &mut items[start..end] {
                if item.frozen { continue; }
                let matched = if freeze_max { item.violation > EPS } else { item.violation < -EPS };
                if matched { item.frozen = true; froze = true; }
            }
            if !froze { freeze_all(items, start, end); break; }
        }
        for item in &mut items[start..end] {
            if !item.frozen { item.target = clamp_size(item.target, item.min_main, item.max_main); item.frozen = true; }
            item.border_main = item.target + item.main_pb;
        }
    }

    pub(super) fn freeze_all(items: &mut [Item], start: usize, end: usize) { for item in &mut items[start..end] { item.frozen = true; } }
    pub(super) fn outer_main(item: &Item, content: f32) -> f32 { content + item.main_pb + margin_sum(item.main_margin) }
    pub(crate) fn line_hyp_extent(items: &[Item], start: usize, end: usize, gap: f32) -> f32 {
        (start..end).map(|i| outer_main(&items[i], items[i].hyp)).sum::<f32>() + gap * (end - start).saturating_sub(1) as f32
    }
    pub(crate) fn line_extent(items: &[Item], start: usize, end: usize, gap: f32) -> f32 {
        (start..end).map(|i| outer_main(&items[i], items[i].target)).sum::<f32>() + gap * (end - start).saturating_sub(1) as f32
    }

    #[derive(Clone, Copy, PartialEq)]
    pub(super) enum PhysSide { Top, Right, Bottom, Left }
    impl PhysSide {
        fn opposite(self) -> Self {
            match self {
                Self::Top => Self::Bottom,
                Self::Right => Self::Left,
                Self::Bottom => Self::Top,
                Self::Left => Self::Right,
            }
        }
    }
    #[derive(Clone, Copy, PartialEq)]
    pub(super) enum AlignSide { Start, End }
    #[derive(Clone, Copy)]
    pub(crate) struct AxisCtx {
        pub(crate) is_inline: bool, pub(crate) reverse: bool, pub(crate) mode: WritingMode,
        pub(crate) dir: Direction, pub(crate) item_mode: WritingMode, pub(crate) item_dir: Direction,
    }
    pub(super) fn inline_start_side(mode: WritingMode, dir: Direction) -> PhysSide {
        match (mode, dir) {
            (WritingMode::HorizontalTb, Direction::Ltr) => PhysSide::Left,
            (WritingMode::HorizontalTb, Direction::Rtl) => PhysSide::Right,
            (WritingMode::SidewaysLr, Direction::Ltr) => PhysSide::Bottom,
            (WritingMode::SidewaysLr, Direction::Rtl) => PhysSide::Top,
            (_, Direction::Ltr) => PhysSide::Top,
            (_, Direction::Rtl) => PhysSide::Bottom,
        }
    }
    pub(super) fn block_start_side(mode: WritingMode) -> PhysSide {
        match mode {
            WritingMode::HorizontalTb => PhysSide::Top,
            WritingMode::VerticalRl | WritingMode::SidewaysRl => PhysSide::Right,
            WritingMode::VerticalLr | WritingMode::SidewaysLr => PhysSide::Left,
        }
    }
    pub(super) fn axis_start_side(is_inline: bool, mode: WritingMode, dir: Direction) -> PhysSide {
        if is_inline { inline_start_side(mode, dir) } else { block_start_side(mode) }
    }
    pub(super) fn self_start_side(ctx: AxisCtx) -> PhysSide {
        let horizontal = matches!(axis_start_side(ctx.is_inline, ctx.mode, ctx.dir), PhysSide::Left | PhysSide::Right);
        if horizontal {
            if ctx.item_mode.is_vertical() { block_start_side(ctx.item_mode) } else { inline_start_side(ctx.item_mode, ctx.item_dir) }
        } else if ctx.item_mode.is_vertical() {
            inline_start_side(ctx.item_mode, ctx.item_dir)
        } else {
            block_start_side(ctx.item_mode)
        }
    }
    pub(super) fn axis_side(align: AlignValue, ctx: AxisCtx) -> Option<AlignSide> {
        let start = axis_start_side(ctx.is_inline, ctx.mode, ctx.dir);
        let end = start.opposite();
        let horizontal = matches!(start, PhysSide::Left | PhysSide::Right);
        let side = match align {
            AlignValue::Start | AlignValue::Baseline => start,
            AlignValue::End | AlignValue::LastBaseline => end,
            AlignValue::Normal | AlignValue::Stretch | AlignValue::FlexStart => {
                if ctx.reverse { end } else { start }
            }
            AlignValue::FlexEnd => if ctx.reverse { start } else { end },
            AlignValue::SpaceBetween | AlignValue::SpaceAround | AlignValue::SpaceEvenly => {
                if ctx.reverse { end } else { start }
            }
            AlignValue::SelfStart => self_start_side(ctx),
            AlignValue::SelfEnd => self_start_side(ctx).opposite(),
            AlignValue::Left if horizontal => PhysSide::Left,
            AlignValue::Right if horizontal => PhysSide::Right,
            AlignValue::Left | AlignValue::Right => start,
            _ => return None,
        };
        Some(if side == start { AlignSide::Start } else { AlignSide::End })
    }
    pub(super) fn side_offset(side: AlignSide, reverse: bool, free: f32) -> f32 {
        match (side, reverse) {
            (AlignSide::Start, false) | (AlignSide::End, true) => 0.0,
            (AlignSide::Start, true) | (AlignSide::End, false) => free,
        }
    }

    pub(super) fn row_line_advance_safe(align: AlignValue, explicit: Option<f32>, max_block: f32, mode: WritingMode, dir: Direction) -> bool {
        if explicit.is_some() || max_block.is_finite() { return true; }
        if align == AlignValue::Center { return false; }
        let ctx = AxisCtx { is_inline: false, reverse: false, mode, dir, item_mode: mode, item_dir: dir };
        !matches!(axis_side(align, ctx), Some(AlignSide::End))
    }

    pub(crate) fn assign_column_offsets(items: &mut [Item], lines: &[Line], justify_content: (AlignValue, bool), container_main: f32, gap: f32, main_reverse: bool, mode: WritingMode, dir: Direction) {
        let ctx = AxisCtx { is_inline: false, reverse: main_reverse, mode, dir, item_mode: mode, item_dir: dir };
        for line in lines {
            let count = line.end - line.start;
            let gaps = gap * count.saturating_sub(1) as f32;
            let used_main = (line.start..line.end).map(|i| items[i].border_main + margin_sum(items[i].main_margin)).sum::<f32>() + gaps;
            let mut free_main = line.main_size - used_main;
            let auto_main: usize = (line.start..line.end).map(|i| items[i].main_margin.iter().filter(|m| m.is_none()).count()).sum();
            let share_main = if auto_main > 0 && free_main > 0.0 { free_main / auto_main as f32 } else { 0.0 };
            if auto_main > 0 && free_main > 0.0 { free_main = 0.0; }
            let (justify_offset, justify_extra) = justify(justify_content, free_main, count, ctx);
            let mut cursor = justify_offset;
            for item in &mut items[line.start..line.end] {
                let main_start = item.main_margin[0].unwrap_or(share_main);
                let main_end = item.main_margin[1].unwrap_or(share_main);
                cursor += main_start;
                let main_coord = cursor;
                cursor += item.border_main + main_end + gap + justify_extra;
                item.block_offset = if main_reverse { container_main - (main_coord + item.border_main) } else { main_coord };
            }
        }
    }

    /// Whether an alignment falls back to the start when there is no room.
    fn is_safe_without_room((align, is_safe): (AlignValue, bool)) -> bool {
        is_safe || matches!(align, AlignValue::SpaceAround | AlignValue::SpaceEvenly)
    }

    pub(crate) fn aligns_safely(own: &BoxStyle, container: &BoxStyle) -> bool {
        if own.align_self() == AlignValue::Auto { container.align_items_safe() } else { own.align_self_safe() }
    }

    pub(crate) fn align_lines(lines: &mut [Line], rule: (AlignValue, bool), container_cross: f32, gap: f32, wrap: FlexWrap, ctx: AxisCtx) {
        let align = rule.0;
        if lines.is_empty() { return; }
        if wrap == FlexWrap::NoWrap { lines[0].origin = 0.0; return; }
        let free = container_cross - (lines.iter().map(|l| l.cross).sum::<f32>() + gap * (lines.len() - 1) as f32);
        let (mut offset, mut extra) = (0.0f32, 0.0f32);
        match align {
            _ if free < 0.0 && is_safe_without_room(rule) => offset = side_offset(AlignSide::Start, ctx.reverse, free),
            AlignValue::Normal | AlignValue::Stretch => if free > 0.0 { let share = free / lines.len() as f32; for l in lines.iter_mut() { l.cross += share; } },
            AlignValue::Center => offset = free / 2.0,
            AlignValue::SpaceBetween if free > 0.0 && lines.len() > 1 => extra = free / (lines.len() - 1) as f32,
            AlignValue::SpaceAround if free > 0.0 => { extra = free / lines.len() as f32; offset = extra / 2.0; }
            AlignValue::SpaceEvenly if free > 0.0 => { extra = free / (lines.len() + 1) as f32; offset = extra; }
            AlignValue::SpaceAround | AlignValue::SpaceEvenly => offset = free / 2.0,
            AlignValue::SpaceBetween => {}
            _ => offset = side_offset(axis_side(align, ctx).unwrap_or(AlignSide::Start), ctx.reverse, free),
        }
        let mut cursor = offset;
        for line in lines.iter_mut() { line.origin = cursor; cursor += line.cross + gap + extra; }
    }

    pub(crate) fn justify(rule: (AlignValue, bool), free: f32, count: usize, ctx: AxisCtx) -> (f32, f32) {
        let align = rule.0;
        match align {
            _ if free < 0.0 && is_safe_without_room(rule) => (side_offset(AlignSide::Start, ctx.reverse, free), 0.0),
            AlignValue::Center => (free / 2.0, 0.0),
            AlignValue::SpaceBetween if free > 0.0 && count > 1 => (0.0, free / (count - 1) as f32),
            AlignValue::SpaceAround if free > 0.0 => { let extra = free / count as f32; (extra / 2.0, extra) }
            AlignValue::SpaceEvenly if free > 0.0 => { let extra = free / (count + 1) as f32; (extra, extra) }
            AlignValue::SpaceAround | AlignValue::SpaceEvenly => (free / 2.0, 0.0),
            AlignValue::SpaceBetween | AlignValue::Normal | AlignValue::Stretch | AlignValue::Auto => (0.0, 0.0),
            _ => (side_offset(axis_side(align, ctx).unwrap_or(AlignSide::Start), ctx.reverse, free), 0.0),
        }
    }
    pub(crate) fn align_offset((align, is_safe): (AlignValue, bool), free: f32, line_baseline: f32, margin_start: f32, baseline: f32, has_baseline: bool, ctx: AxisCtx) -> f32 {
        match align {
            AlignValue::Baseline | AlignValue::LastBaseline if has_baseline => line_baseline - margin_start - baseline,
            _ if is_safe && free < 0.0 => side_offset(AlignSide::Start, ctx.reverse, free),
            AlignValue::Center => free / 2.0,
            _ => side_offset(axis_side(align, ctx).unwrap_or(AlignSide::Start), ctx.reverse, free),
        }
    }
    pub(crate) fn effective_align(self_align: AlignValue, items_align: AlignValue) -> AlignValue {
        let value = match self_align { AlignValue::Auto => items_align, other => other };
        match value { AlignValue::Auto | AlignValue::Normal => AlignValue::Stretch, other => other }
    }
    pub(crate) fn aligns_by_baseline(item: &Item, align: AlignValue) -> bool {
        matches!(align, AlignValue::Baseline | AlignValue::LastBaseline)
            && item.cross_margin[0].is_some()
            && item.cross_margin[1].is_some()
    }
    pub(crate) fn is_oof(style: &BoxStyle) -> bool { matches!(style.position, PositionKind::Absolute | PositionKind::Fixed) }

    pub(super) fn take_flex_oof(
        ctx: &mut Ctx<'_>, box_id: BoxId, style: &BoxStyle, oof_mark: usize,
        container_frag: FragmentId, container_phys: PhysicalSize, border: E4, space: &ConstraintSpace,
    ) -> bool {
        let root = ctx.boxes.root() == Some(box_id);
        if !style.is_abs_cb() && !root { return false; }
        let fixed_cb = style.is_fixed_cb() || root;
        let owned = ctx.take_oof_candidates(oof_mark, fixed_cb);
        if owned.is_empty() { return false; }
        let cb_padding_rect = PhysicalRect {
            x: border[3], y: border[0],
            width: (container_phys.width - border[1] - border[3]).max(0.0),
            height: (container_phys.height - border[0] - border[2]).max(0.0),
        };
        let viewport = ctx.doc.map_or(
            PhysicalSize { width: space.available.inline, height: space.available.block },
            |d| PhysicalSize { width: d.viewport().width, height: d.viewport().height },
        );
        crate::fc::replaced_oof::layout_oof_candidates(ctx, container_frag, cb_padding_rect, viewport, owned);
        true
    }

    pub(crate) fn scroll_size(
        border_rect: PhysicalRect, padding: E4, mode: WritingMode, dir: Direction,
        (is_row, cross_reverse): (bool, bool), (max_x, max_y, min_x, min_y): (f32, f32, f32, f32),
    ) -> PhysicalSize {
        let (pad_l, pad_t) = (padding[3], padding[0]);
        let horizontal = !mode.is_vertical();
        let include_min_x = if horizontal {
            dir == Direction::Rtl || (!is_row && cross_reverse)
        } else {
            matches!(mode, WritingMode::VerticalRl | WritingMode::SidewaysRl) || (is_row && cross_reverse)
        };
        let include_min_y = if horizontal {
            is_row && cross_reverse
        } else {
            dir == Direction::Rtl || (!is_row && cross_reverse)
        };
        let width = if include_min_x { max_x - min_x + pad_l } else { max_x };
        let height = if include_min_y { max_y - min_y + pad_t } else { max_y };
        PhysicalSize { width: width.max(border_rect.width), height: height.max(border_rect.height) }
    }

    pub(crate) fn measure_space_cfg(cfg: &Cfg<'_>) -> ConstraintSpace {
        measure_space(cfg.space, cfg.content_inline.max(0.0), cfg.content_inline.max(0.0))
    }

    pub(crate) fn child_space(cfg: &Cfg<'_>, inline: f32, block: f32, block_known: bool) -> ConstraintSpace {
        let (mode, dir) = (cfg.style.writing_mode, cfg.style.direction);
        let (inline, block) = (inline.max(0.0), block.max(0.0));
        let mut cs = ConstraintSpace {
            writing_mode: mode, direction: dir, available: LogicalSize { inline, block }, pct_inline: Some(cfg.content_inline.max(0.0)),
            pct_block: block_known.then_some(block), fixed_inline: Some(inline), fixed_block: block_known.then_some(block),
            used_inline: Some(inline), used_block: block_known.then_some(block),
            is_new_bfc: true, definite_block: false, stretch_collapses: (false, false),
            quirk_pct_block: false, orthogonal: false, ignore_preferred_inline: false,
            ..cfg.space.clone()
        };
        cs.set_annotation_space(0.0);
        cs.set_trim_start(false);
        cs.set_trim_end(false);
        cs.set_subgrid_cols(None);
        cs.set_subgrid_rows(None);
        cs.set_subgrid_gaps(None);
        cs
    }
    pub(crate) fn item_child_space(ctx: &Ctx<'_>, cfg: &Cfg<'_>, box_id: BoxId, inline: f32, block: f32, block_known: bool) -> ConstraintSpace {
        let mut cs = child_space(cfg, inline, block, block_known);
        let is_table = ctx.boxes.get(box_id).is_some_and(|node| matches!(node.kind, BoxKind::Table | BoxKind::AnonymousTableWrapper));
        let pct_table = is_table && ctx.boxes.style(box_id).is_some_and(|style| matches!(style.width, LengthPctAuto::Percent(_)) || matches!(style.height, LengthPctAuto::Percent(_)) || matches!(style.width, LengthPctAuto::Calc { pct, .. } if pct != 0.0) || matches!(style.height, LengthPctAuto::Calc { pct, .. } if pct != 0.0));
        if pct_table {
            cs.pct_inline = None;
        }
        cs
    }
    pub(super) fn probe_orthogonal_size(ctx: &mut Ctx<'_>, child: BoxId, cfg: &Cfg<'_>, inline_size: f32) -> PhysicalSize {
        let Some((mode, dir)) = ctx.boxes.style(child).map(|style| (style.writing_mode, style.direction)) else { return PhysicalSize::default() };
        let inline_size = inline_size.max(0.0);
        let block_avail = if cfg.is_row { cfg.content_inline } else { cfg.content_block.unwrap_or(cfg.space.available.block) }.max(0.0);
        let mut cs = cfg.space.clone();
        cs.writing_mode = mode;
        cs.direction = dir;
        cs.available = LogicalSize { inline: inline_size, block: block_avail };
        cs.pct_inline = Some(inline_size);
        cs.pct_block = None;
        cs.fixed_inline = Some(inline_size);
        cs.fixed_block = None;
        cs.used_inline = Some(inline_size);
        cs.used_block = None;
        cs.definite_block = false;
        cs.is_new_bfc = true;
        cs.orthogonal = false;
        cs.ignore_preferred_inline = false;
        cs.set_trim_start(false);
        cs.set_trim_end(false);
        ctx.probe(child, &cs).size
    }
    pub(super) fn probe_border_height(ctx: &mut Ctx<'_>, child: BoxId, cs: &ConstraintSpace) -> f32 {
        let size = ctx.probe(child, cs).size;
        if cs.writing_mode.is_vertical() { size.width } else { size.height }
    }
    pub(crate) fn oof_static_position(ctx: &mut Ctx<'_>, child: BoxId, cfg: &Cfg<'_>, content_block: f32, origin: [f32; 2], container: PhysicalSize) -> OofStaticPosition {
        let style = cfg.style;
        let measure = measure_space_cfg(cfg);
        let Some(node) = ctx.boxes.get(child) else { return OofStaticPosition::default() };
        let s = ctx.boxes.style_by_id(node.style_id);
        let (mode, dir) = (style.writing_mode, style.direction);
        let basis = cfg.content_inline;
        let pad = s.padding().map(|v| v.resolve(basis).max(0.0));
        let border = s.border.map(|v| v.max(0.0));
        let pb_log = logical_f32(std::array::from_fn(|i| pad[i] + border[i]), mode, dir);
        let margin_log = logical_margins(s.margin.map(|v| resolve_len(v, Some(basis))), mode, dir);
        let m_inline = [margin_log[0].unwrap_or(0.0), margin_log[1].unwrap_or(0.0)];
        let m_block = [margin_log[2].unwrap_or(0.0), margin_log[3].unwrap_or(0.0)];
        let (pb_i, pb_b) = (pb_log[0] + pb_log[1], pb_log[2] + pb_log[3]);
        let to_content = |v: f32, inset: f32| match s.box_sizing { BoxSizing::BorderBox => (v.max(0.0) - inset).max(0.0), BoxSizing::ContentBox => v.max(0.0) };
        let w_prop = s.width.resolve(Some(basis)).map(|v| to_content(v, pb_i));
        let h_prop = s.height.resolve(cfg.space.pct_block).map(|v| to_content(v, pb_b));
        let intrinsic = ctx.measure_intrinsic(child, &measure);
        let avail_inline = (basis - pb_i - m_inline[0] - m_inline[1]).max(0.0);
        let inline_content = w_prop.unwrap_or_else(|| intrinsic.max_content.max(intrinsic.min_content).max(0.0).min(avail_inline));
        let mut cs = child_space(cfg, inline_content, 0.0, false);
        cs.abs_block_y = cfg.space.abs_block_y;
        let border_i = inline_content + pb_i;
        let border_b = h_prop.map_or_else(|| probe_border_height(ctx, child, &cs), |v| v + pb_b);
        let (main_size, cross_size) = if cfg.is_row { (cfg.content_inline, content_block) } else { (content_block, cfg.content_inline) };
        let (main_m, cross_m) = if cfg.is_row { (m_inline, m_block) } else { (m_block, m_inline) };
        let (main_border, cross_border) = if cfg.is_row { (border_i, border_b) } else { (border_b, border_i) };
        let align = effective_align(s.align_self(), style.align_items());
        let free_main = main_size - (main_border + main_m[0] + main_m[1]);
        let free_cross = cross_size - (cross_border + cross_m[0] + cross_m[1]);
        let main_ctx = AxisCtx { is_inline: cfg.is_row, reverse: cfg.main_reverse, mode, dir, item_mode: s.writing_mode, item_dir: s.direction };
        // Space around the only item centres it, also where it has no room.
        let main_align = match style.justify_content() {
            AlignValue::SpaceAround | AlignValue::SpaceEvenly => AlignValue::Center,
            other => other,
        };
        let (justify_offset, _) = justify((main_align, style.justify_content_safe()), free_main, 1, main_ctx);
        let cross_ctx = AxisCtx { is_inline: !cfg.is_row, reverse: cfg.cross_reverse, mode, dir, item_mode: s.writing_mode, item_dir: s.direction };
        let cross_offset = align_offset((align, aligns_safely(s, style)), free_cross, 0.0, 0.0, 0.0, false, cross_ctx);
        let main_coord = justify_offset;
        let cross_coord = cross_offset;
        let main_logical = if cfg.main_reverse { main_size - (main_coord + main_border) } else { main_coord };
        let cross_logical = if cfg.cross_reverse { cross_size - (cross_coord + cross_border) } else { cross_coord };
        let (inline_from_content, block_from_content) = if cfg.is_row { (main_logical, cross_logical) } else { (cross_logical, main_logical) };
        let margin_box = LogicalRect {
            origin: LogicalPoint { inline: origin[0] + inline_from_content, block: origin[1] + block_from_content },
            size: LogicalSize { inline: border_i + m_inline[0] + m_inline[1], block: border_b + m_block[0] + m_block[1] },
        };
        let rect = margin_box.to_physical(container, mode, dir);
        let main_center = matches!(style.justify_content(), AlignValue::Center);
        let cross_center = align == AlignValue::Center;
        let (center_i, center_b) = if cfg.is_row {
            (
                main_center.then(|| origin[0] + cfg.content_inline * 0.5),
                cross_center.then(|| origin[1] + content_block * 0.5),
            )
        } else {
            (
                cross_center.then(|| origin[0] + cfg.content_inline * 0.5),
                main_center.then(|| origin[1] + content_block * 0.5),
            )
        };
        let center_phys = LogicalRect {
            origin: LogicalPoint {
                inline: center_i.unwrap_or(0.0),
                block: center_b.unwrap_or(0.0),
            },
            size: LogicalSize::default(),
        }
        .to_physical(container, mode, dir);
        let (x_center, y_center) = if mode.is_vertical() {
            (center_b.map(|_| center_phys.x), center_i.map(|_| center_phys.y))
        } else {
            (center_i.map(|_| center_phys.x), center_b.map(|_| center_phys.y))
        };
        OofStaticPosition {
            x: rect.x,
            y: rect.y,
            x_center,
            y_center,
            ..OofStaticPosition::default()
        }
    }
    pub(crate) fn relative_offset(style: &BoxStyle, cb_inline: f32, cb_block: Option<f32>) -> (f32, f32) {
        if style.position != PositionKind::Relative { return (0.0, 0.0); }
        let [top, right, bottom, left] = style.inset();
        let (left, right) = (left.resolve(Some(cb_inline)), right.resolve(Some(cb_inline)));
        let (top, bottom) = (top.resolve(cb_block), bottom.resolve(cb_block));
        let x = match style.direction { Direction::Ltr => left.or(right.map(|value| -value)), Direction::Rtl => right.map(|value| -value).or(left) }.unwrap_or(0.0);
        let y = top.or(bottom.map(|value| -value)).unwrap_or(0.0);
        (x, y)
    }
    pub(super) fn ensure_frag(ctx: &mut Ctx<'_>, item: &mut Item, cs: &ConstraintSpace, exclusions: &mut ExclusionSpace) -> FragmentId {
        if let Some(frag) = item.frag { return frag; }
        let frag = ctx.layout_child(item.box_id, cs, exclusions);
        item.frag = Some(frag); frag
    }
    pub(super) fn place_fragment(ctx: &mut Ctx<'_>, frag_id: FragmentId, target: PhysicalRect, padding: PhysicalEdges, border: PhysicalEdges, margin: PhysicalEdges) {
        let Some(fragment) = ctx.fragments.get(frag_id) else { return };
        let old_ink = fragment.ink_overflow(ctx.fragments);
        let old_scroll = fragment.scroll_overflow(ctx.fragments);
        if let Some(f) = ctx.fragments.get_mut(frag_id) {
            f.border_rect = target;
        }
        ctx.fragments.set_padding(frag_id, padding);
        ctx.fragments.set_border(frag_id, border);
        ctx.fragments.set_margin(frag_id, margin);
        let border_local = rect(0.0, 0.0, target.width, target.height);
        ctx.fragments.set_ink_overflow(frag_id, union_rect(border_local, old_ink));
        ctx.fragments.set_scroll_overflow(frag_id, PhysicalSize { width: old_scroll.width.max(target.width), height: old_scroll.height.max(target.height) });
    }
    pub(crate) fn resolve_len(value: LengthPctAuto, basis: Option<f32>) -> Option<f32> { value.resolve(basis).filter(|v| v.is_finite()) }
    pub(crate) fn resolve_box(value: LengthPctAuto, basis: Option<f32>, pb: f32, sizing: BoxSizing) -> Option<f32> {
        resolve_len(value, basis).map(|v| match sizing { BoxSizing::BorderBox => (v.max(0.0) - pb).max(0.0), BoxSizing::ContentBox => v.max(0.0) })
    }
    pub(crate) fn box_border_size(style: &BoxStyle, value: f32, inset: f32) -> f32 {
        match style.box_sizing { BoxSizing::BorderBox => value.max(inset), BoxSizing::ContentBox => value + inset }
    }
    pub(crate) fn clamp_size(value: f32, min: f32, max: f32) -> f32 { value.max(min).min(max.max(min)) }
    pub(super) fn clamp_border(value: f32, min: Option<f32>, max: Option<f32>, floor: f32) -> f32 {
        let min = min.unwrap_or(floor).max(floor); value.max(min).min(max.unwrap_or(f32::INFINITY).max(min))
    }
    pub(crate) fn logical_f32(values: E4, mode: WritingMode, dir: Direction) -> E4 {
        let e = PhysicalEdges { top: values[0], right: values[1], bottom: values[2], left: values[3] }.to_logical(mode, dir);
        [e.inline_start, e.inline_end, e.block_start, e.block_end]
    }
    pub(crate) fn logical_margins(values: [Option<f32>; 4], mode: WritingMode, dir: Direction) -> [Option<f32>; 4] {
        let v = PhysicalEdges { top: values[0].unwrap_or(0.0), right: values[1].unwrap_or(0.0), bottom: values[2].unwrap_or(0.0), left: values[3].unwrap_or(0.0) }.to_logical(mode, dir);
        let f = PhysicalEdges { top: flag(values[0]), right: flag(values[1]), bottom: flag(values[2]), left: flag(values[3]) }.to_logical(mode, dir);
        let (va, fa) = ([v.inline_start, v.inline_end, v.block_start, v.block_end], [f.inline_start, f.inline_end, f.block_start, f.block_end]);
        std::array::from_fn(|i| if fa[i] > 0.5 { None } else { Some(va[i]) })
    }
    pub(super) fn flag(value: Option<f32>) -> f32 { if value.is_none() { 1.0 } else { 0.0 } }
    pub(crate) fn margin_sum(margin: [Option<f32>; 2]) -> f32 { margin[0].unwrap_or(0.0) + margin[1].unwrap_or(0.0) }
    pub(super) fn rect(x: f32, y: f32, width: f32, height: f32) -> PhysicalRect { PhysicalRect { x, y, width, height } }
    pub(super) fn pe([top, right, bottom, left]: E4) -> PhysicalEdges { PhysicalEdges { top, right, bottom, left } }
    pub(super) fn union_rect(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
        let (x0, y0) = (a.x.min(b.x), a.y.min(b.y));
        let (x1, y1) = ((a.x + a.width).max(b.x + b.width), (a.y + a.height).max(b.y + b.height));
        rect(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
    }
}

use helpers::*;

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;
    use crate::box_tree::{BoxKind, BoxTree};
    use crate::fragment::{Fragment, FragmentPayload, FragmentTree, LayoutCache};
    use crate::style_extract::{DisplayMode, LengthPct};
    use wave_text::TextContext;

    macro_rules! style { ($($f:ident: $v:expr),* $(,)?) => { BoxStyle { $($f: $v,)* ..BoxStyle::default() } } }
    fn p(v: f32) -> LengthPctAuto { LengthPctAuto::Px(v) }
    fn lp(v: f32) -> LengthPct { LengthPct::Px(v) }
    fn add(tree: &mut BoxTree, parent: Option<BoxId>, kind: BoxKind, style: BoxStyle) -> BoxId {
        let id = tree.alloc_box_with_style(kind, None, style);
        if let Some(parent) = parent { tree.append_child(parent, id); }
        id
    }
    fn flex_box(tree: &mut BoxTree, style: BoxStyle) -> BoxId { add(tree, None, BoxKind::Flex, style) }
    fn child_box(tree: &mut BoxTree, parent: BoxId, style: BoxStyle) -> BoxId { add(tree, Some(parent), BoxKind::Block, style) }
    fn text(tree: &mut BoxTree, parent: BoxId, value: &str, style: BoxStyle) {
        let sid = tree.push_style(style);
        let id = tree.alloc_synthetic_text(value.into(), sid);
        tree.append_child(parent, id);
    }
    fn layout_banded(boxes: &BoxTree, root_box: BoxId, band: (f32, f32)) -> (FragmentTree, FragmentId) {
        let (mut text, mut fragments, mut cache) = (TextContext::new(), FragmentTree::new(), LayoutCache::new());
        let mut space = ConstraintSpace::for_viewport(800.0, 800.0, WritingMode::HorizontalTb, Direction::Ltr, false);
        space.keep_inline_band = band;
        let root = { let mut ctx = LayoutCtx::new(None, boxes, &mut text, &mut fragments, &mut cache); layout_flex(&mut ctx, root_box, &space) };
        (fragments, root)
    }
    fn layout(boxes: &BoxTree, root_box: BoxId) -> (FragmentTree, FragmentId) {
        let (mut text, mut fragments, mut cache) = (TextContext::new(), FragmentTree::new(), LayoutCache::new());
        let space = ConstraintSpace::for_viewport(800.0, 600.0, WritingMode::HorizontalTb, Direction::Ltr, false);
        let root = { let mut ctx = LayoutCtx::new(None, boxes, &mut text, &mut fragments, &mut cache); layout_flex(&mut ctx, root_box, &space) };
        (fragments, root)
    }
    fn find(frags: &FragmentTree, root: FragmentId, box_id: BoxId) -> &Fragment {
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let frag = frags.get(id).expect("fragment");
            if frag.box_id == box_id { return frag; }
            stack.extend(frags.children(id));
        }
        panic!("missing fragment");
    }
    fn at(frags: &FragmentTree, root: FragmentId, box_id: BoxId, e: (f32, f32, f32, f32)) {
        let r = find(frags, root, box_id).border_rect;
        for (a, b) in [(r.x, e.0), (r.y, e.1), (r.width, e.2), (r.height, e.3)] { assert!((a - b).abs() < 1e-3, "expected {b}, got {a}"); }
    }
    #[test]
    fn row_flex_grow_with_gap() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, BoxStyle {
                display: DisplayMode::Flex,
                width: p(400.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.column_gap = lp(10.0);
            }));
        let ids: Vec<BoxId> = [1.0, 2.0, 1.0].map(|grow| child_box(&mut tree, flex, BoxStyle {
                width: p(10.0),
                height: p(20.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_grow = grow;
                rare.flex_basis = p(0.0);
            }))).to_vec();
        let (frags, root) = layout(&tree, flex);
        at(&frags, root, ids[0], (0.0, 0.0, 95.0, 20.0));
        at(&frags, root, ids[1], (105.0, 0.0, 190.0, 20.0));
        at(&frags, root, ids[2], (305.0, 0.0, 95.0, 20.0));
        at(&frags, root, flex, (0.0, 0.0, 400.0, 20.0));
    }
    #[test]
    fn flex_shrink_clamps_at_min_width() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, style! { width: p(250.0) });
        let first = child_box(&mut tree, flex, style! { width: p(200.0), height: p(20.0) });
        let second = child_box(&mut tree, flex, BoxStyle {
                width: p(200.0),
                height: p(20.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.min_width = p(150.0);
            }));
        let (frags, root) = layout(&tree, flex);
        at(&frags, root, first, (0.0, 0.0, 100.0, 20.0));
        at(&frags, root, second, (100.0, 0.0, 150.0, 20.0));
    }
    #[test]
    fn wrap_lines_with_align_content_and_gaps() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, BoxStyle {
                width: p(200.0),
                height: p(200.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_wrap = FlexWrap::Wrap;
                rare.align_content = AlignValue::SpaceBetween;
                rare.row_gap = lp(10.0);
                rare.column_gap = lp(10.0);
            }));
        let ids: Vec<BoxId> = (0..4).map(|_| child_box(&mut tree, flex, style! { width: p(80.0), height: p(40.0) })).collect();
        let (frags, root) = layout(&tree, flex);
        at(&frags, root, ids[0], (0.0, 0.0, 80.0, 40.0));
        at(&frags, root, ids[1], (90.0, 0.0, 80.0, 40.0));
        at(&frags, root, ids[2], (0.0, 160.0, 80.0, 40.0));
        at(&frags, root, ids[3], (90.0, 160.0, 80.0, 40.0));
        at(&frags, root, flex, (0.0, 0.0, 200.0, 200.0));
    }
    #[test]
    fn column_and_row_reverse_honor_order() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, BoxStyle {
                width: p(100.0),
                height: p(100.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_direction = FlexDirection::Column;
            }));
        let first = child_box(&mut tree, flex, BoxStyle {
                height: p(20.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.order = 2;
            }));
        let second = child_box(&mut tree, flex, BoxStyle {
                height: p(30.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.order = 1;
            }));
        let (frags, root) = layout(&tree, flex);
        at(&frags, root, second, (0.0, 0.0, 100.0, 30.0));
        at(&frags, root, first, (0.0, 30.0, 100.0, 20.0));
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, BoxStyle {
                width: p(200.0),
                height: p(40.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_direction = FlexDirection::RowReverse;
            }));
        let first = child_box(&mut tree, flex, BoxStyle {
                width: p(50.0),
                height: p(40.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.order = 2;
            }));
        let second = child_box(&mut tree, flex, BoxStyle {
                width: p(50.0),
                height: p(40.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.order = 1;
            }));
        let (frags, root) = layout(&tree, flex);
        at(&frags, root, second, (150.0, 0.0, 50.0, 40.0));
        at(&frags, root, first, (100.0, 0.0, 50.0, 40.0));
    }
    #[test]
    fn tall_column_flex_evicts_far_below_glyphs() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, BoxStyle {
                display: DisplayMode::Flex,
                width: p(200.0),
                height: p(5000.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_direction = FlexDirection::Column;
            }));
        let ids: Vec<BoxId> = (0..10).map(|_| {
            let item = child_box(&mut tree, flex, BoxStyle {
                width: p(200.0),
                height: p(500.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_shrink = 0.0;
            }));
            text(&mut tree, item, "hello world", style! { font_size: 16.0 });
            item
        }).collect();
        let (frags, root) = layout_banded(&tree, flex, (-1600.0, 2400.0));
        at(&frags, root, ids[0], (0.0, 0.0, 200.0, 500.0));
        at(&frags, root, ids[9], (0.0, 4500.0, 200.0, 500.0));
        assert!(matches!(find(&frags, root, ids[0]).payload(), FragmentPayload::LineRange { .. }));
        assert!(matches!(find(&frags, root, ids[9]).payload(), FragmentPayload::EvictedInline { .. }));
        assert!(!frags.glyphs().is_empty());
    }
    #[test]
    fn tall_wrapping_row_flex_evicts_far_below_glyphs() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, BoxStyle {
                display: DisplayMode::Flex,
                width: p(200.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_wrap = FlexWrap::Wrap;
            }));
        let ids: Vec<BoxId> = (0..10).map(|_| {
            let item = child_box(&mut tree, flex, BoxStyle {
                width: p(200.0),
                height: p(500.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_shrink = 0.0;
            }));
            text(&mut tree, item, "hello world", style! { font_size: 16.0 });
            item
        }).collect();
        let (frags, root) = layout_banded(&tree, flex, (-1600.0, 2400.0));
        at(&frags, root, ids[0], (0.0, 0.0, 200.0, 500.0));
        at(&frags, root, ids[9], (0.0, 4500.0, 200.0, 500.0));
        assert!(matches!(find(&frags, root, ids[0]).payload(), FragmentPayload::LineRange { .. }));
        assert!(matches!(find(&frags, root, ids[9]).payload(), FragmentPayload::EvictedInline { .. }));
        assert!(!frags.glyphs().is_empty());
    }
    #[test]
    fn column_flex_stretches_wrapping_row_child() {
        let mut tree = BoxTree::new();
        let column = flex_box(&mut tree, BoxStyle {
                display: DisplayMode::Flex,
                width: p(200.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_direction = FlexDirection::Column;
            }));
        let row = add(&mut tree, Some(column), BoxKind::Flex, BoxStyle {
                display: DisplayMode::Flex,
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_wrap = FlexWrap::Wrap;
            }));
        let ids: Vec<BoxId> = (0..10).map(|_| {
            let item = child_box(&mut tree, row, BoxStyle {
                width: p(200.0),
                height: p(500.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_shrink = 0.0;
            }));
            text(&mut tree, item, "hello world", style! { font_size: 16.0 });
            item
        }).collect();
        let (frags, root) = layout_banded(&tree, column, (-1600.0, 2400.0));
        at(&frags, root, row, (0.0, 0.0, 200.0, 5000.0));
        at(&frags, root, ids[0], (0.0, 0.0, 200.0, 500.0));
        at(&frags, root, ids[9], (0.0, 4500.0, 200.0, 500.0));
        assert!(matches!(find(&frags, root, ids[0]).payload(), FragmentPayload::LineRange { .. }));
        assert!(matches!(find(&frags, root, ids[9]).payload(), FragmentPayload::EvictedInline { .. }));
        assert!(!frags.glyphs().is_empty());
    }
    #[test]
    fn deep_nested_flex_containers_reuse_and_drop_scratch() {
        assert!(std::mem::size_of::<FlexScratch>() < std::mem::size_of::<Item>());
        let mut tree = BoxTree::new();
        let root = flex_box(&mut tree, BoxStyle {
                display: DisplayMode::Flex,
                width: p(200.0),
                height: p(10.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_direction = FlexDirection::Column;
            }));
        let mut parent = root;
        for _ in 0..20 {
            parent = add(&mut tree, Some(parent), BoxKind::Flex, BoxStyle {
                display: DisplayMode::Flex,
                width: p(200.0),
                height: p(10.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_direction = FlexDirection::Column;
            }));
        }
        let leaf = child_box(&mut tree, parent, style! { width: p(200.0), height: p(10.0) });
        let started = std::time::Instant::now();
        let (frags, frag_root) = layout(&tree, root);
        assert!(started.elapsed().as_millis() < 200, "took {:?}", started.elapsed());
        at(&frags, frag_root, root, (0.0, 0.0, 200.0, 10.0));
        at(&frags, frag_root, leaf, (0.0, 0.0, 200.0, 10.0));
    }
    #[test]
    fn auto_min_main_size_uses_min_content_and_respects_overflow() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, style! { width: p(50.0), height: p(20.0) });
        let item = child_box(&mut tree, flex, style! {});
        child_box(&mut tree, item, style! { width: p(80.0), height: p(10.0) });
        let (frags, root) = layout(&tree, flex);
        at(&frags, root, item, (0.0, 0.0, 80.0, 20.0));

        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, style! { width: p(50.0), height: p(20.0) });
        let item = child_box(&mut tree, flex, style! { overflow_x: OverflowMode::Hidden });
        child_box(&mut tree, item, style! { width: p(80.0), height: p(10.0) });
        let (frags, root) = layout(&tree, flex);
        at(&frags, root, item, (0.0, 0.0, 50.0, 20.0));
    }

    #[test]
    fn stretched_row_item_gives_child_definite_percentage_height() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, style! { width: p(200.0), height: p(100.0) });
        let item = child_box(&mut tree, flex, style! { width: p(100.0) });
        let inner = child_box(&mut tree, item, style! { height: LengthPctAuto::Percent(1.0) });
        let (frags, root) = layout(&tree, flex);
        at(&frags, root, item, (0.0, 0.0, 100.0, 100.0));
        at(&frags, root, inner, (0.0, 0.0, 100.0, 100.0));
    }

    #[test]
    fn column_item_relayout_uses_flexed_definite_height() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, BoxStyle {
                width: p(100.0),
                height: p(200.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_direction = FlexDirection::Column;
            }));
        let item = child_box(&mut tree, flex, BoxStyle {
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_grow = 1.0;
            }));
        let inner = child_box(&mut tree, item, style! { height: LengthPctAuto::Percent(1.0) });
        let (frags, root) = layout(&tree, flex);
        at(&frags, root, item, (0.0, 0.0, 100.0, 200.0));
        at(&frags, root, inner, (0.0, 0.0, 100.0, 200.0));
    }

    #[test]
    fn percentage_row_gap_ignores_viewport_in_indefinite_container() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, BoxStyle {
                width: p(200.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_wrap = FlexWrap::Wrap;
                rare.row_gap = LengthPct::Percent(0.5);
            }));
        let first = child_box(&mut tree, flex, style! { width: p(200.0), height: p(20.0) });
        let second = child_box(&mut tree, flex, style! { width: p(200.0), height: p(20.0) });
        let (frags, root) = layout(&tree, flex);
        at(&frags, root, first, (0.0, 0.0, 200.0, 20.0));
        at(&frags, root, second, (0.0, 20.0, 200.0, 20.0));
    }

    #[test]
    fn relative_offset_shifts_flex_item() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, style! { width: p(200.0), height: p(100.0) });
        let item = child_box(&mut tree, flex, BoxStyle {
                width: p(50.0),
                height: p(20.0),
                position: PositionKind::Relative,
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.inset = [p(5.0), LengthPctAuto::Auto, LengthPctAuto::Auto, p(10.0)];
            }));
        let (frags, root) = layout(&tree, flex);
        at(&frags, root, item, (10.0, 5.0, 50.0, 20.0));
    }

    #[test]
    fn percent_height_ignores_indefinite_block_basis() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, style! { width: p(200.0), height: LengthPctAuto::Percent(0.5) });
        let child = child_box(&mut tree, flex, style! { width: p(50.0), height: p(20.0) });
        let (mut text, mut fragments, mut cache) = (TextContext::new(), FragmentTree::new(), LayoutCache::new());
        let mut space = ConstraintSpace::for_viewport(800.0, 600.0, WritingMode::HorizontalTb, Direction::Ltr, false);
        space.pct_block = None;
        let root = { let mut ctx = LayoutCtx::new(None, &tree, &mut text, &mut fragments, &mut cache); layout_flex(&mut ctx, flex, &space) };
        at(&fragments, root, child, (0.0, 0.0, 50.0, 20.0));
        at(&fragments, root, flex, (0.0, 0.0, 200.0, 20.0));
    }

    #[test]
    fn single_line_wrap_applies_align_content() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, BoxStyle {
                width: p(200.0),
                height: p(100.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_wrap = FlexWrap::Wrap;
                rare.align_content = AlignValue::Center;
            }));
        let child = child_box(&mut tree, flex, style! { width: p(50.0), height: p(20.0) });
        let (frags, root) = layout(&tree, flex);
        at(&frags, root, child, (0.0, 40.0, 50.0, 20.0));
    }

    #[test]
    fn single_line_wrap_space_between_stays_finite() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, BoxStyle {
                width: p(200.0),
                height: p(100.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_wrap = FlexWrap::Wrap;
                rare.align_content = AlignValue::SpaceBetween;
            }));
        let child = child_box(&mut tree, flex, style! { width: p(50.0), height: p(20.0) });
        let (frags, root) = layout(&tree, flex);
        at(&frags, root, child, (0.0, 0.0, 50.0, 20.0));
    }

    #[test]
    fn min_height_stretches_single_line_items() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, BoxStyle {
                width: p(200.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.min_height = p(100.0);
            }));
        let child = child_box(&mut tree, flex, style! { width: p(50.0) });
        let (frags, root) = layout(&tree, flex);
        at(&frags, root, child, (0.0, 0.0, 50.0, 100.0));
        at(&frags, root, flex, (0.0, 0.0, 200.0, 100.0));
    }

    #[test]
    fn column_wrap_stretches_items_after_align_content() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, BoxStyle {
                width: p(200.0),
                height: p(100.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_direction = FlexDirection::Column;
                rare.flex_wrap = FlexWrap::Wrap;
            }));
        let first = child_box(&mut tree, flex, style! { height: p(60.0) });
        let second = child_box(&mut tree, flex, style! { height: p(60.0) });
        let (frags, root) = layout(&tree, flex);
        at(&frags, root, first, (0.0, 0.0, 100.0, 60.0));
        at(&frags, root, second, (100.0, 0.0, 100.0, 60.0));
    }

    #[test]
    fn column_non_stretch_clamps_width_to_container() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, BoxStyle {
                width: p(100.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_direction = FlexDirection::Column;
                rare.align_items = AlignValue::Start;
            }));
        let child = child_box(&mut tree, flex, style! { height: p(20.0) });
        text(&mut tree, child, "hello world hello world hello world hello world", style! { font_size: 16.0 });
        let (frags, root) = layout(&tree, flex);
        at(&frags, root, child, (0.0, 0.0, 100.0, 20.0));
    }

    #[test]
    fn block_auto_margins_center_flex_container() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, style! {
            width: p(200.0), margin: [p(0.0), LengthPctAuto::Auto, p(0.0), LengthPctAuto::Auto]
        });
        let (frags, root) = layout(&tree, flex);
        let fragment = find(&frags, root, flex);
        let margin = fragment.margin(&frags);
        assert!((margin.left - 300.0).abs() < 1e-3, "left={}", margin.left);
        assert!((margin.right - 300.0).abs() < 1e-3, "right={}", margin.right);
    }

    #[test]
    fn abspos_child_static_position_follows_alignment() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, BoxStyle {
                width: p(200.0),
                height: p(100.0),
                border: [1.0, 2.0, 3.0, 4.0],
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.justify_content = AlignValue::Center;
                rare.align_items = AlignValue::Center;
                rare.padding = [5.0, 6.0, 7.0, 8.0].map(LengthPct::Px);
            }));
        child_box(&mut tree, flex, style! {
            position: PositionKind::Absolute, width: p(20.0), height: p(10.0)
        });
        let (mut text, mut fragments, mut cache) = (TextContext::new(), FragmentTree::new(), LayoutCache::new());
        let space = ConstraintSpace::for_viewport(800.0, 600.0, WritingMode::HorizontalTb, Direction::Ltr, false);
        let mut ctx = LayoutCtx::new(None, &tree, &mut text, &mut fragments, &mut cache);
        layout_flex(&mut ctx, flex, &space);
        assert_eq!(ctx.oof_candidates.len(), 1);
        let pos = ctx.oof_candidates[0].static_pos;
        assert!((pos.x - 102.0).abs() < 1e-3, "inline={}", pos.x);
        assert!((pos.y - 51.0).abs() < 1e-3, "block={}", pos.y);
    }

    #[test]
    fn percent_item_size_is_not_resolved_twice_for_children() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, style! { width: p(200.0), height: p(200.0) });
        let item = child_box(&mut tree, flex, style! { width: LengthPctAuto::Percent(0.5), height: LengthPctAuto::Percent(0.5) });
        let child = child_box(&mut tree, item, style! { height: LengthPctAuto::Percent(0.5) });
        let (frags, root) = layout(&tree, flex);
        at(&frags, root, item, (0.0, 0.0, 100.0, 100.0));
        at(&frags, root, child, (0.0, 0.0, 100.0, 50.0));
    }

    #[test]
    fn aspect_ratio_item_stretches_cross_axis() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, style! { width: p(200.0), height: p(100.0) });
        let item = child_box(&mut tree, flex, BoxStyle {
                width: p(50.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.aspect_ratio = Some(2.0);
            }));
        let (frags, root) = layout(&tree, flex);
        at(&frags, root, item, (0.0, 0.0, 50.0, 100.0));
    }

    #[test]
    fn column_auto_min_main_respects_explicit_height_and_basis() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, BoxStyle {
                width: p(100.0),
                height: p(10.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_direction = FlexDirection::Column;
            }));
        let item = child_box(&mut tree, flex, style! { height: p(50.0) });
        child_box(&mut tree, item, style! { height: p(80.0) });
        let (frags, root) = layout(&tree, flex);
        at(&frags, root, item, (0.0, 0.0, 100.0, 50.0));

        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, BoxStyle {
                width: p(100.0),
                height: p(10.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_direction = FlexDirection::Column;
            }));
        let item = child_box(&mut tree, flex, BoxStyle {
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_basis = p(50.0);
            }));
        child_box(&mut tree, item, style! { height: p(80.0) });
        let (frags, root) = layout(&tree, flex);
        at(&frags, root, item, (0.0, 0.0, 100.0, 80.0));
    }

    #[test]
    fn measure_flex_includes_resolved_flex_basis() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, BoxStyle {
                display: DisplayMode::InlineFlex,
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_direction = FlexDirection::Row;
            }));
        child_box(&mut tree, flex, BoxStyle {
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_basis = p(100.0);
                rare.flex_grow = 0.0;
                rare.flex_shrink = 0.0;
            }));
        let (mut text_ctx, mut fragments, mut cache) = (TextContext::new(), FragmentTree::new(), LayoutCache::new());
        let space = ConstraintSpace::for_viewport(800.0, 600.0, WritingMode::HorizontalTb, Direction::Ltr, false);
        let sizes = {
            let mut ctx = LayoutCtx::new(None, &tree, &mut text_ctx, &mut fragments, &mut cache);
            measure_flex(&mut ctx, flex, &space)
        };
        assert!((sizes.min_content - 100.0).abs() < 1e-3, "min={}", sizes.min_content);
        assert!((sizes.max_content - 100.0).abs() < 1e-3, "max={}", sizes.max_content);
    }

    #[test]
    fn measure_flex_prefers_flex_basis_over_width() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, BoxStyle {
                display: DisplayMode::InlineFlex,
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_direction = FlexDirection::Row;
            }));
        child_box(&mut tree, flex, BoxStyle {
                width: p(50.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_basis = p(120.0);
                rare.flex_grow = 0.0;
                rare.flex_shrink = 0.0;
            }));
        let (mut text_ctx, mut fragments, mut cache) = (TextContext::new(), FragmentTree::new(), LayoutCache::new());
        let space = ConstraintSpace::for_viewport(800.0, 600.0, WritingMode::HorizontalTb, Direction::Ltr, false);
        let sizes = {
            let mut ctx = LayoutCtx::new(None, &tree, &mut text_ctx, &mut fragments, &mut cache);
            measure_flex(&mut ctx, flex, &space)
        };
        assert!((sizes.min_content - 120.0).abs() < 1e-3, "min={}", sizes.min_content);
        assert!((sizes.max_content - 120.0).abs() < 1e-3, "max={}", sizes.max_content);
    }

    #[test]
    fn measure_flex_treats_percentage_width_and_basis_as_content() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, BoxStyle {
                display: DisplayMode::InlineFlex,
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_direction = FlexDirection::Row;
            }));
        let by_width = add(&mut tree, Some(flex), BoxKind::Grid, style! { width: LengthPctAuto::Percent(0.5) });
        child_box(&mut tree, by_width, style! { width: p(40.0), height: p(10.0) });
        let by_basis = add(&mut tree, Some(flex), BoxKind::Grid, BoxStyle {
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_basis = LengthPctAuto::Percent(0.5);
            }));
        child_box(&mut tree, by_basis, style! { width: p(40.0), height: p(10.0) });
        let (mut text_ctx, mut fragments, mut cache) = (TextContext::new(), FragmentTree::new(), LayoutCache::new());
        let space = ConstraintSpace::for_viewport(800.0, 600.0, WritingMode::HorizontalTb, Direction::Ltr, false);
        let sizes = {
            let mut ctx = LayoutCtx::new(None, &tree, &mut text_ctx, &mut fragments, &mut cache);
            measure_flex(&mut ctx, flex, &space)
        };
        assert!((sizes.min_content - 80.0).abs() < 1e-3, "min={}", sizes.min_content);
        assert!((sizes.max_content - 80.0).abs() < 1e-3, "max={}", sizes.max_content);
    }

    #[test]
    fn measure_flex_block_child_ignores_percentage_width_basis() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, style! { display: DisplayMode::InlineFlex });
        let child = child_box(&mut tree, flex, style! { width: LengthPctAuto::Percent(0.5) });
        child_box(&mut tree, child, style! { width: p(40.0), height: p(10.0) });
        let (mut text_ctx, mut fragments, mut cache) = (TextContext::new(), FragmentTree::new(), LayoutCache::new());
        let mut space = ConstraintSpace::for_viewport(200.0, 600.0, WritingMode::HorizontalTb, Direction::Ltr, false);
        space.pct_inline = Some(200.0);
        let sizes = {
            let mut ctx = LayoutCtx::new(None, &tree, &mut text_ctx, &mut fragments, &mut cache);
            measure_flex(&mut ctx, flex, &space)
        };
        assert!((sizes.min_content - 40.0).abs() < 1e-3, "min={}", sizes.min_content);
        assert!((sizes.max_content - 40.0).abs() < 1e-3, "max={}", sizes.max_content);
    }

    fn replaced_box(tree: &mut BoxTree, parent: BoxId, style: BoxStyle, w: f32, h: f32) -> BoxId {
        let sid = tree.push_style(style);
        let mid = tree.push_meta(crate::box_tree::BoxMetadata {
            natural_width: Some(w),
            natural_height: Some(h),
            ..Default::default()
        });
        let mut node = crate::box_tree::BoxNode::new(BoxKind::Replaced, None, sid);
        node.extra_idx = mid;
        let id = tree.alloc_box(node);
        tree.append_child(parent, id);
        id
    }

    #[test]
    fn column_flex_replaced_item_keeps_intrinsic_min_height() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, BoxStyle {
                width: p(100.0),
                height: p(10.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.flex_direction = FlexDirection::Column;
            }));
        let img = replaced_box(&mut tree, flex, style! {}, 40.0, 20.0);
        let (frags, root) = layout(&tree, flex);
        at(&frags, root, img, (0.0, 0.0, 100.0, 20.0));
        at(&frags, root, flex, (0.0, 0.0, 100.0, 10.0));
    }

    #[test]
    fn row_flex_replaced_item_keeps_intrinsic_min_width() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, style! { width: p(50.0), height: p(50.0) });
        let img = replaced_box(&mut tree, flex, style! {}, 100.0, 50.0);
        let (frags, root) = layout(&tree, flex);
        at(&frags, root, img, (0.0, 0.0, 100.0, 50.0));
        at(&frags, root, flex, (0.0, 0.0, 50.0, 50.0));
    }

    #[test]
    fn flex_paint_contain_sets_clips_overflow() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, style! {
            display: DisplayMode::Flex, width: p(200.0), height: p(100.0)
        }.with_rare_field(|rare| rare.clips_paint_contain = true));
        let (frags, root) = layout(&tree, flex);
        assert!(frags.get(root).expect("fragment").clips_overflow());
    }

    #[test]
    fn flex_item_ink_overflow_stays_border_local() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, style! { width: p(200.0), height: p(50.0) });
        child_box(&mut tree, flex, style! { width: p(50.0), height: p(10.0) });
        let item = child_box(&mut tree, flex, style! { width: p(50.0), height: p(10.0) });
        child_box(&mut tree, item, style! { width: p(200.0), height: p(20.0) });
        let (frags, root) = layout(&tree, flex);
        let item_ink = find(&frags, root, item).ink_overflow(&frags);
        assert!((item_ink.x - 0.0).abs() < 1e-3, "ink x={}", item_ink.x);
        assert!((item_ink.y - 0.0).abs() < 1e-3, "ink y={}", item_ink.y);
        assert!((item_ink.width - 200.0).abs() < 1e-3, "ink width={}", item_ink.width);
        let flex_ink = find(&frags, root, flex).ink_overflow(&frags);
        assert!(flex_ink.width >= 249.0, "container ink width={}", flex_ink.width);
    }

    #[test]
    fn justify_align_and_auto_margins_center() {
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, BoxStyle {
                width: p(300.0),
                height: p(100.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.justify_content = AlignValue::Center;
                rare.align_items = AlignValue::Center;
            }));
        let child = child_box(&mut tree, flex, style! { width: p(60.0), height: p(20.0) });
        let (frags, root) = layout(&tree, flex);
        at(&frags, root, child, (120.0, 40.0, 60.0, 20.0));
        let mut tree = BoxTree::new();
        let flex = flex_box(&mut tree, BoxStyle {
                width: p(200.0),
                height: p(60.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.align_items = AlignValue::Center;
            }));
        let child = child_box(&mut tree, flex, style! {
            width: p(40.0), height: p(20.0), margin: [p(0.0), LengthPctAuto::Auto, p(0.0), LengthPctAuto::Auto]
        });
        let (frags, root) = layout(&tree, flex);
        at(&frags, root, child, (80.0, 20.0, 40.0, 20.0));
    }

    #[test]
    fn nested_column_flex_with_heights_does_not_repeat_layouts() {
        let mut tree = BoxTree::new();
        let root = flex_box(&mut tree, BoxStyle {
            display: DisplayMode::Flex,
            width: p(200.0),
            height: p(100.0),
            ..BoxStyle::default()
        }.with_rare_field(|rare| rare.flex_direction = FlexDirection::Column));
        let mut parent = root;
        let mut ids = Vec::new();
        for _ in 0..8 {
            let child = flex_box(&mut tree, BoxStyle {
                display: DisplayMode::Flex,
                height: p(100.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| rare.flex_direction = FlexDirection::Column));
            tree.append_child(parent, child);
            ids.push(child);
            parent = child;
        }
        let leaf = child_box(&mut tree, parent, style! { width: p(20.0), height: p(20.0) });
        let (mut text, mut fragments, mut cache) =
            (TextContext::new(), FragmentTree::new(), LayoutCache::new());
        let space = ConstraintSpace::for_viewport(800.0, 600.0, WritingMode::HorizontalTb, Direction::Ltr, false);
        let frag_root = {
            let mut ctx = LayoutCtx::new(None, &tree, &mut text, &mut fragments, &mut cache);
            layout_flex(&mut ctx, root, &space)
        };
        assert!(cache.measures.misses < 32, "misses {}", cache.measures.misses);
        for id in ids {
            at(&fragments, frag_root, id, (0.0, 0.0, 200.0, 100.0));
        }
        at(&fragments, frag_root, leaf, (0.0, 0.0, 20.0, 20.0));
    }
}
