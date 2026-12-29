// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Object fit, object position and box-decoration-break longhands.
//! Grammars and computed text follow Stylo's servo build: longhands.toml plus
//! values/specified, values/computed and values/generics.

use super::syntax::{rows, FlagOutput, FlagSpec, Syntax};
use super::ExtRow;

static OBJECT_POSITION: Syntax = Syntax::Position { depth: false };

static BOX_DECORATION_BREAK: Syntax = Syntax::Keywords(&["slice", "clone"]);
/// Canonical object-fit keywords for each matched flag bit mask.
static OBJECT_FIT_WORDS: &[(u32, &[&str])] = &[
    (0b00001, &["fill"]),
    (0b00010, &["none"]),
    (0b00100, &["contain"]),
    (0b01000, &["cover"]),
    (0b11000, &["cover", "scale-down"]),
];
static OBJECT_FIT_SPEC: FlagSpec = FlagSpec::new(
    &["fill", "none", "contain", "cover", "scale-down"],
    FlagOutput::Table {
        rows: OBJECT_FIT_WORDS,
        default: &["scale-down"],
    },
)
.groups(&[0b01111, 0b10011]);
static OBJECT_FIT: Syntax = Syntax::FlagSet(&OBJECT_FIT_SPEC);

pub static ROWS: &[ExtRow] = rows! {
    BoxDecorationBreak => "slice", BOX_DECORATION_BREAK;
    ObjectFit => "fill", OBJECT_FIT;
    ObjectPosition => "50% 50%", OBJECT_POSITION;
};

#[cfg(test)]
mod tests {
    use super::ROWS;
    use crate::properties::ext::{check_id_cases, render_text};
    use crate::properties::PropertyId;

    #[test]
    fn initial_values_write_their_text() {
        for row in ROWS {
            assert_eq!(
                render_text(row, row.initial).as_deref(),
                Some(row.initial),
                "initial for {:?}",
                row.id
            );
        }
    }

    #[test]
    fn computed_text_matches_stylo() {
        // Expected texts come from Stylo's ToCss and the WPT files named below.
        let cases: &[(PropertyId, &str, Option<&str>)] = &[
            // css-break/parsing/box-decoration-break-computed.html
            (PropertyId::BoxDecorationBreak, "clone", Some("clone")),
            (PropertyId::BoxDecorationBreak, "slice", Some("slice")),
            (PropertyId::BoxDecorationBreak, "CLONE", Some("clone")),
            (PropertyId::BoxDecorationBreak, "auto", None),
            (PropertyId::BoxDecorationBreak, "slice clone", None),
            // css-images/parsing/object-fit-computed.html
            (PropertyId::ObjectFit, "contain", Some("contain")),
            (PropertyId::ObjectFit, "fill", Some("fill")),
            (
                PropertyId::ObjectFit,
                "cover scale-down",
                Some("cover scale-down"),
            ),
            (
                PropertyId::ObjectFit,
                "contain scale-down",
                Some("scale-down"),
            ),
            (PropertyId::ObjectFit, "auto", None),
            (PropertyId::ObjectFit, "fill scale-down", None),
            (PropertyId::ObjectFit, "contain cover", None),
            // css-images/parsing/object-position-computed.html
            (PropertyId::ObjectPosition, "top", Some("50% 0%")),
            (PropertyId::ObjectPosition, "10% center", Some("10% 50%")),
            (PropertyId::ObjectPosition, "center left", Some("0% 50%")),
            (
                PropertyId::ObjectPosition,
                "center bottom",
                Some("50% 100%"),
            ),
            (
                PropertyId::ObjectPosition,
                "right 30% top 60px",
                Some("70% 60px"),
            ),
            (PropertyId::ObjectPosition, "auto", None),
            (PropertyId::ObjectPosition, "1px 2px 3px", None),
            (PropertyId::ObjectPosition, "left 4px top", None),
            (PropertyId::ObjectPosition, "right 10px", Some("100% 10px")),
            (PropertyId::ObjectPosition, "left 10px", Some("0% 10px")),
            (PropertyId::ObjectPosition, "top 10px left", None),
            (PropertyId::ObjectPosition, "bottom 10px left", None),
            (PropertyId::ObjectPosition, "bottom 10px", None),
            (PropertyId::ObjectPosition, "left right", None),
        ];
        check_id_cases(ROWS, cases);
    }
}
