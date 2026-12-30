// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Interaction, text and debug reads from a Sand computed style.

use sand::computed::bg_filters::BgImage;
use sand::computed::shapes::ClipPathSpec;
use sand::computed::{
    BorderStyle, ColorRef, Direction, DisplayMode, OverflowMode, StyleId, StylePool, TextAlign,
    WhiteSpaceCollapse, FLAG_WEBKIT_BOX,
};
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use wave_layout::style_extract::DisplayMode as WaveDisplayMode;
use crate::Rgba8;

use super::host_geometry::{display, visibility_is_visible};

/// Stylo's `DisplayInside` as a plain type: the inside display type of a box.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DisplayInside {
    None,
    Contents,
    Flow,
    FlowRoot,
    Flex,
    Grid,
    Table,
    TableRowGroup,
    TableColumn,
    TableColumnGroup,
    TableHeaderGroup,
    TableFooterGroup,
    TableRow,
    TableCell,
    Ruby,
    RubyBase,
    RubyBaseContainer,
    RubyText,
    RubyTextContainer,
    WebkitBox,
}

/// The inside display type of `style`.
pub(crate) fn display_inside(pool: &StylePool, style: StyleId) -> DisplayInside {
    use DisplayInside as I;
    use DisplayMode as D;
    let box_ = pool.get(style);
    match box_.display {
        D::None => I::None,
        D::Contents => I::Contents,
        D::Block | D::Inline | D::ListItem | D::InlineListItem | D::TableCaption => I::Flow,
        D::InlineBlock
        | D::FlowRoot
        | D::FlowRootListItem
        | D::InlineFlowRootListItem
        | D::Math
        | D::BlockMath => I::FlowRoot,
        D::Flex | D::InlineFlex if box_.flags & FLAG_WEBKIT_BOX != 0 => I::WebkitBox,
        D::Flex | D::InlineFlex => I::Flex,
        D::Grid | D::InlineGrid => I::Grid,
        D::Table | D::InlineTable => I::Table,
        D::TableRowGroup => I::TableRowGroup,
        D::TableColumn => I::TableColumn,
        D::TableColumnGroup => I::TableColumnGroup,
        D::TableHeaderGroup => I::TableHeaderGroup,
        D::TableFooterGroup => I::TableFooterGroup,
        D::TableRow => I::TableRow,
        D::TableCell => I::TableCell,
        D::Ruby | D::BlockRuby => I::Ruby,
        D::RubyBase => I::RubyBase,
        D::RubyBaseContainer => I::RubyBaseContainer,
        D::RubyText => I::RubyText,
        D::RubyTextContainer => I::RubyTextContainer,
    }
}

/// Whether `style` generates no box.
pub(crate) fn display_is_none(pool: &StylePool, style: StyleId) -> bool {
    display(pool, style) == WaveDisplayMode::None
}

/// Whether `style` is `display: contents`.
pub(crate) fn is_display_contents(pool: &StylePool, style: StyleId) -> bool {
    display(pool, style) == WaveDisplayMode::Contents
}

/// Whether a hit test passes through `style`.
pub(crate) fn is_hit_test_transparent(pool: &StylePool, style: StyleId) -> bool {
    let pointer_events = pool.ext_value(pool.get(style).ext, PropertyId::PointerEvents);
    !visibility_is_visible(pool, style) || matches!(pointer_events, Some(ExtValue::Keyword("none")))
}

/// The `clip-path` of `style`, or `None` when it clips nothing.
pub(crate) fn clip_path(pool: &StylePool, style: StyleId) -> Option<&ClipPathSpec> {
    let effects = pool.effects(pool.paint(pool.get(style).paint).effects);
    match effects.clip_path.as_ref()? {
        ClipPathSpec::None => None,
        spec => Some(spec),
    }
}

/// The `overflow-x` of `style`.
pub(crate) fn overflow_x(pool: &StylePool, style: StyleId) -> OverflowMode {
    pool.get(style).overflow_x
}

/// The `overflow-y` of `style`.
pub(crate) fn overflow_y(pool: &StylePool, style: StyleId) -> OverflowMode {
    pool.get(style).overflow_y
}

/// Stylo's `OverscrollBehavior` as a plain type.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OverscrollBehavior {
    Auto,
    Contain,
    Chain,
    None,
}

fn overscroll_behavior(pool: &StylePool, style: StyleId, prop: PropertyId) -> OverscrollBehavior {
    match pool.ext_value(pool.get(style).ext, prop) {
        Some(ExtValue::Keyword("contain")) => OverscrollBehavior::Contain,
        Some(ExtValue::Keyword("chain")) => OverscrollBehavior::Chain,
        Some(ExtValue::Keyword("none")) => OverscrollBehavior::None,
        _ => OverscrollBehavior::Auto,
    }
}

