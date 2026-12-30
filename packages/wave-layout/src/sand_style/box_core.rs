// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Box-model and containment fields of a Wave box style, filled from Sand.

use sand::computed::{self as sc, StylePool, StyleId};
use sand::properties::ext::ExtValue;
use sand::properties::{PropertyId, CONTAINER_TYPE_INLINE_SIZE, CONTAINER_TYPE_SIZE};

use super::effects_anchor::{self, AnchorKind};
use super::lengths;
use crate::style_extract as ws;

macro_rules! map_enum {
    ($f:ident, $from:ty => $to:ty { $($variant:ident),* $(,)? }) => {
        fn $f(value: $from) -> $to { match value { $(<$from>::$variant => <$to>::$variant,)* } }
    };
}

/// The Wave display mode of a Sand one.
pub fn map_display(value: sc::DisplayMode) -> ws::DisplayMode {
    use sc::DisplayMode as S;
    use ws::DisplayMode as W;
    match value {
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
        S::Math => W::InlineBlock,
        S::BlockMath => W::Block,
        S::RubyBase | S::RubyBaseContainer | S::RubyTextContainer => W::Inline,
        S::RubyText => W::RubyText,
    }
}

map_enum!(map_pos, sc::PositionKind => ws::PositionKind {
    Static, Relative, Absolute, Fixed, Sticky
});
map_enum!(map_box_sizing, sc::BoxSizing => ws::BoxSizing { ContentBox, BorderBox });
map_enum!(map_overflow, sc::OverflowMode => ws::OverflowMode {
    Visible, Hidden, Clip, Scroll, Auto
});
map_enum!(map_table, sc::TableLayoutMode => ws::TableLayoutMode { Auto, Fixed });
map_enum!(map_collapse, sc::BorderCollapse => ws::BorderCollapse { Separate, Collapse });
map_enum!(map_caption, sc::CaptionSide => ws::CaptionSide { Top, Bottom });

fn map_float(value: sc::FloatSide, direction: sc::Direction) -> ws::FloatSide {
    match value.resolved(direction) {
        sc::FloatSide::Left => ws::FloatSide::Left,
        sc::FloatSide::Right => ws::FloatSide::Right,
        _ => ws::FloatSide::None,
    }
}

fn map_clear(value: sc::ClearSide, direction: sc::Direction) -> ws::ClearSide {
    match value.resolved(direction) {
        sc::ClearSide::Left => ws::ClearSide::Left,
        sc::ClearSide::Right => ws::ClearSide::Right,
        sc::ClearSide::Both => ws::ClearSide::Both,
        _ => ws::ClearSide::None,
    }
}

fn map_lp(pool: &StylePool, value: sc::LengthPct) -> ws::LengthPct {
    lengths::length_pct(pool, value).unwrap_or(ws::LengthPct::Px(0.0))
}

/// A Wave length value, with anchor functions mapped as `style_extract` maps them. A
/// `calc-size()` that Wave cannot hold is `auto`, as there.
fn map_lpa(pool: &StylePool, value: sc::LengthPctAuto, kind: AnchorKind) -> ws::LengthPctAuto {
    if let Some(mapped) = effects_anchor::anchor_length(pool, value, kind) {
        return mapped;
    }
    lengths::length_pct_auto(pool, value).unwrap_or(ws::LengthPctAuto::Auto)
}

const CONTAIN_LAYOUT: u8 = 1;
const CONTAIN_PAINT: u8 = 2;
const CONTAIN_BLOCK_SIZE: u8 = 4;
const CONTAIN_INLINE_SIZE: u8 = 8;
const OWNED_FLAGS: u32 = ws::FLAG_HAS_INLINE_EDGES
    | ws::FLAG_HAS_CONTAIN_CB
    | ws::FLAG_HAS_SIZE_CONTAINMENT
    | ws::FLAG_HAS_INLINE_SIZE_CONTAINMENT
    | ws::FLAG_SKIPS_CONTENTS
    | ws::FLAG_IS_SIZE_CONTAINER
    | ws::FLAG_INLINE_LIST_ITEM
    | ws::FLAG_ORIGINAL_INLINE_LEVEL
    | ws::FLAG_COLUMN_GAP_NORMAL
    | ws::FLAG_ROW_GAP_NORMAL;

