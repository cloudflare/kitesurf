// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Builds the box style that layout reads from a style that Sand computed.

mod box_core;
mod effects_anchor;
mod flex_align;
mod grid;
mod lengths;
mod position_area;
mod text_font;

use sand::{StyleId, StylePool};

use crate::style_extract::{BoxStyle, RareBoxStyle};

/// The box style of one Sand style. Equal ids of one pool give equal box styles.
pub fn box_style(pool: &StylePool, style: StyleId) -> BoxStyle {
    let mut out = BoxStyle::default();
    let mut rare = RareBoxStyle::default();
    let mut flags = out.flags;
    box_core::fill(pool, style, &mut out, &mut rare, &mut flags);
    flex_align::fill(pool, style, &mut out, &mut rare, &mut flags);
    grid::fill(pool, style, &mut out, &mut rare, &mut flags);
    text_font::fill(pool, style, &mut out, &mut rare, &mut flags);
    effects_anchor::fill(pool, style, &mut out, &mut rare, &mut flags);
    out.flags = flags;
    rare.normalize_cold();
    out.rare = rare.into_shared();
    out
}
