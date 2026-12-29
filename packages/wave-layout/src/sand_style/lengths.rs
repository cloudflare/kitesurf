// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Converts Sand length-percentage values, including calc() and calc-size(), to Wave lengths.

use sand::computed::{
    CalcExprId, LengthPct as SandLengthPct, LengthPctAuto as SandLengthPctAuto, StylePool,
};
use sand::values::calc::{CalcCall, CalcNode as SandCalcNode, CalcSizeBasis as SandCalcSizeBasis};
use style::typed_om::NumericBaseType;
use style::values::computed::length_percentage::{
    CalcNode, CalcPercentageLeaf, ComputedLeaf, LengthPercentage,
};
use style::values::computed::Length;
use style::values::generics::calc::{GenericRandomFunction, MinMaxOp, ModRemOp};
use style::values::generics::Optional;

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
            let lp = length_percentage(pool.calc_expr(id))?;
            Some(LengthPctAuto::from_lp(&lp))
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
    let lp = length_percentage(pool.calc_expr(id))?;
    Some(style_extract::length_pct(&lp))
}

fn length_percentage(node: &SandCalcNode) -> Option<LengthPercentage> {
    let node = calc_node(node)?;
    Some(LengthPercentage::new_calc(node, Default::default()))
}

/// A Wave length-percentage from a Sand calc node that holds no anchor function.
pub(crate) fn node_value(node: &SandCalcNode) -> Option<LengthPctAuto> {
    let lp = length_percentage(node)?;
    Some(LengthPctAuto::from_lp(&lp))
}

/// Whether a Sand calc tree holds an `anchor()` or `anchor-size()` function.
pub(crate) fn contains_anchor(node: &SandCalcNode) -> bool {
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
            let lp = length_percentage(node)?;
            Some(CalcSizeBasis::LengthPct(style_extract::length_pct(&lp)))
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

fn calc_node(node: &SandCalcNode) -> Option<CalcNode> {
    Some(match node {
        SandCalcNode::Linear { px, pct } => linear_node(*px, *pct),
        SandCalcNode::Min(items) => CalcNode::MinMax(children(items)?.into(), MinMaxOp::Min),
        SandCalcNode::Max(items) => CalcNode::MinMax(children(items)?.into(), MinMaxOp::Max),
        SandCalcNode::Sum(items) => CalcNode::Sum(children(items)?.into()),
        SandCalcNode::Scale { factor, child } => {
            let product = vec![number_leaf(*factor), calc_node(child)?];
            CalcNode::Product(product.into())
        }
        SandCalcNode::NonNegative(child) => {
            let values = vec![length_leaf(0.0), calc_node(child)?];
            CalcNode::MinMax(values.into(), MinMaxOp::Max)
        }
        SandCalcNode::Abs(child) => CalcNode::Abs(Box::new(calc_node(child)?)),
        SandCalcNode::Anchor(anchor) => anchor_fallback(anchor.fallback.as_deref())?,
        SandCalcNode::AnchorSize(anchor) => anchor_fallback(anchor.fallback.as_deref())?,
        SandCalcNode::Size => length_leaf(0.0),
        SandCalcNode::CalcSize { .. } => return None,
        SandCalcNode::Call { kind, operands } => call_node(*kind, operands)?,
    })
}

fn anchor_fallback(node: Option<&SandCalcNode>) -> Option<CalcNode> {
    match node {
        Some(node) => calc_node(node),
        None => Some(length_leaf(0.0)),
    }
}

fn children(items: &[SandCalcNode]) -> Option<Vec<CalcNode>> {
    items.iter().map(calc_node).collect()
}

fn call_node(kind: CalcCall, operands: &[SandCalcNode]) -> Option<CalcNode> {
    Some(match kind {
        CalcCall::Sign => CalcNode::Sign(Box::new(calc_node(operands.first()?)?)),
        CalcCall::Mod | CalcCall::Rem => mod_rem(kind, operands)?,
        CalcCall::Hypot => CalcNode::Hypot(children(operands)?.into()),
        CalcCall::Mul => CalcNode::Product(children(operands)?.into()),
        CalcCall::Random => random_call(operands)?,
    })
}

fn mod_rem(kind: CalcCall, operands: &[SandCalcNode]) -> Option<CalcNode> {
    if operands.len() != 2 {
        return None;
    }
    let op = if kind == CalcCall::Mod {
        ModRemOp::Mod
    } else {
        ModRemOp::Rem
    };
    Some(CalcNode::ModRem {
        dividend: Box::new(calc_node(&operands[0])?),
        divisor: Box::new(calc_node(&operands[1])?),
        op,
    })
}

fn random_call(operands: &[SandCalcNode]) -> Option<CalcNode> {
    if !(3..=4).contains(&operands.len()) {
        return None;
    }
    let SandCalcNode::Linear { px, pct } = &operands[0] else {
        return None;
    };
    if *pct != 0.0 {
        return None;
    }
    let step = match operands.get(3) {
        Some(node) => Some(calc_node(node)?),
        None => None,
    };
    Some(CalcNode::Random(Box::new(GenericRandomFunction {
        key: number_leaf(*px),
        min: calc_node(&operands[1])?,
        max: calc_node(&operands[2])?,
        step: step.map_or(Optional::None, Optional::Some),
    })))
}

fn linear_node(px: f32, pct: f32) -> CalcNode {
    if pct == 0.0 {
        return length_leaf(px);
    }
    if px == 0.0 {
        return percentage_leaf(pct);
    }
    CalcNode::Sum(vec![length_leaf(px), percentage_leaf(pct)].into())
}

fn length_leaf(px: f32) -> CalcNode {
    CalcNode::Leaf(ComputedLeaf::Length(Length::new(px)))
}

fn number_leaf(value: f32) -> CalcNode {
    CalcNode::Leaf(ComputedLeaf::Number(value))
}

fn percentage_leaf(pct: f32) -> CalcNode {
    let leaf = CalcPercentageLeaf::new(pct / 100.0, Optional::Some(NumericBaseType::Length));
    CalcNode::Leaf(ComputedLeaf::Percentage(leaf))
}
