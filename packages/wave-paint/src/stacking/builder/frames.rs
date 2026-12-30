// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Frame chains, scope markers and outline scheduling for painted entries.
use wave_dom::NodeId;
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::view::{Piece, Rounded, ViewItem};

use crate::borders_shadows::CornerRadius;

use super::super::fragments::{FrameHead, FrameSpec};
use super::super::plan::{PaintEntry, PaintPhase, ScopeMarker, ScopeMarkerKind, StackingPlan};
use super::super::rect::union_rect;
use super::super::scratch::{PlanScratch, ScheduledOutline};
use super::PlanBuilder;

impl<'a> PlanBuilder<'a> {
    /// The frames around a fragment that the walk has reached. Most of a long page is out of view,
    /// so they are only worked out for what is painted.
    fn frame_head(&mut self, id: Piece, scratch: &mut PlanScratch) -> FrameHead {
        if let Some(head) = scratch.state.base_head(id) {
            return head;
        }
        let mut pending = std::mem::take(&mut self.head_path_scratch);
        pending.push(id);
        let mut current = self.view.parent(id);
        while let Some(piece) = current {
            if scratch.state.base_head(piece).is_some() {
                break;
            }
            pending.push(piece);
            current = self.view.parent(piece);
        }
        let mut head = None;
        for piece in pending.drain(..).rev() {
            head = self.build_base_frames(piece, scratch);
        }
        self.head_path_scratch = pending;
        head
    }

    fn build_base_frames(&mut self, child_id: Piece, scratch: &mut PlanScratch) -> FrameHead {
        if self.view.border_box(child_id).is_none() {
            return None;
        }
        let mut head = None;
        if let Some(parent_id) = self.view.parent(child_id) {
            head = scratch.state.base_head(parent_id).flatten();
            if self.view.clips_overflow(parent_id) {
                head = Some(scratch.state.push_frame(FrameSpec::Clip(parent_id), head));
            }
        }
        head = self.append_missing_dom_effects(child_id, head, scratch);
        let origin = scratch.state.origin(child_id).unwrap_or_default();
        if self.legacy_clip_for(child_id, origin, scratch).is_some() {
            head = Some(
                scratch
                    .state
                    .push_frame(FrameSpec::LegacyClip(child_id), head),
            );
        }
        if self.view.is_stacking_context(child_id) {
            head = Some(scratch.state.push_frame(FrameSpec::Effect(child_id), head));
        }
        scratch.state.set_base_head(child_id, head);
        head
    }

    fn append_missing_dom_effects(
        &mut self,
        child_id: Piece,
        mut head: Option<u32>,
        scratch: &mut PlanScratch,
    ) -> Option<u32> {
        if self.styles.is_none() || self.view.border_box(child_id).is_none() {
            return head;
        }
        if let Some(node) = self.view.node(child_id) {
            if self.parent_head_carries_dom_effects(node, child_id, scratch) {
                return head;
            }
        }
        // A pseudo-element's box is a child of its element, whose own effects reach it even
        // when its containing block, and so its parent fragment, is further out.
        let nearest = match self.view.node(child_id) {
            Some(node) => self.nearest_dom_scope_ancestor(node, scratch),
            None => self
                .pseudo_origin_for(child_id, &mut scratch.state)
                .and_then(|origin| {
                    self.dom_scope_for_node(origin, scratch)
                        .or_else(|| self.nearest_dom_scope_ancestor(origin, scratch))
                }),
        };
        scratch.dom_chain_scratch.clear();
        let mut current = nearest;
        while let Some(scope) = current {
            if scope.node.is_none() && scope.fragment == child_id {
                break;
            }
            scratch.dom_chain_scratch.push(scope);
            let scope_node = match scope.node {
                Some(node) => Some(node),
                None => self.view.node(scope.fragment),
            };
            current = scope_node.and_then(|node| self.nearest_dom_scope_ancestor(node, scratch));
        }
        let chain = std::mem::take(&mut scratch.dom_chain_scratch);
        for scope in chain.iter().rev().copied() {
            match scope.node {
                Some(node) => {
                    if !scratch.state.chain_has_dom_effect(head, node) {
                        let frame = FrameSpec::DomEffect {
                            fragment: scope.fragment,
                            node,
                            fallback: child_id,
                        };
                        head = Some(scratch.state.push_frame(frame, head));
                    }
                }
                None => {
                    if !scratch.state.chain_has_effect(head, scope.fragment) {
                        let frame = FrameSpec::Effect(scope.fragment);
                        head = Some(scratch.state.push_frame(frame, head));
                    }
                }
            }
        }
        scratch.dom_chain_scratch = chain;
        head
    }

