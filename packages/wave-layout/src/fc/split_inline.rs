// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Out-of-flow boxes anchored to an inline element that blocks split. The block that holds all
//! its pieces resolves them, from the start of the first piece to the end of the last one.

use wave_dom::NodeId;

use crate::box_tree::BoxKind;
use crate::context::{ConstraintSpace, OofCandidate};
use crate::fc::{replaced_oof, LayoutCtx};
use crate::fragment::LineItem;
use crate::query::split_block_margins;
use crate::geometry::{Direction, PhysicalPoint, PhysicalRect, PhysicalSize};
use crate::style_extract::{extract_box_style, BoxStyle};
use crate::{BoxId, FragmentId};

impl LayoutCtx<'_> {
    /// Lay out the candidates past `mark` whose containing block is an inline element that
    /// `container` holds all pieces of.
    pub(super) fn resolve_split_inline_oofs(
        &mut self,
        container: BoxId,
        fragment: FragmentId,
        mark: usize,
        space: &ConstraintSpace,
    ) {
        let mut owned: Vec<(NodeId, Vec<OofCandidate>)> = Vec::new();
        let candidates: Vec<OofCandidate> = self.oof_candidates.drain(mark..).collect();
        for candidate in candidates {
            let Some(node) = self.split_owner(&candidate, container) else {
                self.oof_candidates.push(candidate);
                continue;
            };
            match owned.iter_mut().find(|(owner, _)| *owner == node) {
                Some((_, list)) => list.push(candidate),
                None => owned.push((node, vec![candidate])),
            }
        }
        let viewport = self.doc.map_or(
            PhysicalSize {
                width: space.available.inline,
                height: space.available.block,
            },
            |doc| PhysicalSize {
                width: doc.viewport().width,
                height: doc.viewport().height,
            },
        );
        for (node, mut candidates) in owned {
            let Some(rect) = self.split_containing_rect(node, fragment) else {
                self.oof_candidates.append(&mut candidates);
                continue;
            };
            self.anchor_to_split(&mut candidates, container, fragment, rect);
            replaced_oof::layout_oof_candidates(self, fragment, rect, viewport, candidates);
        }
    }

    /// Static positions count from the padding box of `container` so far.
    fn anchor_to_split(
        &self,
        candidates: &mut [OofCandidate],
        container: BoxId,
        fragment: FragmentId,
        rect: PhysicalRect,
    ) {
        let border = self
            .fragments
            .get(fragment)
            .map(|fragment| fragment.border(self.fragments))
            .unwrap_or_default();
        let vertical = self
            .boxes
            .style(container)
            .is_some_and(|style| style.writing_mode.is_vertical());
        let (dx, dy) = (rect.x - border.left, rect.y - border.top);
        let (inline, block) = if vertical { (dy, dx) } else { (dx, dy) };
        for candidate in candidates {
            candidate.static_pos.inline_offset -= inline;
            candidate.static_pos.block_offset -= block;
            candidate.static_pos.inline_cb_rect = Some(rect);
            candidate.inline_cb_owner = Some(container);
        }
    }

    /// The split element that is the containing block of `candidate`, if `container` is the
    /// block that holds its pieces.
    fn split_owner(&self, candidate: &OofCandidate, container: BoxId) -> Option<NodeId> {
        let establishes = |style: &BoxStyle| {
            if candidate.is_fixed {
                style.is_fixed_cb()
            } else {
                style.is_abs_cb()
            }
        };
        let mut current = self.boxes.get(candidate.box_id)?.parent;
        while let Some(id) = current.filter(|&id| id != container) {
            let node = self.boxes.get(id)?;
            if establishes(self.boxes.style_by_id(node.style_id)) {
                let element = self.boxes.split_block_node(id).or_else(|| {
                    let element = node.node_id.filter(|_| node.kind == BoxKind::Inline)?;
                    self.boxes.is_split_inline(element).then_some(element)
                })?;
                return (self.boxes.split_container(element) == Some(container)).then_some(element);
            }
            current = node.parent;
        }
        None
    }

    fn split_containing_rect(&self, node: NodeId, container: FragmentId) -> Option<PhysicalRect> {
        let (border, direction) = self
            .doc?
            .with_computed_style(node, extract_box_style)
            .map(|style| (style.border, style.direction))?;
        let mut pieces: Vec<PhysicalRect> = Vec::new();
        for (index, &part) in self.fragments.split_parts(node).iter().enumerate() {
            let origin = self.offset_within(part, container)?;
            if self.fragments.split_block_node(part).is_some() {
                if index == 0 {
                    let (above, _) = split_block_margins(self.fragments, part);
                    pieces.push(PhysicalRect {
                        x: origin.x,
                        y: origin.y - above,
                        width: 0.0,
                        height: 0.0,
                    });
                }
                continue;
            }
            self.push_line_pieces(part, node, origin, &mut pieces);
        }
        let first = *pieces.first()?;
        let mut last = pieces.iter().rev();
        let last = last.find(|rect| rect.width > 0.0 || rect.height > 0.0);
        let last = *last.unwrap_or(&first);
        if last.width <= 0.0 && last.height <= 0.0 {
            return Some(first);
        }
        let (left, right) = match direction {
            Direction::Ltr => (first.x + border[3], last.x + last.width - border[1]),
            Direction::Rtl => (last.x + border[3], first.x + first.width - border[1]),
        };
        let top = first.y + if first.height > 0.0 { border[0] } else { 0.0 };
        let bottom = last.y + last.height - border[2];
        Some(PhysicalRect {
            x: left,
            y: top,
            width: (right - left).max(0.0),
            height: (bottom - top).max(0.0),
        })
    }

    fn push_line_pieces(
        &self,
        part: FragmentId,
        node: NodeId,
        origin: PhysicalPoint,
        pieces: &mut Vec<PhysicalRect>,
    ) {
        let Some(fragment) = self.fragments.get(part) else {
            return;
        };
        for line in self.fragments.lines_for(fragment) {
            for item in self.fragments.line_items(line) {
                let LineItem::InlineBoxDecoration { node_id, rect, .. } = item else {
                    continue;
                };
                if *node_id == Some(node) {
                    pieces.push(PhysicalRect {
                        x: origin.x + rect.x,
                        y: origin.y + rect.y,
                        ..*rect
                    });
                }
            }
        }
    }

    fn offset_within(&self, from: FragmentId, container: FragmentId) -> Option<PhysicalPoint> {
        let mut origin = PhysicalPoint::default();
        let mut current = from;
        while current != container {
            let fragment = self.fragments.get(current)?;
            origin.x += fragment.border_rect.x;
            origin.y += fragment.border_rect.y;
            current = fragment.parent?;
        }
        Some(origin)
    }
}
