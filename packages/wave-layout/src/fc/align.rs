// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Logical axis mapping and box alignment primitives shared by every formatting context.

use crate::geometry::{Direction, PhysicalEdges, PhysicalSize, WritingMode};
use crate::style_extract::AlignValue;

/// One physical side of a box.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PhysSide {
    Top,
    Right,
    Bottom,
    Left,
}

impl PhysSide {
    #[inline]
    pub(crate) fn opposite(self) -> Self {
        match self {
            Self::Top => Self::Bottom,
            Self::Right => Self::Left,
            Self::Bottom => Self::Top,
            Self::Left => Self::Right,
        }
    }

    #[inline]
    pub(crate) fn is_horizontal(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }
}

/// The physical side that the inline axis starts on.
#[inline]
pub(crate) fn inline_start_side(mode: WritingMode, dir: Direction) -> PhysSide {
    match (mode, dir) {
        (WritingMode::HorizontalTb, Direction::Ltr) => PhysSide::Left,
        (WritingMode::HorizontalTb, Direction::Rtl) => PhysSide::Right,
        (WritingMode::SidewaysLr, Direction::Ltr) => PhysSide::Bottom,
        (WritingMode::SidewaysLr, Direction::Rtl) => PhysSide::Top,
        (_, Direction::Ltr) => PhysSide::Top,
        (_, Direction::Rtl) => PhysSide::Bottom,
    }
}

/// The physical side an axis starts on, from whether it is horizontal and starts at its end.
#[inline]
pub(crate) fn start_side_from(horizontal: bool, at_end: bool) -> PhysSide {
    match (horizontal, at_end) {
        (true, false) => PhysSide::Left,
        (true, true) => PhysSide::Right,
        (false, false) => PhysSide::Top,
        (false, true) => PhysSide::Bottom,
    }
}

/// The physical indices of the inline start, inline end, block start and block end sides.
#[inline]
pub(crate) fn side_indices(mode: WritingMode, dir: Direction) -> (usize, usize, usize, usize) {
    let probe = PhysicalEdges {
        top: 0.0,
        right: 1.0,
        bottom: 2.0,
        left: 3.0,
    }
    .to_logical(mode, dir);
    (
        probe.inline_start as usize,
        probe.inline_end as usize,
        probe.block_start as usize,
        probe.block_end as usize,
    )
}

/// The physical side that the block axis of `mode` starts on.
#[inline]
pub(crate) fn block_start_side(mode: WritingMode) -> PhysSide {
    match mode {
        WritingMode::HorizontalTb => PhysSide::Top,
        WritingMode::VerticalRl | WritingMode::SidewaysRl => PhysSide::Right,
        WritingMode::VerticalLr | WritingMode::SidewaysLr => PhysSide::Left,
    }
}

/// The physical side that the start of the inline or the block axis touches.
#[inline]
pub(crate) fn axis_start_side(is_inline: bool, mode: WritingMode, dir: Direction) -> PhysSide {
    if is_inline {
        inline_start_side(mode, dir)
    } else {
        block_start_side(mode)
    }
}

/// The physical side an item's own start edge touches, an orthogonal item turning its axes.
#[inline]
pub(crate) fn self_start_side(
    start: PhysSide,
    child_mode: WritingMode,
    child_dir: Direction,
) -> PhysSide {
    if start.is_horizontal() != child_mode.is_vertical() {
        inline_start_side(child_mode, child_dir)
    } else {
        block_start_side(child_mode)
    }
}

/// The physical sides that the logical axes of one writing mode and direction touch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct AxisMapping {
    pub(crate) inline_start: PhysSide,
    pub(crate) inline_end: PhysSide,
    pub(crate) block_start: PhysSide,
    pub(crate) block_end: PhysSide,
}

impl AxisMapping {
    #[inline]
    pub(crate) fn new(mode: WritingMode, dir: Direction) -> Self {
        let inline_start = inline_start_side(mode, dir);
        let block_start = block_start_side(mode);
        Self {
            inline_start,
            inline_end: inline_start.opposite(),
            block_start,
            block_end: block_start.opposite(),
        }
    }
}

/// Where an extent `extent` long that starts `position` from `side` lies in `container`.
#[inline]
pub(crate) fn offset_from_side(
    container: PhysicalSize,
    side: PhysSide,
    position: f32,
    extent: f32,
) -> f32 {
    match side {
        PhysSide::Left | PhysSide::Top => position,
        PhysSide::Right => container.width - position - extent,
        PhysSide::Bottom => container.height - position - extent,
    }
}

