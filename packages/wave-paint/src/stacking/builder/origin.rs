// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fragment paint origins, scroll offsets and sticky offsets.
use wave_layout::geometry::{snap_to_pixel, PhysicalPoint};
use wave_layout::query::ScrollState;
use wave_layout::view::{LayoutView, Piece, PieceFacts, Rounded};

use super::super::fragments::{ClipIndex, FragmentState};
use super::super::scratch::PlanScratch;
use super::{PendingFragment, PlanBuilder};

impl<'a> PlanBuilder<'a> {
    pub(in crate::stacking) fn origin_for(
        &mut self,
        id: Piece,
        scratch: &mut PlanScratch,
    ) -> PhysicalPoint {
        if let Some(origin) = scratch.state.origin(id) {
            return origin;
        }
        let origin = self.compute_origin_uncached(id, &scratch.state);
        scratch.state.set_origin(id, origin);
        origin
    }

    fn compute_origin_uncached(&self, id: Piece, state: &FragmentState) -> PhysicalPoint {
        let mut pending: Vec<(Piece, PhysicalPoint, Piece)> = Vec::new();
        let mut current = id;
        let mut origin = loop {
            let Some(Rounded(border)) = self.view.border_box(current) else {
                break PhysicalPoint::default();
            };
            if current == self.root {
                break self.root_origin;
            }
            let corner = PhysicalPoint {
                x: border.x,
                y: border.y,
            };
            let Some(parent_id) = self.view.parent(current) else {
                break corner;
            };
            pending.push((current, corner, parent_id));
            match state.origin(parent_id) {
                Some(parent_origin) => break parent_origin,
                None => current = parent_id,
            }
        };
        for (node, corner, parent_id) in pending.into_iter().rev() {
            let scroll = if self.view.clips_overflow(parent_id) && parent_id != self.root {
                self.view.scroll_offset_in(self.scroll, parent_id)
            } else {
                PhysicalPoint::default()
            };
            let sticky = sticky_offset_for(self.view, node, self.scroll);
            let mut next = PhysicalPoint {
                x: origin.x + corner.x - scroll.x + sticky.x,
                y: origin.y + corner.y - scroll.y + sticky.y,
            };
            if self.view.is_fixed_position(node) && parent_id == self.root {
                next.x += self.root_scroll.x;
                next.y += self.root_scroll.y;
            }
            origin = self.transform_paint_origin(node, next);
        }
        origin
    }

    // A transform that is not a pure translation cannot carry a subpixel paint offset.
    fn transform_paint_origin(&self, id: Piece, origin: PhysicalPoint) -> PhysicalPoint {
        match self.view.transform(id) {
            Some([a, b, c, d, _, _]) if [a, b, c, d] != [1.0, 0.0, 0.0, 1.0] => PhysicalPoint {
                x: snap_to_pixel(origin.x),
                y: snap_to_pixel(origin.y),
            },
            _ => origin,
        }
    }

    pub(super) fn child_scroll_offset(
        &self,
        parent_id: Piece,
        clips_overflow: bool,
    ) -> PhysicalPoint {
        if clips_overflow && parent_id != self.root {
            self.view.scroll_offset_in(self.scroll, parent_id)
        } else {
            PhysicalPoint::default()
        }
    }

    pub(super) fn child_state(
        &self,
        pending: &PendingFragment,
        child: Piece,
        facts: PieceFacts,
    ) -> (PhysicalPoint, ClipIndex, bool) {
        let sticky = if facts.is_sticky || facts.is_anchored {
            self.view.sticky_offset(child, self.scroll)
        } else {
            PhysicalPoint::default()
        };
        let border = facts.border;
        let mut origin = PhysicalPoint {
            x: pending.parent_origin.x + border.x - pending.parent_scroll.x + sticky.x,
            y: pending.parent_origin.y + border.y - pending.parent_scroll.y + sticky.y,
        };
        if facts.is_fixed_position && pending.parent_id == self.root {
            origin.x += self.root_scroll.x;
            origin.y += self.root_scroll.y;
        }
        let transform = facts.transform;
        let origin = match transform {
            Some([a, b, c, d, _, _]) if [a, b, c, d] != [1.0, 0.0, 0.0, 1.0] => PhysicalPoint {
                x: snap_to_pixel(origin.x),
                y: snap_to_pixel(origin.y),
            },
            _ => origin,
        };
        (origin, pending.parent_clip, transform.is_some())
    }
}

pub(in crate::stacking) fn sticky_offset_for(
    view: LayoutView,
    id: Piece,
    scroll: &ScrollState,
) -> PhysicalPoint {
    if view.facts(id).is_some_and(|f| f.is_sticky || f.is_anchored) {
        view.sticky_offset(id, scroll)
    } else {
        PhysicalPoint::default()
    }
}
