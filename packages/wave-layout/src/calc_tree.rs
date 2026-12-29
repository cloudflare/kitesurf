// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A stored calc() tree that resolves against a percentage basis without Stylo.

use sand::values::calc::CalcNode as SandCalcNode;

/// A length-percentage expression kept until its percentage basis is known.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CalcTree {
    node: SandCalcNode,
}

impl CalcTree {
    /// Wrap a Sand calc node, rejecting the `calc-size()` form its own path handles.
    pub(crate) fn from_sand(node: &SandCalcNode) -> Option<Self> {
        match node {
            SandCalcNode::CalcSize { .. } => None,
            _ => Some(Self { node: node.clone() }),
        }
    }

    /// The `(px, pct)` of a bare linear node, if this tree is one.
    pub(crate) fn linear(&self) -> Option<(f32, f32)> {
        match &self.node {
            SandCalcNode::Linear { px, pct } => Some((*px, *pct)),
            _ => None,
        }
    }

    /// Resolve against a percentage basis in pixels.
    pub(crate) fn resolve(&self, basis: f32) -> f32 {
        self.node.resolve(basis, 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::CalcTree;
    use sand::values::calc::{CalcCall, CalcNode as Sand};
    use style::typed_om::NumericBaseType;
    use style::values::computed::length_percentage::{
        CalcNode as Stylo, CalcPercentageLeaf, ComputedLeaf, LengthPercentage, Unpacked,
    };
    use style::values::computed::Length;
    use style::values::generics::calc::{GenericRandomFunction, MinMaxOp, ModRemOp};
    use style::values::generics::Optional;

    fn used(value: f32) -> f32 {
        crate::style_extract::clamp_used_length(value)
    }

    fn stylo_px(node: Stylo, basis: f32) -> f32 {
        let lp = LengthPercentage::new_calc(node, Default::default());
        match lp.unpack() {
            Unpacked::Length(length) => length.px(),
            Unpacked::Percentage(percentage) => percentage.0 * basis,
            Unpacked::Calc(calc) => calc.resolve(Length::new(basis)).px(),
        }
    }

    fn check(label: &str, sand: Sand, stylo: impl Fn() -> Stylo) {
        let tree = CalcTree::from_sand(&sand).expect("calc tree");
        for basis in [Some(0.0), Some(100.0), Some(333.3), None] {
            let px = basis.unwrap_or(0.0);
            let actual = used(tree.resolve(px));
            let expected = used(stylo_px(stylo(), px));
            let scale = actual.abs().max(expected.abs()).max(1.0);
            assert!(
                (actual - expected).abs() <= 1.0e-4 * scale,
                "{label} at {basis:?}: {actual} != {expected}"
            );
        }
    }

    fn sand_linear(px: f32, pct: f32) -> Sand {
        Sand::Linear { px, pct }
    }

    fn sand_call(kind: CalcCall, operands: Vec<Sand>) -> Sand {
        Sand::Call { kind, operands }
    }

    fn stylo_linear(px: f32, pct: f32) -> Stylo {
        let percentage =
            CalcPercentageLeaf::new(pct / 100.0, Optional::Some(NumericBaseType::Length));
        Stylo::Sum(
            vec![
                Stylo::Leaf(ComputedLeaf::Length(Length::new(px))),
                Stylo::Leaf(ComputedLeaf::Percentage(percentage)),
            ]
            .into(),
        )
    }

    fn stylo_length(px: f32) -> Stylo {
        Stylo::Leaf(ComputedLeaf::Length(Length::new(px)))
    }

    fn stylo_number(value: f32) -> Stylo {
        Stylo::Leaf(ComputedLeaf::Number(value))
    }

    fn stylo_min_max(items: Vec<Stylo>, op: MinMaxOp) -> Stylo {
        Stylo::MinMax(items.into(), op)
    }

    fn stylo_mod_rem(a: Stylo, b: Stylo, op: ModRemOp) -> Stylo {
        Stylo::ModRem {
            dividend: Box::new(a),
            divisor: Box::new(b),
            op,
        }
    }

    #[test]
    fn matches_stylo_for_every_node_kind() {
        check("linear", sand_linear(10.0, 50.0), || {
            stylo_linear(10.0, 50.0)
        });
        let pair = || vec![sand_linear(10.0, 20.0), sand_linear(5.0, 40.0)];
        let two = || vec![stylo_linear(10.0, 20.0), stylo_linear(5.0, 40.0)];
        check("min", Sand::Min(pair()), || {
            stylo_min_max(two(), MinMaxOp::Min)
        });
        check("max", Sand::Max(pair()), || {
            stylo_min_max(two(), MinMaxOp::Max)
        });
        check("sum", Sand::Sum(pair()), || Stylo::Sum(two().into()));
        check(
            "scale",
            Sand::Scale {
                factor: 2.0,
                child: Box::new(sand_linear(3.0, 10.0)),
            },
            || Stylo::Product(vec![stylo_number(2.0), stylo_linear(3.0, 10.0)].into()),
        );
        let clamped = || vec![stylo_length(0.0), stylo_linear(-5.0, 20.0)];
        check(
            "non-negative",
            Sand::NonNegative(Box::new(sand_linear(-5.0, 20.0))),
            || stylo_min_max(clamped(), MinMaxOp::Max),
        );
        check("abs", Sand::Abs(Box::new(sand_linear(-5.0, 20.0))), || {
            Stylo::Abs(Box::new(stylo_linear(-5.0, 20.0)))
        });
        check(
            "sign",
            sand_call(CalcCall::Sign, vec![sand_linear(-5.0, 20.0)]),
            || Stylo::Sign(Box::new(stylo_linear(-5.0, 20.0))),
        );
        let dividend = || stylo_linear(10.0, 50.0);
        let divisor = || stylo_linear(30.0, 0.0);
        let mod_rem = |op| stylo_mod_rem(dividend(), divisor(), op);
        let operands = || vec![sand_linear(10.0, 50.0), sand_linear(30.0, 0.0)];
        check("mod", sand_call(CalcCall::Mod, operands()), || {
            mod_rem(ModRemOp::Mod)
        });
        check("rem", sand_call(CalcCall::Rem, operands()), || {
            mod_rem(ModRemOp::Rem)
        });
        let hypot = || vec![stylo_linear(3.0, 0.0), stylo_linear(0.0, 4.0)];
        check(
            "hypot",
            sand_call(
                CalcCall::Hypot,
                vec![sand_linear(3.0, 0.0), sand_linear(0.0, 4.0)],
            ),
            || Stylo::Hypot(hypot().into()),
        );
        check(
            "mul",
            sand_call(
                CalcCall::Mul,
                vec![
                    sand_linear(4.0, 0.0),
                    sand_call(CalcCall::Sign, vec![sand_linear(-5.0, 20.0)]),
                ],
            ),
            || {
                Stylo::Product(
                    vec![
                        stylo_linear(4.0, 0.0),
                        Stylo::Sign(Box::new(stylo_linear(-5.0, 20.0))),
                    ]
                    .into(),
                )
            },
        );
        let random = || {
            Stylo::Random(Box::new(GenericRandomFunction {
                key: stylo_number(0.25),
                min: stylo_length(10.0),
                max: stylo_length(20.0),
                step: Optional::None,
            }))
        };
        let key = vec![
            sand_linear(0.25, 0.0),
            sand_linear(10.0, 0.0),
            sand_linear(20.0, 0.0),
        ];
        check("random", sand_call(CalcCall::Random, key), random);
    }

    #[test]
    fn matches_stylo_for_special_values() {
        let nan = sand_call(
            CalcCall::Mod,
            vec![sand_linear(10.0, 0.0), sand_linear(0.0, 0.0)],
        );
        check("nan", nan, || {
            stylo_mod_rem(stylo_length(10.0), stylo_length(0.0), ModRemOp::Mod)
        });
        let infinite = Sand::Scale {
            factor: 1.0 / 0.0,
            child: Box::new(sand_linear(10.0, 0.0)),
        };
        check("infinity", infinite, || {
            Stylo::Product(vec![stylo_number(1.0 / 0.0), stylo_length(10.0)].into())
        });
        let negative_zero = Sand::Scale {
            factor: -1.0,
            child: Box::new(sand_linear(0.0, 0.0)),
        };
        check("negative zero", negative_zero, || {
            Stylo::Product(vec![stylo_number(-1.0), stylo_length(0.0)].into())
        });
        check("clamp", sand_linear(1.0e9, 0.0), || stylo_length(1.0e9));
    }
}
