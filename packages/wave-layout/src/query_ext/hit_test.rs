// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fragment walks, inline hit testing and the stacking hit walk.

use smallvec::SmallVec;
use wave_dom::NodeId;

use crate::fragment::{Fragment, FragmentTree, LineItem};
use crate::geometry::PhysicalPoint;
use crate::query::{
    collect_stacking_order, fragment_to_viewport, mat_apply, mat_invert,
    point_in_clipping_ancestors, rect, rect_contains, HitTestResult, ScrollState, StackingWalk,
};
use crate::FragmentId;

pub(crate) fn walk_fragments(tree: &FragmentTree, visit: &mut impl FnMut(FragmentId, &Fragment)) {
    let Some(root) = tree.root() else {
        return;
    };
    let mut stack: SmallVec<[FragmentId; 32]> = SmallVec::new();
    let mut children: SmallVec<[FragmentId; 8]> = SmallVec::new();
    stack.push(root);
    while let Some(id) = stack.pop() {
        #[cfg(test)]
        crate::lookup_steps::record();
        let Some(fragment) = tree.get(id) else {
            continue;
        };
        visit(id, fragment);
        children.clear();
        let mut child = fragment.first_child;
        while let Some(child_id) = child {
            children.push(child_id);
            child = tree.get(child_id).and_then(|node| node.next_sibling);
        }
        stack.extend(children.iter().rev().copied());
    }
}

/// The fragments whose lines hold `node`. Layout registers each text run and decoration there, so
/// a node it does not know has no lines at all, and searching the tree for some finds nothing.
pub fn fragments_with_lines_for(tree: &FragmentTree, node: NodeId) -> SmallVec<[FragmentId; 2]> {
    let has_lines = |id: &FragmentId| tree.get(*id).is_some_and(|f| !tree.lines_for(f).is_empty());
    let registered = tree.inline_fragments_for_node(node).filter(has_lines);
    let mut found: SmallVec<[FragmentId; 2]> = registered.collect();
    if found.is_empty() {
        let own = tree.fragments_for_node(node).iter();
        found.extend(own.copied().find_map(|id| line_holder_of_box(tree, id)));
    }
    found
}

/// The fragment whose lines place the inline-level box `id`. Layout does not register such a box
/// with its lines, because its parent already leads to them.
fn line_holder_of_box(tree: &FragmentTree, id: FragmentId) -> Option<FragmentId> {
    let holder = tree.text_fragment(tree.get(id)?.parent?)?;
    let has_lines = !tree.lines_for(tree.get(holder)?).is_empty();
    has_lines.then_some(holder)
}

fn inline_hit_at(
    tree: &FragmentTree,
    frag_id: FragmentId,
    fragment: &Fragment,
    point: PhysicalPoint,
) -> Option<HitTestResult> {
    let mut text_hit = None;
    let mut box_hit = None;
    for line in tree.lines_for(fragment) {
        for item in tree.line_items(line) {
            match item {
                LineItem::TextRun {
                    node_id: Some(node_id),
                    x,
                    y,
                    width,
                    ..
                } if rect_contains(rect(*x, *y, *width, line.rect.height), point) => {
                    text_hit = Some(HitTestResult {
                        fragment_id: frag_id,
                        node_id: Some(*node_id),
                    });
                }
                LineItem::InlineBoxDecoration {
                    node_id: Some(node_id),
                    rect: local,
                    ..
                } if rect_contains(*local, point) => {
                    box_hit = Some(HitTestResult {
                        fragment_id: frag_id,
                        node_id: Some(*node_id),
                    });
                }
                LineItem::AtomicBox { fragment_id, x, y } => {
                    let Some(child) = tree.get(*fragment_id) else {
                        continue;
                    };
                    let child_rect =
                        rect(*x, *y, child.border_rect.width, child.border_rect.height);
                    if rect_contains(child_rect, point)
                        && !child.visibility_hidden()
                        && !child.pointer_events_none()
                        && tree.transform(*fragment_id).is_none()
                    {
                        box_hit = Some(HitTestResult {
                            fragment_id: *fragment_id,
                            node_id: child.node_id,
                        });
                    }
                }
                _ => {}
            }
        }
    }
    text_hit.or(box_hit)
}

fn hits_in_fragment(
    tree: &FragmentTree,
    frag_id: FragmentId,
    hit_point: PhysicalPoint,
    scroll: &ScrollState,
) -> Option<(Option<HitTestResult>, HitTestResult)> {
    let fragment = tree.get(frag_id)?;
    if fragment.visibility_hidden() || fragment.pointer_events_none() {
        return None;
    }
    let matrix = fragment_to_viewport(tree, frag_id, Some(scroll))?;
    let inv = mat_invert(matrix)?;
    let (lx, ly) = mat_apply(inv, hit_point.x, hit_point.y);
    let local_point = crate::query::point(lx, ly);
    let own = crate::query::own_line_scroll(tree, frag_id, scroll);
    let line_point = crate::query::point(lx + own.x, ly + own.y);
    let local = rect(
        0.0,
        0.0,
        fragment.border_rect.width,
        fragment.border_rect.height,
    );
    if !rect_contains(local, local_point)
        || !point_in_clipping_ancestors(tree, frag_id, hit_point, scroll)
    {
        return None;
    }
    let base = HitTestResult {
        fragment_id: frag_id,
        node_id: tree.hit_node(frag_id),
    };
    let inline = if fragment.skips_contents() {
        None
    } else {
        inline_hit_at(tree, frag_id, fragment, line_point).filter(|hit| *hit != base)
    };
    Some((inline, base))
}

