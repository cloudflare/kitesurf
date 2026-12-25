// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Geometry of an out-of-flow box in its containing block, from its style and the sizes that
//! the caller answers. Arithmetic only: no fragments, no DOM, no caches.

use crate::box_tree::{BoxKind, BoxMetadata};
use crate::context::OofStaticPosition;
use crate::fc::block::ratio_border_box;
use crate::fc::replaced_oof::{
    effective_ratio, padding_border_extents, ratio_content_h_from_w, ratio_content_w_from_h,
    replaced_size_in, resolve_length, resolve_size, resolved_border, resolved_padding,
    room_between, shrink_to_fit, solve_axis, stretch_content, to_border_box, AxisInput,
};
use crate::geometry::{Direction, PhysicalEdges, PhysicalRect, PhysicalSize, WritingMode};
use crate::style_extract::{AlignValue, BoxStyle, LengthPctAuto};

/// The answers about the box's own content. Sizes are border-box sizes.
pub(super) trait Sizes {
    /// The min-content and max-content content inline sizes.
    fn intrinsic(&mut self) -> (f32, f32);
    /// Lay out the box with a content inline size and an optional definite content block size.
    fn at(&mut self, inline: f32, block: Option<f32>) -> PhysicalSize;
}

/// Everything about the box and its containing block that the arithmetic reads.
pub(super) struct Input<'a> {
    pub(super) style: &'a BoxStyle,
    pub(super) kind: BoxKind,
    pub(super) meta: &'a BoxMetadata,
    /// The containing block's padding box, relative to the containing block's border box.
    pub(super) cb: PhysicalRect,
    pub(super) cb_mode: WritingMode,
    pub(super) cb_direction: Direction,
    /// The static position relative to the containing block's border box, with the origin offset
    /// already added.
    pub(super) static_pos: OofStaticPosition,
    /// The containing block is an inline element or a split box.
    pub(super) cb_inline_or_split: bool,
    /// The box or one of its ancestors is a multi-column container.
    pub(super) multicol: bool,
}

/// Why an out-of-flow box is not placed by this kernel.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Refusal {
    Vertical,
    Anchor,
    Alignment,
    InlineCb,
    Multicol,
    Missing,
}

/// The box's place and the sizes that its content is laid out at.
pub(super) struct Output {
    /// The border box relative to the containing block's padding box.
    pub(super) rect: PhysicalRect,
    /// The used top margin.
    pub(super) margin_top: f32,
    /// The used bottom margin.
    pub(super) margin_bottom: f32,
    pub(super) inline: f32,
    pub(super) block: Option<f32>,
}

fn default_align(value: AlignValue) -> bool {
    matches!(
        value,
        AlignValue::Auto | AlignValue::Normal | AlignValue::Stretch
    )
}

fn check(input: &Input<'_>) -> Result<(), Refusal> {
    if input.style.writing_mode.is_vertical() || input.cb_mode.is_vertical() {
        return Err(Refusal::Vertical);
    }
    if input
        .style
        .anchor_rare()
        .is_some_and(|anchor| anchor.refers_to_anchor())
    {
        return Err(Refusal::Anchor);
    }
    if !default_align(input.style.align_self()) || !default_align(input.style.justify_self()) {
        return Err(Refusal::Alignment);
    }
    if input.cb_inline_or_split {
        return Err(Refusal::InlineCb);
    }
    if input.multicol {
        return Err(Refusal::Multicol);
    }
    Ok(())
}

struct Ctx<'a> {
    input: &'a Input<'a>,
    style: &'a BoxStyle,
    cb_w: f32,
    cb_h: f32,
    extra_w: f32,
    extra_h: f32,
    margin: [Option<f32>; 4],
    h_insets: [Option<f32>; 2],
    v_insets: [Option<f32>; 2],
    h_center: Option<f32>,
    v_center: Option<f32>,
    h_space: Option<f32>,
    horizontal: AxisInput,
    vertical: AxisInput,
    ratio: Option<f32>,
    border_box: bool,
    is_table: bool,
    is_replaced: bool,
    is_replaced_kind: bool,
}

