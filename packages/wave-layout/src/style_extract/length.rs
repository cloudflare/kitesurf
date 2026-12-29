// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Length and calc-size values and their resolution.
use super::calc::{calc_expr_parts, calc_size_data, calc_tree_length_pct, resolve_calc_expr};
use super::enums::BoxSizing;
use crate::calc_tree::CalcTree;
/// Length or percentage resolved against an optional percentage basis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LengthPct {
    Px(f32),
    Percent(f32),
    Calc { px: f32, pct: f32 },
    MinConstPct { px: f32, pct: f32 },
    MaxConstPct { px: f32, pct: f32 },
    CalcExpr(u32),
}

impl Default for LengthPct {
    fn default() -> Self {
        Self::Px(0.0)
    }
}

/// Largest finite used length; infinite `calc()` results clamp to it.
const MAX_USED_LENGTH: f32 = 33_554_432.0;

pub(crate) fn clamp_used_length(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(-MAX_USED_LENGTH, MAX_USED_LENGTH)
    }
}

/// A length as layout adds it up: whole 1/64 px, cut towards zero.
pub(crate) fn layout_length(value: f32) -> f32 {
    (clamp_used_length(value) * 64.0).trunc() / 64.0
}

/// `pct` is a fraction such as `0.29`, which can put a whole result just below its value and get
/// it cut. The percentage as written, with five decimals, does not.
pub(crate) fn percent_of(basis: f32, pct: f32) -> f32 {
    let percent = (f64::from(pct) * 1e7).round_ties_even() / 1e5;
    basis * percent as f32 / 100.0
}

impl LengthPct {
    /// Resolve against a percentage basis in pixels. Pixels are stored rounded to 1/64.
    pub fn resolve(self, basis: f32) -> f32 {
        match self {
            Self::Px(px) => px,
            value => value.resolve_computed(basis),
        }
    }

    #[inline(never)]
    fn resolve_computed(self, basis: f32) -> f32 {
        layout_length(match self {
            Self::Percent(pct) => percent_of(basis, pct),
            Self::Calc { px, pct } => px + percent_of(basis, pct),
            Self::MinConstPct { px, pct } => px.min(percent_of(basis, pct)),
            Self::MaxConstPct { px, pct } => px.max(percent_of(basis, pct)),
            Self::CalcExpr(index) => resolve_calc_expr(index, basis),
            Self::Px(px) => px,
        })
    }

    /// Resolve against an optional basis, treating percentages as zero when absent.
    pub fn resolve_or_zero(self, basis: Option<f32>) -> f32 {
        match self {
            Self::Px(px) => px,
            value => basis.map_or(0.0, |basis| value.resolve_computed(basis)),
        }
    }
}

/// The basis of a `calc-size()` expression.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq)]
pub enum CalcSizeBasis {
    #[default]
    Auto,
    MinContent,
    MaxContent,
    FitContent,
    Stretch,
    LengthPct(LengthPct),
}

/// The payload of a `calc-size()` value, interned to keep `LengthPctAuto` small.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct CalcSizeData {
    pub(super) basis: CalcSizeBasis,
    pub(super) size_coeff: f32,
    pub(super) px: f32,
    pub(super) pct: f32,
}

/// Auto, length-percentage, or intrinsic sizing keyword.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum LengthPctAuto {
    #[default]
    Auto,
    Px(f32),
    Percent(f32),
    Calc {
        px: f32,
        pct: f32,
    },
    MinConstPct {
        px: f32,
        pct: f32,
    },
    MaxConstPct {
        px: f32,
        pct: f32,
    },
    CalcExpr(u32),
    MinContent,
    MaxContent,
    FitContent,
    Stretch,
    CalcSize {
        index: u32,
    },
}

impl LengthPctAuto {
    /// Resolve against an optional percentage basis; auto and keywords yield `None`.
    pub fn resolve(self, basis: Option<f32>) -> Option<f32> {
        match self {
            Self::Auto
            | Self::Stretch
            | Self::MinContent
            | Self::MaxContent
            | Self::FitContent
            | Self::CalcSize { .. } => None,
            Self::Px(px) => Some(px),
            value => basis.map(|basis| value.resolve_computed(basis)),
        }
    }

