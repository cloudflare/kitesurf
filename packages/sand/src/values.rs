// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Values 4: colors, lengths, calc() math, and var() substitution.

pub mod attr;
pub mod calc;
pub mod color;
mod named_colors;
pub mod var;

pub use calc::{eval_calc, parse_length_or_pct, EvalContext, LengthUnit, ResolvedLengthPct};
pub use color::{parse_color, ColorValue};
pub use var::{substitute_vars, VarError};