struct Content {
    inline: f32,
    used_block: Option<f32>,
    width: f32,
    height: f32,
    border_w: Option<f32>,
    border_h: Option<f32>,
    ratio_auto_block: bool,
}

impl<'a> Ctx<'a> {
    fn new(input: &'a Input<'a>) -> Self {
        let style = input.style;
        let cb = input.cb;
        let cb_w = cb.width.max(0.0);
        let cb_h = cb.height.max(0.0);
        let sides = PhysicalEdges {
            top: 0.0,
            right: 1.0,
            bottom: 2.0,
            left: 3.0,
        }
        .to_logical(input.cb_mode, input.cb_direction);
        let x_reversed = sides.inline_start == 1.0 || sides.block_start == 1.0;
        let y_reversed = sides.inline_start == 2.0 || sides.block_start == 2.0;
        let basis = Some(cb_w);
        let padding = resolved_padding(style, basis);
        let border = resolved_border(style);
        let extra_w = padding.left + padding.right + border.left + border.right;
        let extra_h = padding.top + padding.bottom + border.top + border.bottom;
        let margin = style.margin.map(|value| resolve_length(value, basis));
        let [top, right, bottom, left] = style.inset();
        let h_insets = [
            resolve_length(left, Some(cb_w)),
            resolve_length(right, Some(cb_w)),
        ];
        let v_insets = [
            resolve_length(top, Some(cb_h)),
            resolve_length(bottom, Some(cb_h)),
        ];
        let static_pos = input.static_pos;
        let h_center = if h_insets[0].is_none() && h_insets[1].is_none() {
            static_pos.x_center.map(|center| center - cb.x)
        } else {
            None
        };
        let v_center = if v_insets[0].is_none() && v_insets[1].is_none() {
            static_pos.y_center.map(|center| center - cb.y)
        } else {
            None
        };
        let h_space = h_center.map(|center| (2.0 * center.min(cb_w - center)).max(0.0));
        let horizontal = AxisInput {
            cb: cb_w,
            insets: h_insets,
            size: resolve_length(style.width, Some(cb_w))
                .map(|v| to_border_box(v.max(0.0), extra_w, style.box_sizing)),
            margins: [margin[3], margin[1]],
            static_offset: static_pos.x - cb.x,
            reversed: x_reversed,
            block: false,
            static_end: static_pos.x_end,
        };
        let vertical = AxisInput {
            cb: cb_h,
            insets: v_insets,
            size: resolve_length(style.height, Some(cb_h))
                .map(|v| to_border_box(v.max(0.0), extra_h, style.box_sizing)),
            margins: [margin[0], margin[2]],
            static_offset: static_pos.y - cb.y,
            reversed: y_reversed,
            block: true,
            static_end: static_pos.y_end,
        };
        let is_table = matches!(input.kind, BoxKind::Table | BoxKind::AnonymousTableWrapper);
        let is_replaced_kind = input.kind == BoxKind::Replaced;
        Self {
            input,
            style,
            cb_w,
            cb_h,
            extra_w,
            extra_h,
            margin,
            h_insets,
            v_insets,
            h_center,
            v_center,
            h_space,
            horizontal,
            vertical,
            ratio: effective_ratio(style, input.meta),
            border_box: ratio_border_box(style),
            is_table,
            is_replaced: is_replaced_kind && !input.meta.is_form_control,
            is_replaced_kind,
        }
    }
}

