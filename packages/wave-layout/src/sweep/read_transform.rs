// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Transforms and sticky offsets read from the sweep's records, beside the old answers.

use smallvec::SmallVec;
use wave_dom::{Document, NodeId};

use super::read::{NodeIndex, RecordPiece, RecordView};
use super::record::{BlockRecord, NO_RECORD, RECORD_ANONYMOUS, RECORD_DEAD, RECORD_ISLAND};
use super::walk::Records;
use crate::fc::replaced_oof::{
    absolute_length, adjust_overconstrained_axis, resolve_length, resolved_border,
    resolved_padding, to_border_box,
};
use crate::fragment::StickyConstraint;
use crate::geometry::{Direction, PhysicalEdges, PhysicalPoint, PhysicalRect, PhysicalSize};
use crate::query::{
    axis_shift, conjugate_mat4_about, mat4_from_affine, mat4_identity, mat_mul, mat_translate,
    project_mat4_rect, resolve_sticky_inset, transform_about, transform_local_rect, ScrollState,
    StickyChain, IDENTITY,
};
use crate::style_extract::{
    mul_mat4, translate_mat4, BoxStyle, DisplayMode, OverflowMode, PositionKind,
};
use crate::FragmentId;

/// The content box of a border rect, inside its border and padding.
fn content_of(rect: PhysicalRect, border: PhysicalEdges, padding: PhysicalEdges) -> PhysicalRect {
    PhysicalRect {
        x: rect.x + border.left + padding.left,
        y: rect.y + border.top + padding.top,
        width: (rect.width - border.left - border.right - padding.left - padding.right).max(0.0),
        height: (rect.height - border.top - border.bottom - padding.top - padding.bottom).max(0.0),
    }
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
    rare: Vec<Rare>,
    root: Option<FragmentId>,
}

impl<'a> RecordTransform<'a> {
    pub(crate) fn new(
        doc: &'a Document,
        view: RecordView<'a>,
        records: &'a Records,
        index: &'a NodeIndex,
    ) -> Self {
        let root = records
            .blocks
            .live()
            .find(|(_, block)| block.parent == NO_RECORD)
            .and_then(|(id, _)| FragmentId::from_index(id));
        let mut out = Self {
            doc,
            view,
            records,
            index,
            rare: Vec::new(),
            root,
        };
        out.build_rare();
        out
    }

    fn build_rare(&mut self) {
        let mut rare = Vec::new();
        for (id, block) in self.records.blocks.live() {
            if block.flags & (RECORD_ISLAND | RECORD_ANONYMOUS) != 0 {
                continue;
            }
            let Some(style) = self.view.style(id) else {
                continue;
            };
            let sticky = style.position == PositionKind::Sticky;
            let transformed = style.has_transform() || style.has_perspective();
            if !sticky && !transformed {
                continue;
            }
            let Some(fid) = FragmentId::from_index(id) else {
                continue;
            };
            style.resolve_deferred_transform(block.width, block.height);
            let transform = style.transform();
            let origin_pct = style.transform_origin_pct();
            let origin = if transform.is_some() {
                origin_pct
            } else {
                [0.5, 0.5]
            };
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
        self.rare = rare;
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
        self.rare
            .binary_search_by_key(&id, |entry| entry.id)
            .ok()
            .map(|index| &self.rare[index])
    }

    fn parent(&self, id: FragmentId) -> Option<FragmentId> {
        let block = self.block(id)?;
        (block.parent != NO_RECORD)
            .then(|| FragmentId::from_index(block.parent))
            .flatten()
    }

    fn border_rect(&self, id: FragmentId) -> Option<PhysicalRect> {
        self.view.border_box(self.piece(id)).map(|rounded| rounded.0)
    }

    fn style(&self, id: FragmentId) -> Option<&BoxStyle> {
        self.view.style(id.index())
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
            style.overflow_x != OverflowMode::Visible
                || style.overflow_y != OverflowMode::Visible
                || style.clips_paint_contain()
                || style.has_contain_cb()
        }
    }

