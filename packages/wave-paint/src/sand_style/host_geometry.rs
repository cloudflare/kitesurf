// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Display, containment, placement and paint-reach reads from a Sand computed style.

use sand::computed::bg_filters::FilterOp;
use sand::computed::{BorderCollapse, DisplayMode, PositionKind, StyleId, StylePool, Visibility};
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use wave_layout::style_extract::{
    DisplayMode as WaveDisplayMode, FontFamilies, PositionKind as WavePositionKind,
};
use crate::sand_style::backgrounds::background_attachment_fixed;
use crate::sand_style::{borders::computed_border_widths, masks::border_image_outset_reach};

/// Stylo's `DisplayOutside` as a plain type: which side of the line the box sits on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DisplayOutside {
    None,
    Block,
    Inline,
    TableCaption,
    InternalTable,
    InternalRuby,
}

const SHADOW_BLUR_REACH: f64 = 2.5;
const BLUR_DEVIATIONS: f32 = 3.0;

/// `will-change` names that make a containing block for fixed boxes.
const WILL_CHANGE_CB: [&str; 11] = [
    "contain",
    "perspective",
    "transform",
    "transform-style",
    "translate",
    "rotate",
    "scale",
    "offset",
    "offset-path",
    "filter",
    "backdrop-filter",
];

/// The Wave display mode of `style`, as layout reads it.
pub(crate) fn display(pool: &StylePool, style: StyleId) -> WaveDisplayMode {
    use DisplayMode as S;
    use WaveDisplayMode as W;
    match pool.get(style).display {
        S::None => W::None,
        S::Contents => W::Contents,
        S::Block => W::Block,
        S::Inline => W::Inline,
        S::InlineBlock => W::InlineBlock,
        S::Flex => W::Flex,
        S::InlineFlex => W::InlineFlex,
        S::Grid => W::Grid,
        S::InlineGrid => W::InlineGrid,
        S::Table => W::Table,
        S::InlineTable => W::InlineTable,
        S::TableRowGroup => W::TableRowGroup,
        S::TableHeaderGroup => W::TableHeaderGroup,
        S::TableFooterGroup => W::TableFooterGroup,
        S::TableRow => W::TableRow,
        S::TableCell => W::TableCell,
        S::TableColumn => W::TableColumn,
        S::TableColumnGroup => W::TableColumnGroup,
        S::TableCaption => W::TableCaption,
        S::ListItem | S::FlowRootListItem | S::InlineListItem => W::ListItem,
        S::InlineFlowRootListItem => W::InlineBlock,
        S::FlowRoot => W::FlowRoot,
        S::Ruby => W::Ruby,
        S::BlockRuby => W::BlockRuby,
        S::RubyBase | S::RubyBaseContainer | S::RubyTextContainer => W::Inline,
        S::RubyText => W::RubyText,
    }
}

/// Which side of the line `style` puts its box on.
pub(crate) fn display_outside(pool: &StylePool, style: StyleId) -> DisplayOutside {
    use DisplayMode as D;
    match pool.get(style).display {
        D::None | D::Contents => DisplayOutside::None,
        D::TableCaption => DisplayOutside::TableCaption,
        D::Inline
        | D::InlineBlock
        | D::InlineFlex
        | D::InlineGrid
        | D::InlineTable
        | D::InlineListItem
        | D::InlineFlowRootListItem
        | D::Ruby => DisplayOutside::Inline,
        D::RubyBase | D::RubyBaseContainer | D::RubyText | D::RubyTextContainer => {
            DisplayOutside::InternalRuby
        }
        D::TableRowGroup
        | D::TableHeaderGroup
        | D::TableFooterGroup
        | D::TableRow
        | D::TableCell
        | D::TableColumn
        | D::TableColumnGroup => DisplayOutside::InternalTable,
        D::Block
        | D::Flex
        | D::Grid
        | D::Table
        | D::ListItem
        | D::FlowRoot
        | D::FlowRootListItem
        | D::BlockRuby => DisplayOutside::Block,
    }
}

