// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Resolution of logical longhand properties to physical properties.

use super::PropertyId::{self, *};
use super::PROPERTY_COUNT;
use crate::computed::{Direction, WritingMode};

#[derive(Clone, Copy)]
#[repr(usize)]
enum Side {
    Top,
    Right,
    Bottom,
    Left,
}

impl Side {
    fn opposite(self) -> Self {
        match self {
            Self::Top => Self::Bottom,
            Self::Right => Self::Left,
            Self::Bottom => Self::Top,
            Self::Left => Self::Right,
        }
    }
}

#[derive(Clone, Copy)]
enum Edge {
    BlockStart,
    BlockEnd,
    InlineStart,
    InlineEnd,
}

const MARGIN: [PropertyId; 4] = [MarginTop, MarginRight, MarginBottom, MarginLeft];
const PADDING: [PropertyId; 4] = [PaddingTop, PaddingRight, PaddingBottom, PaddingLeft];
const SCROLL_MARGIN: [PropertyId; 4] = [
    ScrollMarginTop,
    ScrollMarginRight,
    ScrollMarginBottom,
    ScrollMarginLeft,
];
const SCROLL_PADDING: [PropertyId; 4] = [
    ScrollPaddingTop,
    ScrollPaddingRight,
    ScrollPaddingBottom,
    ScrollPaddingLeft,
];
const INSET: [PropertyId; 4] = [Top, Right, Bottom, Left];
const BORDER_WIDTH: [PropertyId; 4] = [
    BorderTopWidth,
    BorderRightWidth,
    BorderBottomWidth,
    BorderLeftWidth,
];
const BORDER_STYLE: [PropertyId; 4] = [
    BorderTopStyle,
    BorderRightStyle,
    BorderBottomStyle,
    BorderLeftStyle,
];
const BORDER_COLOR: [PropertyId; 4] = [
    BorderTopColor,
    BorderRightColor,
    BorderBottomColor,
    BorderLeftColor,
];

fn inline_start(wm: WritingMode, dir: Direction) -> Side {
    match (wm, dir) {
        (WritingMode::HorizontalTb, Direction::Ltr) => Side::Left,
        (WritingMode::HorizontalTb, Direction::Rtl) => Side::Right,
        (WritingMode::SidewaysLr, Direction::Ltr) => Side::Bottom,
        (WritingMode::SidewaysLr, Direction::Rtl) => Side::Top,
        (_, Direction::Ltr) => Side::Top,
        (_, Direction::Rtl) => Side::Bottom,
    }
}

fn block_start(wm: WritingMode) -> Side {
    match wm {
        WritingMode::HorizontalTb => Side::Top,
        WritingMode::VerticalRl | WritingMode::SidewaysRl => Side::Right,
        WritingMode::VerticalLr | WritingMode::SidewaysLr => Side::Left,
    }
}

fn edge_side(edge: Edge, wm: WritingMode, dir: Direction) -> Side {
    let block = block_start(wm);
    let inline = inline_start(wm, dir);
    match edge {
        Edge::BlockStart => block,
        Edge::BlockEnd => block.opposite(),
        Edge::InlineStart => inline,
        Edge::InlineEnd => inline.opposite(),
    }
}

