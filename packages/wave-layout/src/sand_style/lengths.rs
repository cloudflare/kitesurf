// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Converts Sand length-percentage values, including calc() and calc-size(), to Wave lengths.

use sand::computed::{
    CalcExprId, LengthPct as SandLengthPct, LengthPctAuto as SandLengthPctAuto, StylePool,
};
use sand::values::calc::{CalcNode as SandCalcNode, CalcSizeBasis as SandCalcSizeBasis};

use crate::calc_tree::CalcTree;
use crate::style_extract::{
    self, calc_size_from_parts, layout_length, CalcSizeBasis, LengthPct, LengthPctAuto,
};

/// A Wave length from a Sand length, matching `style_extract::length_pct` for the same CSS.
pub(crate) fn length_pct(pool: &StylePool, value: SandLengthPct) -> Option<LengthPct> {
    match value {
        SandLengthPct::Px(px) => Some(LengthPct::Px(layout_length(px))),
        SandLengthPct::Pct(pct) => Some(LengthPct::Percent(pct / 100.0)),
        SandLengthPct::Calc { px, pct } => {
            let pct = pct / 100.0;
            if px == 0.0 {
                Some(LengthPct::Percent(pct))
            } else if pct == 0.0 {
                Some(LengthPct::Calc {
                    px: layout_length(px),
                    pct,
                })
            } else {
                Some(LengthPct::Calc { px, pct })
            }
        }
        SandLengthPct::Expr(id) => length_pct_expr(pool, id),
    }
}

/// A Wave length-percentage keyword from a Sand value, matching `style_extract` for the same CSS.
pub(crate) fn length_pct_auto(pool: &StylePool, value: SandLengthPctAuto) -> Option<LengthPctAuto> {
    match value {
        SandLengthPctAuto::Auto => Some(LengthPctAuto::Auto),
        SandLengthPctAuto::Px(px) => Some(LengthPctAuto::Px(layout_length(px))),
        SandLengthPctAuto::Pct(pct) => Some(LengthPctAuto::Percent(pct / 100.0)),
        SandLengthPctAuto::Calc { px, pct } => {
            let pct = pct / 100.0;
            if px == 0.0 {
                Some(LengthPctAuto::Percent(pct))
            } else if pct == 0.0 {
                Some(LengthPctAuto::Calc {
                    px: layout_length(px),
                    pct,
                })
            } else {
                Some(LengthPctAuto::Calc { px, pct })
            }
        }
        SandLengthPctAuto::Expr(id) => {
            let tree = CalcTree::from_sand(pool.calc_expr(id))?;
            Some(LengthPctAuto::from_tree(&tree))
        }
        SandLengthPctAuto::CalcSize(id) => calc_size(pool, id),
        SandLengthPctAuto::MinContent => Some(LengthPctAuto::MinContent),
        SandLengthPctAuto::MaxContent => Some(LengthPctAuto::MaxContent),
        SandLengthPctAuto::FitContent => Some(LengthPctAuto::FitContent),
        SandLengthPctAuto::Stretch => Some(LengthPctAuto::Stretch),
        SandLengthPctAuto::Content | SandLengthPctAuto::FitContentLimit(_) => {
            Some(LengthPctAuto::Auto)
        }
    }
}

fn length_pct_expr(pool: &StylePool, id: CalcExprId) -> Option<LengthPct> {
    let tree = CalcTree::from_sand(pool.calc_expr(id))?;
    Some(style_extract::calc_tree_length_pct(&tree))
}

/// A Wave length-percentage from a Sand calc node that holds no anchor function.
pub(crate) fn node_value(node: &SandCalcNode) -> Option<LengthPctAuto> {
    let tree = CalcTree::from_sand(node)?;
    Some(LengthPctAuto::from_tree(&tree))
}

/// Whether a Sand calc tree holds an `anchor()` or `anchor-size()` function.
pub fn contains_anchor(node: &SandCalcNode) -> bool {
    match node {
        SandCalcNode::Anchor(_) | SandCalcNode::AnchorSize(_) => true,
        SandCalcNode::Min(items) | SandCalcNode::Max(items) | SandCalcNode::Sum(items) => {
            items.iter().any(contains_anchor)
        }
        SandCalcNode::Scale { child, .. }
        | SandCalcNode::NonNegative(child)
        | SandCalcNode::Abs(child) => contains_anchor(child),
        SandCalcNode::CalcSize { expr, .. } => contains_anchor(expr),
        SandCalcNode::Call { operands, .. } => operands.iter().any(contains_anchor),
        SandCalcNode::Linear { .. } | SandCalcNode::Size => false,
    }
}

fn calc_size(pool: &StylePool, id: CalcExprId) -> Option<LengthPctAuto> {
    let SandCalcNode::CalcSize { basis, expr } = pool.calc_expr(id) else {
        return None;
    };
    let basis = calc_size_basis(basis)?;
    let (size_coeff, px, pct) = linear_size(expr)?;
    Some(calc_size_from_parts(basis, size_coeff, px, pct))
}

fn calc_size_basis(basis: &SandCalcSizeBasis) -> Option<CalcSizeBasis> {
    match basis {
        SandCalcSizeBasis::Keyword("auto") => Some(CalcSizeBasis::Auto),
        SandCalcSizeBasis::Keyword("min-content") => Some(CalcSizeBasis::MinContent),
        SandCalcSizeBasis::Keyword("max-content") => Some(CalcSizeBasis::MaxContent),
        SandCalcSizeBasis::Keyword("fit-content") => Some(CalcSizeBasis::FitContent),
        SandCalcSizeBasis::Keyword("stretch") => Some(CalcSizeBasis::Stretch),
        SandCalcSizeBasis::Keyword(_) => None,
        SandCalcSizeBasis::Node(node) => {
            let tree = CalcTree::from_sand(node)?;
            let value = style_extract::calc_tree_length_pct(&tree);
            Some(CalcSizeBasis::LengthPct(value))
        }
    }
}

/// The `(size_coeff, px, pct)` sum of a linear `calc-size()` expression.
fn linear_size(node: &SandCalcNode) -> Option<(f32, f32, f32)> {
    match node {
        SandCalcNode::Linear { px, pct } => Some((0.0, *px, pct / 100.0)),
        SandCalcNode::Size => Some((1.0, 0.0, 0.0)),
        SandCalcNode::Sum(items) => {
            let mut total = (0.0, 0.0, 0.0);
            for item in items {
                let (coeff, px, pct) = linear_size(item)?;
                total.0 += coeff;
                total.1 += px;
                total.2 += pct;
            }
            Some(total)
        }
        SandCalcNode::Scale { factor, child } => {
            let (coeff, px, pct) = linear_size(child)?;
            Some((*factor * coeff, *factor * px, *factor * pct))
        }
        _ => None,
    }
}
