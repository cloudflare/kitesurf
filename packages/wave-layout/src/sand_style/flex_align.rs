// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Flex, gap and alignment fields of a Wave box style from Sand.

use sand::computed::{
    AlignValue as SandAlign, FlexDirection as SandFlexDirection, FlexWrap as SandFlexWrap,
    GapValue, StyleId, StylePool,
};

use super::lengths::{length_pct, length_pct_auto};
use crate::style_extract::{
    AlignValue, BoxStyle, ColdRare, FlexDirection, FlexWrap, LengthPct, RareBoxStyle,
    FLAG_COLUMN_GAP_NORMAL, FLAG_ROW_GAP_NORMAL,
};

pub(crate) fn fill(
    pool: &StylePool,
    style: StyleId,
    _out: &mut BoxStyle,
    rare: &mut RareBoxStyle,
    flags: &mut u32,
) {
    let computed = pool.get(style);
    let layout = pool.rare_layout(computed.rare_layout);

    rare.flex_direction = flex_direction(layout.flex_direction);
    rare.flex_wrap = flex_wrap(layout.flex_wrap);
    rare.flex_grow = layout.flex_grow;
    rare.flex_shrink = layout.flex_shrink;
    if let Some(basis) = length_pct_auto(pool, layout.flex_basis) {
        rare.flex_basis = basis;
    }
    rare.align_items = align_value(layout.align_items);
    rare.align_self = align_value(layout.align_self);
    rare.align_content = align_value(layout.align_content);
    rare.justify_content = align_value(layout.justify_content);
    rare.justify_items = align_value(layout.justify_items);
    rare.justify_self = align_value(layout.justify_self);
    rare.align_content_unsafe = align_unsafe(layout.align_content);
    apply_gap(
        pool,
        layout.row_gap,
        &mut rare.row_gap,
        flags,
        FLAG_ROW_GAP_NORMAL,
    );
    apply_gap(
        pool,
        layout.column_gap,
        &mut rare.column_gap,
        flags,
        FLAG_COLUMN_GAP_NORMAL,
    );

    let align_self_unsafe = align_unsafe(layout.align_self);
    let justify_self_unsafe = align_unsafe(layout.justify_self);
    let safe_align_items = align_safe(layout.align_items);
    let safe_align_self = align_safe(layout.align_self);
    let safe_align_content = align_safe(layout.align_content);
    let safe_justify_content = align_safe(layout.justify_content);
    let safe_justify_items = align_safe(layout.justify_items);
    let safe_justify_self = align_safe(layout.justify_self);
    if align_self_unsafe
        || justify_self_unsafe
        || safe_align_items
        || safe_align_self
        || safe_align_content
        || safe_justify_content
        || safe_justify_items
        || safe_justify_self
    {
        let cold = rare
            .cold
            .get_or_insert_with(|| Box::new(ColdRare::default()));
        cold.align_self_unsafe = align_self_unsafe;
        cold.justify_self_unsafe = justify_self_unsafe;
        cold.safe_align_items = safe_align_items;
        cold.safe_align_self = safe_align_self;
        cold.safe_align_content = safe_align_content;
        cold.safe_justify_content = safe_justify_content;
        cold.safe_justify_items = safe_justify_items;
        cold.safe_justify_self = safe_justify_self;
    }
}

/// Whether `align-self` is `anchor-center`; Wave stores the value as `Center`.
pub(crate) fn align_anchor_center(pool: &StylePool, style: StyleId) -> bool {
    let computed = pool.get(style);
    is_anchor_center(pool.rare_layout(computed.rare_layout).align_self)
}

/// Whether `justify-self` is `anchor-center`; Wave stores the value as `Center`.
pub(crate) fn justify_anchor_center(pool: &StylePool, style: StyleId) -> bool {
    let computed = pool.get(style);
    is_anchor_center(pool.rare_layout(computed.rare_layout).justify_self)
}

fn is_anchor_center(value: SandAlign) -> bool {
    value == SandAlign::AnchorCenter
}

fn apply_gap(
    pool: &StylePool,
    value: GapValue,
    out: &mut LengthPct,
    flags: &mut u32,
    normal_flag: u32,
) {
    match value {
        GapValue::Normal => {
            *out = LengthPct::Px(0.0);
            *flags |= normal_flag;
        }
        GapValue::Length(lp) => {
            if let Some(gap) = length_pct(pool, lp) {
                *out = gap;
            }
        }
    }
}

