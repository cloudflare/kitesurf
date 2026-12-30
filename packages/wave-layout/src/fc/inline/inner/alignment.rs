// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Horizontal alignment of inline line content.

use crate::geometry::{ceil_to_layout_unit, Direction};
use crate::style_extract::{BoxStyle, DisplayMode, TextAlign};
use super::{FIT_SLACK, Plan};
use wave_text::bidi_segment::WhiteSpaceMode;

/// How a line is aligned. Only the last one and those with a forced break do not wrap.
/// `ruby-align` moves the content of a ruby base or annotation once its line is laid out.
pub(super) fn line_align(style: &BoxStyle, plan: Plan) -> TextAlign {
    if matches!(
        style.display,
        DisplayMode::RubyBaseContainer | DisplayMode::RubyText
    ) {
        return TextAlign::Start;
    }
    style
        .text_align_last()
        .filter(|_| !plan.wrapped)
        .unwrap_or(style.text_align)
}
/// Kept spaces hang where a line wraps, and on a whole line when the trailing spaces of the
/// first box overflow it and another box carries them on.
pub(super) fn hanging_space(style: &BoxStyle, plan: Plan) -> f32 {
    let width = plan.band.1 - plan.band.0 - plan.indent;
    let hangs = plan.wrapped
        || (plan.tail_split
            && plan.used - plan.trailing <= width + FIT_SLACK
            && plan.tail_first_end > width + FIT_SLACK);
    if style.white_space == WhiteSpaceMode::PreWrap && !hangs {
        0.0
    } else {
        plan.trailing
    }
}
pub(super) fn align(style: &BoxStyle, plan: Plan) -> f32 {
    let width = plan.band.1 - plan.band.0 - plan.indent;
    let used = ceil_to_layout_unit(plan.used - hanging_space(style, plan)).max(0.0);
    let free = (width - used).max(0.0);
    let rtl = plan.base_rtl;
    let vertical = style.writing_mode.is_vertical();
    let container_rtl = style.direction == Direction::Rtl;
    match line_align(style, plan) {
        TextAlign::Center => free * 0.5,
        TextAlign::End if vertical || rtl == container_rtl => free,
        TextAlign::Start if !vertical && rtl != container_rtl => free,
        TextAlign::Left if container_rtl && !vertical => free,
        TextAlign::Right if !container_rtl && !vertical => free,
        _ => 0.0,
    }
}