/// The debug name of `style`'s display for the layout dump.
pub(crate) fn node_display(pool: &StylePool, style: StyleId) -> String {
    format!("{:?}", display(pool, style))
}

/// The Wave `position` of `style`.
pub(crate) fn position(pool: &StylePool, style: StyleId) -> WavePositionKind {
    match pool.get(style).position {
        PositionKind::Static => WavePositionKind::Static,
        PositionKind::Relative => WavePositionKind::Relative,
        PositionKind::Absolute => WavePositionKind::Absolute,
        PositionKind::Fixed => WavePositionKind::Fixed,
        PositionKind::Sticky => WavePositionKind::Sticky,
    }
}

/// Whether `style` makes its box visible to the paint walk.
pub(crate) fn visibility_is_visible(pool: &StylePool, style: StyleId) -> bool {
    let paint = pool.paint(pool.get(style).paint);
    paint.visibility == Visibility::Visible
}

fn ext_is_none(value: Option<&ExtValue>) -> bool {
    matches!(value, None | Some(ExtValue::Keyword("none")))
}

fn contains_layout_or_paint(value: Option<&ExtValue>) -> bool {
    match value {
        Some(ExtValue::Keyword("strict" | "content" | "layout" | "paint")) => true,
        Some(ExtValue::List { items, .. }) => items
            .iter()
            .any(|item| matches!(item, ExtValue::Keyword("layout" | "paint"))),
        _ => false,
    }
}

fn will_change_fixed_cb(value: Option<&ExtValue>) -> bool {
    let is_listed = |item: &ExtValue| {
        let name: &str = match item {
            ExtValue::Ident(name) => name,
            ExtValue::Keyword(name) => name,
            _ => return false,
        };
        let name = name.strip_prefix("-webkit-").unwrap_or(name);
        WILL_CHANGE_CB
            .iter()
            .any(|listed| name.eq_ignore_ascii_case(listed))
    };
    match value {
        Some(ExtValue::List { items, .. }) => items.iter().any(is_listed),
        Some(item) => is_listed(item),
        None => false,
    }
}

/// Whether `style` makes its element the containing block of `position: fixed` descendants.
pub fn establishes_fixed_containing_block(pool: &StylePool, style: StyleId) -> bool {
    let box_ = pool.get(style);
    let paint = pool.paint(box_.paint);
    let effects = pool.effects(paint.effects);
    let ext = box_.ext;
    let transformed = !effects.transforms.is_empty()
        || !ext_is_none(pool.ext_value(ext, PropertyId::Translate))
        || !ext_is_none(pool.ext_value(ext, PropertyId::Rotate))
        || !ext_is_none(pool.ext_value(ext, PropertyId::Scale))
        || !ext_is_none(pool.ext_value(ext, PropertyId::Perspective));
    let will_change = will_change_fixed_cb(pool.ext_value(ext, PropertyId::WillChange));
    let contained = contains_layout_or_paint(pool.ext_value(ext, PropertyId::Contain))
        || matches!(
            pool.ext_value(ext, PropertyId::ContentVisibility),
            Some(ExtValue::Keyword("auto"))
        );
    transformed
        || will_change
        || contained
        || !effects.filters.is_empty()
        || !ext_is_none(pool.ext_value(ext, PropertyId::BackdropFilter))
}

/// Whether a box with these styles has all placed boxes in it inside, even fixed ones.
pub fn holds_placed_boxes(pool: &StylePool, style: StyleId) -> bool {
    display_outside(pool, style) == DisplayOutside::Block
        && establishes_fixed_containing_block(pool, style)
}

/// How far a list of Sand filters carries a change around its box.
pub(crate) fn spread(filters: &[FilterOp]) -> f64 {
    let reach = |filter: &FilterOp| match filter {
        FilterOp::Blur(deviation) => f64::from(deviation * BLUR_DEVIATIONS),
        FilterOp::DropShadow {
            offset_x,
            offset_y,
            blur,
            ..
        } => f64::from(offset_x.hypot(*offset_y) + blur * BLUR_DEVIATIONS),
        FilterOp::Url(_) => f64::INFINITY,
        _ => 0.0,
    };
    filters.iter().map(reach).sum()
}

