// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Corner shape and shape longhands.

use super::syntax::{clamp_unit, rows, Syntax};
use super::value::ExtValue;
use super::{ExtRow, LENGTH_PCT_NON_NEGATIVE, NUMBER_ANY, PERCENT_ANY};

/// `corner-*-shape` keywords and the `superellipse(K)` argument each computes to.
static CORNER_KEYWORDS: &[(&str, ExtValue)] = &[
    ("round", ExtValue::Number(1.0)),
    ("scoop", ExtValue::Number(-1.0)),
    ("bevel", ExtValue::Number(0.0)),
    ("notch", ExtValue::Keyword("-infinity")),
    ("square", ExtValue::Keyword("infinity")),
    ("squircle", ExtValue::Number(2.0)),
];
static CORNER_KEYWORD: Syntax = Syntax::MapTable(CORNER_KEYWORDS);
static CORNER_ARG: Syntax =
    Syntax::OneOf(&[Syntax::Keywords(&["infinity", "-infinity"]), NUMBER_ANY]);
static CORNER_SUPERELLIPSE: Syntax = Syntax::Func("superellipse", &CORNER_ARG);
static CORNER_SHAPE: Syntax = Syntax::OneOf(&[
    Syntax::Map(&CORNER_KEYWORD, corner_keyword),
    CORNER_SUPERELLIPSE,
]);
static THRESHOLD_INPUT: Syntax = Syntax::OneOf(&[PERCENT_ANY, NUMBER_ANY]);
static SHAPE_IMAGE_THRESHOLD: Syntax = Syntax::Map(&THRESHOLD_INPUT, clamp_unit);

/// Wrap a corner keyword's computed argument in `superellipse(K)` (computed/corner_shape.rs).
fn corner_keyword(value: ExtValue) -> Option<ExtValue> {
    Some(ExtValue::Func {
        name: "superellipse",
        args: Box::new(value),
    })
}

/// This family's rows. The logical border-radius and corner-shape rows are left out.
pub static ROWS: &[ExtRow] = rows! {
    CornerTopLeftShape => "superellipse(1)", CORNER_SHAPE;
    CornerTopRightShape => "superellipse(1)", CORNER_SHAPE;
    CornerBottomLeftShape => "superellipse(1)", CORNER_SHAPE;
    CornerBottomRightShape => "superellipse(1)", CORNER_SHAPE;
    CornerStartStartShape => "superellipse(1)", CORNER_SHAPE;
    CornerStartEndShape => "superellipse(1)", CORNER_SHAPE;
    CornerEndStartShape => "superellipse(1)", CORNER_SHAPE;
    CornerEndEndShape => "superellipse(1)", CORNER_SHAPE;
    ShapeImageThreshold => "0", SHAPE_IMAGE_THRESHOLD;
    ShapeMargin => "0px", LENGTH_PCT_NON_NEGATIVE;
};

#[cfg(test)]
mod tests {
    use super::ROWS;
    use crate::properties::ext::check_cases;

    #[test]
    fn computed_values_match_stylo() {
        // Expected texts are Stylo's computed values.
        let cases: &[(&str, &str, Option<&str>)] = &[
            ("corner-top-left-shape", "scoop", Some("superellipse(-1)")),
            (
                "corner-top-left-shape",
                "superellipse(5)",
                Some("superellipse(5)"),
            ),
            (
                "corner-top-left-shape",
                "square",
                Some("superellipse(infinity)"),
            ),
            (
                "corner-top-left-shape",
                "superellipse(calc(0.5 * 4))",
                Some("superellipse(2)"),
            ),
            ("corner-top-left-shape", "superellipse(foo)", None),
            ("corner-top-left-shape", "bogus", None),
            (
                "corner-top-right-shape",
                "notch",
                Some("superellipse(-infinity)"),
            ),
            (
                "corner-top-right-shape",
                "superellipse(0.2)",
                Some("superellipse(0.2)"),
            ),
            ("corner-top-right-shape", "round", Some("superellipse(1)")),
            ("corner-top-right-shape", "superellipse()", None),
            ("corner-top-right-shape", "superellipse(1px)", None),
            ("corner-bottom-left-shape", "bevel", Some("superellipse(0)")),
            (
                "corner-bottom-left-shape",
                "squircle",
                Some("superellipse(2)"),
            ),
            (
                "corner-bottom-left-shape",
                "superellipse(-4)",
                Some("superellipse(-4)"),
            ),
            ("corner-bottom-left-shape", "scoop 1", None),
            ("corner-bottom-left-shape", "superellipse(infinity) x", None),
            (
                "corner-bottom-right-shape",
                "superellipse(infinity)",
                Some("superellipse(infinity)"),
            ),
            (
                "corner-bottom-right-shape",
                "superellipse(-infinity)",
                Some("superellipse(-infinity)"),
            ),
            (
                "corner-bottom-right-shape",
                "superellipse(7)",
                Some("superellipse(7)"),
            ),
            (
                "corner-bottom-right-shape",
                "superellipse(2) superellipse(3)",
                None,
            ),
            ("corner-bottom-right-shape", "squircle()", None),
            ("shape-image-threshold", "0.5", Some("0.5")),
            ("shape-image-threshold", "12.5", Some("1")),
            ("shape-image-threshold", "50%", Some("0.5")),
            ("shape-image-threshold", "300%", Some("1")),
            ("shape-image-threshold", "-7", Some("0")),
            ("shape-image-threshold", "-100%", Some("0")),
            ("shape-image-threshold", "auto", None),
            ("shape-image-threshold", "10px", None),
            ("shape-margin", "10px", Some("10px")),
            ("shape-margin", "20em", Some("320px")),
            ("shape-margin", "37.5%", Some("37.5%")),
            ("shape-margin", "0", Some("0px")),
            ("shape-margin", "calc(10px - 20px)", Some("0px")),
            ("shape-margin", "none", None),
            ("shape-margin", "10", None),
            ("shape-margin", "-10px", None),
        ];
        check_cases(ROWS, cases);
    }
}