/// How a logical longhand resolves physically: `Side` names a four-side family and
/// its edge, `Axis` holds the horizontal-tb and vertical ids, `Corner` a radius
/// family and its corner.
#[derive(Clone, Copy)]
enum Target {
    Side(&'static [PropertyId; 4], Edge),
    Axis(PropertyId, PropertyId),
    Corner(&'static [PropertyId; 4], Corner),
}

#[derive(Clone, Copy)]
enum Corner {
    StartStart,
    StartEnd,
    EndStart,
    EndEnd,
}

impl Corner {
    fn sides(self, block: Side, inline: Side) -> (Side, Side) {
        match self {
            Self::StartStart => (block, inline),
            Self::StartEnd => (block, inline.opposite()),
            Self::EndStart => (block.opposite(), inline),
            Self::EndEnd => (block.opposite(), inline.opposite()),
        }
    }
}

macro_rules! logical_targets {
    ($($prop:ident => $target:expr),* $(,)?) => {
        /// Physical target of every logical longhand, indexed by `PropertyId`.
        const LOGICAL_TARGETS: [Option<Target>; PROPERTY_COUNT] = {
            let mut table = [None; PROPERTY_COUNT];
            $(table[PropertyId::$prop as usize] = Some($target);)*
            table
        };
    };
}

fn axis_prop(wm: WritingMode, horizontal_tb: PropertyId, vertical: PropertyId) -> PropertyId {
    if matches!(wm, WritingMode::HorizontalTb) {
        horizontal_tb
    } else {
        vertical
    }
}

fn corner_prop(block: Side, inline: Side, table: [PropertyId; 4]) -> PropertyId {
    let (vertical, horizontal) = if matches!(block, Side::Top | Side::Bottom) {
        (block, inline)
    } else {
        (inline, block)
    };
    let index = match (vertical, horizontal) {
        (Side::Top, Side::Left) => 0,
        (Side::Top, Side::Right) => 1,
        (Side::Bottom, Side::Left) => 2,
        _ => 3,
    };
    table[index]
}

const RADII: [PropertyId; 4] = [
    BorderTopLeftRadius,
    BorderTopRightRadius,
    BorderBottomLeftRadius,
    BorderBottomRightRadius,
];
const CORNER_SHAPES: [PropertyId; 4] = [
    CornerTopLeftShape,
    CornerTopRightShape,
    CornerBottomLeftShape,
    CornerBottomRightShape,
];

logical_targets! {
    MarginBlockStart => Target::Side(&MARGIN, Edge::BlockStart),
    MarginBlockEnd => Target::Side(&MARGIN, Edge::BlockEnd),
    MarginInlineStart => Target::Side(&MARGIN, Edge::InlineStart),
    MarginInlineEnd => Target::Side(&MARGIN, Edge::InlineEnd),
    PaddingBlockStart => Target::Side(&PADDING, Edge::BlockStart),
    PaddingBlockEnd => Target::Side(&PADDING, Edge::BlockEnd),
    PaddingInlineStart => Target::Side(&PADDING, Edge::InlineStart),
    PaddingInlineEnd => Target::Side(&PADDING, Edge::InlineEnd),
    ScrollMarginBlockStart => Target::Side(&SCROLL_MARGIN, Edge::BlockStart),
    ScrollMarginBlockEnd => Target::Side(&SCROLL_MARGIN, Edge::BlockEnd),
    ScrollMarginInlineStart => Target::Side(&SCROLL_MARGIN, Edge::InlineStart),
    ScrollMarginInlineEnd => Target::Side(&SCROLL_MARGIN, Edge::InlineEnd),
    ScrollPaddingBlockStart => Target::Side(&SCROLL_PADDING, Edge::BlockStart),
    ScrollPaddingBlockEnd => Target::Side(&SCROLL_PADDING, Edge::BlockEnd),
    ScrollPaddingInlineStart => Target::Side(&SCROLL_PADDING, Edge::InlineStart),
    ScrollPaddingInlineEnd => Target::Side(&SCROLL_PADDING, Edge::InlineEnd),
    InsetBlockStart => Target::Side(&INSET, Edge::BlockStart),
    InsetBlockEnd => Target::Side(&INSET, Edge::BlockEnd),
    InsetInlineStart => Target::Side(&INSET, Edge::InlineStart),
    InsetInlineEnd => Target::Side(&INSET, Edge::InlineEnd),
    BorderBlockStartWidth => Target::Side(&BORDER_WIDTH, Edge::BlockStart),
    BorderBlockEndWidth => Target::Side(&BORDER_WIDTH, Edge::BlockEnd),
    BorderInlineStartWidth => Target::Side(&BORDER_WIDTH, Edge::InlineStart),
    BorderInlineEndWidth => Target::Side(&BORDER_WIDTH, Edge::InlineEnd),
    BorderBlockStartStyle => Target::Side(&BORDER_STYLE, Edge::BlockStart),
    BorderBlockEndStyle => Target::Side(&BORDER_STYLE, Edge::BlockEnd),
    BorderInlineStartStyle => Target::Side(&BORDER_STYLE, Edge::InlineStart),
    BorderInlineEndStyle => Target::Side(&BORDER_STYLE, Edge::InlineEnd),
    BorderBlockStartColor => Target::Side(&BORDER_COLOR, Edge::BlockStart),
    BorderBlockEndColor => Target::Side(&BORDER_COLOR, Edge::BlockEnd),
    BorderInlineStartColor => Target::Side(&BORDER_COLOR, Edge::InlineStart),
    BorderInlineEndColor => Target::Side(&BORDER_COLOR, Edge::InlineEnd),
    BlockSize => Target::Axis(Height, Width),
    InlineSize => Target::Axis(Width, Height),
    MinBlockSize => Target::Axis(MinHeight, MinWidth),
    MinInlineSize => Target::Axis(MinWidth, MinHeight),
    MaxBlockSize => Target::Axis(MaxHeight, MaxWidth),
    MaxInlineSize => Target::Axis(MaxWidth, MaxHeight),
    OverflowBlock => Target::Axis(OverflowY, OverflowX),
    OverflowInline => Target::Axis(OverflowX, OverflowY),
    OverscrollBehaviorBlock => Target::Axis(OverscrollBehaviorY, OverscrollBehaviorX),
    OverscrollBehaviorInline => Target::Axis(OverscrollBehaviorX, OverscrollBehaviorY),
    ContainIntrinsicBlockSize => Target::Axis(ContainIntrinsicHeight, ContainIntrinsicWidth),
    ContainIntrinsicInlineSize => Target::Axis(ContainIntrinsicWidth, ContainIntrinsicHeight),
    BorderStartStartRadius => Target::Corner(&RADII, Corner::StartStart),
    BorderStartEndRadius => Target::Corner(&RADII, Corner::StartEnd),
    BorderEndStartRadius => Target::Corner(&RADII, Corner::EndStart),
    BorderEndEndRadius => Target::Corner(&RADII, Corner::EndEnd),
    CornerStartStartShape => Target::Corner(&CORNER_SHAPES, Corner::StartStart),
    CornerStartEndShape => Target::Corner(&CORNER_SHAPES, Corner::StartEnd),
    CornerEndStartShape => Target::Corner(&CORNER_SHAPES, Corner::EndStart),
    CornerEndEndShape => Target::Corner(&CORNER_SHAPES, Corner::EndEnd),
}

/// Resolve a logical longhand property to its physical counterpart.
pub fn resolve_logical_property(prop: PropertyId, wm: WritingMode, dir: Direction) -> PropertyId {
    let Some(target) = LOGICAL_TARGETS.get(prop as usize).copied().flatten() else {
        return prop;
    };
    match target {
        Target::Side(props, edge) => props[edge_side(edge, wm, dir) as usize],
        Target::Axis(horizontal_tb, vertical) => axis_prop(wm, horizontal_tb, vertical),
        Target::Corner(table, corner) => {
            let (block, inline) = corner.sides(block_start(wm), inline_start(wm, dir));
            corner_prop(block, inline, *table)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computed::Direction::{Ltr, Rtl};
    use crate::computed::WritingMode::{HorizontalTb, SidewaysLr, SidewaysRl, VerticalLr, VerticalRl};

    #[test]
    fn logical_sides_follow_writing_mode_and_direction() {
        let cases = [
            (
                HorizontalTb,
                Ltr,
                [MarginTop, MarginBottom, MarginLeft, MarginRight],
            ),
            (
                HorizontalTb,
                Rtl,
                [MarginTop, MarginBottom, MarginRight, MarginLeft],
            ),
            (
                VerticalRl,
                Ltr,
                [MarginRight, MarginLeft, MarginTop, MarginBottom],
            ),
            (
                VerticalRl,
                Rtl,
                [MarginRight, MarginLeft, MarginBottom, MarginTop],
            ),
            (
                VerticalLr,
                Ltr,
                [MarginLeft, MarginRight, MarginTop, MarginBottom],
            ),
            (
                VerticalLr,
                Rtl,
                [MarginLeft, MarginRight, MarginBottom, MarginTop],
            ),
            (
                SidewaysRl,
                Ltr,
                [MarginRight, MarginLeft, MarginTop, MarginBottom],
            ),
            (
                SidewaysRl,
                Rtl,
                [MarginRight, MarginLeft, MarginBottom, MarginTop],
            ),
            (
                SidewaysLr,
                Ltr,
                [MarginLeft, MarginRight, MarginBottom, MarginTop],
            ),
            (
                SidewaysLr,
                Rtl,
                [MarginLeft, MarginRight, MarginTop, MarginBottom],
            ),
        ];
        for (mode, dir, [block_start, block_end, inline_start, inline_end]) in cases {
            let resolve = |prop| resolve_logical_property(prop, mode, dir);
            assert_eq!(resolve(MarginBlockStart), block_start);
            assert_eq!(resolve(MarginBlockEnd), block_end);
            assert_eq!(resolve(MarginInlineStart), inline_start);
            assert_eq!(resolve(MarginInlineEnd), inline_end);
        }
    }

    #[test]
    fn logical_physical_pairs_map() {
        assert_eq!(
            resolve_logical_property(OverflowBlock, HorizontalTb, Ltr),
            OverflowY
        );
        assert_eq!(
            resolve_logical_property(OverflowInline, HorizontalTb, Ltr),
            OverflowX
        );
        assert_eq!(
            resolve_logical_property(OverflowBlock, VerticalRl, Ltr),
            OverflowX
        );
        assert_eq!(
            resolve_logical_property(OverscrollBehaviorInline, VerticalLr, Ltr),
            OverscrollBehaviorY
        );
        assert_eq!(
            resolve_logical_property(ContainIntrinsicBlockSize, HorizontalTb, Ltr),
            ContainIntrinsicHeight
        );
        assert_eq!(
            resolve_logical_property(BorderStartStartRadius, HorizontalTb, Rtl),
            BorderTopRightRadius
        );
        assert_eq!(
            resolve_logical_property(BorderEndEndRadius, VerticalRl, Ltr),
            BorderBottomLeftRadius
        );
        assert_eq!(
            resolve_logical_property(CornerStartEndShape, HorizontalTb, Ltr),
            CornerTopRightShape
        );
    }

    #[test]
    fn other_side_families_and_sizes_map() {
        assert_eq!(
            resolve_logical_property(PaddingBlockStart, VerticalRl, Ltr),
            PaddingRight
        );
        assert_eq!(
            resolve_logical_property(InsetInlineEnd, HorizontalTb, Rtl),
            Left
        );
        assert_eq!(
            resolve_logical_property(BorderBlockStartWidth, VerticalLr, Ltr),
            BorderLeftWidth
        );
        assert_eq!(
            resolve_logical_property(BorderInlineEndStyle, SidewaysLr, Ltr),
            BorderTopStyle
        );
        assert_eq!(
            resolve_logical_property(BorderInlineStartColor, VerticalRl, Rtl),
            BorderBottomColor
        );
        assert_eq!(
            resolve_logical_property(BlockSize, HorizontalTb, Ltr),
            Height
        );
        assert_eq!(
            resolve_logical_property(InlineSize, HorizontalTb, Ltr),
            Width
        );
        assert_eq!(resolve_logical_property(BlockSize, VerticalRl, Ltr), Width);
        assert_eq!(
            resolve_logical_property(InlineSize, VerticalLr, Ltr),
            Height
        );
        assert_eq!(
            resolve_logical_property(MinBlockSize, SidewaysRl, Ltr),
            MinWidth
        );
        assert_eq!(
            resolve_logical_property(MaxInlineSize, SidewaysLr, Ltr),
            MaxHeight
        );
        assert_eq!(
            resolve_logical_property(MinInlineSize, HorizontalTb, Ltr),
            MinWidth
        );
        assert_eq!(
            resolve_logical_property(MaxBlockSize, HorizontalTb, Ltr),
            MaxHeight
        );
    }

    #[test]
    fn scroll_margins_and_paddings_map() {
        assert_eq!(
            resolve_logical_property(ScrollMarginBlockStart, VerticalRl, Ltr),
            ScrollMarginRight
        );
        assert_eq!(
            resolve_logical_property(ScrollMarginInlineEnd, HorizontalTb, Rtl),
            ScrollMarginLeft
        );
        assert_eq!(
            resolve_logical_property(ScrollPaddingBlockEnd, VerticalLr, Rtl),
            ScrollPaddingRight
        );
        assert_eq!(
            resolve_logical_property(ScrollPaddingInlineStart, SidewaysLr, Ltr),
            ScrollPaddingBottom
        );
    }

    #[test]
    fn physical_and_custom_properties_stay_unchanged() {
        assert_eq!(
            resolve_logical_property(MarginTop, VerticalRl, Rtl),
            MarginTop
        );
        assert_eq!(resolve_logical_property(Color, HorizontalTb, Ltr), Color);
        assert_eq!(resolve_logical_property(Custom, VerticalLr, Ltr), Custom);
    }
}