fn ext_word(value: Option<&ExtValue>) -> Option<&'static str> {
    match value {
        Some(ExtValue::Keyword(word)) => Some(*word),
        _ => None,
    }
}

fn contain_word(word: &str) -> u8 {
    match word {
        "size" => CONTAIN_BLOCK_SIZE | CONTAIN_INLINE_SIZE,
        "inline-size" => CONTAIN_INLINE_SIZE,
        "layout" => CONTAIN_LAYOUT,
        "paint" => CONTAIN_PAINT,
        _ => 0,
    }
}

fn contain_bits(value: Option<&ExtValue>) -> u8 {
    match value {
        Some(ExtValue::Keyword("strict")) => {
            CONTAIN_LAYOUT | CONTAIN_PAINT | CONTAIN_BLOCK_SIZE | CONTAIN_INLINE_SIZE
        }
        Some(ExtValue::Keyword("content")) => CONTAIN_LAYOUT | CONTAIN_PAINT,
        Some(ExtValue::Keyword(word)) => contain_word(*word),
        Some(ExtValue::List { items, .. }) => items.iter().fold(0, |bits, item| match item {
            ExtValue::Keyword(word) => bits | contain_word(*word),
            _ => bits,
        }),
        _ => 0,
    }
}

/// `will-change` names that make a containing block for fixed boxes, and a stacking context.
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
/// `will-change` names that only make a stacking context.
const WILL_CHANGE_STACKING: [&str; 8] = [
    "opacity",
    "position",
    "view-transition-name",
    "mix-blend-mode",
    "isolation",
    "mask",
    "mask-image",
    "clip-path",
];

/// Whether a `will-change` value lists one of `names`.
pub fn will_change_any(value: Option<&ExtValue>, names: &[&str]) -> bool {
    let is_listed = |item: &ExtValue| {
        let name: &str = match item {
            ExtValue::Ident(name) => name,
            ExtValue::Keyword(name) => name,
            _ => return false,
        };
        let name = name.strip_prefix("-webkit-").unwrap_or(name);
        names.iter().any(|listed| name.eq_ignore_ascii_case(listed))
    };
    match value {
        Some(ExtValue::List { items, .. }) => items.iter().any(is_listed),
        Some(item) => is_listed(item),
        None => false,
    }
}

fn break_value(value: Option<&ExtValue>) -> ws::BreakValue {
    match ext_word(value) {
        None | Some("auto") => ws::BreakValue::Auto,
        Some("avoid" | "avoid-page" | "avoid-column" | "avoid-region") => ws::BreakValue::Avoid,
        Some("page") => ws::BreakValue::Page,
        Some("column") => ws::BreakValue::Column,
        Some(_) => ws::BreakValue::Always,
    }
}

fn contain_intrinsic(value: Option<&ExtValue>) -> (Option<f32>, bool) {
    match value {
        Some(ExtValue::Px(px)) => (Some(ws::layout_length(*px)), false),
        Some(ExtValue::List { items, .. }) => match items.as_ref() {
            [ExtValue::Keyword("auto"), ExtValue::Keyword("none")] => (None, true),
            [ExtValue::Keyword("auto"), ExtValue::Px(px)] => (Some(ws::layout_length(*px)), true),
            _ => (None, false),
        },
        _ => (None, false),
    }
}

fn column_height(value: Option<&ExtValue>) -> Option<f32> {
    if let Some(ExtValue::Px(px)) = value {
        Some(px.max(0.0))
    } else {
        None
    }
}

fn column_fill(value: Option<&ExtValue>) -> ws::ColumnFill {
    if ext_word(value) == Some("auto") {
        ws::ColumnFill::Auto
    } else {
        ws::ColumnFill::Balance
    }
}

fn column_wrap(value: Option<&ExtValue>) -> ws::ColumnWrap {
    match ext_word(value) {
        Some("nowrap") => ws::ColumnWrap::Nowrap,
        Some("wrap") => ws::ColumnWrap::Wrap,
        _ => ws::ColumnWrap::Auto,
    }
}

fn column_span(value: Option<&ExtValue>) -> ws::ColumnSpan {
    if ext_word(value) == Some("all") {
        ws::ColumnSpan::All
    } else {
        ws::ColumnSpan::None
    }
}

