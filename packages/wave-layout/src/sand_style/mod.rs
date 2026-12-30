// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Builds the box style that layout reads from a style that Sand computed.

mod box_core;
pub mod box_inputs;
pub mod computed;
pub mod counter_styles;
pub mod declaring_tree;
mod effects_anchor;
pub mod flags;
mod flex_align;
pub mod font_demand;
pub mod font_metrics;
mod grid;
mod lengths;
pub mod markers;
mod position_area;
pub mod print;
pub mod restyle;
mod text_font;
pub mod urls;

pub use box_core::{map_display, will_change_any};
pub use effects_anchor::{is_none, sand_transform_op};
pub use lengths::contains_anchor;
pub use restyle::paints_own_box;
pub use text_font::text_white_space;

use sand::{StyleId, StylePool};
use wave_text::fonts::FontRegistry;

use crate::style_extract::{BoxStyle, RareBoxStyle};

/// The box style of one Sand style. Equal ids of one pool give equal box styles.
pub fn box_style(pool: &StylePool, style: StyleId, fonts: Option<&FontRegistry>) -> BoxStyle {
    let mut out = BoxStyle::default();
    let mut rare = RareBoxStyle::default();
    let mut flags = out.flags;
    box_core::fill(pool, style, &mut out, &mut rare, &mut flags);
    flex_align::fill(pool, style, &mut out, &mut rare, &mut flags);
    grid::fill(pool, style, &mut out, &mut rare, &mut flags);
    text_font::fill(pool, style, &mut out, &mut rare, &mut flags, fonts);
    effects_anchor::fill(pool, style, &mut out, &mut rare, &mut flags);
    out.flags = flags;
    rare.normalize_cold();
    out.rare = rare.into_shared();
    out
}