    /// Whether the parent piece's base head already holds every scope the child's chain adds.
    /// Only a single-piece DOM parent built by `build_base_frames` can guarantee that.
    fn parent_head_carries_dom_effects(
        &mut self,
        node: NodeId,
        child_id: Piece,
        scratch: &mut PlanScratch,
    ) -> bool {
        let Some(parent_piece) = self.view.parent(child_id) else {
            return false;
        };
        if parent_piece == self.root || self.view.border_box(parent_piece).is_none() {
            return false;
        }
        let Some(parent_node) = self.view.node(parent_piece) else {
            return false;
        };
        let Some(doc) = self.styles.map(|styles| styles.doc) else {
            return false;
        };
        if doc.links(node).and_then(|links| links.parent) != Some(parent_node) {
            return false;
        }
        let mut own = self.view.own_pieces(parent_node);
        if own.next() != Some(parent_piece) || own.next().is_some() {
            return false;
        }
        if self.view.inline_pieces(parent_node).next().is_some() {
            return false;
        }
        if scratch.state.base_head(parent_piece).is_none() {
            return false;
        }
        match self.dom_scope_for_node(parent_node, scratch) {
            None => true,
            Some(scope) => scope.node.is_none() && scope.fragment == parent_piece,
        }
    }

    pub(super) fn push_paint_entry(
        &mut self,
        plan: &mut StackingPlan,
        entry: PaintEntry,
        scratch: &mut PlanScratch,
    ) -> FrameHead {
        let id = entry.piece;
        let head = self.frame_head(id, scratch);
        let extra_clip =
            entry.phase == PaintPhase::ForegroundAndLines && self.view.clips_overflow(id);
        self.push_paint_entry_with_head(plan, entry, head, extra_clip, scratch);
        head
    }

    fn push_paint_entry_with_head(
        &mut self,
        plan: &mut StackingPlan,
        entry: PaintEntry,
        head: Option<u32>,
        extra_clip: bool,
        scratch: &mut PlanScratch,
    ) {
        let id = entry.piece;
        scratch.state.materialize(head, &mut scratch.frames_scratch);
        let desired_len = scratch.frames_scratch.len() + usize::from(extra_clip);
        let common = self.common_frame_prefix(&scratch.frames_scratch, id, extra_clip, desired_len);
        while self.active_frames.len() > common {
            let Some(frame) = self.active_frames.pop() else {
                break;
            };
            self.emit_end_marker(plan, frame);
        }
        for index in common..desired_len {
            let frame = scratch
                .frames_scratch
                .get(index)
                .copied()
                .unwrap_or(FrameSpec::Clip(id));
            self.emit_begin_marker(plan, frame, scratch);
            self.active_frames.push(frame);
        }
        plan.entries.push(entry);
    }

    fn has_clip_path(&self, id: Piece) -> bool {
        use style::values::computed::basic_shape::ClipPath;
        self.styles
            .and_then(|styles| {
                styles.with_style(self.view, id, |cv| {
                    !matches!(cv.get_svg().clip_path, ClipPath::None)
                })
            })
            .unwrap_or(false)
    }

    pub(super) fn schedule_outline(
        &mut self,
        entry: &PaintEntry,
        head: FrameHead,
        scratch: &mut PlanScratch,
    ) {
        if entry.phase == PaintPhase::ForegroundAndLines {
            return;
        }
        let id = entry.piece;
        if self.view.border_box(id).is_none() {
            return;
        }
        if !self.has_outline(id, &mut scratch.state) {
            return;
        }
        let mut outline = *entry;
        outline.phase = PaintPhase::Outline;
        let base_head = if self.has_clip_path(id) {
            scratch.state.head_without_own_effect(head, id)
        } else {
            head
        };
        scratch.outline_entries.push(ScheduledOutline {
            entry: outline,
            base_head,
        });
    }

    pub(super) fn flush_outlines(
        &mut self,
        plan: &mut StackingPlan,
        scratch: &mut PlanScratch,
        base: usize,
    ) {
        if base > scratch.outline_entries.len() {
            return;
        }
        let end = scratch.outline_entries.len();
        let mut index = base;
        while index < end {
            let outline = scratch.outline_entries[index];
            self.push_paint_entry_with_head(plan, outline.entry, outline.base_head, false, scratch);
            index += 1;
        }
        scratch.outline_entries.truncate(base);
    }

