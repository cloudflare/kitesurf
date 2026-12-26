// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Resolution of logical longhand properties to physical properties.

use super::PropertyId::{self, *};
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

fn side_props(prop: PropertyId) -> Option<(&'static [PropertyId; 4], Edge)> {
    Some(match prop {
        MarginBlockStart => (&MARGIN, Edge::BlockStart),
        MarginBlockEnd => (&MARGIN, Edge::BlockEnd),
        MarginInlineStart => (&MARGIN, Edge::InlineStart),
        MarginInlineEnd => (&MARGIN, Edge::InlineEnd),
        PaddingBlockStart => (&PADDING, Edge::BlockStart),
        PaddingBlockEnd => (&PADDING, Edge::BlockEnd),
        PaddingInlineStart => (&PADDING, Edge::InlineStart),
        PaddingInlineEnd => (&PADDING, Edge::InlineEnd),
        InsetBlockStart => (&INSET, Edge::BlockStart),
        InsetBlockEnd => (&INSET, Edge::BlockEnd),
        InsetInlineStart => (&INSET, Edge::InlineStart),
        InsetInlineEnd => (&INSET, Edge::InlineEnd),
        BorderBlockStartWidth => (&BORDER_WIDTH, Edge::BlockStart),
        BorderBlockEndWidth => (&BORDER_WIDTH, Edge::BlockEnd),
        BorderInlineStartWidth => (&BORDER_WIDTH, Edge::InlineStart),
        BorderInlineEndWidth => (&BORDER_WIDTH, Edge::InlineEnd),
        BorderBlockStartStyle => (&BORDER_STYLE, Edge::BlockStart),
        BorderBlockEndStyle => (&BORDER_STYLE, Edge::BlockEnd),
        BorderInlineStartStyle => (&BORDER_STYLE, Edge::InlineStart),
        BorderInlineEndStyle => (&BORDER_STYLE, Edge::InlineEnd),
        BorderBlockStartColor => (&BORDER_COLOR, Edge::BlockStart),
        BorderBlockEndColor => (&BORDER_COLOR, Edge::BlockEnd),
        BorderInlineStartColor => (&BORDER_COLOR, Edge::InlineStart),
        BorderInlineEndColor => (&BORDER_COLOR, Edge::InlineEnd),
        _ => return None,
    })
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

/// Resolve a logical longhand property to its physical counterpart.
pub fn resolve_logical_property(prop: PropertyId, wm: WritingMode, dir: Direction) -> PropertyId {
    if let Some((props, edge)) = side_props(prop) {
        let side = edge_side(edge, wm, dir);
        return props[side as usize];
    }
    let block = block_start(wm);
    let inline = inline_start(wm, dir);
    match prop {
        BlockSize => axis_prop(wm, Height, Width),
        InlineSize => axis_prop(wm, Width, Height),
        MinBlockSize => axis_prop(wm, MinHeight, MinWidth),
        MinInlineSize => axis_prop(wm, MinWidth, MinHeight),
        MaxBlockSize => axis_prop(wm, MaxHeight, MaxWidth),
        MaxInlineSize => axis_prop(wm, MaxWidth, MaxHeight),
        OverflowBlock => axis_prop(wm, OverflowY, OverflowX),
        OverflowInline => axis_prop(wm, OverflowX, OverflowY),
        OverscrollBehaviorBlock => axis_prop(wm, OverscrollBehaviorY, OverscrollBehaviorX),
        OverscrollBehaviorInline => axis_prop(wm, OverscrollBehaviorX, OverscrollBehaviorY),
        ContainIntrinsicBlockSize => axis_prop(wm, ContainIntrinsicHeight, ContainIntrinsicWidth),
        ContainIntrinsicInlineSize => axis_prop(wm, ContainIntrinsicWidth, ContainIntrinsicHeight),
        BorderStartStartRadius => corner_prop(block, inline, RADII),
        BorderStartEndRadius => corner_prop(block, inline.opposite(), RADII),
        BorderEndStartRadius => corner_prop(block.opposite(), inline, RADII),
        BorderEndEndRadius => corner_prop(block.opposite(), inline.opposite(), RADII),
        CornerStartStartShape => corner_prop(block, inline, CORNER_SHAPES),
        CornerStartEndShape => corner_prop(block, inline.opposite(), CORNER_SHAPES),
        CornerEndStartShape => corner_prop(block.opposite(), inline, CORNER_SHAPES),
        CornerEndEndShape => corner_prop(block.opposite(), inline.opposite(), CORNER_SHAPES),
        _ => prop,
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
    fn physical_and_custom_properties_stay_unchanged() {
        assert_eq!(
            resolve_logical_property(MarginTop, VerticalRl, Rtl),
            MarginTop
        );
        assert_eq!(resolve_logical_property(Color, HorizontalTb, Ltr), Color);
        assert_eq!(resolve_logical_property(Custom, VerticalLr, Ltr), Custom);
    }
}
