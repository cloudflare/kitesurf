// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Anchor positioning style types.
use super::length::LengthPctAuto;
use crate::sand_style::counter_styles::IdentName;

/// Which side of the anchor an `anchor()` function asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AnchorSide {
    Inside,
    Outside,
    Top,
    Right,
    Bottom,
    Left,
    Start,
    End,
    SelfStart,
    SelfEnd,
    Center,
    /// A percentage between the axis's start and end sides.
    Percent(f32),
}

/// Which size of the anchor an `anchor-size()` function asks for.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum AnchorSizeKind {
    /// No keyword: the axis of the property the function is used in.
    PropertyAxis,
    Width,
    Height,
    Block,
    Inline,
    SelfBlock,
    SelfInline,
}

/// What an `anchor()` or `anchor-size()` function reads from its anchor.
#[derive(Clone, Copy, Debug, PartialEq, Hash)]
pub enum AnchorFnKind {
    Side(AnchorSide),
    Size(AnchorSizeKind),
}

/// An `anchor()` or `anchor-size()` function kept for layout-time resolution.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct AnchorFn {
    /// The anchor name, or `None` for the default anchor of `position-anchor`.
    pub name: Option<IdentName>,
    pub kind: AnchorFnKind,
    /// The fallback length, or `None` when the property keeps its initial value.
    pub fallback: Option<LengthPctAuto>,
}

/// One axis of `position-area`: which track around the anchor the box spans.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum AreaTrack {
    Start,
    Center,
    End,
    SpanStart,
    SpanEnd,
    SpanAll,
}

/// `position-area` resolved to the two physical axes.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct AnchorArea {
    pub inline_track: AreaTrack,
    pub block_track: AreaTrack,
}

/// Anchor properties kept for layout-time resolution, out of line on [`BoxStyle`].
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct AnchorRare {
    /// Anchor functions of top, right, bottom, and left.
    pub insets: [Option<AnchorFn>; 4],
    /// Anchor functions of margin top, right, bottom, and left.
    pub margins: [Option<AnchorFn>; 4],
    /// Anchor functions of width and height.
    pub sizes: [Option<AnchorFn>; 2],
    /// The names this box is an anchor for.
    pub names: Box<[IdentName]>,
    /// The names `anchor-scope` scopes to this box's subtree.
    pub scope: Box<[IdentName]>,
    pub scope_all: bool,
    /// The `position-anchor` name, when it names one.
    pub default_anchor: Option<IdentName>,
    pub area: Option<AnchorArea>,
    pub justify_anchor_center: bool,
    pub align_anchor_center: bool,
}

impl AnchorRare {
    /// Whether the box is placed or sized by an anchor. One that only is an anchor, or limits who
    /// sees the ones in it, looks the same without that.
    pub fn refers_to_anchor(&self) -> bool {
        self.default_anchor.is_some()
            || self.insets.iter().any(Option::is_some)
            || self.margins.iter().any(Option::is_some)
            || self.sizes.iter().any(Option::is_some)
    }
}
