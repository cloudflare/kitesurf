// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Box sizing helpers for grid containers, items and insets.

use crate::fc::{border_box_size, physical_edges};
use crate::geometry::{Direction, LogicalEdges, WritingMode};
use crate::style_extract::{BoxSizing, BoxStyle, LengthPctAuto};

use super::{axis_max, axis_min, axis_value, Axis};

type E4 = [f32; 4];

pub(super) fn container_size(
    s: &BoxStyle,
    mode: WritingMode,
    a: Axis,
    basis: Option<f32>,
    inset: f32,
    auto: f32,
) -> f32 {
    let value = axis_value(s, mode, a);
    let preferred = value.resolve(basis).filter(|v| v.is_finite());
    let content = preferred.map_or_else(
        || {
            let auto = (auto - inset).max(0.0);
            value.calc_size_auto(auto, inset, s.box_sizing, basis)
        },
        |v| content_size(s, v.max(0.0), inset),
    );
    clamp_container_content(s, mode, a, basis, inset, content)
}
pub(super) fn container_size_forced(
    s: &BoxStyle,
    mode: WritingMode,
    a: Axis,
    basis: Option<f32>,
    inset: f32,
    content: f32,
) -> f32 {
    clamp_container_content(s, mode, a, basis, inset, content.max(0.0))
}
pub(super) fn clamp_container_content(
    s: &BoxStyle,
    mode: WritingMode,
    a: Axis,
    basis: Option<f32>,
    inset: f32,
    content: f32,
) -> f32 {
    let min_value = axis_min(s, mode, a);
    let min = min_value
        .resolve(basis)
        .filter(|v| v.is_finite())
        .map(|v| content_size(s, v.max(0.0), inset))
        .or_else(|| {
            min_value
                .is_auto_basis_calc()
                .then(|| min_value.calc_size_auto(0.0, inset, s.box_sizing, basis))
        })
        .unwrap_or(0.0);
    let max_value = axis_max(s, mode, a);
    let max = max_value
        .resolve(basis)
        .filter(|v| v.is_finite())
        .map(|v| content_size(s, v.max(0.0), inset))
        .or_else(|| {
            max_value
                .is_auto_basis_calc()
                .then(|| max_value.calc_size_auto(f32::INFINITY, inset, s.box_sizing, basis))
        })
        .unwrap_or(f32::INFINITY)
        .max(min);
    (content.max(min).min(max) + inset).max(inset)
}
pub(crate) fn content_size(s: &BoxStyle, v: f32, inset: f32) -> f32 {
    match s.box_sizing {
        BoxSizing::BorderBox => (v - inset).max(0.0),
        BoxSizing::ContentBox => v,
    }
}
pub(crate) fn border_size(s: &BoxStyle, v: f32, inset: f32) -> f32 {
    border_box_size(v, inset, s.box_sizing)
}
pub(crate) fn edges(s: &BoxStyle, basis: Option<f32>) -> (E4, E4, E4) {
    (
        s.padding().map(|v| v.resolve_or_zero(basis).max(0.0)),
        s.border.map(|v| v.max(0.0)),
        s.margin
            .map(|v| v.resolve(basis).filter(|n| n.is_finite()).unwrap_or(0.0)),
    )
}
#[derive(Clone, Copy)]
pub(crate) struct OptMargins {
    pub(crate) inline_start: Option<f32>,
    pub(crate) inline_end: Option<f32>,
    pub(crate) block_start: Option<f32>,
    pub(crate) block_end: Option<f32>,
}

pub(crate) fn logical_margins(
    v: [LengthPctAuto; 4],
    basis: Option<f32>,
    mode: WritingMode,
    dir: Direction,
) -> OptMargins {
    let values = v.map(|x| x.resolve(basis).filter(|n| n.is_finite()).unwrap_or(0.0));
    let flags = v.map(|x| if x.is_auto() { 1.0 } else { 0.0 });
    let values = physical_edges(values).to_logical(mode, dir);
    let flags = physical_edges(flags).to_logical(mode, dir);
    OptMargins {
        inline_start: (flags.inline_start == 0.0).then_some(values.inline_start),
        inline_end: (flags.inline_end == 0.0).then_some(values.inline_end),
        block_start: (flags.block_start == 0.0).then_some(values.block_start),
        block_end: (flags.block_end == 0.0).then_some(values.block_end),
    }
}
pub(crate) fn logical(v: E4, mode: WritingMode, dir: Direction) -> LogicalEdges {
    physical_edges(v).to_logical(mode, dir)
}
pub(crate) fn add(a: E4, b: E4) -> E4 {
    std::array::from_fn(|i| a[i] + b[i])
}
pub(super) fn finite(v: f32) -> f32 {
    if v.is_finite() {
        v.max(0.0)
    } else {
        0.0
    }
}
pub(crate) fn clamp(v: f32, min: f32, max: f32) -> f32 {
    finite(v).max(min).min(max.max(min))
}
pub(super) fn inline_from_block(v: f32, r: f32, m: WritingMode) -> f32 {
    if m.is_vertical() {
        v / r
    } else {
        v * r
    }
}
