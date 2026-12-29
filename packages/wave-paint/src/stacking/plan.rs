// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Stacking plan output types: entries, clip info and scope markers.
use super::clip::intersect_corner_radii;
use super::rect::intersect_rect;
use crate::borders_shadows::CornerRadius;
use wave_dom::NodeId;
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::view::Piece;

/// Paint phase within one stacking context.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PaintPhase {
    /// Stacking context root and in-flow non-positioned block content.
    BackgroundAndBorders,
    /// Non-positioned floats.
    Floats,
    /// In-flow inline and line-box foreground.
    ForegroundAndLines,
    /// Positioned descendants and z-indexed stacking contexts.
    Positioned,
    /// Outlines painted last within their stacking context.
    Outline,
}

/// One piece scheduled in a stacking plan.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaintEntry {
    pub piece: Piece,
    pub abs_origin: PhysicalPoint,
    pub clip_rect: Option<PhysicalRect>,
    pub clip_radii: [CornerRadius; 4],
    pub phase: PaintPhase,
    pub z_index: i32,
    pub transformed: bool,
}

/// Effective clip inherited from overflow-clipping ancestors.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClipInfo {
    pub rect: PhysicalRect,
    pub radii: [CornerRadius; 4],
}

impl ClipInfo {
    pub(super) fn intersect(self, other: ClipInfo) -> Self {
        let rect = intersect_rect(self.rect, other.rect);
        let radii = intersect_corner_radii(self, other, rect);
        Self { rect, radii }
    }
}

/// Explicit effect and clip scope boundaries interleaved with paint entries.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScopeMarkerKind {
    BeginEffectScope {
        piece: Piece,
        abs_origin: PhysicalPoint,
        node_id: Option<NodeId>,
        border_rect: Option<PhysicalRect>,
    },
    EndEffectScope {
        piece: Piece,
    },
    BeginClip {
        piece: Piece,
        rect: PhysicalRect,
        radii: [CornerRadius; 4],
    },
    EndClip {
        piece: Piece,
    },
}

/// One scope boundary positioned before `entries[entry_index]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScopeMarker {
    pub entry_index: u32,
    pub kind: ScopeMarkerKind,
}

/// Ordered paint entries, scope markers, and culling count for a fragment tree.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StackingPlan {
    pub entries: Vec<PaintEntry>,
    pub scope_markers: Vec<ScopeMarker>,
    pub culled_count: u32,
}

impl StackingPlan {
    /// Empty the plan while retaining its buffers for the next frame.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.scope_markers.clear();
        self.culled_count = 0;
    }
}