    fn body_overflow_propagates(&self, id: FragmentId) -> bool {
        let Some(block) = self.block(id) else {
            return false;
        };
        let Some(el) = self.doc.element(block.node) else {
            return false;
        };
        if &*el.local_name != "body" {
            return false;
        }
        let Some(parent) = self.parent(id) else {
            return false;
        };
        let parent_is_root = Some(parent) == self.root
            || self
                .block(parent)
                .and_then(|block| self.doc.element(block.node))
                .is_some_and(|el| &*el.local_name == "html");
        if !parent_is_root {
            return false;
        }
        self.style(parent).is_some_and(|style| {
            style.overflow_x == OverflowMode::Visible
                && style.overflow_y == OverflowMode::Visible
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

    fn border(&self, id: FragmentId) -> PhysicalEdges {
        self.edges(id).0
    }

    fn margin(&self, id: FragmentId) -> PhysicalEdges {
        self.view
            .margin(self.piece(id))
            .unwrap_or_default()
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
            let child_end = child.end.max(next + 1);
            if child.flags & RECORD_DEAD == 0 && child.parent == id.index() {
                if let Some(fid) = FragmentId::from_index(next) {
                    out.push(fid);
                }
            }
            next = child_end;
        }
        out
    }

    fn node(&self, id: FragmentId) -> Option<NodeId> {
        self.block(id).map(|block| block.node)
    }

    fn layout_point(&self, id: FragmentId) -> Option<PhysicalPoint> {
        let origin = self.view.origin(self.piece(id))?;
        Some(PhysicalPoint {
            x: origin.rounded.0,
            y: origin.rounded.1,
        })
    }

    fn apply_transform(&self, id: FragmentId, border: PhysicalRect, m: [f32; 6]) -> [f32; 6] {
        let Some(transform) = self.transform_of_id(id) else {
            return m;
        };
        let origin = self.transform_origin_id(id);
        let ox = border.width * origin[0];
        let oy = border.height * origin[1];
        mat_mul(transform_about(transform, ox, oy), m)
    }

    fn to_viewport(&self, id: FragmentId, scroll: Option<&ScrollState>, apply_sticky: bool) -> Option<[f32; 6]> {
        let start = id;
        let mut m = IDENTITY;
        let mut current = Some(id);
        let mut fixed_below = false;
        let mut sticky: Option<StickyChain> = None;
        while let Some(id) = current {
            let border = self.border_rect(id)?;
            if self.is_fixed(id) {
                fixed_below = true;
            }
            m = self.apply_transform(id, border, m);
            let shift = match scroll {
                Some(scroll) if apply_sticky && self.is_sticky_id(id) => {
                    self.next_sticky_shift(id, scroll, &mut sticky)?
                }
                _ => PhysicalPoint::default(),
            };
            m = mat_mul(mat_translate(border.x + shift.x, border.y + shift.y), m);
            if id == start && self.root == Some(id) && !fixed_below {
                m = self.scroll_translate(m, scroll, id);
            }
            current = self.parent(id);
            if let Some(parent) = current {
                if (self.clips_overflow(parent) || self.root == Some(parent)) && !fixed_below {
                    m = self.scroll_translate(m, scroll, parent);
                }
            }
        }
        Some(m)
    }

    fn scroll_translate(&self, m: [f32; 6], scroll: Option<&ScrollState>, id: FragmentId) -> [f32; 6] {
        let Some(scroll) = scroll else {
            return m;
        };
        let offset = scroll.get(id);
        mat_mul(mat_translate(-offset.x, -offset.y), m)
    }

    fn to_viewport_projective(
        &self,
        id: FragmentId,
        scroll: Option<&ScrollState>,
    ) -> Option<([f32; 16], bool)> {
        let start = id;
        let mut m = mat4_identity();
        let mut current = Some(id);
        let mut fixed_below = false;
        let mut sticky: Option<StickyChain> = None;
        let mut saw_perspective = false;
        while let Some(id) = current {
            let border = self.border_rect(id)?;
            if self.is_fixed(id) {
                fixed_below = true;
            }
            if let Some((matrix, origin)) = self.perspective(id) {
                saw_perspective = true;
                let ox = border.width * origin[0];
                let oy = border.height * origin[1];
                let step = conjugate_mat4_about(&matrix, ox, oy);
                m = mul_mat4(&step, &m);
            } else if let Some(transform) = self.transform_of_id(id) {
                let origin = self.transform_origin_id(id);
                let ox = border.width * origin[0];
                let oy = border.height * origin[1];
                let step = mat4_from_affine(transform_about(transform, ox, oy));
                m = mul_mat4(&step, &m);
            }
            let shift = match scroll {
                Some(scroll) if self.is_sticky_id(id) => {
                    self.next_sticky_shift(id, scroll, &mut sticky)?
                }
                _ => PhysicalPoint::default(),
            };
            m = mul_mat4(
                &translate_mat4(border.x + shift.x, border.y + shift.y, 0.0),
                &m,
            );
            if id == start && self.root == Some(id) && !fixed_below {
                m = self.scroll_translate_projective(m, scroll, id);
            }
            current = self.parent(id);
            if let Some(parent) = current {
                if (self.clips_overflow(parent) || self.root == Some(parent)) && !fixed_below {
                    m = self.scroll_translate_projective(m, scroll, parent);
                }
            }
        }
        Some((m, saw_perspective))
    }

    fn scroll_translate_projective(
        &self,
        m: [f32; 16],
        scroll: Option<&ScrollState>,
        id: FragmentId,
    ) -> [f32; 16] {
        let Some(scroll) = scroll else {
            return m;
        };
        let offset = scroll.get(id);
        mul_mat4(&translate_mat4(-offset.x, -offset.y, 0.0), &m)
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
        self.rare.iter().any(|entry| entry.perspective.is_some())
    }

    fn client_rect(&self, id: FragmentId, scroll: Option<&ScrollState>, local: PhysicalRect) -> Option<PhysicalRect> {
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
        let mut current = Some(id);
        while let Some(id) = current {
            let _ = self.block(id)?;
            if self.is_sticky_id(id) {
                chain.push((id, PhysicalPoint::default()));
            }
            current = self.parent(id);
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

    fn next_sticky_shift(
        &self,
        id: FragmentId,
        scroll: &ScrollState,
        chain: &mut Option<StickyChain>,
    ) -> Option<PhysicalPoint> {
        if chain.is_none() {
            *chain = Some(self.sticky_chain(id, scroll)?);
        }
        let shift = chain
            .as_mut()
            .and_then(|chain| chain.pop())
            .map_or_else(PhysicalPoint::default, |(_, shift)| shift);
        Some(shift)
    }

    fn sticky_layout_shift(
        &self,
        id: FragmentId,
        context: StickyContext<'_>,
        include_self: bool,
    ) -> Option<PhysicalPoint> {
        let mut outer = context.outer.iter().rev();
        let mut total = PhysicalPoint::default();
        let mut current = if include_self {
            Some(id)
        } else {
            self.parent(id)
        };
        while let Some(id) = current {
            let _ = self.block(id)?;
            if self.is_sticky_id(id) {
                let known = outer.find(|(outer_id, _)| *outer_id == id);
                let shift = match known {
                    Some((_, shift)) => *shift,
                    None => self.compute_sticky_offset(id, context.scroll),
                };
                total.x += shift.x;
                total.y += shift.y;
            }
            current = self.parent(id);
        }
        Some(total)
    }

    fn sticky_static_origin(&self, id: FragmentId, context: StickyContext<'_>) -> Option<PhysicalPoint> {
        let mut origin = self.layout_point(id)?;
        let shift = self.sticky_layout_shift(id, context, false)?;
        origin.x += shift.x;
        origin.y += shift.y;
        Some(origin)
    }

    fn is_ancestor(&self, id: FragmentId, candidate: FragmentId) -> bool {
        let mut current = self.parent(id);
        while let Some(next) = current {
            if next == candidate {
                return true;
            }
            current = self.parent(next);
        }
        false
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
        let mut current = self.parent(id);
        while let Some(id) = current {
            if id == container {
                return false;
            }
            if self.is_fixed(id) {
                return true;
            }
            current = self.parent(id);
        }
        false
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
            let shift = self.sticky_layout_shift(container, context, true).unwrap_or_default();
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
            let viewport = self.doc.viewport();
            let size = if horizontal {
                viewport.width
            } else {
                viewport.height
            };
            return Some((offset_axis, size));
        }
        let (border, padding) = self.edges(container);
        let padding = if self.root != Some(container) && self.clips_overflow(container) {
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
            constraint.containing_block_fragment.or_else(|| self.parent(id))
        } else {
            self.parent(id).or(constraint.containing_block_fragment)
        };
        let Some(cb_id) = cb_id else {
            return self.inset_by_margins(id, constraint.containing_block, context);
        };
        let frame = self.border_rect(cb_id)?;
        let base = self.layout_point(cb_id)?;
        let shift = self.sticky_layout_shift(cb_id, context, true)?;
        let border = PhysicalRect {
            x: base.x + shift.x,
            y: base.y + shift.y,
            width: frame.width,
            height: frame.height,
        };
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
        let base = self.layout_point(id).unwrap_or_else(|| PhysicalPoint { x: cb.x, y: cb.y });
        let ancestor = self.sticky_layout_shift(id, context, false).unwrap_or_default();
        let origin = PhysicalPoint {
            x: base.x + ancestor.x,
            y: base.y + ancestor.y,
        };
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
        let right = effective(margin.right, cb.x + cb.width - (origin.x + size.0 + margin.right));
        let top = effective(margin.top, origin.y - margin.top - cb.y);
        let bottom = effective(margin.bottom, cb.y + cb.height - (origin.y + size.1 + margin.bottom));
        Some(PhysicalRect {
            x: cb.x + left,
            y: cb.y + top,
            width: (cb.width - left - right).max(0.0),
            height: (cb.height - top - bottom).max(0.0),
        })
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
        Some(PhysicalRect {
            x: origin_x,
            y: origin_y,
            width: overflow_w,
            height: overflow_h,
        })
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
            (static_origin.x, rect.width, constraint.left, constraint.right),
            (port_x, port_x + port_w),
            (cb.x, cb.x + cb.width),
        );
        let dy = axis_shift(
            (static_origin.y, rect.height, constraint.top, constraint.bottom),
            (port_y, port_y + port_h),
            (cb.y, cb.y + cb.height),
        );
        Some(PhysicalPoint { x: dx, y: dy })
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
        let reverse_y = false;
        let scrolls = |mode: OverflowMode| {
            matches!(mode, OverflowMode::Hidden | OverflowMode::Scroll | OverflowMode::Auto)
        };
        let include_margins = scrolls(style.overflow_x)
            || scrolls(style.overflow_y)
            || style.has_contain_cb();
        let (pad_x, pad_y) = if self.body_overflow_propagates(id) {
            (0.0, 0.0)
        } else if reverse_x {
            (edges.padding.left, edges.padding.bottom)
        } else {
            (edges.padding.right, edges.padding.bottom)
        };
        let mut max_x = 0.0f32;
        let mut max_y = 0.0f32;
        let mut min_x = 0.0f32;
        let mut min_y = 0.0f32;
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
            let margin_y = if reverse_y { margin.top } else { margin.bottom };
            let margin_of = |m: f32| if include_margins { m } else { m.min(0.0) };
            let (px, py) = if include_margins { (pad_x, pad_y) } else { (0.0, 0.0) };
            size.0 = size.0.max(rect.width + margin_of(margin_x) + px);
            size.1 = size.1.max(rect.height + margin_of(margin_y) + py);
            if reverse_x {
                min_x = min_x.min(rect.x + rect.width - size.0);
            } else {
                max_x = max_x.max(rect.x + size.0);
            }
            if reverse_y {
                min_y = min_y.min(rect.y + rect.height - size.1);
            } else {
                max_y = max_y.max(rect.y + size.1);
            }
        }
        Some(PhysicalSize {
            width: max_x.max(width) - min_x.min(0.0),
            height: max_y.max(height) - min_y.min(0.0),
        })
    }

    fn ancestor_fragment(&self, id: FragmentId) -> Option<FragmentId> {
        let mut current = self.parent(id);
        while let Some(ancestor) = current {
            let block = self.records.blocks.get(ancestor.index())?;
            if block.flags & RECORD_ANONYMOUS == 0 {
                return Some(ancestor);
            }
            current = self.parent(ancestor);
        }
        self.root
    }

    fn scroll_container_fragment(&self, id: FragmentId) -> Option<FragmentId> {
        let mut current = self.parent(id);
        while let Some(ancestor) = current {
            let style = self.style(ancestor)?;
            let clips = style.overflow_x != OverflowMode::Visible
                || style.overflow_y != OverflowMode::Visible
                || style.clips_paint_contain();
            if clips {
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

    fn scrollport_axis_size(
        &self,
        container_box: Option<(FragmentId, Option<FragmentId>)>,
        container: Option<FragmentId>,
        horizontal: bool,
        cb_rect: PhysicalRect,
    ) -> Option<f32> {
        let viewport = self.doc.viewport();
        let viewport_size = if horizontal {
            viewport.width
        } else {
            viewport.height
        };
        let fallback = if horizontal {
            cb_rect.width.max(0.0)
        } else {
            cb_rect.height.max(0.0)
        };
        if let Some((ancestor, _)) = container_box {
            if Some(ancestor) == self.root {
                return Some(viewport_size);
            }
        }
        let Some(scroll) = container else {
            if let Some((ancestor, _)) = container_box {
                return Some(
                    self.styled_content_axis(ancestor, horizontal)
                        .unwrap_or(fallback),
                );
            }
            return Some(viewport_size);
        };
        if Some(scroll) == self.root {
            return Some(viewport_size);
        }
        if !self.clips_overflow(scroll) {
            return Some(fallback);
        }
        let rect = self.border_rect(scroll)?;
        let (border, padding) = self.edges(scroll);
        let content = content_of(rect, border, padding);
        let size = if horizontal {
            content.width
        } else {
            content.height
        };
        if size > 0.0 {
            return Some(size);
        }
        Some(
            self.styled_content_axis(scroll, horizontal)
                .unwrap_or(fallback),
        )
    }

    fn sticky_constraint(&self, id: FragmentId) -> Option<StickyConstraint> {
        let block = self.block(id)?;
        let style = self.style(id)?;
        let size = (block.width, block.height);
        let cb_fragment = self.ancestor_fragment(id);
        let cb_rect = cb_fragment.and_then(|cb| self.containing_block_rect(cb)).unwrap_or(
            PhysicalRect {
                x: 0.0,
                y: 0.0,
                width: size.0,
                height: size.1,
            });
        let vertical_box = self.ancestor_scroll_container(id, false);
        let fallback_scroll = self
            .scroll_container_fragment(id)
            .filter(|&sc| Some(sc) != self.root);
        let vertical = vertical_box
            .and_then(|(_, frag)| frag)
            .or_else(|| vertical_box.is_none().then_some(fallback_scroll).flatten());
        let horizontal_box = self.ancestor_scroll_container(id, true).or(vertical_box);
        let horizontal = horizontal_box.and_then(|(_, frag)| frag).or(vertical);
        let cb_style = cb_fragment.and_then(|cb| self.style(cb));
        let cb_mode = cb_style.map_or(style.writing_mode, |style| style.writing_mode);
        let cb_dir = cb_style.map_or(style.direction, |style| style.direction);
        let port_h = self.scrollport_axis_size(vertical_box, vertical, false, cb_rect);
        let port_w = self.scrollport_axis_size(horizontal_box, horizontal, true, cb_rect);
        let [top, right, bottom, left] = style.inset();
        let mut top = resolve_length(top, port_h);
        let mut bottom = resolve_length(bottom, port_h);
        let mut right = resolve_length(right, port_w);
        let mut left = resolve_length(left, port_w);
        if vertical_box.is_some() || vertical.is_some() {
            adjust_overconstrained_axis(
                &mut top,
                &mut bottom,
                port_h,
                size.1,
                cb_mode,
                cb_dir,
                false,
            );
        }
        if horizontal_box.is_some() || horizontal.is_some() {
            adjust_overconstrained_axis(
                &mut left,
                &mut right,
                port_w,
                size.0,
                cb_mode,
                cb_dir,
                true,
            );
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
        let border = self.border(id);
        Some(PhysicalRect {
            x: border.left,
            y: border.top,
            width: block.width - border.left - border.right,
            height: block.height - border.top - border.bottom,
        })
    }

    fn sticky_fragment_for_node(&self, node: NodeId) -> Option<FragmentId> {
        if let Some(id) = self.index.get(self.records, node) {
            if let Some(fid) = FragmentId::from_index(id) {
                if self.is_sticky_id(fid) {
                    return Some(fid);
                }
            }
        }
        self.rare.iter().find_map(|entry| {
            let id = entry.id;
            (entry.sticky.is_some() && self.node(id) == Some(node)).then_some(id)
        })
    }

    fn scrollport_size(
        &self,
        container: Option<FragmentId>,
        horizontal: bool,
        fallback: f32,
        viewport: PhysicalSize,
    ) -> Option<f32> {
        let Some(id) = container else {
            return Some(fallback);
        };
        if self.root == Some(id) {
            return Some(if horizontal {
                viewport.width
            } else {
                viewport.height
            });
        }
        if !self.clips_overflow(id) {
            return Some(fallback);
        }
        let rect = self.border_rect(id)?;
        let (border, padding) = self.edges(id);
        let content = content_of(rect, border, padding);
        let size = if horizontal {
            content.width
        } else {
            content.height
        };
        Some(if size > 0.0 { size } else { fallback })
    }

    fn raw_insets(&self, node: NodeId, viewport: PhysicalSize) -> Option<[Option<f32>; 4]> {
        let id = self.sticky_fragment_for_node(node)?;
        let constraint = self.constraint(id)?;
        let style = self.style(id)?;
        let (vertical, horizontal) = self.sticky_axes(id, &constraint);
        let cb = constraint.containing_block;
        let port_w = self.scrollport_size(horizontal, true, cb.width.max(0.0), viewport);
        let port_h = self.scrollport_size(vertical, false, cb.height.max(0.0), viewport);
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

    pub(crate) fn transform_of(&self, piece: RecordPiece) -> Option<[f32; 6]> {
        if self.refused(piece) {
            return None;
        }
        let id = self.id(piece)?;
        self.transform_of_id(id)
    }

    pub(crate) fn transform_origin_pct(&self, piece: RecordPiece) -> Option<[f32; 2]> {
        if self.refused(piece) {
            return None;
        }
        let id = self.id(piece)?;
        Some(self.transform_origin_id(id))
    }

    pub(crate) fn composed_transform(&self, piece: RecordPiece) -> Option<[f32; 6]> {
        if self.refused(piece) {
            return None;
        }
        let id = self.id(piece)?;
        self.to_viewport(id, None, false)
    }

    pub(crate) fn viewport_transform(
        &self,
        piece: RecordPiece,
        scroll: &ScrollState,
    ) -> Option<[f32; 6]> {
        if self.refused(piece) {
            return None;
        }
        let id = self.id(piece)?;
        self.to_viewport(id, Some(scroll), true)
    }

    /// Where the border box of id lands on the screen.
    fn border_client_rect(&self, id: FragmentId, scroll: &ScrollState) -> Option<PhysicalRect> {
        let rect = self.border_rect(id)?;
        let local = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: rect.width,
            height: rect.height,
        };
        self.client_rect(id, Some(scroll), local)
    }

    pub(crate) fn absolute_border_rect(
        &self,
        piece: RecordPiece,
        scroll: &ScrollState,
    ) -> Option<PhysicalRect> {
        if self.refused(piece) {
            return None;
        }
        let id = self.id(piece)?;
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
        let id = self.index.get(self.records, node)?;
        let piece = RecordPiece(id);
        if self.refused(piece) {
            return None;
        }
        let fid = FragmentId::from_index(id)?;
        self.border_client_rect(fid, scroll)
    }

    pub(crate) fn is_sticky(&self, piece: RecordPiece) -> Option<bool> {
        if self.refused(piece) {
            return None;
        }
        let id = self.id(piece)?;
        Some(self.is_sticky_id(id))
    }

    pub(crate) fn sticky_offset(
        &self,
        piece: RecordPiece,
        scroll: &ScrollState,
    ) -> Option<PhysicalPoint> {
        if self.refused(piece) {
            return None;
        }
        let id = self.id(piece)?;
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
        if self.refused(piece) {
            return None;
        }
        let id = self.id(piece)?;
        let chain = self.sticky_chain(id, scroll)?;
        let mut shift = PhysicalPoint::default();
        for (_, offset) in chain.into_iter().rev() {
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
        if self.refused(piece) {
            return None;
        }
        let id = self.id(piece)?;
        let chain = self.sticky_chain(id, scroll)?;
        Some(chain.into_iter().rev().map(|(_, shift)| shift).collect())
    }

    pub(crate) fn sticky_nodes(&self) -> Vec<(RecordPiece, Option<NodeId>)> {
        self.rare
            .iter()
            .filter(|entry| entry.sticky.is_some())
            .map(|entry| (self.piece(entry.id), self.node(entry.id)))
            .collect()
    }

    pub(crate) fn sticky_insets(&self, piece: RecordPiece) -> Option<[Option<f32>; 4]> {
        if self.refused(piece) {
            return None;
        }
        let id = self.id(piece)?;
        let constraint = self.constraint(id)?;
        Some([
            constraint.top,
            constraint.right,
            constraint.bottom,
            constraint.left,
        ])
    }

    pub(crate) fn sticky_resolved_insets(&self, node: NodeId) -> Option<[Option<f32>; 4]> {
        let id = self.sticky_fragment_for_node(node)?;
        let constraint = self.constraint(id)?;
        Some([
            constraint.top,
            constraint.right,
            constraint.bottom,
            constraint.left,
        ])
    }

    pub(crate) fn sticky_raw_insets(
        &self,
        node: NodeId,
        viewport: PhysicalSize,
    ) -> Option<[Option<f32>; 4]> {
        self.raw_insets(node, viewport)
    }

    pub(crate) fn sticky_shift_for_node(
        &self,
        node: NodeId,
        scroll: &ScrollState,
    ) -> Option<PhysicalPoint> {
        let Some(id) = self.sticky_fragment_for_node(node) else {
            let record = self.index.get(self.records, node)?;
            if self.refused(RecordPiece(record)) {
                return None;
            }
            return Some(PhysicalPoint::default());
        };
        if self.refused(self.piece(id)) {
            return None;
        }
        Some(self.compute_sticky_offset(id, scroll))
    }
}

#[derive(Clone, Copy)]
struct StickyContext<'a> {
    scroll: &'a ScrollState,
    outer: &'a [(FragmentId, PhysicalPoint)],
}

#[derive(Clone, Copy)]
enum RectTransform {
    Affine([f32; 6]),
    Projective([f32; 16]),
}