fn clone_decoration(value: Option<&ExtValue>) -> bool {
    ext_word(value) == Some("clone")
}

fn aspect_ratio_of(rare: &sc::RareLayout) -> Option<f32> {
    let (width, height) = rare.aspect_ratio.ratio?;
    (width != 0.0 && height != 0.0).then_some(width / height)
}

fn column_count_of(count: i32) -> u16 {
    if count == 0 {
        0
    } else {
        count.clamp(1, 1024) as u16
    }
}

/// Fill the box-model, containment and column fields of one Wave style from Sand.
pub(crate) fn fill(
    pool: &StylePool,
    style: StyleId,
    out: &mut ws::BoxStyle,
    rare: &mut ws::RareBoxStyle,
    flags: &mut u32,
) {
    let b = pool.get(style);
    let rare_layout = pool.rare_layout(b.rare_layout);
    let paint = pool.paint(b.paint);
    let display = map_display(b.display);
    let margin = b
        .margin
        .map(|value| map_lpa(pool, value, AnchorKind::Margin));
    let padding = b.padding.map(|value| map_lp(pool, value));
    let border = b.border_width;

    out.display = display;
    out.position = map_pos(b.position);
    out.float = map_float(b.float, b.direction);
    out.clear = map_clear(b.clear, b.direction);
    out.box_sizing = map_box_sizing(b.box_sizing);
    out.width = map_lpa(pool, b.width, AnchorKind::Size);
    out.height = map_lpa(pool, b.height, AnchorKind::Size);
    out.margin = margin;
    out.border = border;
    out.overflow_x = map_overflow(b.overflow_x);
    out.overflow_y = map_overflow(b.overflow_y);

    let ext = b.ext;
    let contain = contain_bits(pool.ext_value(ext, PropertyId::Contain));
    let content_visibility = ext_word(pool.ext_value(ext, PropertyId::ContentVisibility));
    let skips_contents = content_visibility == Some("hidden");
    let content_visibility_contained = skips_contents || content_visibility == Some("auto");
    let clips_paint_contain = contain & CONTAIN_PAINT != 0 || content_visibility_contained;
    let container_type = rare_layout.container_type;
    let applies = ws::containment_applies_to_display(display);
    let block_size_containment = applies
        && (contain & CONTAIN_BLOCK_SIZE != 0
            || skips_contents
            || container_type & CONTAINER_TYPE_SIZE != 0);
    let inline_size_containment = applies
        && (block_size_containment
            || contain & CONTAIN_INLINE_SIZE != 0
            || container_type & CONTAINER_TYPE_INLINE_SIZE != 0);
    let is_size_container =
        container_type & (CONTAINER_TYPE_SIZE | CONTAINER_TYPE_INLINE_SIZE) != 0;
    let inline_list_item = matches!(
        b.display,
        sc::DisplayMode::InlineListItem | sc::DisplayMode::InlineFlowRootListItem
    );
    let has_inline_edges = padding.iter().any(|&value| ws::length_pct_nonzero(value))
        || border.iter().any(|&width| width != 0.0)
        || margin.iter().any(|&value| ws::margin_nonzero(value))
        || paint.opacity < 1.0;
    let will_change = pool.ext_value(ext, PropertyId::WillChange);
    let will_change_cb = will_change_any(will_change, &WILL_CHANGE_CB);
    let will_change_stacking =
        will_change_cb || will_change_any(will_change, &WILL_CHANGE_STACKING);
    let contain_cb = contain & CONTAIN_LAYOUT != 0
        || clips_paint_contain
        || will_change_any(will_change, &["contain"]);
    let mut bits = 0u32;
    if has_inline_edges {
        bits |= ws::FLAG_HAS_INLINE_EDGES;
    }
    if contain_cb {
        bits |= ws::FLAG_HAS_CONTAIN_CB;
    }
    if block_size_containment {
        bits |= ws::FLAG_HAS_SIZE_CONTAINMENT;
    }
    if inline_size_containment {
        bits |= ws::FLAG_HAS_INLINE_SIZE_CONTAINMENT;
    }
    if skips_contents {
        bits |= ws::FLAG_SKIPS_CONTENTS;
    }
    if is_size_container {
        bits |= ws::FLAG_IS_SIZE_CONTAINER;
    }
    if inline_list_item {
        bits |= ws::FLAG_INLINE_LIST_ITEM;
    }
    if b.flags & sc::FLAG_ORIGINAL_INLINE_LEVEL != 0 {
        bits |= ws::FLAG_ORIGINAL_INLINE_LEVEL;
    }
    if rare_layout.column_gap == sc::GapValue::Normal {
        bits |= ws::FLAG_COLUMN_GAP_NORMAL;
    }
    if rare_layout.row_gap == sc::GapValue::Normal {
        bits |= ws::FLAG_ROW_GAP_NORMAL;
    }
    *flags = (*flags & !OWNED_FLAGS) | bits;

    let aspect_ratio = aspect_ratio_of(rare_layout);
    rare.padding = padding;
    rare.inset = rare_layout
        .inset
        .map(|value| map_lpa(pool, value, AnchorKind::Inset));
    rare.min_width = map_lpa(pool, rare_layout.min_width, AnchorKind::Size);
    rare.min_height = map_lpa(pool, rare_layout.min_height, AnchorKind::Size);
    rare.max_width = map_lpa(pool, rare_layout.max_width, AnchorKind::Size);
    rare.max_height = map_lpa(pool, rare_layout.max_height, AnchorKind::Size);
    rare.aspect_ratio = aspect_ratio;
    rare.aspect_ratio_auto = rare_layout.aspect_ratio.auto && aspect_ratio.is_some();
    rare.z_index = rare_layout.z_index;
    rare.order = rare_layout.order;
    rare.opacity = paint.opacity;
    rare.table_layout = map_table(rare_layout.table_layout);
    rare.border_collapse = map_collapse(rare_layout.border_collapse);
    let (spacing_x, spacing_y) = rare_layout.border_spacing;
    rare.border_spacing = (ws::layout_length(spacing_x), ws::layout_length(spacing_y));
    rare.caption_side = map_caption(rare_layout.caption_side);
    rare.column_count = column_count_of(rare_layout.column_count);
    rare.column_width = rare_layout.column_width.map(|width| width.max(0.0));
    rare.column_height = column_height(pool.ext_value(ext, PropertyId::ColumnHeight));
    rare.clips_paint_contain = clips_paint_contain;
    rare.break_before = break_value(pool.ext_value(ext, PropertyId::BreakBefore));
    rare.break_after = break_value(pool.ext_value(ext, PropertyId::BreakAfter));
    rare.break_inside = break_value(pool.ext_value(ext, PropertyId::BreakInside));

    let (contain_width, width_auto) =
        contain_intrinsic(pool.ext_value(ext, PropertyId::ContainIntrinsicWidth));
    let (contain_height, height_auto) =
        contain_intrinsic(pool.ext_value(ext, PropertyId::ContainIntrinsicHeight));
    let clone = clone_decoration(pool.ext_value(ext, PropertyId::BoxDecorationBreak));
    let fill_mode = column_fill(pool.ext_value(ext, PropertyId::ColumnFill));
    let wrap_mode = column_wrap(pool.ext_value(ext, PropertyId::ColumnWrap));
    let span = column_span(pool.ext_value(ext, PropertyId::ColumnSpan));
    let hides_baselines = contain & CONTAIN_LAYOUT != 0 || content_visibility_contained;
    let cold_default = !hides_baselines
        && !will_change_stacking
        && !clone
        && contain_width.is_none()
        && contain_height.is_none()
        && !width_auto
        && !height_auto
        && fill_mode == ws::ColumnFill::Balance
        && wrap_mode == ws::ColumnWrap::Auto
        && span == ws::ColumnSpan::None;
    if !cold_default || rare.cold.is_some() {
        let cold = rare
            .cold
            .get_or_insert_with(|| Box::new(ws::ColdRare::default()));
        cold.hides_baselines = hides_baselines;
        cold.will_change_cb = will_change_cb;
        cold.will_change_stacking = will_change_stacking;
        cold.keeps_auto_min = [false; 2];
        cold.clone_decoration = clone;
        cold.contain_intrinsic_width = contain_width;
        cold.contain_intrinsic_height = contain_height;
        cold.contain_intrinsic_width_auto = width_auto;
        cold.contain_intrinsic_height_auto = height_auto;
        cold.column_fill = fill_mode;
        cold.column_wrap = wrap_mode;
        cold.column_span = span;
    }
}