fn flex_direction(value: SandFlexDirection) -> FlexDirection {
    match value {
        SandFlexDirection::Row => FlexDirection::Row,
        SandFlexDirection::RowReverse => FlexDirection::RowReverse,
        SandFlexDirection::Column => FlexDirection::Column,
        SandFlexDirection::ColumnReverse => FlexDirection::ColumnReverse,
    }
}

fn flex_wrap(value: SandFlexWrap) -> FlexWrap {
    match value {
        SandFlexWrap::Wrap => FlexWrap::Wrap,
        SandFlexWrap::WrapReverse | SandFlexWrap::WrapReverseBalance => FlexWrap::WrapReverse,
        SandFlexWrap::NoWrap | SandFlexWrap::Balance => FlexWrap::NoWrap,
    }
}

fn align_value(value: SandAlign) -> AlignValue {
    match value {
        SandAlign::Legacy => AlignValue::Normal,
        SandAlign::LegacyLeft => AlignValue::Left,
        SandAlign::LegacyRight => AlignValue::Right,
        SandAlign::LegacyCenter => AlignValue::Center,
        SandAlign::Auto => AlignValue::Auto,
        SandAlign::Normal => AlignValue::Normal,
        SandAlign::Stretch => AlignValue::Stretch,
        SandAlign::Start => AlignValue::Start,
        SandAlign::End => AlignValue::End,
        SandAlign::FlexStart => AlignValue::FlexStart,
        SandAlign::FlexEnd => AlignValue::FlexEnd,
        SandAlign::SelfStart => AlignValue::SelfStart,
        SandAlign::SelfEnd => AlignValue::SelfEnd,
        SandAlign::Left => AlignValue::Left,
        SandAlign::Right => AlignValue::Right,
        SandAlign::Center | SandAlign::AnchorCenter => AlignValue::Center,
        SandAlign::Baseline => AlignValue::Baseline,
        SandAlign::LastBaseline => AlignValue::LastBaseline,
        SandAlign::SpaceBetween => AlignValue::SpaceBetween,
        SandAlign::SpaceAround => AlignValue::SpaceAround,
        SandAlign::SpaceEvenly => AlignValue::SpaceEvenly,
        SandAlign::SafeStart | SandAlign::UnsafeStart => AlignValue::Start,
        SandAlign::SafeEnd | SandAlign::UnsafeEnd => AlignValue::End,
        SandAlign::SafeFlexStart | SandAlign::UnsafeFlexStart => AlignValue::FlexStart,
        SandAlign::SafeFlexEnd | SandAlign::UnsafeFlexEnd => AlignValue::FlexEnd,
        SandAlign::SafeSelfStart | SandAlign::UnsafeSelfStart => AlignValue::SelfStart,
        SandAlign::SafeSelfEnd | SandAlign::UnsafeSelfEnd => AlignValue::SelfEnd,
        SandAlign::SafeLeft | SandAlign::UnsafeLeft => AlignValue::Left,
        SandAlign::SafeRight | SandAlign::UnsafeRight => AlignValue::Right,
        SandAlign::SafeCenter | SandAlign::UnsafeCenter => AlignValue::Center,
    }
}

fn align_safe(value: SandAlign) -> bool {
    matches!(
        value,
        SandAlign::SafeStart
            | SandAlign::SafeEnd
            | SandAlign::SafeFlexStart
            | SandAlign::SafeFlexEnd
            | SandAlign::SafeSelfStart
            | SandAlign::SafeSelfEnd
            | SandAlign::SafeLeft
            | SandAlign::SafeRight
            | SandAlign::SafeCenter
    )
}

fn align_unsafe(value: SandAlign) -> bool {
    matches!(
        value,
        SandAlign::UnsafeStart
            | SandAlign::UnsafeEnd
            | SandAlign::UnsafeFlexStart
            | SandAlign::UnsafeFlexEnd
            | SandAlign::UnsafeSelfStart
            | SandAlign::UnsafeSelfEnd
            | SandAlign::UnsafeLeft
            | SandAlign::UnsafeRight
            | SandAlign::UnsafeCenter
    )
}
