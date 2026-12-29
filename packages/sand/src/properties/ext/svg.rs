// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! SVG paint, geometry, marker, text and rendering longhands.

use super::syntax::{rows, Syntax};
use super::ExtRow;

/// `alignment-baseline` keywords, which `vertical-align` also accepts.
pub(crate) const ALIGNMENT_BASELINES: &[&str] = &[
    "baseline",
    "text-bottom",
    "alphabetic",
    "ideographic",
    "middle",
    "central",
    "hanging",
    "mathematical",
    "text-top",
];

pub static ROWS: &[ExtRow] = rows! {
    AlignmentBaseline => "baseline", Syntax::Keywords(ALIGNMENT_BASELINES);
    BaselineSource => "auto", Syntax::Keywords(&["auto", "first", "last"]);
};
#[cfg(test)]
mod tests {
    use super::ROWS;
    use crate::properties::ext::check_cases;

    #[test]
    fn computed_values_match_stylo() {
        // Expected texts come from Stylo's ToCss.
        let cases: &[(&str, &str, Option<&str>)] = &[
            ("alignment-baseline", "baseline", Some("baseline")),
            ("alignment-baseline", "text-bottom", Some("text-bottom")),
            ("alignment-baseline", "middle", Some("middle")),
            ("alignment-baseline", "text-top", Some("text-top")),
            ("alignment-baseline", "auto", None),
            ("alignment-baseline", "alphabetic", Some("alphabetic")),
            ("alignment-baseline", "central", Some("central")),
            ("alignment-baseline", "hanging", Some("hanging")),
            ("alignment-baseline", "middle central", None),
            ("baseline-source", "first", Some("first")),
            ("baseline-source", "last", Some("last")),
            ("baseline-source", "auto", Some("auto")),
            ("baseline-source", "none", None),
            ("baseline-source", "first last", None),
        ];
        check_cases(ROWS, cases);
    }
}
