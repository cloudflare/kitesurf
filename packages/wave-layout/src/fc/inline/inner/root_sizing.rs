// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Root inline box sizing and containing block setup.

use crate::context::ConstraintSpace;
use crate::fc::block::{ratio_inline_from_block, solve_auto_margins};
use crate::geometry::{Direction, IntrinsicSizes, WritingMode};
use crate::style_extract::{BoxSizing, BoxStyle, DisplayMode, FloatSide, LengthPctAuto, OverflowMode};

pub(super) fn root_margins(
    style: &BoxStyle,
    available: f32,
    basis: f32,
    content: f32,
    pb: f32,
    cb_direction: Direction,
) -> (f32, f32) {
    let vertical = style.writing_mode.is_vertical();
    let raw = style
        .margin
        .map(|v| v.resolve(Some(basis)).filter(|v| v.is_finite()));
    let (first_raw, second_raw) = if vertical {
        (raw[0], raw[2])
    } else {
        (raw[3], raw[1])
    };
    let first0 = first_raw.unwrap_or(0.0);
    let second0 = second_raw.unwrap_or(0.0);
    let auto_allowed = matches!(
        style.display,
        DisplayMode::Block | DisplayMode::ListItem | DisplayMode::FlowRoot | DisplayMode::TableCell
    );
    if auto_allowed {
        let free = available - (content + pb) - first0 - second0;
        let margin_dir = if style.writing_mode == WritingMode::SidewaysLr {
            match cb_direction {
                Direction::Ltr => Direction::Rtl,
                Direction::Rtl => Direction::Ltr,
            }
        } else {
            cb_direction
        };
        solve_auto_margins(first_raw, second_raw, free, margin_dir)
    } else {
        (first0, second0)
    }
}
pub(super) fn root_inline_plan(
    style: &BoxStyle,
    available: f32,
    basis: f32,
    pb: f32,
    cb_direction: Direction,
    intrinsic: Option<IntrinsicSizes>,
    shrink: bool,
) -> (f32, f32, f32) {
    let vertical = style.writing_mode.is_vertical();
    let (value, min, max) = if vertical {
        (style.height, style.min_height(), style.max_height())
    } else {
        (style.width, style.min_width(), style.max_width())
    };
    let resolve = |value: LengthPctAuto| {
        value
            .resolve(Some(basis))
            .filter(|v| v.is_finite())
            .map(|v| {
                if style.box_sizing == BoxSizing::BorderBox {
                    (v - pb).max(0.0)
                } else {
                    v.max(0.0)
                }
            })
    };
    let auto_limit = |value: LengthPctAuto, auto_content: f32| {
        resolve(value).or_else(|| {
            value
                .is_auto_basis_calc()
                .then(|| value.calc_size_auto(auto_content, pb, style.box_sizing, Some(basis)))
        })
    };
    let min = auto_limit(min, 0.0).unwrap_or(0.0);
    let max = auto_limit(max, f32::INFINITY)
        .unwrap_or(f32::INFINITY)
        .max(min);
    let raw = style
        .margin
        .map(|v| v.resolve(Some(basis)).filter(|v| v.is_finite()));
    let (first_raw, second_raw) = if vertical {
        (raw[0], raw[2])
    } else {
        (raw[3], raw[1])
    };
    let available_content =
        (available - first_raw.unwrap_or(0.0) - second_raw.unwrap_or(0.0) - pb).max(0.0);
    let stretch = available
        .is_finite()
        .then(|| value.stretch_size(available_content, Some(basis)))
        .flatten();
    let content = match resolve(value) {
        Some(w) => w.max(min).min(max),
        None => {
            let raw = if let Some(size) = stretch {
                size
            } else if value.is_auto_basis_calc() {
                let auto = if shrink {
                    intrinsic.map_or(available_content, |sizes| {
                        sizes
                            .max_content
                            .min(available_content)
                            .max(sizes.min_content)
                    })
                } else {
                    available_content
                };
                value.calc_size_auto(auto, pb, style.box_sizing, Some(basis))
            } else {
                match (value, intrinsic) {
                    (LengthPctAuto::MinContent, Some(sizes)) => sizes.min_content,
                    (LengthPctAuto::MaxContent, Some(sizes)) => sizes.max_content,
                    (LengthPctAuto::FitContent, Some(sizes)) => sizes
                        .max_content
                        .min(available_content)
                        .max(sizes.min_content),
                    (LengthPctAuto::CalcSize { .. }, Some(sizes)) => value
                        .calc_size_basis(
                            sizes.min_content,
                            sizes.max_content,
                            available_content,
                            Some(basis),
                        )
                        .unwrap_or(available_content),
                    (_, Some(sizes)) if shrink => sizes
                        .max_content
                        .min(available_content)
                        .max(sizes.min_content),
                    _ => available_content,
                }
            };
            raw.max(min).min(max)
        }
    };
    let (first, second) = root_margins(style, available, basis, content, pb, cb_direction);
    (content, first, second)
}
pub(super) fn transfer_ratio_bounds(
    ratio: f32,
    block_min: f32,
    block_max: f32,
    pb_inline: f32,
    pb_block: f32,
    vertical: bool,
    border_box: bool,
) -> (f32, f32) {
    let max_inline = if block_max.is_finite() {
        ratio_inline_from_block(ratio, block_max, pb_inline, pb_block, vertical, border_box)
    } else {
        f32::INFINITY
    };
    let min_inline = if block_min > 0.0 {
        ratio_inline_from_block(ratio, block_min, pb_inline, pb_block, vertical, border_box)
    } else {
        0.0
    };
    (min_inline, max_inline)
}
pub(super) fn bound_inline_height(
    value: LengthPctAuto,
    basis: Option<f32>,
    pb: f32,
    sizing: BoxSizing,
) -> Option<f32> {
    value
        .resolve(basis)
        .filter(|v| v.is_finite())
        .map(|v| match sizing {
            BoxSizing::BorderBox => (v.max(0.0) - pb).max(0.0),
            BoxSizing::ContentBox => v.max(0.0),
        })
}
pub(super) fn root_block_size(
    style: &BoxStyle,
    space: &ConstraintSpace,
    pb: f32,
    mode: WritingMode,
    sizing: BoxSizing,
) -> f32 {
    let value = if mode.is_vertical() {
        style.width
    } else {
        style.height
    };
    let basis = if space.quirks_mode {
        space.pct_block.or(space.fixed_block)
    } else {
        space.pct_block
    };
    bound_inline_height(value, basis, pb, sizing).unwrap_or(0.0)
}
pub(super) fn root_definite_block(
    style: &BoxStyle,
    space: &ConstraintSpace,
    pb: f32,
    mode: WritingMode,
    sizing: BoxSizing,
) -> Option<f32> {
    if let Some(used) = space.used_block {
        return Some(used.max(0.0));
    }
    if space.definite_block {
        if let Some(block) = space.pct_block.or(space.fixed_block) {
            return Some(block.max(0.0));
        }
    }
    let value = if mode.is_vertical() {
        style.width
    } else {
        style.height
    };
    let basis = if space.quirks_mode {
        space.pct_block.or(space.fixed_block)
    } else {
        space.pct_block
    };
    bound_inline_height(value, basis, pb, sizing)
}
pub(super) fn establishes_inline_bfc(style: &BoxStyle) -> bool {
    if matches!(
        style.overflow_x,
        OverflowMode::Hidden | OverflowMode::Scroll | OverflowMode::Auto
    ) || matches!(
        style.overflow_y,
        OverflowMode::Hidden | OverflowMode::Scroll | OverflowMode::Auto
    ) {
        return true;
    }
    if style.float != FloatSide::None || style.has_contain_cb() {
        return true;
    }
    matches!(
        style.display,
        DisplayMode::InlineBlock
            | DisplayMode::FlowRoot
            | DisplayMode::TableCell
            | DisplayMode::Flex
            | DisplayMode::InlineFlex
            | DisplayMode::Grid
            | DisplayMode::InlineGrid
    )
}