fn backdrop_item_reach(item: &ExtValue) -> f64 {
    match item {
        ExtValue::Url(_) => f64::INFINITY,
        ExtValue::Func { name: "blur", args } => match args.as_ref() {
            ExtValue::Px(px) => f64::from(px * BLUR_DEVIATIONS),
            _ => 0.0,
        },
        ExtValue::Func {
            name: "drop-shadow",
            args,
        } => {
            let ExtValue::List { items, .. } = args.as_ref() else {
                return 0.0;
            };
            let [ExtValue::Color(_), ExtValue::Px(dx), ExtValue::Px(dy), ExtValue::Px(blur)] =
                items.as_ref()
            else {
                return 0.0;
            };
            f64::from(dx.hypot(*dy) + blur * BLUR_DEVIATIONS)
        }
        _ => 0.0,
    }
}

fn backdrop_filter_reach(value: Option<&ExtValue>) -> f64 {
    match value {
        Some(ExtValue::List { items, .. }) => items.iter().map(backdrop_item_reach).sum(),
        Some(item) => backdrop_item_reach(item),
        None => 0.0,
    }
}

/// How far the filters and backdrop filters of `style` carry a change around its box.
pub(crate) fn filter_reach(pool: &StylePool, style: StyleId) -> f64 {
    let box_ = pool.get(style);
    let effects = pool.effects(pool.paint(box_.paint).effects);
    spread(&effects.filters)
        + backdrop_filter_reach(pool.ext_value(box_.ext, PropertyId::BackdropFilter))
}

/// How far from its box or text an element draws, or `None` if a filter carries that further.
pub(crate) fn outset_reach(pool: &StylePool, style: StyleId) -> Option<f64> {
    let box_ = pool.get(style);
    let paint = pool.paint(box_.paint);
    let effects = pool.effects(paint.effects);
    if spread(&effects.filters) > 0.0 {
        return None;
    }
    let shadow = |dx: f32, dy: f32, blur: f32, spread: f32| {
        (dx.hypot(dy) + spread.max(0.0)) as f64 + SHADOW_BLUR_REACH * blur as f64
    };
    let mut own: f64 = 0.0;
    for s in effects.box_shadows.iter().filter(|s| !s.inset) {
        own = own.max(shadow(s.offset_x, s.offset_y, s.blur, s.spread));
    }
    for s in effects.text_shadows.iter() {
        own = own.max(shadow(s.offset_x, s.offset_y, s.blur, 0.0));
    }
    own = own.max(f64::from(border_image_outset_reach(pool, style)));
    if !paint.outline_style.is_none_or_hidden() {
        let width = f64::from(paint.outline_width);
        let offset = if paint.outline_offset.is_finite() {
            f64::from(paint.outline_offset)
        } else {
            0.0
        };
        own = own.max(width + offset);
    }
    let rare_layout = pool.rare_layout(box_.rare_layout);
    if rare_layout.border_collapse == BorderCollapse::Collapse {
        // Collapsed borders lie half in the cells beside them.
        // The side that wins is as wide as it was declared.
        let border = computed_border_widths(pool, style);
        let sides = [border.top, border.right, border.bottom, border.left];
        own = own.max(sides.into_iter().fold(0.0, f32::max).into());
    }
    Some(own)
}

/// The font family list of `style`, for text shaping and synthetic oblique lookup.
pub(crate) fn font_families(pool: &StylePool, style: StyleId) -> FontFamilies {
    wave_layout::sand_style::box_style(pool, style).font_families
}

/// Whether any background layer of `style` uses fixed attachment.
pub(crate) fn has_fixed_background(pool: &StylePool, style: StyleId) -> bool {
    let box_ = pool.get(style);
    let effects = pool.effects(pool.paint(box_.paint).effects);
    let layers = effects.background_images.len().max(1);
    (0..layers).any(|index| background_attachment_fixed(pool, style, index))
}

#[cfg(test)]
mod tests;
