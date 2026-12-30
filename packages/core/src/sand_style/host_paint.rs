// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Paint reach reads from a Sand style, with old styles of a restyled element.

use sand::computed::{LengthPct, StyleId, StylePool};
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;

/// The thickness share `reach_into_content` adds for wavy lines.
const WAVY: f64 = 1.5;

/// How far an element makes the ink of all in it reach, or `None` when uncertain.
pub(crate) fn reach_into_content(
    pool: &StylePool,
    primary: Option<StyleId>,
    has_first_line: bool,
) -> Option<f64> {
    if has_first_line {
        return None;
    }
    let Some(primary) = primary else {
        return Some(0.0);
    };
    let box_ = pool.get(primary);
    let paint = pool.paint(box_.paint);
    let spread = wave_paint::sand_style::host_geometry::spread;
    if spread(&pool.effects(paint.effects).filters) > 0.0 {
        return None;
    }
    if paint.text_decoration_line == 0 {
        return Some(0.0);
    }
    let thickness = pool.ext_value(box_.ext, PropertyId::TextDecorationThickness);
    let Some(ExtValue::LengthPct(value)) = thickness else {
        return Some(0.0);
    };
    let px = match *value {
        LengthPct::Px(px) => Some(px),
        LengthPct::Calc { px, pct: 0.0 } => Some(px),
        _ => None,
    };
    Some(f64::from(px?) * WAVY)
}
