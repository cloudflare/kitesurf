// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Transforms and sticky offsets read from the sweep's records, beside the old answers.

use std::cell::OnceCell;

use smallvec::SmallVec;
use wave_dom::{Document, NodeId};

use super::read::{NodeIndex, RecordPiece, RecordView};
use super::record::{BlockRecord, RECORD_ANONYMOUS, RECORD_DEAD, RECORD_ISLAND};
use super::walk::Records;
use crate::fc::replaced_oof::{
    absolute_length, adjust_overconstrained_axis, resolve_length, resolved_border,
    resolved_padding, to_border_box,
};
use crate::fragment::StickyConstraint;
use crate::geometry::{Direction, PhysicalEdges, PhysicalPoint, PhysicalRect, PhysicalSize};
use crate::query::{
    self, axis_shift, conjugate_mat4_about, mat4_from_affine, mat4_identity, mat_mul,
    mat_translate, project_mat4_rect, resolve_sticky_inset, transform_about, transform_local_rect,
    ScrollState, StickyChain, IDENTITY,
};
use crate::style_extract::{
    mul_mat4, translate_mat4, BoxStyle, DisplayMode, OverflowMode, PositionKind,
};
use crate::FragmentId;

/// The content box of a border rect, inside its border and padding.
pub(super) fn content_of(
    outer: PhysicalRect,
    border: PhysicalEdges,
    padding: PhysicalEdges,
) -> PhysicalRect {
    query::rect(
        outer.x + border.left + padding.left,
        outer.y + border.top + padding.top,
        (outer.width - border.left - border.right - padding.left - padding.right).max(0.0),
        (outer.height - border.top - border.bottom - padding.top - padding.bottom).max(0.0),
    )
}

pub(super) fn physical_size(width: f32, height: f32) -> PhysicalSize {
    PhysicalSize { width, height }
}

fn clips_style(style: &BoxStyle) -> bool {
    style.overflow_x != OverflowMode::Visible
        || style.overflow_y != OverflowMode::Visible
        || style.clips_paint_contain()
}

#[derive(Clone, Copy)]
struct Rare {
    id: FragmentId,
    transform: Option<[f32; 6]>,
    origin: [f32; 2],
    perspective: Option<([f32; 16], [f32; 2])>,
    sticky: Option<StickyConstraint>,
}

/// Geometry and effects read from the sweep's records, with rare effects found from styles.
#[derive(Clone)]
pub(crate) struct RecordTransform<'a> {
    doc: &'a Document,
    view: RecordView<'a>,
    records: &'a Records,
    index: &'a NodeIndex,
    rare: OnceCell<Vec<Rare>>,
    root: Option<FragmentId>,
}

impl<'a> RecordTransform<'a> {
    pub(crate) fn new(
        doc: &'a Document,
        view: RecordView<'a>,
        records: &'a Records,
        index: &'a NodeIndex,
    ) -> Self {
        let root = view
            .root()
            .and_then(|piece| FragmentId::from_index(piece.0));
        Self {
            doc,
            view,
            records,
            index,
            rare: OnceCell::new(),
            root,
        }
    }

    fn build_rare(&self) -> Vec<Rare> {
        let mut rare = Vec::new();
        for (id, block) in self.records.blocks.live() {
            if block.flags & (RECORD_ISLAND | RECORD_ANONYMOUS) != 0 {
                continue;
            }
            let Some(style) = self.view.style(id) else {
                continue;
            };
            let sticky = style.position == PositionKind::Sticky;
            if !sticky && !style.has_transform() && !style.has_perspective() {
                continue;
            }
            let Some(fid) = FragmentId::from_index(id) else {
                continue;
            };
            style.resolve_deferred_transform(block.width, block.height);
            let transform = style.transform();
            let origin_pct = style.transform_origin_pct();
            let origin = transform.map_or([0.5, 0.5], |_| origin_pct);
            let perspective = style
                .transform_perspective()
                .map(|matrix| (matrix, origin_pct));
            let constraint = sticky.then(|| self.sticky_constraint(fid)).flatten();
            rare.push(Rare {
                id: fid,
                transform,
                origin,
                perspective,
                sticky: constraint,
            });
        }
        rare
    }

    fn rare_entries(&self) -> &[Rare] {
        self.rare.get_or_init(|| self.build_rare())
    }

    fn piece(&self, id: FragmentId) -> RecordPiece {
        RecordPiece(id.index())
    }

    fn id(&self, piece: RecordPiece) -> Option<FragmentId> {
        FragmentId::from_index(piece.0)
    }