fn limits(c: &Ctx<'_>) -> (f32, f32, f32, f32, Option<f32>, Option<f32>) {
    let style = c.style;
    let sizing = style.box_sizing;
    let (cb_w, cb_h) = (Some(c.cb_w), Some(c.cb_h));
    let min_w = resolve_size(style.min_width(), cb_w, c.extra_w, sizing)
        .unwrap_or(0.0)
        .max(0.0);
    let max_w = resolve_size(style.max_width(), cb_w, c.extra_w, sizing)
        .unwrap_or(f32::INFINITY)
        .max(min_w);
    let min_h = resolve_size(style.min_height(), cb_h, c.extra_h, sizing)
        .unwrap_or(0.0)
        .max(0.0);
    let max_h = resolve_size(style.max_height(), cb_h, c.extra_h, sizing)
        .unwrap_or(f32::INFINITY)
        .max(min_h);
    let spec_w = resolve_size(style.width, cb_w, c.extra_w, sizing).map(|w| w.clamp(min_w, max_w));
    let spec_h = resolve_size(style.height, cb_h, c.extra_h, sizing).map(|h| h.clamp(min_h, max_h));
    (min_w, max_w, min_h, max_h, spec_w, spec_h)
}

fn effective_limits(
    c: &Ctx<'_>,
    min_w: f32,
    max_w: f32,
    min_h: f32,
    max_h: f32,
    spec_w: Option<f32>,
    spec_h: Option<f32>,
) -> (f32, f32, f32, f32) {
    let Some(r) = c.ratio else {
        return (min_w, max_w, min_h, max_h);
    };
    if c.is_replaced || spec_w.is_some() || spec_h.is_some() {
        return (min_w, max_w, min_h, max_h);
    }
    let (ew, eh, border_box) = (c.extra_w, c.extra_h, c.border_box);
    let min_w_from_h = if min_h > 0.0 {
        ratio_content_w_from_h(r, min_h, ew, eh, border_box)
    } else {
        0.0
    };
    let min_h_from_w = if min_w > 0.0 {
        ratio_content_h_from_w(r, min_w, ew, eh, border_box)
    } else {
        0.0
    };
    let min_w_eff = min_w.max(min_w_from_h.min(max_w));
    let max_w_eff = max_w.min(ratio_content_w_from_h(r, max_h, ew, eh, border_box).max(min_w));
    let min_h_eff = min_h.max(min_h_from_w.min(max_h));
    let max_h_eff = max_h.min(ratio_content_h_from_w(r, max_w, ew, eh, border_box).max(min_h));
    (
        min_w_eff,
        max_w_eff.max(min_w_eff),
        min_h_eff,
        max_h_eff.max(min_h_eff),
    )
}

fn preferred(c: &Ctx<'_>, spec_w: Option<f32>, spec_h: Option<f32>) -> (Option<f32>, Option<f32>) {
    let ratio = c.ratio;
    let (mut content_w, mut content_h) = match ratio {
        Some(r) => match (spec_w, spec_h) {
            (Some(w), Some(h)) => (Some(w), Some(h)),
            (Some(w), None) => (
                Some(w),
                Some(ratio_content_h_from_w(
                    r,
                    w,
                    c.extra_w,
                    c.extra_h,
                    c.border_box,
                )),
            ),
            (None, Some(h)) => (
                Some(ratio_content_w_from_h(
                    r,
                    h,
                    c.extra_w,
                    c.extra_h,
                    c.border_box,
                )),
                Some(h),
            ),
            (None, None) => (None, None),
        },
        None => (spec_w, spec_h),
    };
    if c.is_replaced {
        let room = PhysicalSize {
            width: room_between(c.cb_w, c.h_insets),
            height: room_between(c.cb_h, c.v_insets),
        };
        let size = replaced_size_in(
            c.style,
            c.input.meta,
            (c.cb_w, c.cb_h),
            room,
            (c.style.width, c.style.height),
        );
        content_w = Some((size.width - c.extra_w).max(0.0));
        content_h = Some((size.height - c.extra_h).max(0.0));
    }
    (content_w, content_h)
}