    #[inline(never)]
    fn resolve_computed(self, basis: f32) -> f32 {
        layout_length(match self {
            Self::Percent(pct) => percent_of(basis, pct),
            Self::Calc { px, pct } => px + percent_of(basis, pct),
            Self::MinConstPct { px, pct } => px.min(percent_of(basis, pct)),
            Self::MaxConstPct { px, pct } => px.max(percent_of(basis, pct)),
            Self::CalcExpr(index) => resolve_calc_expr(index, basis),
            _ => 0.0,
        })
    }

    /// Resolve a `calc-size()` sum against an already resolved basis value.
    pub fn resolve_calc_size(self, basis_value: f32, pct_basis: Option<f32>) -> Option<f32> {
        let Self::CalcSize { index } = self else {
            return None;
        };
        let data = calc_size_data(index)?;
        let pct_term = data.pct * pct_basis.unwrap_or(0.0);
        Some(layout_length(
            data.size_coeff * basis_value + data.px + pct_term,
        ))
    }

    /// Whether this is `calc-size(auto, ...)`, which sizes as `auto` before its sum.
    pub fn is_auto_basis_calc(self) -> bool {
        let Self::CalcSize { index } = self else {
            return false;
        };
        calc_size_data(index).is_some_and(|data| data.basis == CalcSizeBasis::Auto)
    }

    /// Whether this is `stretch` or a `calc-size()` with `stretch` as its basis.
    pub fn has_stretch_basis(self) -> bool {
        match self {
            Self::Stretch => true,
            Self::CalcSize { index } => {
                calc_size_data(index).is_some_and(|data| data.basis == CalcSizeBasis::Stretch)
            }
            _ => false,
        }
    }

    /// The content size of a value with a `stretch` basis, with a `calc-size()` sum applied.
    pub fn stretch_size(self, room: f32, pct_basis: Option<f32>) -> Option<f32> {
        if !self.has_stretch_basis() {
            return None;
        }
        if self == Self::Stretch {
            return Some(room);
        }
        self.calc_size_basis(0.0, 0.0, room, pct_basis)
    }

    /// Whether the value takes the `auto` size in its context.
    pub fn is_auto_sizing(self) -> bool {
        self.is_auto() || self.is_auto_basis_calc()
    }

    /// Whether the value names an intrinsic size or a `calc-size()` with one as its basis.
    pub fn is_intrinsic_size(self) -> bool {
        matches!(self, Self::MinContent | Self::MaxContent | Self::FitContent)
            || (matches!(self, Self::CalcSize { .. }) && !self.is_auto_basis_calc())
    }

    /// The content size after a `calc-size(auto, ...)` sum is applied to the `auto` content size.
    pub fn calc_size_auto(
        self,
        content: f32,
        extra: f32,
        sizing: BoxSizing,
        pct_basis: Option<f32>,
    ) -> f32 {
        if !self.is_auto_basis_calc() || !content.is_finite() {
            return content;
        }
        let basis = match sizing {
            BoxSizing::BorderBox => content + extra,
            BoxSizing::ContentBox => content,
        };
        let Some(resolved) = self.resolve_calc_size(basis, pct_basis) else {
            return content;
        };
        match sizing {
            BoxSizing::BorderBox => (resolved - extra).max(0.0),
            BoxSizing::ContentBox => resolved.max(0.0),
        }
    }

    /// The `auto` limit result with a `calc-size(auto, ...)` sum applied to it.
    pub fn calc_size_auto_limit(
        self,
        auto_value: f32,
        extra: f32,
        sizing: BoxSizing,
        pct_basis: Option<f32>,
    ) -> f32 {
        if self.is_auto_basis_calc() {
            self.calc_size_auto(auto_value, extra, sizing, pct_basis)
        } else {
            auto_value
        }
    }

