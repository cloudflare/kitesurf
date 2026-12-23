// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! How `justify-self` and `align-self` place a positioned box between its insets.

use super::AxisInput;
use crate::fc::anchor::Anchors;
use crate::geometry::WritingMode;
use crate::style_extract::{AlignValue, BoxStyle};

#[derive(Clone, Copy, Debug)]
pub(super) struct Alignment {
    value: AlignValue,
    is_safe: bool,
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
    let (value, is_safe) = if cb_mode.is_vertical() == horizontal {
        (style.align_self, style.align_self_safe())
    } else {
        (style.justify_self, style.justify_self_safe())
    };
    let is_default = matches!(
        value,
        AlignValue::Auto | AlignValue::Normal | AlignValue::Stretch
    );
    (!is_default && anchors.stretches(horizontal)).then_some(Alignment { value, is_safe })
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
        let is_at_end = match self.value {
            AlignValue::Center => None,
            AlignValue::End | AlignValue::FlexEnd | AlignValue::LastBaseline => {
                Some(!is_reversed.container)
            }
            AlignValue::SelfStart => Some(is_reversed.own),
            AlignValue::SelfEnd => Some(!is_reversed.own),
            AlignValue::Left if horizontal => Some(false),
            AlignValue::Right if horizontal => Some(true),
            _ => Some(is_reversed.container),
        };
        let place = match is_at_end {
            None => start + free * 0.5,
            Some(true) => start + free,
            Some(false) => start,
        };
        let (low, high) = (start.min(0.0), end.max(input.cb) - outer);
        Some(if is_reversed.container {
            place.max(low).min(high)
        } else {
            place.min(high).max(low)
        })
    }
}