fn stretched(
    c: &Ctx<'_>,
    mut content_w: Option<f32>,
    mut content_h: Option<f32>,
) -> (Option<f32>, Option<f32>) {
    let style = c.style;
    let can_stretch =
        |own: AlignValue| !c.is_table && (!c.is_replaced || own == AlignValue::Stretch);
    let stretched_w = stretch_content(c.cb_w, c.h_insets, c.margin[3], c.margin[1], c.extra_w);
    let stretched_h = stretch_content(c.cb_h, c.v_insets, c.margin[0], c.margin[2], c.extra_h);
    if style.width.is_auto() && can_stretch(style.justify_self()) {
        content_w = if c.is_replaced {
            stretched_w.or(content_w)
        } else {
            content_w.or(stretched_w)
        };
    } else if style.width == LengthPctAuto::Stretch && !c.is_table {
        let insets = c.h_insets.map(|inset| inset.or(Some(0.0)));
        content_w = stretch_content(c.cb_w, insets, c.margin[3], c.margin[1], c.extra_w);
    }
    if style.height.is_auto() && can_stretch(style.align_self()) {
        content_h = if c.is_replaced {
            stretched_h.or(content_h)
        } else {
            content_h.or(stretched_h)
        };
    } else if style.height == LengthPctAuto::Stretch && !c.is_table {
        let insets = c.v_insets.map(|inset| inset.or(Some(0.0)));
        content_h = stretch_content(c.cb_h, insets, c.margin[0], c.margin[2], c.extra_h);
    }
    let both_auto = style.width.is_auto() && style.height.is_auto();
    if c.ratio.is_some() && both_auto && !c.is_replaced {
        if let Some(w) = stretched_w {
            content_w = Some(w);
            content_h = None;
        }
    }
    (content_w, content_h)
}

fn clamped(
    c: &Ctx<'_>,
    mut content_w: Option<f32>,
    mut content_h: Option<f32>,
    spec_w: Option<f32>,
    spec_h: Option<f32>,
) -> (Option<f32>, Option<f32>) {
    let (min_w, max_w, min_h, max_h, _, _) = limits(c);
    let (eff_min_w, eff_max_w, eff_min_h, eff_max_h) =
        effective_limits(c, min_w, max_w, min_h, max_h, spec_w, spec_h);
    if let Some(w) = content_w {
        content_w = Some(w.clamp(eff_min_w, eff_max_w));
    }
    if let Some(h) = content_h {
        content_h = Some(h.clamp(eff_min_h, eff_max_h));
    }
    if let Some(r) = c.ratio {
        if content_w.is_some() && content_h.is_none() {
            content_h = content_w.map(|w| {
                ratio_content_h_from_w(r, w, c.extra_w, c.extra_h, c.border_box)
                    .clamp(eff_min_h, eff_max_h)
            });
        } else if content_h.is_some() && content_w.is_none() {
            content_w = content_h.map(|h| {
                ratio_content_w_from_h(r, h, c.extra_w, c.extra_h, c.border_box)
                    .clamp(eff_min_w, eff_max_w)
            });
        }
    }
    (content_w, content_h)
}

fn shrunk(
    c: &Ctx<'_>,
    content_w: Option<f32>,
    content_h: Option<f32>,
    sizes: &mut impl Sizes,
) -> (Option<f32>, Option<f32>) {
    let mut content_w = content_w;
    let mut content_h = content_h;
    if content_w.is_none() {
        let basis = if c.style.width.is_auto() {
            c.h_space.unwrap_or(c.cb_w)
        } else {
            c.cb_w
        };
        let available = (basis
            - c.h_insets[0].unwrap_or(0.0)
            - c.h_insets[1].unwrap_or(0.0)
            - c.margin[3].unwrap_or(0.0)
            - c.margin[1].unwrap_or(0.0)
            - c.extra_w)
            .max(0.0);
        let (min, max) = sizes.intrinsic();
        let shrink = shrink_to_fit(min, max, c.style.width, available);
        let (min_w, max_w, min_h, max_h, spec_w, spec_h) = limits(c);
        let (eff_min_w, eff_max_w, eff_min_h, eff_max_h) =
            effective_limits(c, min_w, max_w, min_h, max_h, spec_w, spec_h);
        content_w = Some(shrink.clamp(eff_min_w, eff_max_w));
        if content_h.is_none() {
            if let Some(r) = c.ratio {
                content_h = content_w.map(|w| {
                    ratio_content_h_from_w(r, w, c.extra_w, c.extra_h, c.border_box)
                        .clamp(eff_min_h, eff_max_h)
                });
            }
        }
    }
    (content_w, content_h)
}