    /// Resolve a `calc-size()` value from intrinsic sizes and the available inline space.
    pub fn calc_size_basis(
        self,
        min_content: f32,
        max_content: f32,
        available: f32,
        pct_basis: Option<f32>,
    ) -> Option<f32> {
        let Self::CalcSize { index } = self else {
            return None;
        };
        let data = calc_size_data(index)?;
        let basis_value = match data.basis {
            CalcSizeBasis::Auto | CalcSizeBasis::Stretch => available,
            CalcSizeBasis::MinContent => min_content,
            CalcSizeBasis::MaxContent => max_content,
            CalcSizeBasis::FitContent => max_content.min(available).max(min_content),
            CalcSizeBasis::LengthPct(lp) => lp.resolve_or_zero(pct_basis),
        };
        self.resolve_calc_size(basis_value, pct_basis)
    }

    /// Whether the content alone decides a block size with this value.
    pub fn fits_content(self) -> bool {
        self.is_auto_basis_calc()
            || matches!(
                self,
                Self::Auto | Self::MinContent | Self::MaxContent | Self::FitContent
            )
    }

    /// Whether this value is the CSS `auto` keyword.
    pub fn is_auto(self) -> bool {
        matches!(self, Self::Auto)
    }

    /// Whether the value contains a percentage component.
    pub fn has_percentage(self) -> bool {
        match self {
            Self::Percent(_)
            | Self::Calc { .. }
            | Self::MinConstPct { .. }
            | Self::MaxConstPct { .. }
            | Self::CalcExpr(_) => true,
            Self::CalcSize { index } => calc_size_data(index).is_some_and(|data| {
                data.pct != 0.0
                    || matches!(
                        data.basis,
                        CalcSizeBasis::LengthPct(
                            LengthPct::Percent(_)
                                | LengthPct::Calc { .. }
                                | LengthPct::MinConstPct { .. }
                                | LengthPct::MaxConstPct { .. }
                                | LengthPct::CalcExpr(_)
                        )
                    )
            }),
            _ => false,
        }
    }

    /// A length-percentage keyword from a stored Sand calc tree.
    pub(crate) fn from_tree(tree: &CalcTree) -> Self {
        Self::from_length_pct(calc_tree_length_pct(tree))
    }

    pub(super) fn from_length_pct(value: LengthPct) -> Self {
        match value {
            LengthPct::Px(px) => Self::Px(px),
            LengthPct::Percent(pct) => Self::Percent(pct),
            LengthPct::Calc { px, pct } => Self::Calc { px, pct },
            LengthPct::MinConstPct { px, pct } => Self::MinConstPct { px, pct },
            LengthPct::MaxConstPct { px, pct } => Self::MaxConstPct { px, pct },
            LengthPct::CalcExpr(index) => Self::CalcExpr(index),
        }
    }
}

pub(crate) fn length_pct_nonzero(value: LengthPct) -> bool {
    match value {
        LengthPct::Px(px) => px != 0.0,
        LengthPct::Percent(pct) => pct != 0.0,
        LengthPct::Calc { px, pct } => px != 0.0 || pct != 0.0,
        LengthPct::MinConstPct { px, pct } | LengthPct::MaxConstPct { px, pct } => {
            px != 0.0 || pct != 0.0
        }
        LengthPct::CalcExpr(index) => {
            let (px, pct) = calc_expr_parts(index);
            px != 0.0 || pct != 0.0
        }
    }
}

#[inline]
pub(crate) fn margin_nonzero(value: LengthPctAuto) -> bool {
    match value {
        LengthPctAuto::Px(px) => px != 0.0,
        LengthPctAuto::Percent(pct) => pct != 0.0,
        LengthPctAuto::Calc { px, pct } => px != 0.0 || pct != 0.0,
        LengthPctAuto::CalcExpr(index) => {
            let (px, pct) = calc_expr_parts(index);
            px != 0.0 || pct != 0.0
        }
        _ => false,
    }
}