    fn block(&self, id: FragmentId) -> Option<&'a BlockRecord> {
        let block = self.records.blocks.get(id.index())?;
        (block.flags & RECORD_DEAD == 0).then_some(block)
    }

    fn rare(&self, id: FragmentId) -> Option<&Rare> {
        let entries = self.rare_entries();
        entries
            .binary_search_by_key(&id, |entry| entry.id)
            .ok()
            .map(|index| &entries[index])
    }

    fn parent(&self, id: FragmentId) -> Option<FragmentId> {
        FragmentId::from_index(self.block(id)?.parent)
    }

    fn border_rect(&self, id: FragmentId) -> Option<PhysicalRect> {
        self.view
            .border_box(self.piece(id))
            .map(|rounded| rounded.0)
    }

    fn style(&self, id: FragmentId) -> Option<&BoxStyle> {
        self.view.style(id.index())
    }

    fn is_local_name(&self, id: FragmentId, name: &str) -> bool {
        self.block(id)
            .and_then(|block| self.doc.element(block.node))
            .is_some_and(|el| &*el.local_name == name)
    }

    fn transform_of_id(&self, id: FragmentId) -> Option<[f32; 6]> {
        self.rare(id).and_then(|entry| entry.transform)
    }

    fn transform_origin_id(&self, id: FragmentId) -> [f32; 2] {
        self.rare(id).map_or([0.5, 0.5], |entry| entry.origin)
    }

    fn perspective(&self, id: FragmentId) -> Option<([f32; 16], [f32; 2])> {
        self.rare(id).and_then(|entry| entry.perspective)
    }

    fn is_sticky_id(&self, id: FragmentId) -> bool {
        self.rare(id).is_some_and(|entry| entry.sticky.is_some())
    }

    fn constraint(&self, id: FragmentId) -> Option<StickyConstraint> {
        self.rare(id).and_then(|entry| entry.sticky)
    }

    fn clips_overflow(&self, id: FragmentId) -> bool {
        let Some(style) = self.style(id) else {
            return false;
        };
        if self.body_overflow_propagates(id) {
            style.clips_paint_contain() || style.has_contain_cb()
        } else {
            clips_style(style) || style.has_contain_cb()
        }
    }

    fn body_overflow_propagates(&self, id: FragmentId) -> bool {
        if !self.is_local_name(id, "body") {
            return false;
        }
        let Some(parent) = self.parent(id) else {
            return false;
        };
        if Some(parent) != self.root && !self.is_local_name(parent, "html") {
            return false;
        }
        self.style(parent).is_some_and(|style| {
            style.overflow_x == OverflowMode::Visible && style.overflow_y == OverflowMode::Visible
        })
    }

    fn is_fixed(&self, id: FragmentId) -> bool {
        self.style(id)
            .is_some_and(|style| style.position == PositionKind::Fixed)
    }

    fn is_table_part(&self, id: FragmentId) -> bool {
        self.style(id).is_some_and(|style| {
            matches!(
                style.display,
                DisplayMode::TableCell | DisplayMode::Table | DisplayMode::TableRow
            )
        })
    }

    /// The border and padding edges of a record, from one lookup.
    fn edges(&self, id: FragmentId) -> (PhysicalEdges, PhysicalEdges) {
        self.view.edges(self.piece(id)).map_or(
            (PhysicalEdges::default(), PhysicalEdges::default()),
            |edges| (edges.border, edges.padding),
        )
    }

    fn margin(&self, id: FragmentId) -> PhysicalEdges {
        self.view.margin(self.piece(id)).unwrap_or_default()
    }

    fn children(&self, id: FragmentId) -> SmallVec<[FragmentId; 4]> {
        let mut out = SmallVec::new();
        let Some(block) = self.records.blocks.get(id.index()) else {
            return out;
        };
        let end = block.end.max(id.index() + 1);
        let mut next = id.index() + 1;
        while next < end {
            let Some(child) = self.records.blocks.get(next) else {
                break;
            };
            if child.flags & RECORD_DEAD == 0 && child.parent == id.index() {
                if let Some(fid) = FragmentId::from_index(next) {
                    out.push(fid);
                }
            }
            next = child.end.max(next + 1);
        }
        out
    }

    fn node(&self, id: FragmentId) -> Option<NodeId> {
        self.block(id).map(|block| block.node)
    }

    fn layout_point(&self, id: FragmentId) -> Option<PhysicalPoint> {
        let origin = self.view.origin(self.piece(id))?;
        Some(query::point(origin.rounded.0, origin.rounded.1))
    }

    fn to_viewport_with<M: ViewportMatrix>(
        &self,
        id: FragmentId,
        scroll: Option<&ScrollState>,
        apply_sticky: bool,
    ) -> Option<(M, bool)> {
        let start = id;
        let mut m = M::identity();
        let mut current = Some(id);
        let mut fixed_below = false;
        let mut sticky: Option<StickyChain> = None;
        let mut saw_perspective = false;
        while let Some(id) = current {
            let border = self.border_rect(id)?;
            if self.is_fixed(id) {
                fixed_below = true;
            }
            m.apply(self, id, border, &mut saw_perspective);
            let shift = match scroll {
                Some(scroll) if apply_sticky && self.is_sticky_id(id) => {
                    if sticky.is_none() {
                        sticky = Some(self.sticky_chain(id, scroll)?);
                    }
                    sticky
                        .as_mut()
                        .and_then(|chain| chain.pop())
                        .map_or_else(PhysicalPoint::default, |(_, shift)| shift)
                }
                _ => PhysicalPoint::default(),
            };
            m.translate(border.x + shift.x, border.y + shift.y);
            if id == start && self.root == Some(id) && !fixed_below {
                m.scroll_translate(scroll, id);
            }
            current = self.parent(id);
            if let Some(parent) = current {
                if (self.clips_overflow(parent) || self.root == Some(parent)) && !fixed_below {
                    m.scroll_translate(scroll, parent);
                }
            }
        }
        Some((m, saw_perspective))
    }

    fn to_viewport(
        &self,
        id: FragmentId,
        scroll: Option<&ScrollState>,
        apply_sticky: bool,
    ) -> Option<[f32; 6]> {
        self.to_viewport_with::<[f32; 6]>(id, scroll, apply_sticky)
            .map(|(m, _)| m)
    }

    fn to_viewport_projective(
        &self,
        id: FragmentId,
        scroll: Option<&ScrollState>,
    ) -> Option<([f32; 16], bool)> {
        self.to_viewport_with::<[f32; 16]>(id, scroll, true)
    }

    fn for_rect(&self, id: FragmentId, scroll: Option<&ScrollState>) -> Option<RectTransform> {
        if !self.has_perspective() {
            return Some(RectTransform::Affine(self.to_viewport(id, scroll, true)?));
        }
        let (matrix, saw) = self.to_viewport_projective(id, scroll)?;
        if !saw {
            return Some(RectTransform::Affine(self.to_viewport(id, scroll, true)?));
        }
        Some(RectTransform::Projective(matrix))
    }

    fn has_perspective(&self) -> bool {
        self.rare_entries()
            .iter()
            .any(|entry| entry.perspective.is_some())
    }

    /// Whether any record carries a transform or perspective effect.
    pub(crate) fn has_any_transform(&self) -> bool {
        self.rare_entries()
            .iter()
            .any(|entry| entry.transform.is_some() || entry.perspective.is_some())
    }

    fn client_rect(
        &self,
        id: FragmentId,
        scroll: Option<&ScrollState>,
        local: PhysicalRect,
    ) -> Option<PhysicalRect> {
        match self.for_rect(id, scroll)? {
            RectTransform::Affine(matrix) => Some(transform_local_rect(matrix, local)),
            RectTransform::Projective(matrix) => project_mat4_rect(&matrix, local).or_else(|| {
                let matrix = self.to_viewport(id, scroll, true)?;
                Some(transform_local_rect(matrix, local))
            }),
        }
    }

    fn sticky_chain(&self, id: FragmentId, scroll: &ScrollState) -> Option<StickyChain> {
        let mut chain = StickyChain::new();
        for id in std::iter::successors(Some(id), |&id| self.parent(id)) {
            let _ = self.block(id)?;
            if self.is_sticky_id(id) {
                chain.push((id, PhysicalPoint::default()));
            }
        }
        chain.reverse();
        for index in 0..chain.len() {
            let (outer, inner) = chain.split_at_mut(index);
            let context = StickyContext { scroll, outer };
            let (id, offset) = &mut inner[0];
            *offset = self.resolve_sticky_offset(*id, context)?;
        }
        Some(chain)
    }

    fn sticky_layout_shift(
        &self,
        id: FragmentId,
        context: StickyContext<'_>,
        include_self: bool,
    ) -> Option<PhysicalPoint> {
        let mut outer = context.outer.iter().rev();
        let mut total = PhysicalPoint::default();
        let start = if include_self {
            Some(id)
        } else {
            self.parent(id)
        };
        for id in std::iter::successors(start, |&id| self.parent(id)) {
            let _ = self.block(id)?;
            if self.is_sticky_id(id) {
                let shift = outer.find(|(outer_id, _)| *outer_id == id).map_or_else(
                    || self.compute_sticky_offset(id, context.scroll),
                    |(_, shift)| *shift,
                );
                total.x += shift.x;
                total.y += shift.y;
            }
        }
        Some(total)
    }

    fn sticky_static_origin(
        &self,
        id: FragmentId,
        context: StickyContext<'_>,
    ) -> Option<PhysicalPoint> {
        let mut origin = self.layout_point(id)?;
        let shift = self.sticky_layout_shift(id, context, false)?;
        origin.x += shift.x;
        origin.y += shift.y;
        Some(origin)
    }

    fn is_ancestor(&self, id: FragmentId, candidate: FragmentId) -> bool {
        std::iter::successors(self.parent(id), |&id| self.parent(id)).any(|id| id == candidate)
    }

    fn axis_container(&self, id: FragmentId, stored: Option<FragmentId>) -> Option<FragmentId> {
        if let Some(stored) = stored {
            if stored == id || self.is_ancestor(id, stored) {
                return Some(stored);
            }
        }
        let mut current = self.parent(id);
        while let Some(id) = current {
            if self.clips_overflow(id) {
                return Some(id);
            }
            if self.is_fixed(id) {
                return self.root;
            }
            current = self.parent(id);
        }
        self.root
    }

    fn fixed_ancestor_before(&self, id: FragmentId, container: FragmentId) -> bool {
        std::iter::successors(self.parent(id), |&id| self.parent(id))
            .take_while(|&id| id != container)
            .any(|id| self.is_fixed(id))
    }

    fn axis_port(
        &self,
        id: FragmentId,
        container: FragmentId,
        context: StickyContext<'_>,
        horizontal: bool,
    ) -> Option<(f32, f32)> {
        let frame_rect = self.border_rect(container)?;
        let mut base = self.layout_point(container)?;
        if container != id {
            let shift = self
                .sticky_layout_shift(container, context, true)
                .unwrap_or_default();
            base.x += shift.x;
            base.y += shift.y;
        }
        let offset = if self.fixed_ancestor_before(id, container) {
            PhysicalPoint::default()
        } else {
            context.scroll.get(container)
        };
        let (base_axis, frame, offset_axis) = if horizontal {
            (base.x, frame_rect.width, offset.x)
        } else {
            (base.y, frame_rect.height, offset.y)
        };
        if self.root == Some(container) {
            return Some((offset_axis, self.viewport_axis(horizontal)));
        }
        let (border, padding) = self.edges(container);
        let padding = if self.clips_overflow(container) {
            padding
        } else {
            PhysicalEdges::default()
        };
        let (start_edge, end_edge, pad_start, pad_end) = if horizontal {
            (border.left, border.right, padding.left, padding.right)
        } else {
            (border.top, border.bottom, padding.top, padding.bottom)
        };
        let start = base_axis + start_edge + pad_start + offset_axis;
        let size = (frame - start_edge - end_edge - pad_start - pad_end).max(0.0);
        Some((start, size))
    }

    fn containing_block(
        &self,
        id: FragmentId,
        constraint: &StickyConstraint,
        context: StickyContext<'_>,
    ) -> Option<PhysicalRect> {
        let cb_id = if self.is_table_part(id) {
            constraint
                .containing_block_fragment
                .or_else(|| self.parent(id))
        } else {
            self.parent(id).or(constraint.containing_block_fragment)
        };
        let Some(cb_id) = cb_id else {
            return self.inset_by_margins(id, constraint.containing_block, context);
        };
        let frame = self.border_rect(cb_id)?;
        let base = self.layout_point(cb_id)?;
        let shift = self.sticky_layout_shift(cb_id, context, true)?;
        let border = query::rect(
            base.x + shift.x,
            base.y + shift.y,
            frame.width,
            frame.height,
        );
        let cb = if self.clips_overflow(cb_id) {
            self.scroll_content_rect(cb_id, border)?
        } else {
            let (edges, padding) = self.edges(cb_id);
            content_of(border, edges, padding)
        };
        self.inset_by_margins(id, cb, context)
    }

    fn inset_by_margins(
        &self,
        id: FragmentId,
        cb: PhysicalRect,
        context: StickyContext<'_>,
    ) -> Option<PhysicalRect> {
        let margin = self.margin(id);
        let base = self
            .layout_point(id)
            .unwrap_or_else(|| query::point(cb.x, cb.y));
        let ancestor = self
            .sticky_layout_shift(id, context, false)
            .unwrap_or_default();
        let origin = query::point(base.x + ancestor.x, base.y + ancestor.y);
        let rect = self.border_rect(id)?;
        let size = (rect.width, rect.height);
        let effective = |value: f32, distance: f32| {
            if distance < value {
                distance.max(0.0)
            } else {
                value
            }
        };
        let left = effective(margin.left, origin.x - margin.left - cb.x);
        let right = effective(
            margin.right,
            cb.x + cb.width - (origin.x + size.0 + margin.right),
        );
        let top = effective(margin.top, origin.y - margin.top - cb.y);
        let bottom = effective(
            margin.bottom,
            cb.y + cb.height - (origin.y + size.1 + margin.bottom),
        );
        Some(query::rect(
            cb.x + left,
            cb.y + top,
            (cb.width - left - right).max(0.0),
            (cb.height - top - bottom).max(0.0),
        ))
    }

    fn scroll_content_rect(&self, id: FragmentId, border: PhysicalRect) -> Option<PhysicalRect> {
        let (edges, padding) = self.edges(id);
        let scroll = self.scroll_overflow_of(id)?;
        let content = content_of(border, edges, padding);
        let overflow_w = if scroll.width > border.width {
            (scroll.width - padding.right - edges.left - padding.left).max(content.width)
        } else {
            content.width
        };
        let overflow_h = if scroll.height > border.height {
            (scroll.height - padding.bottom - edges.top - padding.top).max(content.height)
        } else {
            content.height
        };
        let (min_x, min_y) = self.child_min_origin(id)?;
        let origin_x = if min_x < 0.0 {
            border.x + min_x
        } else {
            content.x
        };
        let origin_y = if min_y < 0.0 {
            border.y + min_y
        } else {
            content.y
        };
        Some(query::rect(origin_x, origin_y, overflow_w, overflow_h))
    }

    fn child_min_origin(&self, id: FragmentId) -> Option<(f32, f32)> {
        let mut min_x = 0.0f32;
        let mut min_y = 0.0f32;
        for child in self.children(id) {
            let rect = self.border_rect(child)?;
            min_x = min_x.min(rect.x);
            min_y = min_y.min(rect.y);
        }
        Some((min_x, min_y))
    }

    /// The vertical and horizontal sticky containers that a constraint names.
    fn sticky_axes(
        &self,
        id: FragmentId,
        constraint: &StickyConstraint,
    ) -> (Option<FragmentId>, Option<FragmentId>) {
        let vertical = self.axis_container(id, constraint.scroll_container_fragment);
        let horizontal = if self.is_table_part(id) {
            vertical
        } else {
            self.axis_container(id, constraint.containing_block_fragment)
                .or(vertical)
        };
        (vertical, horizontal)
    }

    fn resolve_sticky_offset(
        &self,
        id: FragmentId,
        context: StickyContext<'_>,
    ) -> Option<PhysicalPoint> {
        let _ = self.block(id)?;
        let constraint = self.constraint(id)?;
        let static_origin = self.sticky_static_origin(id, context)?;
        let (vertical, horizontal) = self.sticky_axes(id, &constraint);
        let vertical = vertical?;
        let horizontal = horizontal.unwrap_or(vertical);
        let (port_y, port_h) = self.axis_port(id, vertical, context, false)?;
        let (port_x, port_w) = self.axis_port(id, horizontal, context, true)?;
        let cb = self
            .containing_block(id, &constraint, context)
            .unwrap_or(constraint.containing_block);
        let rect = self.border_rect(id)?;
        let dx = axis_shift(
            (
                static_origin.x,
                rect.width,
                constraint.left,
                constraint.right,
            ),
            (port_x, port_x + port_w),
            (cb.x, cb.x + cb.width),
        );
        let dy = axis_shift(
            (
                static_origin.y,
                rect.height,
                constraint.top,
                constraint.bottom,
            ),
            (port_y, port_y + port_h),
            (cb.y, cb.y + cb.height),
        );
        Some(query::point(dx, dy))
    }

    /// The offset of the innermost sticky box in the chain of id, if the chain resolves.
    fn innermost_sticky_offset(
        &self,
        id: FragmentId,
        scroll: &ScrollState,
    ) -> Option<PhysicalPoint> {
        let mut chain = self.sticky_chain(id, scroll)?;
        Some(
            chain
                .pop()
                .map_or_else(PhysicalPoint::default, |(_, offset)| offset),
        )
    }

    fn compute_sticky_offset(&self, id: FragmentId, scroll: &ScrollState) -> PhysicalPoint {
        if !self.is_sticky_id(id) {
            return PhysicalPoint::default();
        }
        self.innermost_sticky_offset(id, scroll).unwrap_or_default()
    }

    fn scroll_overflow_of(&self, id: FragmentId) -> Option<PhysicalSize> {
        let block = self.block(id)?;
        let style = self.style(id)?;
        let (width, height) = (block.width, block.height);
        let edges = self.view.edges(self.piece(id))?;
        let reverse_x = style.direction == Direction::Rtl;
        let scrolls = |mode: OverflowMode| {
            matches!(
                mode,
                OverflowMode::Hidden | OverflowMode::Scroll | OverflowMode::Auto
            )
        };
        let include_margins =
            scrolls(style.overflow_x) || scrolls(style.overflow_y) || style.has_contain_cb();
        let (pad_x, pad_y) = if self.body_overflow_propagates(id) {
            (0.0, 0.0)
        } else if reverse_x {
            (edges.padding.left, edges.padding.bottom)
        } else {
            (edges.padding.right, edges.padding.bottom)
        };
        let (mut max_x, mut max_y, mut min_x) = (0.0f32, 0.0f32, 0.0f32);
        for child in self.children(id) {
            let Some(child_block) = self.records.blocks.get(child.index()) else {
                continue;
            };
            let child_style = self.style(child)?;
            if child_style.position == PositionKind::Relative {
                return None;
            }
            let rect = child_block.rect();
            let mut size = (rect.width, rect.height);
            if !self.clips_overflow(child) {
                let scroll = self.scroll_overflow_of(child)?;
                size.0 = size.0.max(scroll.width);
                size.1 = size.1.max(scroll.height);
            }
            let margin = self.margin(child);
            let margin_x = if reverse_x { margin.left } else { margin.right };
            let margin_of = |m: f32| if include_margins { m } else { m.min(0.0) };
            let (px, py) = if include_margins {
                (pad_x, pad_y)
            } else {
                (0.0, 0.0)
            };
            size.0 = size.0.max(rect.width + margin_of(margin_x) + px);
            size.1 = size.1.max(rect.height + margin_of(margin.bottom) + py);
            if reverse_x {
                min_x = min_x.min(rect.x + rect.width - size.0);
            } else {
                max_x = max_x.max(rect.x + size.0);
            }
            max_y = max_y.max(rect.y + size.1);
        }
        Some(physical_size(
            max_x.max(width) - min_x.min(0.0),
            max_y.max(height),
        ))
    }

    fn ancestor_fragment(&self, id: FragmentId) -> Option<FragmentId> {
        for ancestor in std::iter::successors(self.parent(id), |&id| self.parent(id)) {
            let block = self.records.blocks.get(ancestor.index())?;
            if block.flags & RECORD_ANONYMOUS == 0 {
                return Some(ancestor);
            }
        }
        self.root
    }

    fn scroll_container_fragment(&self, id: FragmentId) -> Option<FragmentId> {
        let mut current = self.parent(id);
        while let Some(ancestor) = current {
            let style = self.style(ancestor)?;
            if clips_style(style) {
                return Some(ancestor);
            }
            let parent = self.parent(ancestor);
            current = self.containing_block_parent(parent, style);
        }
        self.root
    }

    fn containing_block_parent(
        &self,
        parent: Option<FragmentId>,
        style: &BoxStyle,
    ) -> Option<FragmentId> {
        match style.position {
            PositionKind::Fixed => self.nearest_cb_ancestor(parent, BoxStyle::is_fixed_cb),
            PositionKind::Absolute => self.nearest_cb_ancestor(parent, BoxStyle::is_abs_cb),
            _ => parent,
        }
    }

    fn nearest_cb_ancestor(
        &self,
        mut current: Option<FragmentId>,
        establishes: impl Fn(&BoxStyle) -> bool,
    ) -> Option<FragmentId> {
        while let Some(id) = current {
            if establishes(self.style(id)?) {
                return Some(id);
            }
            current = self.parent(id);
        }
        None
    }

    fn ancestor_scroll_container(
        &self,
        id: FragmentId,
        horizontal: bool,
    ) -> Option<(FragmentId, Option<FragmentId>)> {
        let mut current = self.parent(id);
        while let Some(ancestor) = current {
            let style = self.style(ancestor)?;
            let body_scrolls = style.overflow_x != OverflowMode::Visible
                || style.overflow_y != OverflowMode::Visible;
            if body_scrolls && self.body_overflow_propagates(ancestor) {
                let parent = self.parent(ancestor)?;
                return Some((parent, Some(parent)));
            }
            let overflow = if horizontal {
                style.overflow_x
            } else {
                style.overflow_y
            };
            if matches!(
                overflow,
                OverflowMode::Hidden | OverflowMode::Scroll | OverflowMode::Auto
            ) {
                return Some((ancestor, Some(ancestor)));
            }
            current = self.containing_block_parent(self.parent(ancestor), style);
        }
        None
    }

    fn styled_content_axis(&self, id: FragmentId, horizontal: bool) -> Option<f32> {
        let style = self.style(id)?;
        let padding = resolved_padding(style, None);
        let border = resolved_border(style);
        let (value, padding_extra, border_extra) = if horizontal {
            (
                absolute_length(style.width),
                padding.left + padding.right,
                border.left + border.right,
            )
        } else {
            (
                absolute_length(style.height),
                padding.top + padding.bottom,
                border.top + border.bottom,
            )
        };
        let value = value?;
        let border_box = to_border_box(
            value.max(0.0),
            padding_extra + border_extra,
            style.box_sizing,
        );
        Some((border_box - padding_extra - border_extra).max(0.0))
    }

    fn viewport_axis(&self, horizontal: bool) -> f32 {
        let viewport = self.doc.viewport();
        if horizontal {
            viewport.width
        } else {
            viewport.height
        }
    }

    fn content_axis(&self, id: FragmentId, horizontal: bool) -> Option<f32> {
        let rect = self.border_rect(id)?;
        let (border, padding) = self.edges(id);
        let content = content_of(rect, border, padding);
        Some(if horizontal {
            content.width
        } else {
            content.height
        })
    }

    /// The scrollport extent of one axis. styled_fallback lets the constraint fall back to the
    /// styled content size while raw insets keep the containing block size.
    fn scrollport_axis(
        &self,
        container_box: Option<(FragmentId, Option<FragmentId>)>,
        container: Option<FragmentId>,
        horizontal: bool,
        fallback: f32,
        styled_fallback: bool,
    ) -> Option<f32> {
        let viewport = self.viewport_axis(horizontal);
        if container_box.is_some_and(|(ancestor, _)| Some(ancestor) == self.root) {
            return Some(viewport);
        }
        let Some(scroll) = container else {
            if let Some((ancestor, _)) = container_box {
                return Some(
                    self.styled_content_axis(ancestor, horizontal)
                        .unwrap_or(fallback),
                );
            }
            return Some(if styled_fallback { viewport } else { fallback });
        };
        if Some(scroll) == self.root {
            return Some(viewport);
        }
        if !self.clips_overflow(scroll) {
            return Some(fallback);
        }
        let size = self.content_axis(scroll, horizontal)?;
        if size > 0.0 {
            return Some(size);
        }
        if styled_fallback {
            Some(
                self.styled_content_axis(scroll, horizontal)
                    .unwrap_or(fallback),
            )
        } else {
            Some(fallback)
        }
    }

    fn sticky_constraint(&self, id: FragmentId) -> Option<StickyConstraint> {
        let block = self.block(id)?;
        let style = self.style(id)?;
        let size = (block.width, block.height);
        let cb_fragment = self.ancestor_fragment(id);
        let cb_rect = cb_fragment
            .and_then(|cb| self.containing_block_rect(cb))
            .unwrap_or(query::rect(0.0, 0.0, size.0, size.1));
        let vertical_box = self.ancestor_scroll_container(id, false);
        let vertical = match vertical_box {
            Some((_, fragment)) => fragment,
            None => self
                .scroll_container_fragment(id)
                .filter(|&sc| Some(sc) != self.root),
        };
        let horizontal_box = self.ancestor_scroll_container(id, true).or(vertical_box);
        let horizontal = horizontal_box.and_then(|(_, frag)| frag).or(vertical);
        let cb_style = cb_fragment.and_then(|cb| self.style(cb));
        let (cb_mode, cb_dir) = cb_style.map_or((style.writing_mode, style.direction), |style| {
            (style.writing_mode, style.direction)
        });
        let port_h =
            self.scrollport_axis(vertical_box, vertical, false, cb_rect.height.max(0.0), true);
        let port_w = self.scrollport_axis(
            horizontal_box,
            horizontal,
            true,
            cb_rect.width.max(0.0),
            true,
        );
        let [top, right, bottom, left] = style.inset();
        let mut top = resolve_length(top, port_h);
        let mut bottom = resolve_length(bottom, port_h);
        let mut right = resolve_length(right, port_w);
        let mut left = resolve_length(left, port_w);
        let adjust = |first: &mut Option<f32>, second: &mut Option<f32>, port, axis, horizontal| {
            adjust_overconstrained_axis(first, second, port, axis, cb_mode, cb_dir, horizontal);
        };
        if vertical_box.is_some() || vertical.is_some() {
            adjust(&mut top, &mut bottom, port_h, size.1, false);
        }
        if horizontal_box.is_some() || horizontal.is_some() {
            adjust(&mut left, &mut right, port_w, size.0, true);
        }
        Some(StickyConstraint {
            top,
            right,
            bottom,
            left,
            containing_block: cb_rect,
            containing_block_fragment: horizontal,
            scroll_container_fragment: vertical,
        })
    }

    fn containing_block_rect(&self, id: FragmentId) -> Option<PhysicalRect> {
        let block = self.records.blocks.get(id.index())?;
        let border = self.edges(id).0;
        Some(query::rect(
            border.left,
            border.top,
            block.width - border.left - border.right,
            block.height - border.top - border.bottom,
        ))
    }

    fn sticky_fragment_for_node(&self, node: NodeId) -> Option<FragmentId> {
        self.index
            .get(self.records, node)
            .and_then(FragmentId::from_index)
            .filter(|&fid| self.is_sticky_id(fid))
            .or_else(|| {
                self.rare_entries().iter().find_map(|entry| {
                    let id = entry.id;
                    (entry.sticky.is_some() && self.node(id) == Some(node)).then_some(id)
                })
            })
    }

    pub(crate) fn sticky_raw_insets(
        &self,
        node: NodeId,
        _viewport: PhysicalSize,
    ) -> Option<[Option<f32>; 4]> {
        let id = self.sticky_fragment_for_node(node)?;
        let constraint = self.constraint(id)?;
        let style = self.style(id)?;
        let (vertical, horizontal) = self.sticky_axes(id, &constraint);
        let cb = constraint.containing_block;
        let port_w = self.scrollport_axis(None, horizontal, true, cb.width.max(0.0), false);
        let port_h = self.scrollport_axis(None, vertical, false, cb.height.max(0.0), false);
        let [top, right, bottom, left] = style.inset();
        Some([
            resolve_sticky_inset(top, port_h),
            resolve_sticky_inset(right, port_w),
            resolve_sticky_inset(bottom, port_h),
            resolve_sticky_inset(left, port_w),
        ])
    }

    fn refused(&self, piece: RecordPiece) -> bool {
        let Some(block) = self.records.blocks.get(piece.0) else {
            return true;
        };
        block.flags & (RECORD_DEAD | RECORD_ISLAND) != 0
    }

    fn live_id(&self, piece: RecordPiece) -> Option<FragmentId> {
        if self.refused(piece) {
            return None;
        }
        self.id(piece)
    }

    fn sticky_chain_shifts(
        &self,
        id: FragmentId,
        scroll: &ScrollState,
    ) -> Option<impl Iterator<Item = PhysicalPoint>> {
        let chain = self.sticky_chain(id, scroll)?;
        Some(chain.into_iter().rev().map(|(_, shift)| shift))
    }

    pub(crate) fn transform_of(&self, piece: RecordPiece) -> Option<[f32; 6]> {
        let id = self.live_id(piece)?;
        self.transform_of_id(id)
    }

    pub(crate) fn transform_origin_pct(&self, piece: RecordPiece) -> Option<[f32; 2]> {
        let id = self.live_id(piece)?;
        Some(self.transform_origin_id(id))
    }

    pub(crate) fn composed_transform(&self, piece: RecordPiece) -> Option<[f32; 6]> {
        let id = self.live_id(piece)?;
        self.to_viewport(id, None, false)
    }

    pub(crate) fn viewport_transform(
        &self,
        piece: RecordPiece,
        scroll: &ScrollState,
    ) -> Option<[f32; 6]> {
        let id = self.live_id(piece)?;
        self.to_viewport(id, Some(scroll), true)
    }

    /// Where the border box of id lands on the screen.
    fn border_client_rect(&self, id: FragmentId, scroll: &ScrollState) -> Option<PhysicalRect> {
        let rect = self.border_rect(id)?;
        let local = query::rect(0.0, 0.0, rect.width, rect.height);
        self.client_rect(id, Some(scroll), local)
    }

    pub(crate) fn absolute_border_rect(
        &self,
        piece: RecordPiece,
        scroll: &ScrollState,
    ) -> Option<PhysicalRect> {
        let id = self.live_id(piece)?;
        self.border_client_rect(id, scroll)
    }

    pub(crate) fn bounding_client_rect(
        &self,
        node: NodeId,
        scroll: &ScrollState,
    ) -> Option<PhysicalRect> {
        if self.doc.element(node).is_none() {
            return None;
        }
        let fid = self.live_id(RecordPiece(self.index.get(self.records, node)?))?;
        self.border_client_rect(fid, scroll)
    }

    pub(crate) fn is_sticky(&self, piece: RecordPiece) -> Option<bool> {
        let id = self.live_id(piece)?;
        Some(self.is_sticky_id(id))
    }

    pub(crate) fn sticky_offset(
        &self,
        piece: RecordPiece,
        scroll: &ScrollState,
    ) -> Option<PhysicalPoint> {
        let id = self.live_id(piece)?;
        if !self.is_sticky_id(id) {
            return Some(PhysicalPoint::default());
        }
        self.innermost_sticky_offset(id, scroll)
    }

    pub(crate) fn sticky_shift(
        &self,
        piece: RecordPiece,
        scroll: &ScrollState,
    ) -> Option<PhysicalPoint> {
        let id = self.live_id(piece)?;
        let mut shift = PhysicalPoint::default();
        for offset in self.sticky_chain_shifts(id, scroll)? {
            shift.x += offset.x;
            shift.y += offset.y;
        }
        Some(shift)
    }

    pub(crate) fn sticky_shifts(
        &self,
        piece: RecordPiece,
        scroll: &ScrollState,
    ) -> Option<Vec<PhysicalPoint>> {
        let id = self.live_id(piece)?;
        Some(self.sticky_chain_shifts(id, scroll)?.collect())
    }

    pub(crate) fn sticky_nodes(&self) -> Vec<(RecordPiece, Option<NodeId>)> {
        self.rare_entries()
            .iter()
            .filter(|entry| entry.sticky.is_some())
            .map(|entry| (self.piece(entry.id), self.node(entry.id)))
            .collect()
    }

    pub(crate) fn sticky_insets(&self, piece: RecordPiece) -> Option<[Option<f32>; 4]> {
        let id = self.live_id(piece)?;
        Some(constraint_insets(&self.constraint(id)?))
    }

    pub(crate) fn sticky_resolved_insets(&self, node: NodeId) -> Option<[Option<f32>; 4]> {
        let id = self.sticky_fragment_for_node(node)?;
        Some(constraint_insets(&self.constraint(id)?))
    }

    pub(crate) fn sticky_shift_for_node(
        &self,
        node: NodeId,
        scroll: &ScrollState,
    ) -> Option<PhysicalPoint> {
        let Some(id) = self.sticky_fragment_for_node(node) else {
            let record = self.index.get(self.records, node)?;
            self.live_id(RecordPiece(record))?;
            return Some(PhysicalPoint::default());
        };
        self.live_id(self.piece(id))?;
        Some(self.compute_sticky_offset(id, scroll))
    }
}

