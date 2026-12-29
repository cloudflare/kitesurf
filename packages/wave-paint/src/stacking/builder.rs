// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The stacking walk builder: shared state, pending items and root setup.
use wave_dom::NodeId;
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::query::ScrollState;
use wave_layout::view::{LayoutView, Piece};

use crate::borders_shadows::CornerRadius;
use crate::box_styles::BoxStyles;

use super::fragments::FrameSpec;
use super::plan::ClipInfo;
use super::scratch::PlanScratch;
use super::style_cache::PlanStyleCache;

mod clip;
mod collect;
mod dom_scope;
mod emit;
mod frames;
mod origin;
mod style_facts;
mod visibility;

pub(super) use origin::sticky_offset_for;

#[derive(Clone, Copy)]
pub(super) struct PendingFragment {
    id: Piece,
    parent_id: Piece,
    parent_is_flex_or_grid: bool,
    parent_origin: PhysicalPoint,
    parent_scroll: PhysicalPoint,
    /// Clip that every child of the parent receives, already intersected with the parent's own.
    parent_clip: Option<ClipInfo>,
    clip_ancestor: Option<Piece>,
    ancestor_in_fixed: bool,
    ancestor_transformed: bool,
    group: Option<usize>,
    siblings_pushed: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct DomScope {
    fragment: Piece,
    node: Option<NodeId>,
}

pub(super) struct PlanBuilder<'a> {
    view: LayoutView<'a>,
    scroll: &'a ScrollState,
    viewport_clip: PhysicalRect,
    styles: Option<BoxStyles<'a>>,
    clip_radii: &'a dyn Fn(Piece) -> [CornerRadius; 4],
    root: Piece,
    root_origin: PhysicalPoint,
    root_scroll: PhysicalPoint,
    active_frames: Vec<FrameSpec>,
    head_path_scratch: Vec<Piece>,
    cache: Option<&'a mut PlanStyleCache>,
}

impl<'a> PlanBuilder<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        view: LayoutView<'a>,
        scroll: &'a ScrollState,
        viewport_clip: PhysicalRect,
        styles: Option<BoxStyles<'a>>,
        clip_radii: &'a dyn Fn(Piece) -> [CornerRadius; 4],
        root: Piece,
        root_origin: PhysicalPoint,
        root_scroll: PhysicalPoint,
        cache: Option<&'a mut PlanStyleCache>,
    ) -> Self {
        Self {
            view,
            scroll,
            viewport_clip,
            styles,
            clip_radii,
            root,
            root_origin,
            root_scroll,
            active_frames: Vec::new(),
            head_path_scratch: Vec::new(),
            cache,
        }
    }

    pub(super) fn prepare_root(&mut self, root: Piece, scratch: &mut PlanScratch) {
        let transformed = self.view.transform(root).is_some();
        let in_fixed = self.view.is_fixed_position(root);
        self.record_fragment(root, self.root_origin, None, in_fixed, transformed, scratch);
        let mut head = None;
        if self
            .legacy_clip_for(root, self.root_origin, scratch)
            .is_some()
        {
            head = Some(scratch.state.push_frame(FrameSpec::LegacyClip(root), head));
        }
        if self.view.is_stacking_context(root) {
            head = Some(scratch.state.push_frame(FrameSpec::Effect(root), head));
        }
        scratch.state.set_base_head(root, head);
    }

    fn record_fragment(
        &mut self,
        id: Piece,
        origin: PhysicalPoint,
        clip_ancestor: Option<Piece>,
        in_fixed: bool,
        transformed: bool,
        scratch: &mut PlanScratch,
    ) {
        scratch.state.record_origin(id, origin);
        scratch.state.set_clip_parent(id, clip_ancestor);
        scratch.state.set_flags(id, (in_fixed, transformed));
    }
}