/// Which side of its axis an alignment names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AlignSide {
    Start,
    End,
}

impl AlignSide {
    /// The offset that places an extent `free` long on this side. `reverse` swaps the two.
    #[inline]
    pub(crate) fn offset(self, reverse: bool, free: f32) -> f32 {
        match (self, reverse) {
            (Self::Start, false) | (Self::End, true) => 0.0,
            (Self::Start, true) | (Self::End, false) => free,
        }
    }

    #[inline]
    pub(crate) fn opposite(self) -> Self {
        match self {
            Self::Start => Self::End,
            Self::End => Self::Start,
        }
    }
}

/// Which side of its axis `align` names, from the physical sides the container's and the item's
/// axes start on. `physical` says `left` and `right` name physical sides. `None` for `center`.
#[inline]
pub(crate) fn align_side(
    align: AlignValue,
    start: PhysSide,
    self_start: PhysSide,
    physical: bool,
) -> Option<AlignSide> {
    let side = match align {
        AlignValue::Center => return None,
        AlignValue::End | AlignValue::FlexEnd | AlignValue::LastBaseline => start.opposite(),
        AlignValue::SelfStart => self_start,
        AlignValue::SelfEnd => self_start.opposite(),
        AlignValue::Left if physical => PhysSide::Left,
        AlignValue::Right if physical => PhysSide::Right,
        AlignValue::Start
        | AlignValue::Baseline
        | AlignValue::Auto
        | AlignValue::Normal
        | AlignValue::Stretch
        | AlignValue::FlexStart
        | AlignValue::SpaceBetween
        | AlignValue::SpaceAround
        | AlignValue::SpaceEvenly
        | AlignValue::Left
        | AlignValue::Right => start,
    };
    Some(if side == start {
        AlignSide::Start
    } else {
        AlignSide::End
    })
}

/// The axes, writing modes and directions that one alignment reads.
#[derive(Clone, Copy)]
pub(crate) struct AxisCtx {
    pub(crate) is_inline: bool,
    pub(crate) reverse: bool,
    pub(crate) mode: WritingMode,
    pub(crate) dir: Direction,
    pub(crate) item_mode: WritingMode,
    pub(crate) item_dir: Direction,
}

impl AxisCtx {
    /// The physical side that the axis starts on.
    #[inline]
    pub(crate) fn axis_start(self) -> PhysSide {
        axis_start_side(self.is_inline, self.mode, self.dir)
    }

    /// The physical side that the item's own start edge touches.
    #[inline]
    pub(crate) fn self_start(self) -> PhysSide {
        self_start_side(self.axis_start(), self.item_mode, self.item_dir)
    }

    /// The side that `align` names, with a reversed line swapping its distribution values.
    #[inline]
    pub(crate) fn side(self, align: AlignValue) -> Option<AlignSide> {
        let start = self.axis_start();
        let side = align_side(align, start, self.self_start(), start.is_horizontal())?;
        let reversed = matches!(
            align,
            AlignValue::Normal
                | AlignValue::Stretch
                | AlignValue::FlexStart
                | AlignValue::FlexEnd
                | AlignValue::SpaceBetween
                | AlignValue::SpaceAround
                | AlignValue::SpaceEvenly
        );
        Some(if self.reverse && reversed {
            side.opposite()
        } else {
            side
        })
    }

    /// The offset of the side that `align` names, with the start side for a distribution value.
    #[inline]
    pub(crate) fn align_offset(self, align: AlignValue, free: f32) -> f32 {
        let side = self.side(align).unwrap_or(AlignSide::Start);
        side.offset(self.reverse, free)
    }

    #[inline]
    pub(crate) fn start_offset(self, free: f32) -> f32 {
        AlignSide::Start.offset(self.reverse, free)
    }
}

/// The alignment a box uses: its `own` value, the container's `items` value when `auto`. A
/// `replaced` box does not stretch under the default, so it starts instead.
#[inline]
pub(crate) fn effective(own: AlignValue, items: AlignValue, replaced: bool) -> AlignValue {
    let value = match own {
        AlignValue::Auto => items,
        other => other,
    };
    match value {
        AlignValue::Auto | AlignValue::Normal if replaced => AlignValue::Start,
        AlignValue::Auto | AlignValue::Normal => AlignValue::Stretch,
        other => other,
    }
}
