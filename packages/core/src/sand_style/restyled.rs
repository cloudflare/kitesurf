// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Twins of the restyle readers in `wave_doc.rs` that compare or read styles.

use rustc_hash::FxHashSet;
use sand::cascade::changes::Restyled;
use sand::cascade::DocumentStyles;
use sand::computed::bg_filters::BgImage;
use sand::computed::{ColorRef, Content, ContentItem, DisplayMode, OverflowMode, StyleId, StylePool};
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use sand::selectors::PseudoElement;
use wave_dom::sand_change::{classify_style_change, compare_styles, StyleChange};
use wave_dom::{Document, NodeId, NodeKind};
use wave_layout::restyle::RestyleEffect;
use wave_layout::sand_style::restyle::between;
use wave_paint::sand_style::host_paint::filter_reach;

const BOX_PSEUDOS: [PseudoElement; 3] = [
    PseudoElement::Before,
    PseudoElement::After,
    PseudoElement::FirstLetter,
];

fn is_list_item(display: DisplayMode) -> bool {
    matches!(
        display,
        DisplayMode::ListItem
            | DisplayMode::FlowRootListItem
            | DisplayMode::InlineListItem
            | DisplayMode::InlineFlowRootListItem
    )
}
/// The `url()` images of `content`.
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
/// The `list-style-image` URL of a list item.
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

/// Whether two styles of one pool name the same images.
fn same_images(pool: &StylePool, old: StyleId, new: StyleId) -> bool {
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
        && !is_list_item(new_box.display)
}

/// Twin of `WaveDoc::discover_css_images` style reading: fills the URLs that the restyled
/// elements and their pseudo-elements name, and remembers marker image URLs.
pub(crate) fn discover_css_images(
    dom: &Document,
    styles: &DocumentStyles,
    restyled: &[Restyled],
    all_new: bool,
    marker_image_urls: &mut FxHashSet<String>,
    urls: &mut Vec<String>,
    content_urls: &mut Vec<String>,
) {
    let pool = &styles.pool;
    let mut bare: FxHashSet<StyleId> = FxHashSet::default();
    let mut look = |style: StyleId, marker: bool| {
        if bare.contains(&style) {
            return;
        }
        let before = urls.len() + content_urls.len();
        collect_background_urls(pool, style, urls);
        collect_content_urls(pool, style, content_urls);
        if marker {
            push_marker_image_url(pool, style, urls, marker_image_urls);
        }
        if urls.len() + content_urls.len() == before {
            bare.insert(style);
        }
    };
    if all_new {
        for (id, links) in dom.iter_nodes() {
            if links.kind != NodeKind::Element {
                continue;
            }
            let index = id.index() as usize;
            look(styles.style_for(index), true);
            for pseudo in BOX_PSEUDOS {
                if let Some(style) = styles.pseudo_style_for(index, pseudo) {
                    look(style, false);
                }
            }
        }
        return;
    }
    for restyle in restyled {
        if restyle.pseudo.is_none() {
            if !same_images(pool, restyle.old, restyle.new) {
                look(restyle.new, true);
            }
        } else {
            look(restyle.new, false);
        }
    }
}

/// The images that the styles of an element and its pseudo-elements name.
pub(crate) fn collect_css_image_urls(styles: &DocumentStyles, id: NodeId, urls: &mut Vec<String>) {
    let pool = &styles.pool;
    let index = id.index() as usize;
    let primary = styles.style_for(index);
    collect_background_urls(pool, primary, urls);
    if let Some(url) = marker_image_url(pool, primary) {
        urls.push(url.to_string());
    }
    for pseudo in BOX_PSEUDOS {
        if let Some(style) = styles.pseudo_style_for(index, pseudo) {
            collect_background_urls(pool, style, urls);
        }
    }
    collect_element_content_urls(styles, id, urls);
}

/// The `content: url()` images of an element and its pseudo-elements.
pub(crate) fn collect_element_content_urls(
    styles: &DocumentStyles,
    id: NodeId,
    urls: &mut Vec<String>,
) {
    let pool = &styles.pool;
    let index = id.index() as usize;
    collect_content_urls(pool, styles.style_for(index), urls);
    for pseudo in BOX_PSEUDOS {
        if let Some(style) = styles.pseudo_style_for(index, pseudo) {
            collect_content_urls(pool, style, urls);
        }
    }
}

/// The filter reach of styles, skipping the check for the many styles that carry no filter.
pub(crate) fn styles_filter_reach(styles: &DocumentStyles, id: NodeId) -> f64 {
    let pool = &styles.pool;
    let index = id.index() as usize;
    let box_ = pool.get(styles.style_for(index));
    let effects = pool.effects(pool.paint(box_.paint).effects);
    let plain_backdrop = matches!(
        pool.ext_value(box_.ext, PropertyId::BackdropFilter),
        None | Some(ExtValue::Keyword("none"))
    );
    let no_pseudos = BOX_PSEUDOS
        .iter()
        .all(|&pseudo| styles.pseudo_style_for(index, pseudo).is_none());
    if effects.filters.is_empty() && plain_backdrop && no_pseudos {
        return 0.0;
    }
    filter_reach(styles, id)
}

/// Whether nothing that a replaced element draws can be outside of its box.
pub(crate) fn clips_to_box(styles: &DocumentStyles, id: NodeId) -> bool {
    let box_ = styles.pool.get(styles.style_for(id.index() as usize));
    box_.overflow_x != OverflowMode::Visible && box_.overflow_y != OverflowMode::Visible
}

/// Whether `::selection` rules give an element other colours than before.
pub(crate) fn highlight_changed(
    pool: &StylePool,
    old: Option<StyleId>,
    new: Option<StyleId>,
) -> bool {
    let colors = |style: Option<StyleId>| {
        let style = style?;
        let paint = pool.paint(pool.get(style).paint);
        let background = if paint.background_color == ColorRef::CURRENT {
            paint.color
        } else {
            paint.background_color
        };
        Some((pool.color_rgba8(background), pool.color_rgba8(paint.color)))
    };
    colors(old) != colors(new)
}

/// Whether an element of an inline SVG goes into its source the same way with either style.
pub(crate) fn draws_alike(pool: &StylePool, old: Option<StyleId>, new: Option<StyleId>) -> bool {
    let (Some(old), Some(new)) = (old, new) else {
        return false;
    };
    classify_style_change(pool, old, new) == StyleChange::None
        && pool.get(old).custom_props == pool.get(new).custom_props
}

/// How a restyle shows, and what it changes in boxes and fragments.
pub(crate) struct RestyledLook {
    pub(crate) change: StyleChange,
    pub(crate) effect: RestyleEffect,
    pub(crate) changes_effects: bool,
}

/// Twin of `wave_doc::style_change`; equal interned ids mean equal values.
pub(crate) fn style_change(pool: &StylePool, old: StyleId, new: StyleId) -> RestyledLook {
    let (change, structs) = compare_styles(pool, old, new);
    let is_repaint = matches!(change, StyleChange::Paint | StyleChange::Ink);
    let changes_effects = is_repaint && structs.effects;
    if !is_repaint || !structs.box_values {
        return RestyledLook {
            change,
            effect: RestyleEffect::None,
            changes_effects,
        };
    }
    let effect = between(pool, old, new);
    RestyledLook {
        change,
        effect,
        changes_effects,
    }
}

#[cfg(test)]
mod tests;