/// The `overscroll-behavior-x` of `style`.
pub(crate) fn overscroll_behavior_x(pool: &StylePool, style: StyleId) -> OverscrollBehavior {
    overscroll_behavior(pool, style, PropertyId::OverscrollBehaviorX)
}

/// The `overscroll-behavior-y` of `style`.
pub(crate) fn overscroll_behavior_y(pool: &StylePool, style: StyleId) -> OverscrollBehavior {
    overscroll_behavior(pool, style, PropertyId::OverscrollBehaviorY)
}

/// Whether `style` is right-to-left.
pub(crate) fn direction_is_rtl(pool: &StylePool, style: StyleId) -> bool {
    pool.get(style).direction == Direction::Rtl
}

/// Whether `style` has a `transform` list.
pub(crate) fn has_transform(pool: &StylePool, style: StyleId) -> bool {
    let effects = pool.effects(pool.paint(pool.get(style).paint).effects);
    !effects.transforms.is_empty()
}

/// The `text-align` of `style`.
pub(crate) fn text_align(pool: &StylePool, style: StyleId) -> TextAlign {
    pool.get(style).text_align
}

/// The `white-space-collapse` of `style`.
pub(crate) fn white_space_collapse(pool: &StylePool, style: StyleId) -> WhiteSpaceCollapse {
    WhiteSpaceCollapse::from_flags(pool.get(style).flags)
}

/// Stylo's `TextTransform` bits: case, math-auto, full-width and full-size-kana.
pub(crate) const TEXT_TRANSFORM_UPPERCASE: u8 = 1;
pub(crate) const TEXT_TRANSFORM_LOWERCASE: u8 = 2;
pub(crate) const TEXT_TRANSFORM_CAPITALIZE: u8 = 4;
pub(crate) const TEXT_TRANSFORM_MATH_AUTO: u8 = 8;
pub(crate) const TEXT_TRANSFORM_FULL_WIDTH: u8 = 16;
pub(crate) const TEXT_TRANSFORM_FULL_SIZE_KANA: u8 = 32;

/// Map one `text-transform` keyword to its Stylo bit.
fn text_transform_bit(word: &str) -> u8 {
    match word {
        "uppercase" => TEXT_TRANSFORM_UPPERCASE,
        "lowercase" => TEXT_TRANSFORM_LOWERCASE,
        "capitalize" => TEXT_TRANSFORM_CAPITALIZE,
        "math-auto" => TEXT_TRANSFORM_MATH_AUTO,
        "full-width" => TEXT_TRANSFORM_FULL_WIDTH,
        "full-size-kana" => TEXT_TRANSFORM_FULL_SIZE_KANA,
        _ => 0,
    }
}

/// The `text-transform` bits of `style`.
pub(crate) fn text_transform(pool: &StylePool, style: StyleId) -> u8 {
    let value = pool.ext_value(pool.get(style).ext, PropertyId::TextTransform);
    let bit = |item: &ExtValue| match item {
        ExtValue::Keyword(word) => text_transform_bit(word),
        _ => 0,
    };
    match value {
        Some(ExtValue::List { items, .. }) => items.iter().fold(0, |bits, item| bits | bit(item)),
        Some(item) => bit(item),
        None => 0,
    }
}

/// Whether `style` skips its own contents with `content-visibility: hidden`.
pub(crate) fn skips_own_contents(pool: &StylePool, style: StyleId) -> bool {
    matches!(
        pool.ext_value(pool.get(style).ext, PropertyId::ContentVisibility),
        Some(ExtValue::Keyword("hidden"))
    )
}

/// Resolve `color` against the `color` of `style` for `currentcolor`.
fn resolve_color(pool: &StylePool, style: StyleId, color: ColorRef) -> Rgba8 {
    let color = if color == ColorRef::CURRENT {
        pool.paint(pool.get(style).paint).color
    } else {
        color
    };
    Rgba8(pool.color_rgba8(color).0)
}

/// The resolved top, right, bottom and left border colors of `style`.
pub(crate) fn border_colors(pool: &StylePool, style: StyleId) -> [Rgba8; 4] {
    let colors = pool.paint(pool.get(style).paint).border_color;
    colors.map(|color| resolve_color(pool, style, color))
}

/// The top, right, bottom and left border styles of `style`.
pub(crate) fn border_styles(pool: &StylePool, style: StyleId) -> [BorderStyle; 4] {
    pool.paint(pool.get(style).paint).border_style
}

/// The `background-image` URLs of `style` in layer order.
pub(crate) fn background_image_urls(pool: &StylePool, style: StyleId) -> Vec<String> {
    let effects = pool.effects(pool.paint(pool.get(style).paint).effects);
    effects
        .background_images
        .iter()
        .filter_map(|image| match image {
            BgImage::Url(url) => Some(url.clone()),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests;
