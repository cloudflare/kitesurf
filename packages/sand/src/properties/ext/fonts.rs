// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Font-width longhand.

use super::syntax::{rows, Syntax};
use super::value::ExtValue;
use super::{ExtRow, PERCENT_NON_NEGATIVE};

/// Font-width keywords and the percentage each computes to.
static FONT_WIDTH_KEYWORDS: &[(&str, ExtValue)] = &[
    ("ultra-condensed", ExtValue::Percent(50.0)),
    ("extra-condensed", ExtValue::Percent(62.5)),
    ("condensed", ExtValue::Percent(75.0)),
    ("semi-condensed", ExtValue::Percent(87.5)),
    ("normal", ExtValue::Percent(100.0)),
    ("semi-expanded", ExtValue::Percent(112.5)),
    ("expanded", ExtValue::Percent(125.0)),
    ("extra-expanded", ExtValue::Percent(150.0)),
    ("ultra-expanded", ExtValue::Percent(200.0)),
];

static FONT_WIDTH: Syntax = Syntax::Map(
    &Syntax::OneOf(&[Syntax::MapTable(FONT_WIDTH_KEYWORDS), PERCENT_NON_NEGATIVE]),
    font_width,
);

pub static ROWS: &[ExtRow] = rows! {
    FontWidth => "100%", FONT_WIDTH;
};

/// Snap a font-width percentage to the 1/64 percent fixed point.
#[inline(never)]
fn font_width(value: ExtValue) -> Option<ExtValue> {
    let ExtValue::Percent(percent) = value else {
        return None;
    };
    let clamped = percent.clamp(0.0, 1000.0);
    Some(ExtValue::Percent((clamped * 64.0).round() / 64.0))
}

#[cfg(test)]
mod tests {
    use super::ROWS;
    use crate::properties::ext::check_cases;

    #[test]
    fn computed_values_match_stylo() {
        // Accepted texts are Stylo's computed values. Refused ones come from WPT
        // css/css-fonts/parsing/*-invalid.html.
        let cases: &[(&str, &str, Option<&str>)] = &[
            ("font-width", "ultra-condensed", Some("50%")),
            ("font-width", "extra-condensed", Some("62.5%")),
            ("font-width", "semi-condensed", Some("87.5%")),
            ("font-width", "normal", Some("100%")),
            ("font-width", "semi-expanded", Some("112.5%")),
            ("font-width", "ultra-expanded", Some("200%")),
            ("font-width", "234.5%", Some("234.5%")),
            ("font-width", "calc(0%)", Some("0%")),
            ("font-width", "calc(-100%)", Some("0%")),
            ("font-width", "calc(100% + 100%)", Some("200%")),
            ("font-width", "auto", None),
            ("font-width", "-50%", None),
            ("font-width", "condensed expanded", None),
            ("font-width", "normal, ultra-condensed", None),
        ];
        check_cases(ROWS, cases);
    }
}