    fn inline_decoration_bounds(
        &self,
        piece: Piece,
        origin: PhysicalPoint,
        node: NodeId,
    ) -> Option<PhysicalRect> {
        let mut bounds: Option<PhysicalRect> = None;
        for line in self.view.lines(piece) {
            for item in line.items() {
                let ViewItem::Decoration {
                    node: Some(id),
                    rect: local,
                    margin_offset_x,
                    ..
                } = item
                else {
                    continue;
                };
                if id != node {
                    continue;
                }
                let segment = PhysicalRect {
                    x: origin.x + local.x + margin_offset_x,
                    y: origin.y + local.y,
                    width: local.width,
                    height: local.height,
                };
                bounds = Some(match bounds {
                    Some(existing) => union_rect(existing, segment),
                    None => segment,
                });
            }
        }
        bounds
    }

    fn common_frame_prefix(
        &self,
        base: &[FrameSpec],
        id: Piece,
        extra_clip: bool,
        desired_len: usize,
    ) -> usize {
        let mut common = 0;
        while common < self.active_frames.len() && common < desired_len {
            let desired = match base.get(common) {
                Some(frame) => *frame,
                None if extra_clip => FrameSpec::Clip(id),
                None => break,
            };
            if self.active_frames.get(common) != Some(&desired) {
                break;
            }
            common += 1;
        }
        common
    }

    fn emit_begin_marker(
        &mut self,
        plan: &mut StackingPlan,
        frame: FrameSpec,
        scratch: &mut PlanScratch,
    ) {
        let entry_index = plan.entries.len() as u32;
        let kind = match frame {
            FrameSpec::Effect(fragment_id) => {
                let abs_origin = self.origin_for(fragment_id, scratch);
                ScopeMarkerKind::BeginEffectScope {
                    piece: fragment_id,
                    abs_origin,
                    node_id: None,
                    border_rect: None,
                }
            }
            FrameSpec::DomEffect {
                fragment,
                node,
                fallback,
            } => {
                let abs_origin = self.origin_for(fragment, scratch);
                let border_rect = self
                    .inline_decoration_bounds(fragment, abs_origin, node)
                    .or_else(|| {
                        let fallback_origin = self.origin_for(fallback, scratch);
                        self.view
                            .border_box(fallback)
                            .map(|Rounded(border)| PhysicalRect {
                                x: fallback_origin.x,
                                y: fallback_origin.y,
                                width: border.width,
                                height: border.height,
                            })
                    })
                    .map(PhysicalRect::pixel_snapped);
                ScopeMarkerKind::BeginEffectScope {
                    piece: fragment,
                    abs_origin,
                    node_id: Some(node),
                    border_rect,
                }
            }
            FrameSpec::Clip(fragment_id) => {
                let origin = self.origin_for(fragment_id, scratch);
                let index = self.clip_info_for(fragment_id, origin, scratch);
                let info = scratch.state.clip_at(index).unwrap_or_default();
                ScopeMarkerKind::BeginClip {
                    piece: fragment_id,
                    rect: info.rect,
                    radii: info.radii,
                }
            }
            FrameSpec::LegacyClip(fragment_id) => {
                let origin = self.origin_for(fragment_id, scratch);
                let legacy = self.legacy_clip_for(fragment_id, origin, scratch);
                let rect = match legacy {
                    Some(rect) => rect,
                    None => {
                        let index = self.clip_info_for(fragment_id, origin, scratch);
                        scratch.state.clip_rect(index).unwrap_or_default()
                    }
                };
                ScopeMarkerKind::BeginClip {
                    piece: fragment_id,
                    rect,
                    radii: [CornerRadius::ZERO; 4],
                }
            }
        };
        plan.scope_markers.push(ScopeMarker { entry_index, kind });
    }

    fn emit_end_marker(&mut self, plan: &mut StackingPlan, frame: FrameSpec) {
        let entry_index = plan.entries.len() as u32;
        let kind = match frame {
            FrameSpec::Effect(fragment_id)
            | FrameSpec::DomEffect {
                fragment: fragment_id,
                ..
            } => ScopeMarkerKind::EndEffectScope { piece: fragment_id },
            FrameSpec::Clip(fragment_id) | FrameSpec::LegacyClip(fragment_id) => {
                ScopeMarkerKind::EndClip { piece: fragment_id }
            }
        };
        plan.scope_markers.push(ScopeMarker { entry_index, kind });
    }

    pub(in crate::stacking) fn finish_scopes(&mut self, plan: &mut StackingPlan) {
        while let Some(frame) = self.active_frames.pop() {
            self.emit_end_marker(plan, frame);
        }
    }
}