#[derive(Clone, Copy)]
struct StickyContext<'a> {
    scroll: &'a ScrollState,
    outer: &'a [(FragmentId, PhysicalPoint)],
}

fn constraint_insets(constraint: &StickyConstraint) -> [Option<f32>; 4] {
    [
        constraint.top,
        constraint.right,
        constraint.bottom,
        constraint.left,
    ]
}

#[derive(Clone, Copy)]
enum RectTransform {
    Affine([f32; 6]),
    Projective([f32; 16]),
}

trait ViewportMatrix: Copy {
    fn identity() -> Self;
    fn apply(
        &mut self,
        reader: &RecordTransform<'_>,
        id: FragmentId,
        border: PhysicalRect,
        saw_perspective: &mut bool,
    );
    fn translate(&mut self, x: f32, y: f32);
    fn scroll_translate(&mut self, scroll: Option<&ScrollState>, id: FragmentId);
}

impl ViewportMatrix for [f32; 6] {
    fn identity() -> Self {
        IDENTITY
    }

    fn apply(
        &mut self,
        reader: &RecordTransform<'_>,
        id: FragmentId,
        border: PhysicalRect,
        _saw_perspective: &mut bool,
    ) {
        let Some(transform) = reader.transform_of_id(id) else {
            return;
        };
        let origin = reader.transform_origin_id(id);
        let (ox, oy) = (border.width * origin[0], border.height * origin[1]);
        *self = mat_mul(transform_about(transform, ox, oy), *self);
    }

