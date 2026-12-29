// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Text family: text decoration, emphasis, box edge, ruby and bidi longhands.

use super::syntax::{rows, Syntax};
use super::{ExtRow, LENGTH_PCT};

static OVERSCROLL_BEHAVIOR: Syntax = Syntax::Keywords(&["auto", "contain", "none"]);

/// `baseline-shift` keywords, which `vertical-align` also accepts.
pub(crate) const BASELINE_SHIFTS: &[&str] = &["sub", "super", "top", "center", "bottom"];

pub static ROWS: &[ExtRow] = rows! {
    BaselineShift => "0px", Syntax::OneOf(&[
        Syntax::Keywords(BASELINE_SHIFTS),
        LENGTH_PCT,
    ]);
    ContentVisibility => "visible", Syntax::Keywords(&["visible", "auto", "hidden"]);
    OverscrollBehaviorBlock => "auto", OVERSCROLL_BEHAVIOR;
    OverscrollBehaviorInline => "auto", OVERSCROLL_BEHAVIOR;
    ListStylePosition => "outside", Syntax::Keywords(&["outside", "inside"]);
};
