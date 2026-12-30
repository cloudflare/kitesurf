// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Twins of the restyle checks that read a Sand style: `RestyleEffect::between` and
//! `LayoutEngine::is_resized_by_paint`.

use sand::computed::bg_filters::BgImage;
use sand::computed::{
    ComputedBox, CustomPropsId, ExtId, PaintStyle, PaintStyleId, RareLayoutId, StyleId, StylePool,
};
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use wave_dom::NodeId;

use crate::restyle::RestyleEffect;
use crate::sand_style::box_style;
use crate::LayoutEngine;

/// The restyle effect of changing `old` into `new`, both from `pool`. Mirrors
/// `RestyleEffect::between`; equal interned ids of one pool mean equal values.
pub fn between(pool: &StylePool, old: StyleId, new: StyleId) -> RestyleEffect {
    if same_box_style(pool, old, new) {
        return RestyleEffect::None;
    }
    let (old_box, new_box) = (pool.get(old), pool.get(new));
    let appearance_changed = old_box.ext != new_box.ext
        && appearance(pool.ext_value(old_box.ext, PropertyId::Appearance))
            != appearance(pool.ext_value(new_box.ext, PropertyId::Appearance));
    let visibility_changed = old_box.paint != new_box.paint
        && pool.paint(old_box.paint).visibility != pool.paint(new_box.paint).visibility;
    if appearance_changed || visibility_changed {
        return RestyleEffect::Layout;
    }
    let (old_style, new_style) = (box_style(pool, old, None), box_style(pool, new, None));
    if crate::restyle::is_same_style(&old_style, &new_style) {
        return RestyleEffect::None;
    }
    let is_inline = new_style.display.is_inline_element();
    let opacity_only = !is_inline
        && crate::restyle::is_same_style(&old_style.with_opacity_of(&new_style), &new_style);
    if opacity_only {
        RestyleEffect::Opacity
    } else {
        RestyleEffect::Layout
    }
}

/// `appearance` with its initial value `none` folded into `None`.
fn appearance(value: Option<&ExtValue>) -> Option<&ExtValue> {
    match value {
        None | Some(ExtValue::Keyword("none")) => None,
        value => value,
    }
}

/// Whether two styles of one pool extract to equal box styles. Equal interned ids mean equal
/// values, so only the ids box extraction reads and the inline fields need comparing.
fn same_box_style(pool: &StylePool, old: StyleId, new: StyleId) -> bool {
    if old == new {
        return true;
    }
    let (old_box, new_box) = (pool.get(old), pool.get(new));
    old_box.paint == new_box.paint
        && old_box.rare_layout == new_box.rare_layout
        && old_box.ext == new_box.ext
        && old_box.font_family == new_box.font_family
        && inline_fields(old_box) == inline_fields(new_box)
}

/// The computed box without its interned ids, for comparing the inline fields alone.
fn inline_fields(style: &ComputedBox) -> ComputedBox {
    ComputedBox {
        rare_layout: RareLayoutId(0),
        paint: PaintStyleId(0),
        custom_props: CustomPropsId(0),
        ext: ExtId(0),
        ..*style
    }
}

/// Whether `node`'s rects change when its style changes from `old` to `new` because it starts or
/// stops painting a box. Mirrors `LayoutEngine::is_resized_by_paint`, with `engine` for `self`.
pub fn is_resized_by_paint(
    engine: &LayoutEngine,
    node: NodeId,
    pool: &StylePool,
    old: StyleId,
    new: StyleId,
) -> bool {
    if pool.get(old).paint == pool.get(new).paint {
        return false;
    }
    engine.fragments.is_wide_span(node)
        && paints_own_box(pool, old) != paints_own_box(pool, new)
        && box_style(pool, new, None).joins_children()
}

/// Whether `style` paints a box of its own: a background, an outline or a box shadow.
pub fn paints_own_box(pool: &StylePool, style: StyleId) -> bool {
    let paint = pool.paint(pool.get(style).paint);
    if background_alpha(pool, paint) > 0 {
        return true;
    }
    let effects = pool.effects(paint.effects);
    let has_image = effects
        .background_images
        .iter()
        .any(|image| !matches!(image, BgImage::None));
    if has_image {
        return true;
    }
    let has_outline = !paint.outline_style.is_none_or_hidden() && paint.outline_width > 0.0;
    has_outline || !effects.box_shadows.is_empty()
}

/// The alpha byte of the background color, with `currentcolor` taken from `color`.
fn background_alpha(pool: &StylePool, paint: &PaintStyle) -> u8 {
    let color = if paint.background_color.is_current() {
        paint.color
    } else {
        paint.background_color
    };
    pool.color_rgba8(color).0[3]
}

#[cfg(test)]
mod tests;