    fn translate(&mut self, x: f32, y: f32) {
        *self = mat_mul(mat_translate(x, y), *self);
    }

    fn scroll_translate(&mut self, scroll: Option<&ScrollState>, id: FragmentId) {
        let Some(scroll) = scroll else {
            return;
        };
        let offset = scroll.get(id);
        *self = mat_mul(mat_translate(-offset.x, -offset.y), *self);
    }
}

impl ViewportMatrix for [f32; 16] {
    fn identity() -> Self {
        mat4_identity()
    }

    fn apply(
        &mut self,
        reader: &RecordTransform<'_>,
        id: FragmentId,
        border: PhysicalRect,
        saw_perspective: &mut bool,
    ) {
        if let Some((matrix, origin)) = reader.perspective(id) {
            *saw_perspective = true;
            let (ox, oy) = (border.width * origin[0], border.height * origin[1]);
            let step = conjugate_mat4_about(&matrix, ox, oy);
            *self = mul_mat4(&step, self);
        } else if let Some(transform) = reader.transform_of_id(id) {
            let origin = reader.transform_origin_id(id);
            let (ox, oy) = (border.width * origin[0], border.height * origin[1]);
            let step = mat4_from_affine(transform_about(transform, ox, oy));
            *self = mul_mat4(&step, self);
        }
    }

    fn translate(&mut self, x: f32, y: f32) {
        *self = mul_mat4(&translate_mat4(x, y, 0.0), self);
    }

    fn scroll_translate(&mut self, scroll: Option<&ScrollState>, id: FragmentId) {
        let Some(scroll) = scroll else {
            return;
        };
        let offset = scroll.get(id);
        *self = mul_mat4(&translate_mat4(-offset.x, -offset.y, 0.0), self);
    }
}
