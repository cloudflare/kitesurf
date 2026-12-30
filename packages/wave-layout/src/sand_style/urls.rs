// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Image URLs, font-family names, pseudo changes and image equality from a Sand style.

use rustc_hash::FxHashSet;
use sand::cascade::apply::parse;
use sand::cascade::damage::{style_damage, StyleDamage};
use sand::computed::bg_filters::BgImage;
use sand::computed::{ComputedBox, Content, ContentItem, DisplayMode, PositionKind, StyleId, StylePool};
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use super::box_style;

fn is_list_item(display: DisplayMode) -> bool {
    matches!(
        display,
        DisplayMode::ListItem
            | DisplayMode::FlowRootListItem
            | DisplayMode::InlineListItem
            | DisplayMode::InlineFlowRootListItem
    )
}

/// The `url()` images of `content` before the alternative text.
pub(crate) fn collect_content_urls(pool: &StylePool, style: StyleId, urls: &mut Vec<String>) {
    let box_ = pool.get(style);
    let rare = pool.rare_layout(box_.rare_layout);
    let Content::Items { items, .. } = pool.content(rare.content) else {
        return;
    };
    for item in items {
        if let ContentItem::Url(url) = item {
            urls.push(url.clone());
        }
    }
}

fn collect_image_urls(images: &[BgImage], urls: &mut Vec<String>) {
    for image in images {
        if let BgImage::Url(url) = image {
            urls.push(url.clone());
        }
    }
}

fn collect_ext_image_urls(value: Option<&ExtValue>, urls: &mut Vec<String>) {
    match value {
        Some(ExtValue::Image(image)) => {
            collect_image_urls(std::slice::from_ref(image.as_ref()), urls);
        }
        Some(ExtValue::List { items, .. }) => {
            for item in items.iter() {
                if let ExtValue::Image(image) = item {
                    collect_image_urls(std::slice::from_ref(image.as_ref()), urls);
                }
            }
        }
        _ => {}
    }
}

/// The `url()` images of `background-image`, `border-image-source` and `mask-image`.
pub(crate) fn collect_background_urls(pool: &StylePool, style: StyleId, urls: &mut Vec<String>) {
    let box_ = pool.get(style);
    let paint = pool.paint(box_.paint);
    collect_image_urls(&pool.effects(paint.effects).background_images, urls);
    collect_ext_image_urls(
        pool.ext_value(box_.ext, PropertyId::BorderImageSource),
        urls,
    );
    collect_ext_image_urls(pool.ext_value(box_.ext, PropertyId::MaskImage), urls);
}

/// The `list-style-image` URL of a list item. The property inherits, so every descendant has the
/// value too, but only a list item has a marker to draw it in.
pub(crate) fn marker_image_url(pool: &StylePool, style: StyleId) -> Option<&str> {
    let box_ = pool.get(style);
    if !is_list_item(box_.display) {
        return None;
    }
    let ExtValue::Image(image) = pool.ext_value(box_.ext, PropertyId::ListStyleImage)? else {
        return None;
    };
    match image.as_ref() {
        BgImage::Url(url) => Some(url),
        _ => None,
    }
}

/// Adds the style's marker image URL to `urls` and remembers it as a marker image.
pub(crate) fn push_marker_image_url(
    pool: &StylePool,
    style: StyleId,
    urls: &mut Vec<String>,
    marker_image_urls: &mut FxHashSet<String>,
) {
    let Some(url) = marker_image_url(pool, style) else {
        return;
    };
    if !marker_image_urls.contains(url) {
        marker_image_urls.insert(url.to_string());
    }
    urls.push(url.to_string());
}

/// Whether the style names one of `names` as a font family, ignoring generic families.
pub(crate) fn computed_names_family(pool: &StylePool, style: StyleId, names: &[String]) -> bool {
    let box_ = pool.get(style);
    pool.font_families(box_.font_family)
        .iter()
        .filter(|entry| parse::generic_family(entry).is_none())
        .any(|entry| {
            let name = parse::family_name(entry);
            names
                .iter()
                .any(|family| family.eq_ignore_ascii_case(&name))
        })
}

/// Whether two Sand styles name the same images, as the primary style comparison does.
pub(crate) fn same_images(pool: &StylePool, old: StyleId, new: StyleId) -> bool {
    if old == new {
        return true;
    }
    let (old_box, new_box) = (pool.get(old), pool.get(new));
    let same_ext = |prop| pool.ext_value(old_box.ext, prop) == pool.ext_value(new_box.ext, prop);
    let old_effects = pool.effects(pool.paint(old_box.paint).effects);
    let new_effects = pool.effects(pool.paint(new_box.paint).effects);
    let old_content = pool.rare_layout(old_box.rare_layout).content;
    let new_content = pool.rare_layout(new_box.rare_layout).content;
    old_effects.background_images == new_effects.background_images
        && old_content == new_content
        && same_ext(PropertyId::BorderImageSource)
        && same_ext(PropertyId::MaskImage)
        && same_ext(PropertyId::ListStyleImage)
        && same_ext(PropertyId::CounterIncrement)
        && same_ext(PropertyId::CounterReset)
        && same_ext(PropertyId::CounterSet)
        && !is_list_item(new_box.display)
}

/// What a restyled pseudo-element asks for, from least to most. The ink of its element covers a
/// `Near` box, but may not cover a `Far` one, whose containing block can be further out.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum PseudoChange {
    None,
    Near,
    Far,
    Layout,
}

/// Whether the restyle changes what layout reads from the box, besides paint.
fn layout_reads_box(pool: &StylePool, old: StyleId, new: StyleId) -> bool {
    let (old_box, new_box) = (pool.get(old), pool.get(new));
    let appearance = |box_: &ComputedBox| pool.ext_value(box_.ext, PropertyId::Appearance);
    if appearance(old_box) != appearance(new_box) {
        return true;
    }
    box_style(pool, old, None) != box_style(pool, new, None)
}

pub(crate) fn pseudo_change(
    pool: &StylePool,
    origin: StyleId,
    old: Option<StyleId>,
    new: Option<StyleId>,
) -> PseudoChange {
    let (old, new) = match (old, new) {
        (None, None) => return PseudoChange::None,
        (Some(old), Some(new)) => (old, new),
        _ => return PseudoChange::Layout,
    };
    match style_damage(pool, old, new) {
        StyleDamage::None => PseudoChange::None,
        StyleDamage::Repaint if !layout_reads_box(pool, old, new) => {
            if is_near_pseudo(pool, origin, new) {
                PseudoChange::Near
            } else {
                PseudoChange::Far
            }
        }
        _ => PseudoChange::Layout,
    }
}

/// Whether the box of a pseudo-element is in that of its element. One that is placed can be in any
/// box further out.
pub fn is_near_pseudo(pool: &StylePool, origin: StyleId, pseudo: StyleId) -> bool {
    match pool.get(pseudo).position {
        PositionKind::Absolute => pool.get(origin).position != PositionKind::Static,
        PositionKind::Fixed => false,
        _ => pool.get(origin).display != DisplayMode::Contents,
    }
}

#[cfg(test)]
mod tests;
