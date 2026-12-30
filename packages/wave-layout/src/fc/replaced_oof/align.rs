// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! How `justify-self` and `align-self` place a positioned box between its insets, or at its static
//! position.

use super::AxisInput;
use crate::context::OofStaticPosition;
use crate::fc::align::{align_side, start_side_from, AlignSide};
use crate::fc::anchor::Anchors;
use crate::geometry::WritingMode;
use crate::style_extract::{AlignValue, BoxStyle};

#[derive(Clone, Copy, Debug)]
pub(super) struct Alignment {
    value: AlignValue,
    is_safe: bool,
    is_unsafe: bool,
}

/// The side of a box that touches its static position.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Held {
    Start,
    Center,
    End,
}

/// The held sides on the inline and block axis of the block around the box.
fn held(style: &BoxStyle) -> [Held; 2] {
    let anchor = style.anchor_rare();
    let side = |value, is_safe, is_anchored| match value {
        _ if is_safe || is_anchored => Held::Start,
        AlignValue::Center => Held::Center,
        AlignValue::End | AlignValue::FlexEnd | AlignValue::SelfEnd => Held::End,
        _ => Held::Start,
    };
    [
        side(
            style.justify_self(),
            style.justify_self_safe(),
            anchor.is_some_and(|anchor| anchor.justify_anchor_center),
        ),
        side(
            style.align_self(),
            style.align_self_safe(),
            anchor.is_some_and(|anchor| anchor.align_anchor_center),
        ),
    ]
}

/// How far into the content box of the block around it a block-level box has its static position.
pub(in crate::fc) fn static_share(style: &BoxStyle) -> f32 {
    match held(style)[0] {
        Held::Start => 0.0,
        Held::Center => 0.5,
        Held::End => 1.0,
    }
}

/// Let the side that the alignment of the box names touch `position`, not its start side. `mode`
/// is that of the block around the box.
pub(crate) fn align_static(position: &mut OofStaticPosition, style: &BoxStyle, mode: WritingMode) {
    let [inline, block] = held(style);
    let (horizontal, vertical) = if mode.is_vertical() {
        (block, inline)
    } else {
        (inline, block)
    };
    match horizontal {
        Held::Start => {}
        Held::Center => position.x_center = Some(position.x),
        Held::End => position.x_end = !position.x_end,
    }
    match vertical {
        Held::Start => {}
        Held::Center => position.y_center = Some(position.y),
        Held::End => position.y_end = !position.y_end,
    }
}

/// Whether the start side of an axis is the right or bottom one.
#[derive(Clone, Copy, Debug)]
pub(super) struct Sides {
    pub container: bool,
    pub own: bool,
}

/// The alignment on a physical axis. `None` if the box stretches there or an anchor places it.
pub(super) fn between_insets(
    style: &BoxStyle,
    cb_mode: WritingMode,
    anchors: &Anchors,
    horizontal: bool,
) -> Option<Alignment> {
    let (value, is_safe, is_unsafe) = if cb_mode.is_vertical() == horizontal {
        (
            style.align_self(),
            style.align_self_safe(),
            style.align_self_unsafe(),
        )
    } else {
        (
            style.justify_self(),
            style.justify_self_safe(),
            style.justify_self_unsafe(),
        )
    };
    let is_default = matches!(
        value,
        AlignValue::Auto | AlignValue::Normal | AlignValue::Stretch
    );
    (!is_default && anchors.stretches(horizontal)).then_some(Alignment {
        value,
        is_safe,
        is_unsafe,
    })
}

impl Alignment {
    /// Where a margin box of `outer` starts. `None` without two insets or with an `auto` margin,
    /// which wins. A box too large for the room between the insets can use the containing block.
    pub fn start(
        self,
        input: &AxisInput,
        outer: f32,
        is_reversed: Sides,
        horizontal: bool,
    ) -> Option<f32> {
        let (start, end) = (input.insets[0]?, input.cb - input.insets[1]?);
        if input.margins.iter().any(Option::is_none) {
            return None;
        }
        let free = end - start - outer;
        if self.is_safe && free < 0.0 {
            return Some(start + if is_reversed.container { free } else { 0.0 });
        }
        let start_side = start_side_from(horizontal, is_reversed.container);
        let own_side = start_side_from(horizontal, is_reversed.own);
        let place = match align_side(self.value, start_side, own_side, horizontal) {
            None => start + free * 0.5,
            Some(side) => {
                // The physical end is the logical start when the container's start is that end.
                let at_end = (side == AlignSide::Start) == is_reversed.container;
                if at_end {
                    start + free
                } else {
                    start
                }
            }
        };
        if self.is_unsafe {
            return Some(place);
        }
        let (low, high) = (start.min(0.0), end.max(input.cb) - outer);
        Some(if is_reversed.container {
            place.max(low).min(high)
        } else {
            place.min(high).max(low)
        })
    }
}
