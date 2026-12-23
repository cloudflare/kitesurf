// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Flex intrinsic inline sizes from the pure helpers of `fc::flex`.

use super::flex::Container;
use super::intrinsic::Reason;
use crate::box_tree::BoxKind;
use crate::context::ConstraintSpace;
use crate::fc::block::intrinsic_block_basis;
use crate::fc::flex::helpers::{
    box_border_size, is_oof, resolve_box, resolve_len, set_item_block_basis, stretched_row_cross,
};
use crate::fc::flex::non_pct_box;
use crate::style_extract::{BoxStyle, FlexDirection, FlexWrap, LengthPct};

/// What `Container::intrinsic` asks of the flex items.
pub(super) trait Items {
    fn len(&self) -> usize;
    fn style(&self, item: usize) -> &BoxStyle;
    fn kind(&self, item: usize) -> BoxKind;
    fn intrinsic(&mut self, item: usize, space: &ConstraintSpace) -> Result<(f32, f32), Reason>;
}

impl Container<'_> {
    /// Content-box min-content and max-content inline sizes, as `fc::flex::measure_flex`.
    pub(super) fn intrinsic(
        &self,
        items: &mut impl Items,
        space: &ConstraintSpace,
        reads: &mut bool,
    ) -> Result<(f32, f32), Reason> {
        let style = self.style;
        let is_row = matches!(
            style.flex_direction,
            FlexDirection::Row | FlexDirection::RowReverse
        );
        let vertical = style.writing_mode.is_vertical();
        let reads_basis = space.pct_inline.is_none();
        let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
        let gap_style = if is_row {
            style.column_gap
        } else {
            style.row_gap
        };
        if reads_basis
            && (!matches!(gap_style, LengthPct::Px(_))
                || style.padding.iter().any(|v| !matches!(v, LengthPct::Px(_))))
        {
            *reads = true;
        }
        let gap = gap_style.resolve(basis).max(0.0);
        let block_style = if vertical { style.width } else { style.height };
        let block_basis = block_style.resolve(space.pct_block).or(space.used_block);
        let (cpad, cborder) = (
            style.padding.map(|v| v.resolve(basis).max(0.0)),
            style.border.map(|v| v.max(0.0)),
        );
        let block_sides = if vertical { [1, 3] } else { [0, 2] };
        let own_block = if space.writing_mode.is_vertical() == vertical {
            let block_pb = block_sides
                .map(|side| cpad[side] + cborder[side])
                .iter()
                .sum();
            intrinsic_block_basis(BoxKind::Flex, style, space, block_pb, style.writing_mode)
        } else {
            None
        };
        let (mut min, mut max, mut count) = (0.0f32, 0.0f32, 0usize);
        let (mut line_used, mut line_min, mut line_max, mut has_line) =
            (0.0f32, 0.0f32, 0.0f32, false);
        for i in 0..items.len() {
            let node_kind = items.kind(i);
            let (inline_pb, inline_m, child_space, min_w, max_w, preferred, is_table, wrap_line) = {
                let s = items.style(i);
                if is_oof(s) {
                    continue;
                }
                let (pad, border) = (
                    s.padding.map(|v| v.resolve(basis).max(0.0)),
                    s.border.map(|v| v.max(0.0)),
                );
                let margin = s.margin.map(|v| resolve_len(v, Some(basis)).unwrap_or(0.0));
                let (inline_pb, inline_m) = (
                    pad[1] + pad[3] + border[1] + border[3],
                    margin[1] + margin[3],
                );
                let mut child_space = space.clone();
                child_space.pct_inline = None;
                child_space.orthogonal = false;
                child_space.ignore_preferred_inline = false;
                let stretched = if is_row {
                    let cross_pb = block_sides
                        .map(|side| pad[side] + border[side])
                        .iter()
                        .sum();
                    let cross_margin =
                        block_sides.map(|side| resolve_len(s.margin[side], Some(basis)));
                    stretched_row_cross(style, s, own_block, cross_pb, cross_margin)
                } else {
                    None
                };
                set_item_block_basis(&mut child_space, node_kind, s, own_block, stretched);
                let (child_inline, child_min, child_max) = if vertical {
                    (s.height, s.min_height, s.max_height)
                } else {
                    (s.width, s.min_width, s.max_width)
                };
                if reads_basis
                    && (s.padding.iter().any(|v| !matches!(v, LengthPct::Px(_)))
                        || s.margin.iter().any(|v| v.has_percentage())
                        || s.flex_basis.has_percentage()
                        || child_inline.has_percentage()
                        || child_min.has_percentage()
                        || child_max.has_percentage())
                {
                    *reads = true;
                }
                let min_w = resolve_box(child_min, Some(basis), inline_pb, s.box_sizing);
                let max_w = resolve_box(child_max, Some(basis), inline_pb, s.box_sizing);
                let explicit = if node_kind == BoxKind::Replaced {
                    resolve_box(child_inline, Some(basis), inline_pb, s.box_sizing)
                } else {
                    non_pct_box(child_inline, Some(basis), inline_pb, s.box_sizing)
                };
                let flex_basis = if is_row && s.flex_shrink == 0.0 {
                    non_pct_box(s.flex_basis, Some(basis), inline_pb, s.box_sizing)
                } else {
                    None
                };
                let preferred = flex_basis.or(explicit);
                let is_table = matches!(node_kind, BoxKind::Table | BoxKind::AnonymousTableWrapper);
                let wrap_line =
                    if !is_row && style.flex_wrap != FlexWrap::NoWrap && block_basis.is_some() {
                        let block_pb = pad[0] + pad[2] + border[0] + border[2];
                        let block_m = margin[0] + margin[2];
                        let main_prop = non_pct_box(s.height, block_basis, block_pb, s.box_sizing);
                        let main_basis =
                            non_pct_box(s.flex_basis, block_basis, block_pb, s.box_sizing)
                                .or(main_prop)
                                .unwrap_or(0.0);
                        let main_outer = (main_basis + block_pb + block_m).max(0.0);
                        let limit = block_basis.map_or(0.0, |v| {
                            (box_border_size(style, v.max(0.0), block_pb) - block_pb).max(0.0)
                        });
                        Some((main_outer, limit))
                    } else {
                        None
                    };
                (
                    inline_pb,
                    inline_m,
                    child_space,
                    min_w,
                    max_w,
                    preferred,
                    is_table,
                    wrap_line,
                )
            };
            let (intrinsic_min, intrinsic_max) = items.intrinsic(i, &child_space)?;
            let table_floor = if is_table {
                intrinsic_min.max(0.0)
            } else {
                0.0
            };
            let lo_min = min_w.unwrap_or(0.0).max(table_floor);
            let hi_max = max_w.unwrap_or(f32::INFINITY).max(lo_min);
            let lo = preferred
                .unwrap_or(intrinsic_min.max(0.0))
                .max(lo_min)
                .min(hi_max);
            let hi = preferred
                .unwrap_or(intrinsic_max.max(0.0))
                .max(lo)
                .max(lo_min)
                .min(hi_max);
            let (outer_lo, outer_hi) = (lo + inline_pb + inline_m, hi + inline_pb + inline_m);
            if is_row {
                min = if style.flex_wrap == FlexWrap::NoWrap {
                    min + outer_lo
                } else {
                    min.max(outer_lo)
                };
                max += outer_hi;
            } else if let Some((main_outer, limit)) = wrap_line {
                if has_line && line_used + gap + main_outer > limit + crate::fc::flex::EPS {
                    min += line_min;
                    max += line_max;
                    line_min = 0.0;
                    line_max = 0.0;
                    line_used = 0.0;
                }
                if has_line {
                    line_used += gap;
                }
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
            if style.flex_wrap == FlexWrap::NoWrap {
                min += gap * (count - 1) as f32;
            }
            max += gap * (count - 1) as f32;
        }
        if style.has_inline_size_containment() {
            let intrinsic = style.contain_intrinsic_inline(style.writing_mode);
            min = intrinsic;
            max = intrinsic;
        }
        let inline_pb = cpad[1] + cpad[3] + cborder[1] + cborder[3];
        let (inline_style, min_inline, max_inline) = if style.writing_mode.is_vertical() {
            (style.height, style.min_height, style.max_height)
        } else {
            (style.width, style.min_width, style.max_width)
        };
        let explicit = if space.ignore_preferred_inline || inline_style.has_percentage() {
            None
        } else {
            resolve_box(inline_style, Some(basis), inline_pb, style.box_sizing)
        };
        let min_w = if min_inline.has_percentage() {
            0.0
        } else {
            resolve_box(min_inline, Some(basis), inline_pb, style.box_sizing)
                .unwrap_or(0.0)
                .max(0.0)
        };
        let max_w = if max_inline.has_percentage() {
            f32::INFINITY
        } else {
            resolve_box(max_inline, Some(basis), inline_pb, style.box_sizing)
                .unwrap_or(f32::INFINITY)
        }
        .max(min_w);
        let (mut min, mut max) = match explicit {
            Some(width) => (width, width),
            None => (min.max(0.0), max.max(min).max(0.0)),
        };
        min = min.max(min_w).min(max_w).max(0.0);
        max = max.max(min).max(min_w).min(max_w).max(min);
        Ok((min, max))
    }
}