fn finish(
    c: &Ctx<'_>,
    content_w: Option<f32>,
    content_h: Option<f32>,
    spec_h: Option<f32>,
    sizes: &mut impl Sizes,
) -> Content {
    let border_w = content_w.map(|w| (w + c.extra_w).max(0.0));
    let border_h = content_h.map(|h| (h + c.extra_h).max(0.0));
    let block_stretched = c.v_insets[0].is_some() && c.v_insets[1].is_some();
    let ratio_auto_block = !c.is_replaced_kind
        && c.style.height.is_auto()
        && c.ratio.is_some()
        && !block_stretched
        && spec_h.is_none();
    let used_block = if ratio_auto_block { None } else { content_h };
    let inline = content_w.unwrap_or(0.0).max(0.0);
    let laid = if c.is_table || ratio_auto_block || border_h.is_none() {
        sizes.at(inline, used_block)
    } else {
        PhysicalSize::default()
    };
    let width = if c.is_table {
        laid.width
    } else {
        border_w.unwrap_or(laid.width)
    };
    let height = if c.is_table || ratio_auto_block {
        laid.height
    } else {
        border_h.unwrap_or(laid.height)
    };
    Content {
        inline,
        used_block,
        width,
        height,
        border_w,
        border_h,
        ratio_auto_block,
    }
}

fn content_sizes(c: &Ctx<'_>, sizes: &mut impl Sizes) -> Content {
    let (_, _, _, _, spec_w, spec_h) = limits(c);
    let (content_w, content_h) = preferred(c, spec_w, spec_h);
    let (content_w, content_h) = stretched(c, content_w, content_h);
    let (content_w, content_h) = clamped(c, content_w, content_h, spec_w, spec_h);
    let (content_w, content_h) = shrunk(c, content_w, content_h, sizes);
    finish(c, content_w, content_h, spec_h, sizes)
}

/// Size and place one out-of-flow box in its containing block.
pub(super) fn place(input: &Input<'_>, sizes: &mut impl Sizes) -> Result<Output, Refusal> {
    check(input)?;
    let c = Ctx::new(input);
    let content = content_sizes(&c, sizes);
    let mut horizontal = c.horizontal;
    let mut vertical = c.vertical;
    horizontal.size = horizontal
        .size
        .or(if c.is_table {
            Some(content.width)
        } else {
            content.border_w
        })
        .or(Some(content.width));
    vertical.size = vertical
        .size
        .or(if content.ratio_auto_block || c.is_table {
            Some(content.height)
        } else {
            content.border_h
        })
        .or(Some(content.height));
    let (hm_start, hm_end, h_pos) = solve_axis(&horizontal, content.width);
    let (vm_start, vm_end, v_pos) = solve_axis(&vertical, content.height);
    let mut x = h_pos;
    let mut y = v_pos;
    if let Some(center) = c.h_center {
        x = center - (content.width + hm_start + hm_end) * 0.5 + hm_start;
    }
    if let Some(center) = c.v_center {
        y = center - (content.height + vm_start + vm_end) * 0.5 + vm_start;
    }
    Ok(Output {
        rect: PhysicalRect {
            x,
            y,
            width: content.width,
            height: content.height,
        },
        margin_top: vm_start,
        margin_bottom: vm_end,
        inline: content.inline,
        block: content.used_block,
    })
}