/// Where the content of a fragment starts in the viewport, summed on the way down. It only has to
/// tell which fragments are nowhere near a point, and `hits_in_fragment` decides about the rest.
#[derive(Clone, Copy, Default)]
struct HitOffset {
    /// `None` below a transform, where every fragment stays a candidate.
    scrolled: Option<(f64, f64)>,
    /// The same without any scrolling, for fixed fragments further down.
    unscrolled: (f64, f64),
}

struct HitWalk<'a> {
    tree: &'a FragmentTree,
    boxes: Option<&'a crate::box_tree::BoxTree>,
    scroll: &'a ScrollState,
    point: (f64, f64),
}

impl HitWalk<'_> {
    /// How far a sum in `f32` from the fragment up may be from the one in `f64` from the root down.
    const SLACK: f64 = 8.0;

    /// Whether the point can be in `fragment`, and the offset of its content.
    fn enter(&self, id: FragmentId, fragment: &Fragment, parent: HitOffset) -> (bool, HitOffset) {
        let base = if fragment.is_fixed_position() {
            parent.scrolled.map(|_| parent.unscrolled)
        } else {
            parent.scrolled
        };
        let is_root = self.tree.root() == Some(id);
        let sticky = crate::query::own_sticky_shift(self.tree, id, fragment, self.scroll);
        let anchor = crate::query::anchor_scroll_shift(self.tree, id, self.scroll);
        let border = fragment.border_rect;
        let dx = f64::from(border.x) + f64::from(sticky.x) + f64::from(anchor.x);
        let dy = f64::from(border.y) + f64::from(sticky.y) + f64::from(anchor.y);
        let unscrolled = (parent.unscrolled.0 + dx, parent.unscrolled.1 + dy);
        let Some((x, y)) = base.filter(|_| self.tree.transform(id).is_none()) else {
            let offset = HitOffset {
                scrolled: None,
                unscrolled,
            };
            return (true, offset);
        };
        let (x, y) = (x + dx, y + dy);
        let near = |at: f64, start: f64, size: f32| {
            at >= start - Self::SLACK && at <= start + f64::from(size) + Self::SLACK
        };
        let is_near = near(self.point.0, x, border.width) && near(self.point.1, y, border.height);
        let scroll = if is_root || fragment.clips_overflow() {
            self.scroll.get(id)
        } else {
            PhysicalPoint::default()
        };
        let scrolled = Some((x - f64::from(scroll.x), y - f64::from(scroll.y)));
        let is_finite = x.is_finite() && y.is_finite();
        (
            is_root || is_near || !is_finite,
            HitOffset {
                scrolled,
                unscrolled,
            },
        )
    }
}

/// Whether the point can be in a stacking context's box, and the offset of its content.
#[derive(Clone, Copy, Default)]
struct HitContext {
    is_near: bool,
    offset: HitOffset,
}

impl StackingWalk for HitWalk<'_> {
    type Context = HitContext;
    fn emit_root(&self, context: HitContext) -> bool {
        context.is_near
    }
    fn for_children(
        &self,
        tree: &FragmentTree,
        parent: FragmentId,
        context: HitContext,
        visit: &mut impl FnMut(FragmentId),
    ) {
        if tree.get(parent).is_none_or(|owner| owner.skips_contents()) {
            return;
        }
        if let Some((_, oy)) = context.offset.scrolled {
            let local = self.point.1 - oy;
            if let Some(index) = tree.child_index().get(parent) {
                let mut children: SmallVec<[FragmentId; 8]> = SmallVec::new();
                index.visit_rev(local as f32 - 8.0, local as f32 + 8.0, |id| {
                    children.push(id)
                });
                for child in children.iter().rev() {
                    visit(*child);
                }
                return;
            }
        }
        for child in tree.children(parent) {
            visit(child);
        }
    }
    fn enter_child(
        &self,
        context: HitContext,
        child: FragmentId,
        fragment: &Fragment,
    ) -> (HitContext, bool) {
        let (is_near, offset) = self.enter(child, fragment, context.offset);
        (HitContext { is_near, offset }, is_near)
    }
    // A generated box can be laid out under a different ancestor. Its source order is still
    // right after its own element, or a tie would put the element's box on top of it.
    fn order(&self, counter: usize, child: FragmentId, fragment: &Fragment) -> usize {
        self.tree
            .hit_node(child)
            .map(|node| node.index() as usize * 2)
            .or_else(|| {
                let origin = self.boxes?.pseudo_origin(fragment.box_id)?;
                Some(origin.index() as usize * 2 + 1)
            })
            .unwrap_or((u32::MAX as usize).saturating_add(counter))
    }
    fn splits_flow(&self, fragment: &Fragment) -> bool {
        fragment.is_float() || fragment.is_inline_level()
    }
}

pub(crate) fn hit_candidates<'a>(
    tree: &'a FragmentTree,
    boxes: Option<&'a crate::box_tree::BoxTree>,
    hit_point: PhysicalPoint,
    scroll: &'a ScrollState,
) -> impl Iterator<Item = HitTestResult> + 'a {
    let mut order = Vec::with_capacity(32);
    let root = tree.root().and_then(|id| Some((id, tree.get(id)?)));
    if let Some((id, fragment)) = root {
        let walk = HitWalk {
            tree,
            boxes,
            scroll,
            point: (f64::from(hit_point.x), f64::from(hit_point.y)),
        };
        let start = HitOffset {
            scrolled: Some((0.0, 0.0)),
            unscrolled: (0.0, 0.0),
        };
        let (is_near, offset) = walk.enter(id, fragment, start);
        let context = HitContext { is_near, offset };
        collect_stacking_order(tree, &walk, id, context, &mut order);
    }
    order
        .into_iter()
        .rev()
        .filter_map(move |id| hits_in_fragment(tree, id, hit_point, scroll))
        .flat_map(|(inline, base)| inline.into_iter().chain([base]))
}
