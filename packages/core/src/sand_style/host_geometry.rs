// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Containment and box geometry reads shared by core's geometry and damage walks.

use sand::computed::{DisplayMode, LengthPct, StyleId, StylePool};
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;

/// Whether `style` generates no box outside its content.
pub(crate) fn display_outside_none(pool: &StylePool, style: StyleId) -> bool {
    matches!(
        pool.get(style).display,
        DisplayMode::None | DisplayMode::Contents
    )
}

/// Whether containment makes `style` a containing block for placed descendants.
pub(crate) fn establishes_containing_block(pool: &StylePool, style: StyleId) -> bool {
    let box_ = pool.get(style);
    wave_paint::sand_style::host_geometry::contains_layout_or_paint(
        pool.ext_value(box_.ext, PropertyId::Contain),
    ) || matches!(
        pool.ext_value(box_.ext, PropertyId::ContentVisibility),
        Some(ExtValue::Keyword("auto"))
    )
}

/// `value` in px, with percentages taken of `basis`.
pub(crate) fn resolve_length(pool: &StylePool, value: LengthPct, basis: f32) -> f32 {
    match value {
        LengthPct::Px(px) => px,
        LengthPct::Pct(pct) => basis * pct / 100.0,
        LengthPct::Calc { px, pct } => px + basis * pct / 100.0,
        LengthPct::Expr(id) => pool.resolve_calc_expr(id, basis),
    }
}
