// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Basic family: easy keyword and color longhands.

use super::syntax::rows;
use super::{ExtRow, Syntax, AUTO, IMAGE, LENGTH_NON_NEGATIVE, NONE, NONE_ALL};

pub static ROWS: &[ExtRow] = rows! {
    BackfaceVisibility => "visible", Syntax::Keywords(&["visible", "hidden"]);
    TransformBox => "view-box", Syntax::Keywords(&[
        "content-box",
        "border-box",
        "fill-box",
        "stroke-box",
        "view-box",
    ]);
    ColumnFill => "balance", Syntax::Keywords(&["balance", "auto", "balance-all"]);
    ColumnHeight => "auto", Syntax::OneOf(&[AUTO, LENGTH_NON_NEGATIVE]);
    ColumnWrap => "auto", Syntax::Keywords(&["auto", "nowrap", "wrap"]);
    ListStyleImage => "none", Syntax::OneOf(&[NONE, IMAGE]);
    ColumnSpan => "none", NONE_ALL;
    EmptyCells => "show", Syntax::Keywords(&["show", "hide"]);
    Hyphens => "manual", Syntax::Keywords(&["manual", "none", "auto"]);
    ImageRendering => "auto", Syntax::Keywords(&[
        "auto",
        "smooth",
        "high-quality",
        "crisp-edges",
        "pixelated",
        "-webkit-optimize-contrast",
    ]);
    Isolation => "auto", Syntax::Keywords(&["auto", "isolate"]);
    Resize => "none", Syntax::OneOf(&[
        Syntax::Alias(&[("auto", "both")]),
        Syntax::Keywords(&["none", "both", "horizontal", "vertical", "block", "inline"]),
    ]);
    ScrollBehavior => "auto", Syntax::Keywords(&["auto", "smooth"]);
    TextAlignLast => "auto", Syntax::Keywords(&[
        "auto", "start", "end", "left", "right", "center", "justify",
    ]);
    TransformStyle => "flat", Syntax::Keywords(&["flat", "preserve-3d"]);
    UserSelect => "auto", Syntax::Keywords(&["auto", "text", "none", "contain", "all"]);
};

#[cfg(test)]
mod tests;
