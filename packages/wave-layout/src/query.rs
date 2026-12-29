// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Geometry, sticky, scroll, and hit-test queries over the fragment tree.

use wave_dom::NodeId;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use crate::fragment::{Fragment, FragmentPayload, FragmentTree, LineItem, StickyConstraint};
use crate::geometry::{PhysicalPoint, PhysicalRect, PhysicalSize};
use crate::sort::{sort_keyed, stable_by};
use crate::style_extract::{mul_mat4, translate_mat4, LengthPctAuto};
use crate::FragmentId;

mod caret_lines;
mod places;
mod text_rects;

pub use crate::query_ext::*;
pub use caret_lines::{Caret, LinePart, LineStep};
pub(crate) use places::{Places, Rows, EVERYWHERE};
pub(crate) use text_rects::Run;
pub use text_rects::RunText;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScrollState {
    offsets: FxHashMap<FragmentId, PhysicalPoint>,
}

impl ScrollState {
    pub fn get(&self, fragment_id: FragmentId) -> PhysicalPoint {
        self.offsets.get(&fragment_id).copied().unwrap_or_default()
    }

    pub fn set(&mut self, fragment_id: FragmentId, offset: PhysicalPoint) {
        self.offsets.insert(fragment_id, offset);
    }

    pub(crate) fn forget(&mut self, freed: &FxHashSet<FragmentId>) {
        self.offsets.retain(|id, _| !freed.contains(id));
    }

    pub(crate) fn offsets(&self) -> impl Iterator<Item = (FragmentId, PhysicalPoint)> + '_ {
        self.offsets.iter().map(|(&id, &offset)| (id, offset))
    }

    /// The fragments that are scrolled to another place than in `before`. Only what was ever
    /// scrolled has an entry, so this looks at no other fragment.
    pub fn changed_since(&self, before: &Self) -> Vec<FragmentId> {
        let has_moved = |id: &FragmentId| {
            let (old, new) = (before.get(*id), self.get(*id));
            (old.x - new.x).abs() > 0.001 || (old.y - new.y).abs() > 0.001
        };
        let gone = before.offsets.keys();
        let gone = gone.filter(|id| !self.offsets.contains_key(id));
        let ids = self.offsets.keys().chain(gone);
        ids.copied().filter(has_moved).collect()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OffsetMetrics {
    pub offset_left: f32,
    pub offset_top: f32,
    pub offset_width: f32,
    pub offset_height: f32,
    pub offset_parent: Option<NodeId>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScrollMetrics {
    pub client_width: f32,
    pub client_height: f32,
    pub scroll_width: f32,
    pub scroll_height: f32,
    pub scroll_left: f32,
    pub scroll_top: f32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HitTestResult {
    pub fragment_id: FragmentId,
    pub node_id: Option<NodeId>,
}

pub(crate) type Mat = [f32; 6];
pub(crate) const IDENTITY: Mat = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

pub(crate) fn mat_mul(lhs: Mat, rhs: Mat) -> Mat {
    let [a1, b1, c1, d1, e1, f1] = lhs;
    let [a2, b2, c2, d2, e2, f2] = rhs;
    [
        a1 * a2 + c1 * b2,
        b1 * a2 + d1 * b2,
        a1 * c2 + c1 * d2,
        b1 * c2 + d1 * d2,
        a1 * e2 + c1 * f2 + e1,
        b1 * e2 + d1 * f2 + f1,
    ]
}

pub(crate) fn mat_translate(x: f32, y: f32) -> Mat {
    [1.0, 0.0, 0.0, 1.0, x, y]
}

pub(crate) fn mat_apply(m: Mat, x: f32, y: f32) -> (f32, f32) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

pub(crate) fn mat_invert(m: Mat) -> Option<Mat> {
    let det = m[0] * m[3] - m[1] * m[2];
    if det == 0.0 || !det.is_finite() {
        return None;
    }
    let inv = 1.0 / det;
    if !inv.is_finite() {
        return None;
    }
    let a = m[3] * inv;
    let b = -m[1] * inv;
    let c = -m[2] * inv;
    let d = m[0] * inv;
    let e = -(a * m[4] + c * m[5]);
    let f = -(b * m[4] + d * m[5]);
    Some([a, b, c, d, e, f])
}

pub(crate) fn transform_about(t: Mat, ox: f32, oy: f32) -> Mat {
    mat_mul(mat_translate(ox, oy), mat_mul(t, mat_translate(-ox, -oy)))
}

pub(crate) fn transform_local_rect(m: Mat, local: PhysicalRect) -> PhysicalRect {
    // Transform edge vectors separately from the origin so large translations
    // do not erode width and height precision.
    if m[0] == 1.0 && m[1] == 0.0 && m[2] == 0.0 && m[3] == 1.0 {
        return rect(local.x + m[4], local.y + m[5], local.width, local.height);
    }
    let (origin_x, origin_y) = mat_apply(m, local.x, local.y);
    let edge_x = (m[0] * local.width, m[1] * local.width);
    let edge_y = (m[2] * local.height, m[3] * local.height);
    let min_x = origin_x + edge_x.0.min(0.0) + edge_y.0.min(0.0);
    let min_y = origin_y + edge_x.1.min(0.0) + edge_y.1.min(0.0);
    rect(
        min_x,
        min_y,
        edge_x.0.abs() + edge_y.0.abs(),
        edge_x.1.abs() + edge_y.1.abs(),
    )
}

#[derive(Clone, Copy)]
enum RectTransform {
    Affine(Mat),
    Projective([f32; 16]),
}

pub(crate) fn mat4_identity() -> [f32; 16] {
    [
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
    ]
}

pub(crate) fn mat4_from_affine(m: Mat) -> [f32; 16] {
    [
        m[0], m[1], 0.0, 0.0, m[2], m[3], 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, m[4], m[5], 0.0, 1.0,
    ]
}

pub(crate) fn conjugate_mat4_about(matrix: &[f32; 16], ox: f32, oy: f32) -> [f32; 16] {
    mul_mat4(
        &translate_mat4(ox, oy, 0.0),
        &mul_mat4(matrix, &translate_mat4(-ox, -oy, 0.0)),
    )
}

pub(crate) fn project_mat4_rect(matrix: &[f32; 16], local: PhysicalRect) -> Option<PhysicalRect> {
    let x0 = local.x;
    let y0 = local.y;
    let x1 = local.x + local.width;
    let y1 = local.y + local.height;
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for (x, y) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
        let w = matrix[3] * x + matrix[7] * y + matrix[15];
        if w == 0.0 || !w.is_finite() {
            return None;
        }
        let px = (matrix[0] * x + matrix[4] * y + matrix[12]) / w;
        let py = (matrix[1] * x + matrix[5] * y + matrix[13]) / w;
        if !px.is_finite() || !py.is_finite() {
            return None;
        }
        min_x = min_x.min(px);
        min_y = min_y.min(py);
        max_x = max_x.max(px);
        max_y = max_y.max(py);
    }
    Some(rect(min_x, min_y, max_x - min_x, max_y - min_y))
}

pub(crate) fn raw_fragment_to_viewport(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: Option<&ScrollState>,
) -> Option<Mat> {
    fragment_to_viewport_inner(tree, frag_id, scroll, false)
}

pub(crate) fn fragment_to_viewport(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: Option<&ScrollState>,
) -> Option<Mat> {
    fragment_to_viewport_inner(tree, frag_id, scroll, true)
}

/// A fragment-to-viewport transform: affine, or projective with whether a perspective step ran.
enum ViewportTransform {
    Affine(Mat),
    Projective([f32; 16], bool),
}

/// Walk from `frag_id` to the root, composing transforms, sticky shifts and scroll offsets.
/// `projective` selects the 4x4 path that also applies perspective transforms.
fn viewport_walk(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: Option<&ScrollState>,
    apply_sticky: bool,
    projective: bool,
) -> Option<ViewportTransform> {
    let mut affine = IDENTITY;
    let mut matrix = mat4_identity();
    let mut current = Some(frag_id);
    let mut fixed_below = false;
    let mut sticky = None;
    let mut saw_perspective = false;
    while let Some(id) = current {
        let fragment = tree.get(id)?;
        if fragment.is_fixed_position() {
            fixed_below = true;
        }
        if projective {
            let rect = fragment.border_rect;
            if let Some(perspective) = tree.perspective_transform(id) {
                saw_perspective = true;
                let origin = perspective.origin_pct;
                let step = conjugate_mat4_about(
                    &perspective.matrix,
                    rect.width * origin[0],
                    rect.height * origin[1],
                );
                matrix = mul_mat4(&step, &matrix);
            } else if let Some(transform) = tree.transform(id) {
                let origin = tree.transform_origin_pct(id);
                let step = mat4_from_affine(transform_about(
                    transform,
                    rect.width * origin[0],
                    rect.height * origin[1],
                ));
                matrix = mul_mat4(&step, &matrix);
            }
        } else if let Some(transform) = tree.transform(id) {
            let origin = tree.transform_origin_pct(id);
            let rect = fragment.border_rect;
            let step = transform_about(transform, rect.width * origin[0], rect.height * origin[1]);
            affine = mat_mul(step, affine);
        }
        let shift = match scroll {
            Some(scroll) if apply_sticky && is_sticky(fragment) => {
                next_sticky_shift(tree, id, scroll, &mut sticky)
            }
            Some(scroll) if apply_sticky => anchor_scroll_shift(tree, id, scroll),
            _ => PhysicalPoint::default(),
        };
        let x = fragment.border_rect.x + shift.x;
        let y = fragment.border_rect.y + shift.y;
        if projective {
            matrix = mul_mat4(&translate_mat4(x, y, 0.0), &matrix);
        } else {
            affine = mat_mul(mat_translate(x, y), affine);
        }
        let mut scroll_step = |scroll_id: FragmentId| {
            let Some(scroll) = scroll else {
                return;
            };
            let offset = scroll.get(scroll_id);
            if projective {
                matrix = mul_mat4(&translate_mat4(-offset.x, -offset.y, 0.0), &matrix);
            } else {
                affine = mat_mul(mat_translate(-offset.x, -offset.y), affine);
            }
        };
        if id == frag_id && tree.root() == Some(id) && !fixed_below {
            scroll_step(id);
        }
        current = fragment.parent;
        if let Some(parent_id) = current {
            let parent = tree.get(parent_id)?;
            if (parent.clips_overflow() || tree.root() == Some(parent_id)) && !fixed_below {
                scroll_step(parent_id);
            }
        }
    }
    Some(if projective {
        ViewportTransform::Projective(matrix, saw_perspective)
    } else {
        ViewportTransform::Affine(affine)
    })
}

fn fragment_to_viewport_inner(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: Option<&ScrollState>,
    apply_sticky: bool,
) -> Option<Mat> {
    match viewport_walk(tree, frag_id, scroll, apply_sticky, false)? {
        ViewportTransform::Affine(m) => Some(m),
        ViewportTransform::Projective(..) => None,
    }
}

fn is_sticky(fragment: &crate::fragment::Fragment) -> bool {
    matches!(fragment.payload(), FragmentPayload::Sticky(_))
}

/// Shift of an anchored fragment by the scroll between its anchor and its containing block.
/// Scroll containers that move both are left out, and a fixed box also counts the root.
pub(crate) fn anchor_scroll_shift(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: &ScrollState,
) -> PhysicalPoint {
    let mut shift = PhysicalPoint::default();
    let Some(fragment) = tree.get(frag_id).filter(|f| f.is_anchored()) else {
        return shift;
    };
    let Some((anchor, axes)) = tree.anchor_link(frag_id) else {
        return shift;
    };
    let Some(anchor) = tree.get(anchor).filter(|a| !a.is_fixed_position()) else {
        return shift;
    };
    let fixed = fragment.is_fixed_position();
    let mut current = anchor.parent;
    while let Some((id, step)) = current.and_then(|id| Some((id, tree.get(id)?))) {
        if !fixed && Some(id) == fragment.parent {
            break;
        }
        if step.clips_overflow() || (fixed && tree.root() == Some(id)) {
            let offset = scroll.get(id);
            shift.x -= offset.x;
            shift.y -= offset.y;
        }
        current = (!step.is_fixed_position()).then_some(step.parent).flatten();
    }
    shift.x *= f32::from(axes & 1);
    shift.y *= f32::from((axes >> 1) & 1);
    shift
}

/// Scroll that moves the lines a fragment holds itself; the walk applies parents and root.
pub(crate) fn own_line_scroll(
    tree: &FragmentTree,
    id: FragmentId,
    scroll: &ScrollState,
) -> PhysicalPoint {
    let scrolls = tree.get(id).is_some_and(Fragment::clips_overflow) && tree.root() != Some(id);
    if scrolls {
        scroll.get(id)
    } else {
        PhysicalPoint::default()
    }
}

/// Transform from the lines a fragment holds itself to the viewport, with its own scroll.
pub(crate) fn lines_to_viewport(
    tree: &FragmentTree,
    id: FragmentId,
    scroll: &ScrollState,
) -> Option<Mat> {
    let own = own_line_scroll(tree, id, scroll);
    let matrix = fragment_to_viewport(tree, id, Some(scroll))?;
    Some(mat_mul(matrix, mat_translate(-own.x, -own.y)))
}

/// Offset of a sticky fragment itself, without the sticky boxes around it.
pub(crate) fn own_sticky_shift(
    tree: &FragmentTree,
    id: FragmentId,
    fragment: &crate::fragment::Fragment,
    scroll: &ScrollState,
) -> PhysicalPoint {
    if !is_sticky(fragment) {
        return PhysicalPoint::default();
    }
    next_sticky_shift(tree, id, scroll, &mut None)
}

/// Offset of the next sticky box on a walk to the root. The innermost one resolves the whole
/// chain, and the walk then meets the others in the order the chain pops them.
fn next_sticky_shift(
    tree: &FragmentTree,
    id: FragmentId,
    scroll: &ScrollState,
    chain: &mut Option<StickyChain>,
) -> PhysicalPoint {
    let chain = chain.get_or_insert_with(|| sticky_chain(tree, id, scroll));
    chain.pop().map(|(_, shift)| shift).unwrap_or_default()
}

fn layout_origin(tree: &FragmentTree, frag_id: FragmentId) -> Option<(f32, f32)> {
    let mut x = 0.0f32;
    let mut y = 0.0f32;
    let mut current = Some(frag_id);
    while let Some(id) = current {
        let fragment = tree.get(id)?;
        x += fragment.border_rect.x;
        y += fragment.border_rect.y;
        current = fragment.parent;
    }
    Some((x, y))
}

pub fn absolute_layout_rect(tree: &FragmentTree, frag_id: FragmentId) -> Option<PhysicalRect> {
    let fragment = tree.get(frag_id)?;
    let (x, y) = layout_origin(tree, frag_id)?;
    Some(rect(
        x,
        y,
        fragment.border_rect.width,
        fragment.border_rect.height,
    ))
}

pub(crate) fn union_rects(rects: impl Iterator<Item = PhysicalRect>) -> Option<PhysicalRect> {
    let mut rects = rects;
    let mut bounds = rects.next()?;
    for next in rects {
        let x0 = bounds.x.min(next.x);
        let y0 = bounds.y.min(next.y);
        let x1 = (bounds.x + bounds.width).max(next.x + next.width);
        let y1 = (bounds.y + bounds.height).max(next.y + next.height);
        bounds = rect(x0, y0, x1 - x0, y1 - y0);
    }
    Some(bounds)
}

/// The rects of an inline element that blocks split, one for each line piece and each run of
/// blocks. Next to a run of blocks that has no line piece, an empty rect stands for it.
fn split_inline_rects(
    tree: &FragmentTree,
    node: NodeId,
    block_rect: impl Fn(FragmentId) -> Option<PhysicalRect>,
    mut push_lines: impl FnMut(FragmentId, &mut Vec<PhysicalRect>),
) -> Vec<PhysicalRect> {
    let mut rects = Vec::new();
    let mut end_of_blocks = None;
    let parts = tree.split_parts(node);
    for &part in &parts {
        if tree.split_block_node(part).is_none() {
            let count = rects.len();
            push_lines(part, &mut rects);
            if rects.len() > count {
                end_of_blocks = None;
            }
            continue;
        }
        let Some(block) = block_rect(part) else {
            continue;
        };
        let (above, below) = split_block_margins(tree, part);
        if rects.is_empty() || end_of_blocks.is_some() {
            rects.push(rect(block.x, block.y - above, 0.0, 0.0));
        }
        rects.push(block);
        end_of_blocks = Some(rect(block.x, block.y + block.height + below, 0.0, 0.0));
    }
    for frag_id in tree.inline_fragments_for_node(node) {
        if parts.contains(&frag_id) || tree.split_block_node(frag_id).is_some() {
            continue;
        }
        push_lines(frag_id, &mut rects);
    }
    rects.extend(end_of_blocks);
    rects
}

/// How far the empty pieces around a run of blocks are from it. The margin above lies between
/// them only at the start of a container; elsewhere it collapses with the one before.
pub(crate) fn split_block_margins(tree: &FragmentTree, block: FragmentId) -> (f32, f32) {
    let margins = tree.get(block).and_then(|fragment| {
        let parent = tree.get(fragment.parent?)?;
        // Out-of-flow boxes come after every other child.
        let in_flow = |id: &FragmentId| tree.get(*id).is_some_and(|child| !child.is_float());
        let is_first = tree.children(fragment.parent?).find(in_flow) == Some(block);
        let content_top = parent.border(tree).top + parent.padding(tree).top;
        let above = if is_first {
            (fragment.border_rect.y - content_top).max(0.0)
        } else {
            0.0
        };
        Some((above, fragment.margin(tree).bottom))
    });
    margins.unwrap_or_default()
}

/// The offset box of an inline element: at its first rect, as large as all that are not empty.
fn offset_box(rects: Vec<PhysicalRect>) -> Option<PhysicalRect> {
    let first = *rects.first()?;
    let sized = |rect: &PhysicalRect| rect.width > 0.0 || rect.height > 0.0;
    let bounds = union_rects(rects.into_iter().filter(sized)).unwrap_or(first);
    Some(rect(first.x, first.y, bounds.width, bounds.height))
}

/// The offset box of an inline element that blocks split, or `None` for any other.
pub fn split_inline_offset_box(tree: &FragmentTree, node: NodeId) -> Option<PhysicalRect> {
    if tree.split_parts(node).is_empty() {
        return None;
    }
    offset_box(node_layout_rects(tree, node))
}

fn node_layout_rects(tree: &FragmentTree, node: NodeId) -> Vec<PhysicalRect> {
    if !tree.split_parts(node).is_empty() {
        return split_inline_rects(
            tree,
            node,
            |part| absolute_layout_rect(tree, part),
            |part, rects| push_line_layout_rects(tree, node, part, rects),
        );
    }
    let mut rects: Vec<PhysicalRect> = tree
        .fragments_for_node(node)
        .iter()
        .filter_map(|&frag_id| absolute_layout_rect(tree, frag_id))
        .collect();
    for frag_id in tree.inline_fragments_for_node(node) {
        push_line_layout_rects(tree, node, frag_id, &mut rects);
    }
    rects
}

fn push_line_layout_rects(
    tree: &FragmentTree,
    node: NodeId,
    frag_id: FragmentId,
    rects: &mut Vec<PhysicalRect>,
) {
    let Some(fragment) = tree.get(frag_id) else {
        return;
    };
    let Some((origin_x, origin_y)) = layout_origin(tree, frag_id) else {
        return;
    };
    for line in tree.lines_for(fragment) {
        for item in tree.line_items(line) {
            match item {
                LineItem::TextRun {
                    node_id,
                    x,
                    y,
                    width,
                    ..
                } if *node_id == Some(node) => {
                    rects.push(rect(origin_x + *x, origin_y + *y, *width, line.rect.height));
                }
                LineItem::InlineBoxDecoration {
                    node_id,
                    rect: local,
                    ..
                } if *node_id == Some(node) => {
                    rects.push(rect(
                        origin_x + local.x,
                        origin_y + local.y,
                        local.width,
                        local.height,
                    ));
                }
                LineItem::AtomicBox { fragment_id, .. }
                    if tree.get(*fragment_id).and_then(|f| f.node_id) == Some(node) =>
                {
                    if let Some(r) = absolute_layout_rect(tree, *fragment_id) {
                        rects.push(r);
                    }
                }
                _ => {}
            }
        }
    }
}

fn fragment_to_viewport_for_rect(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: Option<&ScrollState>,
) -> Option<RectTransform> {
    if !tree.has_perspective() {
        return Some(RectTransform::Affine(fragment_to_viewport(
            tree, frag_id, scroll,
        )?));
    }
    let (matrix, saw_perspective) = fragment_to_viewport_projective(tree, frag_id, scroll)?;
    if !saw_perspective {
        return Some(RectTransform::Affine(fragment_to_viewport(
            tree, frag_id, scroll,
        )?));
    }
    Some(RectTransform::Projective(matrix))
}

fn fragment_to_viewport_projective(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: Option<&ScrollState>,
) -> Option<([f32; 16], bool)> {
    match viewport_walk(tree, frag_id, scroll, true, true)? {
        ViewportTransform::Projective(m, saw_perspective) => Some((m, saw_perspective)),
        ViewportTransform::Affine(_) => None,
    }
}

fn transform_client_rect(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: Option<&ScrollState>,
    transform: RectTransform,
    local: PhysicalRect,
) -> Option<PhysicalRect> {
    match transform {
        RectTransform::Affine(matrix) => Some(transform_local_rect(matrix, local)),
        RectTransform::Projective(matrix) => project_mat4_rect(&matrix, local).or_else(|| {
            let matrix = fragment_to_viewport(tree, frag_id, scroll)?;
            Some(transform_local_rect(matrix, local))
        }),
    }
}

pub fn absolute_border_rect(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: &ScrollState,
) -> Option<PhysicalRect> {
    let fragment = tree.get(frag_id)?;
    let local = rect(
        0.0,
        0.0,
        fragment.border_rect.width,
        fragment.border_rect.height,
    );
    let transform = fragment_to_viewport_for_rect(tree, frag_id, Some(scroll))?;
    transform_client_rect(tree, frag_id, Some(scroll), transform, local)
}

pub fn compute_sticky_offset(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: &ScrollState,
) -> PhysicalPoint {
    let sticky = sticky_offset(tree, frag_id, scroll).unwrap_or_default();
    let anchor = anchor_scroll_shift(tree, frag_id, scroll);
    PhysicalPoint {
        x: sticky.x + anchor.x,
        y: sticky.y + anchor.y,
    }
}

fn node_rects(tree: &FragmentTree, node: NodeId, scroll: &ScrollState) -> Vec<PhysicalRect> {
    if !tree.split_parts(node).is_empty() {
        return split_inline_rects(
            tree,
            node,
            |part| absolute_border_rect(tree, part, scroll),
            |part, rects| push_line_rects(tree, node, part, scroll, rects),
        );
    }
    let mut rects: Vec<PhysicalRect> = tree
        .fragments_for_node(node)
        .iter()
        .filter_map(|&frag_id| absolute_border_rect(tree, frag_id, scroll))
        .collect();
    let inline_ids: Vec<FragmentId> = tree.inline_fragments_for_node(node).collect();
    for frag_id in inline_ids {
        push_line_rects(tree, node, frag_id, scroll, &mut rects);
    }
    rects
}

fn push_line_rects(
    tree: &FragmentTree,
    node: NodeId,
    frag_id: FragmentId,
    scroll: &ScrollState,
    rects: &mut Vec<PhysicalRect>,
) {
    let Some(fragment) = tree.get(frag_id) else {
        return;
    };
    let Some(transform) = fragment_to_viewport_for_rect(tree, frag_id, Some(scroll)) else {
        return;
    };
    let own = own_line_scroll(tree, frag_id, scroll);
    for line in tree.lines_for(fragment) {
        for item in tree.line_items(line) {
            collect_line_item_rect(
                tree,
                node,
                frag_id,
                scroll,
                transform,
                own,
                line.rect.height,
                item,
                rects,
            );
        }
    }
}

fn collect_line_item_rect(
    tree: &FragmentTree,
    node: NodeId,
    frag_id: FragmentId,
    scroll: &ScrollState,
    transform: RectTransform,
    own: PhysicalPoint,
    line_height: f32,
    item: &LineItem,
    rects: &mut Vec<PhysicalRect>,
) {
    match item {
        LineItem::TextRun {
            node_id,
            x,
            y,
            width,
            ..
        } if *node_id == Some(node) => {
            let local = rect(*x - own.x, *y - own.y, *width, line_height);
            if let Some(r) = transform_client_rect(tree, frag_id, Some(scroll), transform, local) {
                rects.push(r);
            }
        }
        LineItem::InlineBoxDecoration {
            node_id,
            rect: local,
            ..
        } if *node_id == Some(node) => {
            let local = rect(local.x - own.x, local.y - own.y, local.width, local.height);
            if let Some(r) = transform_client_rect(tree, frag_id, Some(scroll), transform, local) {
                rects.push(r);
            }
        }
        // The box of an atomic inline is a fragment of its own, so its rect is there already. A
        // copied layout also finds the line by its node, and would give the box a second time.
        _ => {}
    }
}

pub fn bounding_client_rect(
    tree: &FragmentTree,
    node: NodeId,
    scroll: &ScrollState,
) -> Option<PhysicalRect> {
    if let [id] = tree.fragments_for_node(node) {
        if tree.inline_fragment_for_node(node).is_none() {
            return absolute_border_rect(tree, *id, scroll);
        }
    }
    let rects = node_rects(tree, node, scroll);
    // Empty pieces do not stretch the bounds of a box that has others.
    let shown = |rect: &PhysicalRect| rect.width > 0.0 && rect.height > 0.0;
    union_rects(rects.iter().copied().filter(shown)).or_else(|| rects.last().copied())
}

pub fn client_rects(tree: &FragmentTree, node: NodeId, scroll: &ScrollState) -> Vec<PhysicalRect> {
    node_rects(tree, node, scroll)
}

pub fn offset_metrics(tree: &FragmentTree, node: NodeId) -> Option<OffsetMetrics> {
    let fragments = tree.fragments_for_node(node);
    let first = fragments
        .first()
        .copied()
        .or_else(|| {
            let mut parts = tree.split_parts(node).into_iter();
            parts.find(|&part| tree.split_block_node(part).is_some())
        })
        .or_else(|| tree.inline_fragment_for_node(node))?;
    let first_fragment = tree.get(first)?;
    let inline_fallback = fragments.is_empty() && tree.split_block_node(first).is_none();
    let bounds = if fragments.is_empty() {
        offset_box(node_layout_rects(tree, node))?
    } else {
        union_rects(node_layout_rects(tree, node).into_iter())?
    };
    if first_fragment.offset_root() {
        return Some(OffsetMetrics {
            offset_left: bounds.x,
            offset_top: bounds.y,
            offset_width: bounds.width,
            offset_height: bounds.height,
            offset_parent: None,
        });
    }
    let mut reference = None;
    let mut table_candidate = None;
    let mut body_candidate = None;
    let mut current = if inline_fallback {
        Some(first)
    } else {
        first_fragment.parent
    };
    while let Some(id) = current {
        let fragment = tree.get(id)?;
        if fragment.is_positioned() {
            reference = Some(id);
            break;
        }
        if table_candidate.is_none() && fragment.is_table_part() {
            table_candidate = Some(id);
        }
        if body_candidate.is_none() && fragment.is_body() {
            body_candidate = Some(id);
        }
        current = fragment.parent;
    }
    let reference = reference
        .or(table_candidate)
        .or(body_candidate)
        .or(tree.root())
        .unwrap_or(first);
    if let Some(element) = tree.split_block_node(reference) {
        let origin = node_layout_rects(tree, element).into_iter().next()?;
        return Some(OffsetMetrics {
            offset_left: bounds.x - origin.x,
            offset_top: bounds.y - origin.y,
            offset_width: bounds.width,
            offset_height: bounds.height,
            offset_parent: Some(element),
        });
    }
    let reference_rect = absolute_layout_rect(tree, reference)?;
    let reference_fragment = tree.get(reference)?;
    let reference_border = reference_fragment.border(tree);
    let padding_edge_x = reference_rect.x + reference_border.left;
    let padding_edge_y = reference_rect.y + reference_border.top;
    Some(OffsetMetrics {
        offset_left: bounds.x - padding_edge_x,
        offset_top: bounds.y - padding_edge_y,
        offset_width: bounds.width,
        offset_height: bounds.height,
        offset_parent: reference_fragment.node_id,
    })
}

/// Visit the fragments below `start` with the matrix that places each one, composed on the way
/// down from `start_matrix`. `visit` returns whether to go on into the fragment's children.
pub fn visit_placed_fragments(
    tree: &FragmentTree,
    start: FragmentId,
    start_matrix: [f32; 6],
    mut visit: impl FnMut(FragmentId, &crate::fragment::Fragment, [f32; 6]) -> bool,
) {
    let mut stack: Vec<(FragmentId, Mat)> = tree
        .children(start)
        .map(|child| (child, start_matrix))
        .collect();
    while let Some((id, outer)) = stack.pop() {
        #[cfg(test)]
        crate::lookup_steps::record();
        let Some(fragment) = tree.get(id) else {
            continue;
        };
        let position = mat_translate(fragment.border_rect.x, fragment.border_rect.y);
        let own = match tree.transform(id) {
            Some(transform) => {
                let origin = tree.transform_origin_pct(id);
                let ox = fragment.border_rect.width * origin[0];
                let oy = fragment.border_rect.height * origin[1];
                mat_mul(position, transform_about(transform, ox, oy))
            }
            None => position,
        };
        let matrix = mat_mul(outer, own);
        if visit(id, fragment, matrix) {
            stack.extend(tree.children(id).map(|child| (child, matrix)));
        }
    }
}

fn transformed_scroll_extent(tree: &FragmentTree, container: FragmentId) -> (f32, f32) {
    if !tree.has_transforms() {
        return (0.0, 0.0);
    }
    let mut max_x = 0.0f32;
    let mut max_y = 0.0f32;
    let mut has_transform = false;
    visit_placed_fragments(tree, container, IDENTITY, |id, fragment, matrix| {
        if fragment.is_fixed_position() {
            return false;
        }
        has_transform |= tree.transform(id).is_some();
        let size = fragment.border_rect;
        let bbox = transform_local_rect(matrix, rect(0.0, 0.0, size.width, size.height));
        max_x = max_x.max(bbox.x + bbox.width);
        max_y = max_y.max(bbox.y + bbox.height);
        !fragment.clips_overflow()
    });
    if has_transform {
        (max_x, max_y)
    } else {
        (0.0, 0.0)
    }
}

pub fn scroll_metrics(
    tree: &FragmentTree,
    node: NodeId,
    scroll: &ScrollState,
) -> Option<ScrollMetrics> {
    let fragments = tree.fragments_for_node(node);
    let Some(&frag_id) = fragments.first() else {
        let bounds = union_rects(node_layout_rects(tree, node).into_iter())?;
        return Some(ScrollMetrics {
            client_width: bounds.width,
            client_height: bounds.height,
            scroll_width: bounds.width,
            scroll_height: bounds.height,
            scroll_left: 0.0,
            scroll_top: 0.0,
        });
    };
    let fragment = tree.get(frag_id)?;
    let border = fragment.border(tree);
    let mut scroll_overflow = fragment.scroll_overflow(tree);
    let (extent_w, extent_h) = transformed_scroll_extent(tree, frag_id);
    scroll_overflow.width = scroll_overflow.width.max(extent_w);
    scroll_overflow.height = scroll_overflow.height.max(extent_h);
    let client_width = (fragment.border_rect.width - border.left - border.right).max(0.0);
    let client_height = (fragment.border_rect.height - border.top - border.bottom).max(0.0);
    let offset = scroll.get(frag_id);
    Some(ScrollMetrics {
        client_width,
        client_height,
        scroll_width: scroll_overflow.width.max(client_width),
        scroll_height: scroll_overflow.height.max(client_height),
        scroll_left: offset.x,
        scroll_top: offset.y,
    })
}

pub fn hit_test(
    tree: &FragmentTree,
    hit_point: PhysicalPoint,
    scroll: &ScrollState,
) -> Option<HitTestResult> {
    hit_candidates(tree, None, hit_point, scroll).next()
}

pub(crate) fn point_in_clipping_ancestors(
    tree: &FragmentTree,
    frag_id: FragmentId,
    hit_point: PhysicalPoint,
    scroll: &ScrollState,
) -> bool {
    let Some(fragment) = tree.get(frag_id) else {
        return false;
    };
    let is_fixed = |candidate: &crate::fragment::Fragment| {
        candidate.is_fixed_position()
            || (candidate.offset_root() && candidate.is_positioned() && !candidate.is_body())
    };
    let mut fixed_skip = is_fixed(fragment);
    let mut current = fragment.parent;
    while let Some(id) = current {
        let Some(ancestor) = tree.get(id) else {
            break;
        };
        if tree.root() == Some(id) {
            break;
        }
        let ancestor_fixed = is_fixed(ancestor);
        if fixed_skip && tree.transform(id).is_some() {
            fixed_skip = false;
        }
        if ancestor.clips_overflow() && !fixed_skip {
            let Some(matrix) = fragment_to_viewport(tree, id, Some(scroll)) else {
                return false;
            };
            let border = ancestor.border(tree);
            let local_padding = PhysicalRect {
                x: border.left,
                y: border.top,
                width: (ancestor.border_rect.width - border.left - border.right).max(0.0),
                height: (ancestor.border_rect.height - border.top - border.bottom).max(0.0),
            };
            let Some(inv) = mat_invert(matrix) else {
                return false;
            };
            let (lx, ly) = mat_apply(inv, hit_point.x, hit_point.y);
            if !rect_contains(local_padding, point(lx, ly)) {
                return false;
            }
        }
        if ancestor_fixed {
            fixed_skip = true;
        }
        current = ancestor.parent;
    }
    true
}

/// Blocks, floats, then inline.
struct FlowOrder([Vec<FragmentId>; 3]);

impl FlowOrder {
    fn slot(&mut self, is_float: bool) -> &mut Vec<FragmentId> {
        &mut self.0[if is_float { 1 } else { 2 }]
    }
    fn extend_into(self, out: &mut Vec<FragmentId>) {
        for part in self.0 {
            out.extend(part);
        }
    }
}

enum ZeroEntry<C> {
    Stack(FragmentId, C),
    Auto(FlowOrder),
}

#[derive(Default)]
struct StackingBuckets<C> {
    neg: Vec<(i32, usize, FragmentId, C)>,
    pos0: Vec<(usize, ZeroEntry<C>)>,
    pos: Vec<(i32, usize, FragmentId, C)>,
}

/// How a stacking-order walk reaches its children and records them.
pub(crate) trait StackingWalk {
    type Context: Copy + Default;
    fn for_children(
        &self,
        tree: &FragmentTree,
        parent: FragmentId,
        _: Self::Context,
        visit: &mut impl FnMut(FragmentId),
    ) {
        for child in tree.children(parent) {
            visit(child);
        }
    }
    fn enter_child(
        &self,
        context: Self::Context,
        _: FragmentId,
        _: &Fragment,
    ) -> (Self::Context, bool) {
        (context, true)
    }
    fn order(&self, counter: usize, _: FragmentId, fragment: &Fragment) -> usize {
        let fallback = (u32::MAX as usize).saturating_add(counter);
        fragment
            .node_id
            .map_or(fallback, |node| node.index() as usize)
    }
    fn splits_flow(&self, _: &Fragment) -> bool {
        false
    }
    fn emit_root(&self, _: Self::Context) -> bool {
        true
    }
}

struct StackingRun<'a, W: StackingWalk> {
    tree: &'a FragmentTree,
    walk: &'a W,
    counter: usize,
    buckets: StackingBuckets<W::Context>,
}

impl<W: StackingWalk> StackingRun<'_, W> {
    fn participants(&mut self, parent: FragmentId, context: W::Context, flow: &mut FlowOrder) {
        if crate::fc::stack_is_low() {
            return;
        }
        let (tree, walk) = (self.tree, self.walk);
        walk.for_children(tree, parent, context, &mut |child| {
            let Some(fragment) = tree.get(child) else {
                return;
            };
            let (child_context, near) = walk.enter_child(context, child, fragment);
            let order = walk.order(self.counter, child, fragment);
            self.counter += 1;
            if fragment.is_stacking_context() {
                let zval = fragment.z_index(tree).unwrap_or(0);
                if zval < 0 {
                    self.buckets.neg.push((zval, order, child, child_context));
                } else if zval > 0 {
                    self.buckets.pos.push((zval, order, child, child_context));
                } else {
                    let entry = ZeroEntry::Stack(child, child_context);
                    self.buckets.pos0.push((order, entry));
                }
            } else {
                let positioned = fragment.is_positioned();
                let split = !positioned && walk.splits_flow(fragment);
                let mut sub = FlowOrder([Vec::new(), Vec::new(), Vec::new()]);
                if positioned {
                    sub.0[0].extend(near.then_some(child));
                } else if split {
                    flow.slot(fragment.is_float()).extend(near.then_some(child));
                } else {
                    flow.0[0].extend(near.then_some(child));
                }
                let use_sub = positioned || split;
                let child_flow = if use_sub { &mut sub } else { &mut *flow };
                if fragment.first_child.is_some() {
                    self.participants(child, child_context, child_flow);
                }
                if positioned && sub.0.iter().any(|part| !part.is_empty()) {
                    self.buckets.pos0.push((order, ZeroEntry::Auto(sub)));
                } else if split {
                    sub.extend_into(flow.slot(fragment.is_float()));
                }
            }
        });
    }
}

pub(crate) fn collect_stacking_order<W: StackingWalk>(
    tree: &FragmentTree,
    walk: &W,
    root: FragmentId,
    context: W::Context,
    out: &mut Vec<FragmentId>,
) {
    if walk.emit_root(context) {
        out.push(root);
    }
    if crate::fc::stack_is_low() {
        return;
    }
    let mut run = StackingRun {
        tree,
        walk,
        counter: 0,
        buckets: StackingBuckets::default(),
    };
    let mut flow = FlowOrder([Vec::new(), Vec::new(), Vec::new()]);
    run.participants(root, context, &mut flow);
    let mut buckets = run.buckets;
    stable_by(&mut buckets.neg, &mut |a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    for (_, _, id, context) in buckets.neg {
        collect_stacking_order(tree, walk, id, context, out);
    }
    flow.extend_into(out);
    sort_keyed(&mut buckets.pos0, &mut |(order, _)| (*order, 0));
    for (_, entry) in buckets.pos0 {
        match entry {
            ZeroEntry::Stack(id, context) => collect_stacking_order(tree, walk, id, context, out),
            ZeroEntry::Auto(flow) => flow.extend_into(out),
        }
    }
    stable_by(&mut buckets.pos, &mut |a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    for (_, _, id, context) in buckets.pos {
        collect_stacking_order(tree, walk, id, context, out);
    }
}

impl StackingWalk for () {
    type Context = ();
}

pub(crate) fn collect_stacking(tree: &FragmentTree, root: FragmentId, out: &mut Vec<FragmentId>) {
    collect_stacking_order(tree, &(), root, (), out);
}

pub(crate) fn origin(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: Option<&ScrollState>,
) -> Option<PhysicalPoint> {
    let matrix = raw_fragment_to_viewport(tree, frag_id, scroll)?;
    let (x, y) = mat_apply(matrix, 0.0, 0.0);
    Some(point(x, y))
}

/// Offsets of the sticky boxes from the root down to one fragment, outermost first.
/// Popping it gives them in the order a walk up the tree meets their boxes.
pub type StickyChain = SmallVec<[(FragmentId, PhysicalPoint); 4]>;

/// What a sticky box needs to resolve its offset: the scroll state and the offsets of the
/// sticky boxes around it, outermost first.
#[derive(Clone, Copy)]
struct StickyContext<'a> {
    scroll: &'a ScrollState,
    outer: &'a [(FragmentId, PhysicalPoint)],
}

/// Resolve every sticky box from the root to `id` once. An offset reads each one outside it three
/// to five times, so resolving them again for each read costs 4^depth or 6^depth.
pub fn sticky_chain(tree: &FragmentTree, id: FragmentId, scroll: &ScrollState) -> StickyChain {
    let mut chain = StickyChain::new();
    let mut current = Some(id);
    while let Some((id, fragment)) = current.and_then(|id| Some((id, tree.get(id)?))) {
        if is_sticky(fragment) {
            chain.push((id, PhysicalPoint::default()));
        }
        current = fragment.parent;
    }
    chain.reverse();
    for index in 0..chain.len() {
        let (outer, inner) = chain.split_at_mut(index);
        let context = StickyContext { scroll, outer };
        let (id, offset) = &mut inner[0];
        *offset = resolve_sticky_offset(tree, *id, context).unwrap_or_default();
    }
    chain
}

fn sticky_layout_shift(
    tree: &FragmentTree,
    frag_id: FragmentId,
    context: StickyContext<'_>,
    include_self: bool,
) -> Option<PhysicalPoint> {
    let mut outer = context.outer.iter().rev();
    let mut total = PhysicalPoint::default();
    let mut current = if include_self {
        Some(frag_id)
    } else {
        tree.get(frag_id)?.parent
    };
    while let Some(id) = current {
        let fragment = tree.get(id)?;
        if is_sticky(fragment) {
            // A table part names its containing block, which nothing here proves to be around it.
            // A sticky box missing from the known offsets resolves a chain of its own.
            let known = outer.find(|(outer_id, _)| *outer_id == id);
            let shift = known.map_or_else(
                || compute_sticky_offset(tree, id, context.scroll),
                |(_, shift)| *shift,
            );
            total.x += shift.x;
            total.y += shift.y;
        }
        current = fragment.parent;
    }
    Some(total)
}

fn layout_point(tree: &FragmentTree, frag_id: FragmentId) -> Option<PhysicalPoint> {
    let (x, y) = layout_origin(tree, frag_id)?;
    Some(point(x, y))
}

fn sticky_static_origin(
    tree: &FragmentTree,
    frag_id: FragmentId,
    context: StickyContext<'_>,
) -> Option<PhysicalPoint> {
    let mut static_origin = layout_point(tree, frag_id)?;
    let shift = sticky_layout_shift(tree, frag_id, context, false)?;
    static_origin.x += shift.x;
    static_origin.y += shift.y;
    Some(static_origin)
}

fn sticky_axis_container(
    tree: &FragmentTree,
    frag_id: FragmentId,
    stored: Option<FragmentId>,
) -> Option<FragmentId> {
    if let Some(id) = stored {
        if id == frag_id || is_fragment_ancestor(tree, frag_id, id) {
            return Some(id);
        }
    }
    let mut current = tree.get(frag_id)?.parent;
    while let Some(id) = current {
        let fragment = tree.get(id)?;
        if fragment.clips_overflow() {
            return Some(id);
        }
        if fragment.is_fixed_position() {
            return tree.root();
        }
        current = fragment.parent;
    }
    tree.root()
}

fn is_fragment_ancestor(tree: &FragmentTree, frag_id: FragmentId, candidate: FragmentId) -> bool {
    let mut current = tree.get(frag_id).and_then(|fragment| fragment.parent);
    while let Some(id) = current {
        if id == candidate {
            return true;
        }
        current = tree.get(id).and_then(|fragment| fragment.parent);
    }
    false
}

fn fixed_ancestor_before(tree: &FragmentTree, frag_id: FragmentId, container: FragmentId) -> bool {
    let mut current = tree.get(frag_id).and_then(|fragment| fragment.parent);
    while let Some(id) = current {
        if id == container {
            return false;
        }
        let Some(fragment) = tree.get(id) else {
            return false;
        };
        if fragment.is_fixed_position() {
            return true;
        }
        current = fragment.parent;
    }
    false
}

fn sticky_axis_port(
    tree: &FragmentTree,
    frag_id: FragmentId,
    container: FragmentId,
    context: StickyContext<'_>,
    horizontal: bool,
) -> Option<(f32, f32)> {
    let frame = tree.get(container)?;
    let mut base = layout_point(tree, container)?;
    if container != frag_id {
        let shift = sticky_layout_shift(tree, container, context, true).unwrap_or_default();
        base.x += shift.x;
        base.y += shift.y;
    }
    let border = frame.border(tree);
    let use_padding = tree.root() != Some(container) && frame.clips_overflow();
    let padding = if use_padding {
        frame.padding(tree)
    } else {
        crate::geometry::PhysicalEdges::default()
    };
    let offset = if fixed_ancestor_before(tree, frag_id, container) {
        PhysicalPoint::default()
    } else {
        context.scroll.get(container)
    };
    if tree.root() == Some(container) {
        // The page scrolls in the viewport, and the box of its root is as high as all of it.
        let viewport = tree.viewport();
        return Some(if horizontal {
            (offset.x, viewport.width)
        } else {
            (offset.y, viewport.height)
        });
    }
    if horizontal {
        let start = base.x + border.left + padding.left + offset.x;
        let size =
            (frame.border_rect.width - border.left - border.right - padding.left - padding.right)
                .max(0.0);
        Some((start, size))
    } else {
        let start = base.y + border.top + padding.top + offset.y;
        let size =
            (frame.border_rect.height - border.top - border.bottom - padding.top - padding.bottom)
                .max(0.0);
        Some((start, size))
    }
}

fn sticky_containing_block(
    tree: &FragmentTree,
    frag_id: FragmentId,
    constraint: &StickyConstraint,
    context: StickyContext<'_>,
) -> Option<PhysicalRect> {
    let sticky_fragment = tree.get(frag_id)?;
    let cb_id = if sticky_fragment.is_table_part() {
        constraint
            .containing_block_fragment
            .or(sticky_fragment.parent)
    } else {
        sticky_fragment
            .parent
            .or(constraint.containing_block_fragment)
    };
    let Some(cb_id) = cb_id else {
        return Some(inset_by_sticky_margins(
            tree,
            frag_id,
            sticky_fragment,
            constraint.containing_block,
            context,
        ));
    };
    let fragment = tree.get(cb_id)?;
    let base = layout_point(tree, cb_id)?;
    let shift = sticky_layout_shift(tree, cb_id, context, true)?;
    let border = rect(
        base.x + shift.x,
        base.y + shift.y,
        fragment.border_rect.width,
        fragment.border_rect.height,
    );
    let cb = if fragment.clips_overflow() {
        scroll_container_content_rect(tree, cb_id, border)
    } else {
        let edges = fragment.border(tree);
        let padding = fragment.padding(tree);
        rect(
            border.x + edges.left + padding.left,
            border.y + edges.top + padding.top,
            (border.width - edges.left - edges.right - padding.left - padding.right).max(0.0),
            (border.height - edges.top - edges.bottom - padding.top - padding.bottom).max(0.0),
        )
    };
    Some(inset_by_sticky_margins(
        tree,
        frag_id,
        sticky_fragment,
        cb,
        context,
    ))
}

fn inset_by_sticky_margins(
    tree: &FragmentTree,
    frag_id: FragmentId,
    sticky_fragment: &crate::fragment::Fragment,
    cb: PhysicalRect,
    context: StickyContext<'_>,
) -> PhysicalRect {
    let margin = sticky_fragment.margin(tree);
    let base = layout_point(tree, frag_id).unwrap_or_else(|| point(cb.x, cb.y));
    let ancestor = sticky_layout_shift(tree, frag_id, context, false).unwrap_or_default();
    let origin = point(base.x + ancestor.x, base.y + ancestor.y);
    let size = (
        sticky_fragment.border_rect.width,
        sticky_fragment.border_rect.height,
    );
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
    rect(
        cb.x + left,
        cb.y + top,
        (cb.width - left - right).max(0.0),
        (cb.height - top - bottom).max(0.0),
    )
}

fn scroll_container_content_rect(
    tree: &FragmentTree,
    cb_id: FragmentId,
    border: PhysicalRect,
) -> PhysicalRect {
    let Some(fragment) = tree.get(cb_id) else {
        return border;
    };
    let edges = fragment.border(tree);
    let padding = fragment.padding(tree);
    let scroll = fragment.scroll_overflow(tree);
    let content_w =
        (border.width - edges.left - edges.right - padding.left - padding.right).max(0.0);
    let content_h =
        (border.height - edges.top - edges.bottom - padding.top - padding.bottom).max(0.0);
    let overflow_w = if scroll.width > border.width {
        (scroll.width - padding.right - edges.left - padding.left).max(content_w)
    } else {
        content_w
    };
    let overflow_h = if scroll.height > border.height {
        (scroll.height - padding.bottom - edges.top - padding.top).max(content_h)
    } else {
        content_h
    };
    let (min_x, min_y) = child_min_origin(tree, cb_id);
    let origin_x = if min_x < 0.0 {
        border.x + min_x
    } else {
        border.x + edges.left + padding.left
    };
    let origin_y = if min_y < 0.0 {
        border.y + min_y
    } else {
        border.y + edges.top + padding.top
    };
    rect(origin_x, origin_y, overflow_w, overflow_h)
}

fn child_min_origin(tree: &FragmentTree, parent: FragmentId) -> (f32, f32) {
    let mut min_x = 0.0f32;
    let mut min_y = 0.0f32;
    for child in tree.children(parent) {
        if let Some(frag) = tree.get(child) {
            min_x = min_x.min(frag.border_rect.x);
            min_y = min_y.min(frag.border_rect.y);
        }
    }
    (min_x, min_y)
}

/// Resolve a sticky node's insets against its per-axis scrollport before
/// over-constraint adjustment, for `getComputedStyle`.
pub fn sticky_raw_insets(
    tree: &FragmentTree,
    node: NodeId,
    inset: [LengthPctAuto; 4],
    viewport: PhysicalSize,
) -> Option<[Option<f32>; 4]> {
    let frag_id = sticky_fragment_for_node(tree, node)?;
    let fragment = tree.get(frag_id)?;
    let FragmentPayload::Sticky(index) = fragment.payload() else {
        return None;
    };
    let constraint = tree.sticky(index)?;
    let vertical = sticky_axis_container(tree, frag_id, constraint.scroll_container_fragment);
    let horizontal = if fragment.is_table_part() {
        vertical
    } else {
        sticky_axis_container(tree, frag_id, constraint.containing_block_fragment).or(vertical)
    };
    let cb = constraint.containing_block;
    let port_w = sticky_scrollport_size(tree, horizontal, true, cb.width.max(0.0), viewport);
    let port_h = sticky_scrollport_size(tree, vertical, false, cb.height.max(0.0), viewport);
    let [top, right, bottom, left] = inset;
    Some([
        resolve_sticky_inset(top, port_h),
        resolve_sticky_inset(right, port_w),
        resolve_sticky_inset(bottom, port_h),
        resolve_sticky_inset(left, port_w),
    ])
}

pub(crate) fn sticky_fragment_for_node(tree: &FragmentTree, node: NodeId) -> Option<FragmentId> {
    if tree.sticky(0).is_none() {
        return None;
    }
    tree.fragments_for_node(node)
        .iter()
        .copied()
        .find(|&id| {
            tree.get(id)
                .is_some_and(|f| matches!(f.payload(), FragmentPayload::Sticky(_)))
        })
        .or_else(|| {
            sticky_nodes(tree)
                .into_iter()
                .find_map(|(id, n)| (n == Some(node)).then_some(id))
        })
}

fn sticky_scrollport_size(
    tree: &FragmentTree,
    container: Option<FragmentId>,
    horizontal: bool,
    fallback: f32,
    viewport: PhysicalSize,
) -> Option<f32> {
    let Some(id) = container else {
        return Some(fallback);
    };
    if tree.root() == Some(id) {
        return Some(if horizontal {
            viewport.width
        } else {
            viewport.height
        });
    }
    let Some(fragment) = tree.get(id) else {
        return Some(fallback);
    };
    if !fragment.clips_overflow() {
        return Some(fallback);
    }
    let border = fragment.border(tree);
    let padding = fragment.padding(tree);
    let size = if horizontal {
        fragment.border_rect.width - border.left - border.right - padding.left - padding.right
    } else {
        fragment.border_rect.height - border.top - border.bottom - padding.top - padding.bottom
    };
    Some(if size > 0.0 { size } else { fallback })
}

pub(crate) fn resolve_sticky_inset(value: LengthPctAuto, basis: Option<f32>) -> Option<f32> {
    let resolved = value.resolve(basis)?;
    resolved.is_finite().then_some(resolved)
}

pub(crate) fn sticky_offset(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: &ScrollState,
) -> Option<PhysicalPoint> {
    if !is_sticky(tree.get(frag_id)?) {
        return None;
    }
    let (_, offset) = sticky_chain(tree, frag_id, scroll).pop()?;
    Some(offset)
}

fn resolve_sticky_offset(
    tree: &FragmentTree,
    frag_id: FragmentId,
    context: StickyContext<'_>,
) -> Option<PhysicalPoint> {
    #[cfg(test)]
    crate::lookup_steps::record();
    let fragment = tree.get(frag_id)?;
    let FragmentPayload::Sticky(index) = fragment.payload() else {
        return None;
    };
    let constraint = tree.sticky(index)?;
    let static_origin = sticky_static_origin(tree, frag_id, context)?;
    let vertical = sticky_axis_container(tree, frag_id, constraint.scroll_container_fragment)?;
    let horizontal = if fragment.is_table_part() {
        vertical
    } else {
        sticky_axis_container(tree, frag_id, constraint.containing_block_fragment)
            .unwrap_or(vertical)
    };
    let (port_y, port_h) = sticky_axis_port(tree, frag_id, vertical, context, false)?;
    let (port_x, port_w) = sticky_axis_port(tree, frag_id, horizontal, context, true)?;
    let cb = sticky_containing_block(tree, frag_id, constraint, context)
        .unwrap_or(constraint.containing_block);
    let dx = axis_shift(
        (
            static_origin.x,
            fragment.border_rect.width,
            constraint.left,
            constraint.right,
        ),
        (port_x, port_x + port_w),
        (cb.x, cb.x + cb.width),
    );
    let dy = axis_shift(
        (
            static_origin.y,
            fragment.border_rect.height,
            constraint.top,
            constraint.bottom,
        ),
        (port_y, port_y + port_h),
        (cb.y, cb.y + cb.height),
    );
    Some(point(dx, dy))
}
pub(crate) fn axis_shift(
    (static_pos, size, start, mut end): (f32, f32, Option<f32>, Option<f32>),
    (port_start, port_end): (f32, f32),
    (cb_start, cb_end): (f32, f32),
) -> f32 {
    if let (Some(s), Some(e)) = (start, end) {
        let port_size = port_end - port_start;
        if port_size - s - e < size {
            end = Some((port_size - s - size).min(e));
        }
    }
    let start_shift = start.map_or(0.0, |s| (port_start + s - static_pos).max(0.0));
    let shift = match start_shift {
        0.0 => end.map_or(0.0, |e| (port_end - e - (static_pos + size)).min(0.0)),
        _ => start_shift,
    };
    shift.clamp(
        (cb_start - static_pos).min(0.0),
        (cb_end - (static_pos + size)).max(0.0),
    )
}
pub(crate) fn rect_contains(rect: PhysicalRect, point: PhysicalPoint) -> bool {
    let inside_x = point.x >= rect.x && point.x < rect.x + rect.width;
    let inside_y = point.y >= rect.y && point.y < rect.y + rect.height;
    inside_x && inside_y
}
pub(crate) use crate::fc::rect;
pub(crate) fn point(x: f32, y: f32) -> PhysicalPoint {
    PhysicalPoint { x, y }
}
#[cfg(test)]
mod line_lookup_tests;
#[cfg(test)]
mod placed_fragment_tests;
#[cfg(test)]
mod sticky_tests;
#[cfg(test)]
mod tests {
    use super::*;
    use crate::fragment::{Fragment, FragmentInit, FragmentTree, LineBox, StickyConstraint};
    use crate::geometry::{PhysicalEdges, PhysicalRect, PhysicalSize};
    use crate::{BoxId, FragmentId};
    use wave_dom::NodeId;

    fn node(index: u32) -> NodeId {
        NodeId::from_index(index).expect("node id")
    }
    fn fragment(node_index: Option<u32>, border_rect: PhysicalRect) -> FragmentInit {
        FragmentInit::new(
            BoxId::from_index(0).expect("box id"),
            node_index.map(node),
            border_rect,
        )
    }
    fn add(tree: &mut FragmentTree, node_index: Option<u32>, r: PhysicalRect) -> FragmentId {
        tree.alloc_fragment(fragment(node_index, r))
    }
    fn edit(tree: &mut FragmentTree, id: FragmentId) -> &mut Fragment {
        tree.get_mut(id).expect("fragment")
    }

    #[test]
    fn absolute_rect_sums_parents_and_subtracts_clipped_scroll() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 500.0, 500.0));
        let scroller = add(&mut tree, Some(1), rect(10.0, 20.0, 300.0, 200.0));
        edit(&mut tree, scroller).set_clips_overflow(true);
        let child = add(&mut tree, Some(2), rect(5.0, 7.0, 50.0, 40.0));
        tree.append_child(root, scroller);
        tree.append_child(scroller, child);
        tree.set_root(root);
        let mut scroll = ScrollState::default();
        scroll.set(scroller, point(15.0, 30.0));
        let abs = |id| absolute_border_rect(&tree, id, &scroll);
        assert_eq!(abs(scroller), Some(rect(10.0, 20.0, 300.0, 200.0)));
        assert_eq!(abs(child), Some(rect(0.0, -3.0, 50.0, 40.0)));
    }

    #[test]
    fn sticky_offset_pins_and_clamps_to_containing_block() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 800.0, 600.0));
        let scroller = add(&mut tree, Some(1), rect(0.0, 0.0, 300.0, 200.0));
        edit(&mut tree, scroller).set_clips_overflow(true);
        let index = tree.push_sticky(StickyConstraint {
            top: Some(10.0),
            containing_block: rect(0.0, 0.0, 300.0, 200.0),
            scroll_container_fragment: Some(scroller),
            ..Default::default()
        });
        let sticky = add(&mut tree, Some(2), rect(0.0, 50.0, 100.0, 40.0));
        edit(&mut tree, sticky).set_payload(FragmentPayload::Sticky(index));
        tree.append_child(root, scroller);
        tree.append_child(scroller, sticky);
        tree.set_root(root);
        let mut scroll = ScrollState::default();
        let offset = |s: &ScrollState| compute_sticky_offset(&tree, sticky, s);
        let abs = |s: &ScrollState| absolute_border_rect(&tree, sticky, s);
        assert_eq!(offset(&scroll), point(0.0, 0.0));
        scroll.set(scroller, point(0.0, 100.0));
        assert_eq!(offset(&scroll), point(0.0, 60.0));
        assert_eq!(abs(&scroll), Some(rect(0.0, 10.0, 100.0, 40.0)));
        scroll.set(scroller, point(0.0, 200.0));
        assert_eq!(offset(&scroll), point(0.0, 110.0));
    }

    #[test]
    fn client_rects_union_fragments() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 200.0, 200.0));
        let first = add(&mut tree, Some(5), rect(10.0, 20.0, 30.0, 40.0));
        let second = add(&mut tree, Some(5), rect(60.0, 20.0, 30.0, 40.0));
        tree.append_child(root, first);
        tree.append_child(root, second);
        tree.set_root(root);
        let scroll = ScrollState::default();
        let bounds = bounding_client_rect(&tree, node(5), &scroll);
        assert_eq!(bounds, Some(rect(10.0, 20.0, 80.0, 40.0)));
        let rects = client_rects(&tree, node(5), &scroll);
        assert_eq!(
            rects,
            vec![rect(10.0, 20.0, 30.0, 40.0), rect(60.0, 20.0, 30.0, 40.0),]
        );
    }

    #[test]
    fn offset_and_scroll_metrics_read_fragment_geometry() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 800.0, 600.0));
        let parent = add(&mut tree, Some(1), rect(20.0, 30.0, 200.0, 100.0));
        edit(&mut tree, parent).set_positioned(true);
        tree.set_border(
            parent,
            PhysicalEdges {
                top: 3.0,
                right: 2.0,
                bottom: 3.0,
                left: 2.0,
            },
        );
        tree.set_scroll_overflow(
            parent,
            PhysicalSize {
                width: 500.0,
                height: 400.0,
            },
        );
        let child = add(&mut tree, Some(2), rect(5.0, 7.0, 50.0, 40.0));
        tree.append_child(root, parent);
        tree.append_child(parent, child);
        tree.set_root(root);
        let metrics = offset_metrics(&tree, node(2)).expect("offset metrics");
        assert_eq!(metrics.offset_left, 3.0);
        assert_eq!(metrics.offset_top, 4.0);
        assert_eq!(metrics.offset_width, 50.0);
        assert_eq!(metrics.offset_height, 40.0);
        assert_eq!(metrics.offset_parent, Some(node(1)));
        let mut scroll = ScrollState::default();
        scroll.set(parent, point(12.0, 34.0));
        let metrics = scroll_metrics(&tree, node(1), &scroll).expect("scroll metrics");
        assert_eq!(metrics.client_width, 196.0);
        assert_eq!(metrics.client_height, 94.0);
        assert_eq!(metrics.scroll_width, 500.0);
        assert_eq!(metrics.scroll_height, 400.0);
        assert_eq!(metrics.scroll_left, 12.0);
        assert_eq!(metrics.scroll_top, 34.0);
    }

    #[test]
    fn hit_test_follows_stacking_order_and_reverse_tree_order() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 100.0, 100.0));
        let flow_a = add(&mut tree, Some(1), rect(0.0, 0.0, 80.0, 80.0));
        let positive = add(&mut tree, Some(2), rect(0.0, 0.0, 10.0, 10.0));
        edit(&mut tree, positive).set_positioned(true);
        edit(&mut tree, positive).set_stacking_context(true);
        tree.set_z_index(positive, Some(5));
        let flow_b = add(&mut tree, Some(3), rect(0.0, 0.0, 70.0, 70.0));
        let negative = add(&mut tree, Some(4), rect(0.0, 0.0, 90.0, 90.0));
        edit(&mut tree, negative).set_stacking_context(true);
        tree.set_z_index(negative, Some(-1));
        let positioned = add(&mut tree, Some(5), rect(0.0, 0.0, 60.0, 60.0));
        edit(&mut tree, positioned).set_positioned(true);
        for child in [flow_a, positive, flow_b, negative, positioned] {
            tree.append_child(root, child);
        }
        tree.set_root(root);
        let scroll = ScrollState::default();
        let hit = |x: f32, y: f32| hit_test(&tree, point(x, y), &scroll).map(|r| r.node_id);
        assert_eq!(hit(5.0, 5.0), Some(Some(node(2))));
        assert_eq!(hit(15.0, 15.0), Some(Some(node(5))));
        assert_eq!(hit(65.0, 65.0), Some(Some(node(3))));
        assert_eq!(hit(75.0, 75.0), Some(Some(node(1))));
        assert_eq!(hit(85.0, 85.0), Some(Some(node(4))));
        assert_eq!(hit(95.0, 95.0), Some(Some(node(0))));
    }

    #[test]
    fn stacking_walk_matches_between_paint_and_hit_orders() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 100.0, 100.0));
        let negative = add(&mut tree, Some(1), rect(0.0, 0.0, 100.0, 100.0));
        edit(&mut tree, negative).set_stacking_context(true);
        tree.set_z_index(negative, Some(-1));
        let float = add(&mut tree, Some(2), rect(0.0, 0.0, 100.0, 100.0));
        edit(&mut tree, float).set_float(true);
        let block = add(&mut tree, Some(3), rect(0.0, 0.0, 100.0, 100.0));
        let zero = add(&mut tree, Some(4), rect(0.0, 0.0, 100.0, 100.0));
        edit(&mut tree, zero).set_stacking_context(true);
        let positioned = add(&mut tree, Some(5), rect(0.0, 0.0, 100.0, 100.0));
        edit(&mut tree, positioned).set_positioned(true);
        let positioned_child = add(&mut tree, Some(6), rect(0.0, 0.0, 100.0, 100.0));
        tree.append_child(positioned, positioned_child);
        let inline = add(&mut tree, Some(7), rect(0.0, 0.0, 100.0, 100.0));
        edit(&mut tree, inline).set_inline_level(true);
        let nested = add(&mut tree, Some(8), rect(0.0, 0.0, 100.0, 100.0));
        edit(&mut tree, nested).set_stacking_context(true);
        tree.set_z_index(nested, Some(2));
        let nested_negative = add(&mut tree, Some(9), rect(0.0, 0.0, 100.0, 100.0));
        edit(&mut tree, nested_negative).set_stacking_context(true);
        tree.set_z_index(nested_negative, Some(-1));
        tree.append_child(nested, nested_negative);
        let sticky = add(&mut tree, Some(10), rect(0.0, 0.0, 100.0, 100.0));
        edit(&mut tree, sticky).set_positioned(true);
        let sticky_index = tree.push_sticky(StickyConstraint::default());
        edit(&mut tree, sticky).set_payload(FragmentPayload::Sticky(sticky_index));
        for child in [
            negative, float, block, zero, positioned, inline, nested, sticky,
        ] {
            tree.append_child(root, child);
        }
        tree.set_root(root);
        let mut paint = Vec::new();
        collect_stacking(&tree, root, &mut paint);
        // Paint keeps source flow order; hit order groups blocks before floats and inline.
        assert_eq!(
            paint,
            [
                root,
                negative,
                float,
                block,
                inline,
                zero,
                positioned,
                positioned_child,
                sticky,
                nested,
                nested_negative
            ]
        );
        let scroll = ScrollState::default();
        let mut hit: Vec<FragmentId> = hit_candidates(&tree, None, point(50.0, 50.0), &scroll)
            .map(|hit| hit.fragment_id)
            .collect();
        hit.reverse();
        assert_eq!(
            hit,
            [
                root,
                negative,
                block,
                float,
                inline,
                zero,
                positioned,
                positioned_child,
                sticky,
                nested,
                nested_negative
            ]
        );
    }

    fn layout_html(html: &str) -> (wave_dom::Document, crate::LayoutEngine) {
        let mut doc = wave_dom::Document::from_html(html);
        doc.resolve_styles();
        let mut text = wave_text::TextContext::new();
        let mut engine = crate::LayoutEngine::new();
        engine.layout_document(&doc, &mut text);
        (doc, engine)
    }

    fn query_node(doc: &wave_dom::Document, id: &str) -> NodeId {
        doc.query_selector(doc.root(), &format!("#{id}"))
            .expect("selector")
            .expect("node")
    }

    #[test]
    fn span_bounding_client_rect_uses_inline_line_items() {
        let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:300px'><span id='sp'>hello span</span></div></body></html>",
        );
        let span = query_node(&doc, "sp");
        let bounds =
            bounding_client_rect(engine.fragments(), span, engine.scroll()).expect("span bounds");
        assert!(bounds.width > 0.0, "width={}", bounds.width);
        assert!(bounds.height > 0.0, "height={}", bounds.height);
    }

    #[test]
    fn transform_translates_rect_and_hit_test() {
        let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='box' style='width:50px;height:40px;transform:translateX(100px)'></div></body></html>",
        );
        let box_node = query_node(&doc, "box");
        let bounds = bounding_client_rect(engine.fragments(), box_node, engine.scroll())
            .expect("transformed bounds");
        assert!((bounds.x - 100.0).abs() < 1e-2, "x={}", bounds.x);
        assert!((bounds.width - 50.0).abs() < 1e-2);
        let hit = hit_test(engine.fragments(), point(110.0, 10.0), engine.scroll())
            .and_then(|r| r.node_id);
        assert_eq!(hit, Some(box_node));
        let miss = hit_test(engine.fragments(), point(10.0, 10.0), engine.scroll())
            .and_then(|r| r.node_id);
        assert_ne!(miss, Some(box_node));
    }

    #[test]
    fn offset_parent_body_and_padding_edge() {
        let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body{margin:0;padding:10px;border:5px solid black}</style></head><body>\
             <div id='child' style='width:50px;height:20px'></div></body></html>",
        );
        let child = query_node(&doc, "child");
        let body = doc
            .query_selector(doc.root(), "body")
            .expect("selector")
            .expect("body");
        let metrics = offset_metrics(engine.fragments(), child).expect("offset metrics");
        assert_eq!(metrics.offset_parent, Some(body));
        assert!(
            (metrics.offset_left - 10.0).abs() < 1e-2,
            "left={}",
            metrics.offset_left
        );
        assert!(
            (metrics.offset_top - 10.0).abs() < 1e-2,
            "top={}",
            metrics.offset_top
        );
        let body_metrics = offset_metrics(engine.fragments(), body).expect("body metrics");
        assert_eq!(body_metrics.offset_parent, None);
    }

    #[test]
    fn hit_test_skips_pointer_events_none_and_visibility_hidden() {
        let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='p1' style='width:100px;height:100px;pointer-events:none'>\
             <div id='c1' style='width:50px;height:50px;pointer-events:auto'></div></div>\
             <div id='p2' style='width:100px;height:100px;visibility:hidden'>\
             <div id='c2' style='width:50px;height:50px;visibility:visible'></div></div></body></html>",
        );
        let c1 = query_node(&doc, "c1");
        let c2 = query_node(&doc, "c2");
        let p1 = query_node(&doc, "p1");
        let p2 = query_node(&doc, "p2");
        let hit1 = hit_test(engine.fragments(), point(10.0, 10.0), engine.scroll())
            .and_then(|r| r.node_id);
        assert_eq!(hit1, Some(c1));
        assert_ne!(hit1, Some(p1));
        let hit2 = hit_test(engine.fragments(), point(10.0, 110.0), engine.scroll())
            .and_then(|r| r.node_id);
        assert_eq!(hit2, Some(c2));
        assert_ne!(hit2, Some(p2));
    }

    #[test]
    fn nested_z_index_descendant_hits_over_sibling() {
        let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='wrap' style='width:100px;height:100px'>\
             <div id='top' style='position:absolute;left:0;top:0;width:60px;height:60px;z-index:5'></div></div>\
             <div id='sib' style='position:absolute;left:0;top:0;width:80px;height:80px;z-index:1'></div></body></html>",
        );
        let top = query_node(&doc, "top");
        let sib = query_node(&doc, "sib");
        let hit = hit_test(engine.fragments(), point(10.0, 10.0), engine.scroll())
            .and_then(|r| r.node_id);
        assert_eq!(hit, Some(top));
        assert_ne!(hit, Some(sib));
    }

    #[test]
    fn positioned_z_auto_child_recurse_into_parent_stacking_context() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 100.0, 100.0));
        let auto = add(&mut tree, Some(1), rect(0.0, 0.0, 80.0, 80.0));
        edit(&mut tree, auto).set_positioned(true);
        let z_high = add(&mut tree, Some(2), rect(0.0, 0.0, 10.0, 10.0));
        edit(&mut tree, z_high).set_positioned(true);
        edit(&mut tree, z_high).set_stacking_context(true);
        tree.set_z_index(z_high, Some(5));
        let sibling = add(&mut tree, Some(3), rect(0.0, 0.0, 60.0, 60.0));
        edit(&mut tree, sibling).set_stacking_context(true);
        tree.set_z_index(sibling, Some(1));
        tree.append_child(auto, z_high);
        tree.append_child(root, auto);
        tree.append_child(root, sibling);
        tree.set_root(root);
        let scroll = ScrollState::default();
        let hit = hit_test(&tree, point(5.0, 5.0), &scroll).map(|r| r.node_id);
        assert_eq!(hit, Some(Some(node(2))));
    }

    #[test]
    fn root_document_scroll_shifts_descendants_without_clipping() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 500.0, 500.0));
        let child = add(&mut tree, Some(1), rect(10.0, 20.0, 50.0, 40.0));
        tree.append_child(root, child);
        tree.set_root(root);
        let mut scroll = ScrollState::default();
        scroll.set(root, point(15.0, 30.0));
        assert_eq!(
            absolute_border_rect(&tree, child, &scroll),
            Some(rect(-5.0, -10.0, 50.0, 40.0))
        );
    }

    #[test]
    fn inline_span_offset_and_scroll_metrics_fall_back_to_line_items() {
        let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body{margin:0;padding:10px}</style></head><body>\
             <div id='host' style='width:300px'><span id='sp'>hello span</span></div></body></html>",
        );
        let span = query_node(&doc, "sp");
        let metrics = offset_metrics(engine.fragments(), span).expect("span offset metrics");
        assert!(metrics.offset_width > 0.0, "width={}", metrics.offset_width);
        assert!(
            metrics.offset_height > 0.0,
            "height={}",
            metrics.offset_height
        );
        assert!(metrics.offset_parent.is_some());
        let scroll =
            scroll_metrics(engine.fragments(), span, engine.scroll()).expect("span scroll metrics");
        assert!(scroll.client_width > 0.0);
    }

    #[test]
    fn offset_metrics_ignore_transforms() {
        let (doc, engine) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='box' style='width:50px;height:40px;transform:translateX(100px)'></div></body></html>",
        );
        let box_node = query_node(&doc, "box");
        let bounds = bounding_client_rect(engine.fragments(), box_node, engine.scroll())
            .expect("transformed bounds");
        assert!((bounds.x - 100.0).abs() < 1e-2);
        let metrics = offset_metrics(engine.fragments(), box_node).expect("offset metrics");
        assert!(
            (metrics.offset_left).abs() < 1e-2,
            "left={}",
            metrics.offset_left
        );
    }

    #[test]
    fn root_scroll_offsets_root_and_fixed_elements_ignore_scroll() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 500.0, 500.0));
        let fixed = add(&mut tree, Some(1), rect(10.0, 20.0, 50.0, 40.0));
        edit(&mut tree, fixed).set_fixed_position(true);
        let fixed_child = add(&mut tree, Some(2), rect(5.0, 5.0, 30.0, 20.0));
        tree.append_child(root, fixed);
        tree.append_child(fixed, fixed_child);
        tree.set_root(root);
        let mut scroll = ScrollState::default();
        scroll.set(root, point(15.0, 30.0));
        assert_eq!(
            absolute_border_rect(&tree, root, &scroll),
            Some(rect(-15.0, -30.0, 500.0, 500.0))
        );
        assert_eq!(
            absolute_border_rect(&tree, fixed, &scroll),
            Some(rect(10.0, 20.0, 50.0, 40.0))
        );
        assert_eq!(
            absolute_border_rect(&tree, fixed_child, &scroll),
            Some(rect(15.0, 25.0, 30.0, 20.0))
        );
        let hit = hit_test(&tree, point(20.0, 30.0), &scroll).map(|r| r.node_id);
        assert_eq!(hit, Some(Some(node(2))));

        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 500.0, 500.0));
        let scroller = add(&mut tree, Some(1), rect(0.0, 0.0, 300.0, 200.0));
        edit(&mut tree, scroller).set_clips_overflow(true);
        let fixed = add(&mut tree, Some(3), rect(0.0, 50.0, 100.0, 40.0));
        edit(&mut tree, fixed).set_fixed_position(true);
        tree.append_child(root, scroller);
        tree.append_child(scroller, fixed);
        tree.set_root(root);
        let mut scroll = ScrollState::default();
        scroll.set(scroller, point(0.0, 100.0));
        assert_eq!(
            absolute_border_rect(&tree, fixed, &scroll),
            Some(rect(0.0, 50.0, 100.0, 40.0))
        );
        let hit = hit_test(&tree, point(10.0, 60.0), &scroll).map(|r| r.node_id);
        assert_eq!(hit, Some(Some(node(3))));
    }

    #[test]
    fn sticky_hit_test_uses_pinned_position() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 800.0, 600.0));
        let scroller = add(&mut tree, Some(1), rect(0.0, 0.0, 300.0, 200.0));
        edit(&mut tree, scroller).set_clips_overflow(true);
        let index = tree.push_sticky(StickyConstraint {
            top: Some(10.0),
            containing_block: rect(0.0, 0.0, 300.0, 200.0),
            scroll_container_fragment: Some(scroller),
            ..Default::default()
        });
        let sticky = add(&mut tree, Some(2), rect(0.0, 50.0, 100.0, 40.0));
        edit(&mut tree, sticky).set_payload(FragmentPayload::Sticky(index));
        tree.append_child(root, scroller);
        tree.append_child(scroller, sticky);
        tree.set_root(root);
        let mut scroll = ScrollState::default();
        scroll.set(scroller, point(0.0, 100.0));
        let hit = hit_test(&tree, point(10.0, 20.0), &scroll).map(|r| r.node_id);
        assert_eq!(hit, Some(Some(node(2))));
        let miss = hit_test(&tree, point(10.0, 60.0), &scroll).map(|r| r.node_id);
        assert_ne!(miss, Some(Some(node(2))));
    }

    fn add_text_lines(tree: &mut FragmentTree, frag: FragmentId, lines: &[(PhysicalRect, NodeId)]) {
        let mut boxes = Vec::new();
        for &(rect, text) in lines {
            let item = LineItem::TextRun {
                node_id: Some(text),
                generated_by: None,
                font_id: 0,
                font_size_px: 10.0,
                glyph_start: 0,
                glyph_len: 0,
                source_start: 0,
                source_end: 1,
                x: rect.x,
                y: rect.y,
                width: rect.width,
                is_rtl: false,
                is_vertical: false,
            };
            let (item_start, item_len) = tree.push_line_items(&[item]);
            boxes.push(LineBox {
                rect,
                ascent: 8.0,
                descent: 2.0,
                item_start,
                item_len,
                ..Default::default()
            });
        }
        let (start, len) = tree.push_lines(boxes);
        edit(tree, frag).set_payload(FragmentPayload::LineRange { start, len });
    }

    #[test]
    fn inline_lines_follow_the_scroll_of_their_scroller() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 800.0, 600.0));
        let scroller = add(&mut tree, Some(1), rect(0.0, 0.0, 300.0, 100.0));
        edit(&mut tree, scroller).set_clips_overflow(true);
        tree.append_child(root, scroller);
        tree.set_root(root);
        let lines = [
            (rect(0.0, 0.0, 50.0, 20.0), node(2)),
            (rect(0.0, 150.0, 50.0, 20.0), node(3)),
        ];
        add_text_lines(&mut tree, scroller, &lines);
        tree.register_inline_node(node(2), scroller);
        tree.register_inline_node(node(3), scroller);
        let atomic = add(&mut tree, Some(4), rect(100.0, 150.0, 40.0, 20.0));
        tree.append_child(scroller, atomic);
        let mut scroll = ScrollState::default();
        scroll.set(scroller, point(0.0, 100.0));
        let late = client_rects(&tree, node(3), &scroll);
        assert_eq!(late, vec![rect(0.0, 50.0, 50.0, 20.0)]);
        let hit = hit_test(&tree, point(10.0, 55.0), &scroll).and_then(|r| r.node_id);
        assert_eq!(hit, Some(node(3)));
        let top = hit_test(&tree, point(10.0, 5.0), &scroll).and_then(|r| r.node_id);
        assert_eq!(top, Some(node(1)));
        let border = absolute_border_rect(&tree, scroller, &scroll);
        assert_eq!(border, Some(rect(0.0, 0.0, 300.0, 100.0)));
        let moved = absolute_border_rect(&tree, atomic, &scroll);
        assert_eq!(moved, Some(rect(100.0, 50.0, 40.0, 20.0)));
    }

    #[test]
    fn text_rects_follow_the_scroll_of_the_inline_lines() {
        let (doc, mut engine) = layout_html(
            "<!doctype html><html><head><style>body{margin:0;font:20px/30px monospace}\
             #c{width:400px;height:60px;overflow:auto}</style></head><body>\
             <div id='c'><span id='a'>aa</span><br><span id='b'>bb</span></div></body></html>",
        );
        let scroller = engine.fragments().fragments_for_node(query_node(&doc, "c"))[0];
        engine.scroll_mut().set(scroller, point(0.0, 20.0));
        let span = query_node(&doc, "b");
        let bounds = bounding_client_rect(engine.fragments(), span, engine.scroll());
        assert_eq!(bounds, Some(rect(0.0, 15.0, 24.0, 20.0)));
        let text = doc
            .links(span)
            .and_then(|links| links.first_child())
            .expect("text");
        let text_ctx = wave_text::TextContext::new();
        let rects = engine.text_rects(&doc, &text_ctx, text, 0..2);
        assert_eq!(rects, vec![rect(0.0, 15.0, 24.0, 20.0)]);
    }

    #[test]
    fn sticky_pins_at_zero_scroll_in_bounds_and_hit_test() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 800.0, 600.0));
        let scroller = add(&mut tree, Some(1), rect(0.0, 0.0, 300.0, 200.0));
        edit(&mut tree, scroller).set_clips_overflow(true);
        let index = tree.push_sticky(StickyConstraint {
            top: Some(10.0),
            containing_block: rect(0.0, 0.0, 300.0, 200.0),
            scroll_container_fragment: Some(scroller),
            ..Default::default()
        });
        let sticky = add(&mut tree, Some(2), rect(0.0, 0.0, 100.0, 40.0));
        edit(&mut tree, sticky).set_payload(FragmentPayload::Sticky(index));
        tree.append_child(root, scroller);
        tree.append_child(scroller, sticky);
        tree.set_root(root);
        let scroll = ScrollState::default();
        assert_eq!(
            absolute_border_rect(&tree, sticky, &scroll),
            Some(rect(0.0, 10.0, 100.0, 40.0))
        );
        assert_eq!(
            bounding_client_rect(&tree, node(2), &scroll),
            Some(rect(0.0, 10.0, 100.0, 40.0))
        );
        let hit = hit_test(&tree, point(10.0, 15.0), &scroll).map(|r| r.node_id);
        assert_eq!(hit, Some(Some(node(2))));
        let miss = hit_test(&tree, point(10.0, 5.0), &scroll).map(|r| r.node_id);
        assert_ne!(miss, Some(Some(node(2))));
    }

    #[test]
    fn positioned_z_auto_hits_over_later_in_flow_sibling() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 100.0, 100.0));
        let flow_before = add(&mut tree, Some(1), rect(0.0, 0.0, 80.0, 80.0));
        let auto = add(&mut tree, Some(2), rect(0.0, 0.0, 60.0, 60.0));
        edit(&mut tree, auto).set_positioned(true);
        let flow_after = add(&mut tree, Some(3), rect(0.0, 0.0, 70.0, 70.0));
        tree.append_child(root, flow_before);
        tree.append_child(root, auto);
        tree.append_child(root, flow_after);
        tree.set_root(root);
        let scroll = ScrollState::default();
        let hit = hit_test(&tree, point(10.0, 10.0), &scroll).map(|r| r.node_id);
        assert_eq!(hit, Some(Some(node(2))));
        let hit_outside = hit_test(&tree, point(65.0, 65.0), &scroll).map(|r| r.node_id);
        assert_eq!(hit_outside, Some(Some(node(3))));
    }

    #[test]
    fn hit_test_respects_overflow_clips() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 100.0, 100.0));
        let clipper = add(&mut tree, Some(1), rect(10.0, 10.0, 20.0, 20.0));
        edit(&mut tree, clipper).set_clips_overflow(true);
        let child = add(&mut tree, Some(2), rect(0.0, 0.0, 50.0, 50.0));
        tree.append_child(root, clipper);
        tree.append_child(clipper, child);
        tree.set_root(root);
        let scroll = ScrollState::default();
        let hit = |x: f32, y: f32| hit_test(&tree, point(x, y), &scroll).map(|r| r.node_id);
        assert_eq!(hit(20.0, 20.0), Some(Some(node(2))));
        assert_eq!(hit(40.0, 40.0), Some(Some(node(0))));
    }

    #[test]
    fn sticky_respects_own_margins_scroller_padding_and_transforms() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 800.0, 600.0));
        let scroller = add(&mut tree, Some(1), rect(0.0, 0.0, 100.0, 240.0));
        edit(&mut tree, scroller).set_clips_overflow(true);
        tree.set_padding(
            scroller,
            PhysicalEdges {
                top: 20.0,
                right: 0.0,
                bottom: 20.0,
                left: 0.0,
            },
        );
        let container = add(&mut tree, Some(2), rect(0.0, 120.0, 100.0, 300.0));
        let sticky = add(&mut tree, Some(3), rect(0.0, 115.0, 100.0, 100.0));
        tree.set_margin(
            sticky,
            PhysicalEdges {
                top: 15.0,
                right: 15.0,
                bottom: 15.0,
                left: 15.0,
            },
        );
        let index = tree.push_sticky(StickyConstraint {
            top: Some(0.0),
            containing_block: rect(0.0, 120.0, 100.0, 300.0),
            containing_block_fragment: Some(scroller),
            scroll_container_fragment: Some(scroller),
            ..Default::default()
        });
        edit(&mut tree, sticky).set_payload(FragmentPayload::Sticky(index));
        tree.append_child(root, scroller);
        tree.append_child(scroller, container);
        tree.append_child(container, sticky);
        tree.set_root(root);

        let mut scroll = ScrollState::default();
        scroll.set(scroller, point(0.0, 315.0));
        assert_eq!(
            compute_sticky_offset(&tree, sticky, &scroll),
            point(0.0, 70.0)
        );

        tree.set_transform(
            container,
            Some([1.0, 0.0, 0.0, 1.0, 0.0, 100.0]),
            [0.5, 0.5],
        );
        assert_eq!(
            compute_sticky_offset(&tree, sticky, &scroll),
            point(0.0, 70.0)
        );
        assert_eq!(
            absolute_border_rect(&tree, sticky, &scroll),
            Some(rect(0.0, 90.0, 100.0, 100.0))
        );

        let raw = sticky_raw_insets(
            &tree,
            node(3),
            [
                LengthPctAuto::Percent(0.1),
                LengthPctAuto::Auto,
                LengthPctAuto::Auto,
                LengthPctAuto::Percent(0.25),
            ],
            PhysicalSize {
                width: 800.0,
                height: 600.0,
            },
        )
        .expect("raw insets");
        assert_eq!(raw, [Some(20.0), None, None, Some(25.0)]);
    }

    #[test]
    fn anonymous_stacking_context_sorts_above_same_z_index_elements() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 100.0, 100.0));
        let flow = add(&mut tree, Some(1), rect(0.0, 0.0, 80.0, 80.0));
        let anonymous = add(&mut tree, None, rect(0.0, 0.0, 40.0, 40.0));
        edit(&mut tree, anonymous).set_stacking_context(true);
        tree.set_z_index(anonymous, Some(1));
        let real = add(&mut tree, Some(3), rect(0.0, 0.0, 60.0, 60.0));
        edit(&mut tree, real).set_stacking_context(true);
        tree.set_z_index(real, Some(1));
        for child in [flow, anonymous, real] {
            tree.append_child(root, child);
        }
        tree.set_root(root);
        let mut order = Vec::new();
        collect_stacking_order(&tree, &(), root, (), &mut order);
        // The fallback key sorts above every node index, as it does on 64-bit targets.
        assert_eq!(order, [root, flow, real, anonymous]);
    }

    #[test]
    fn rotated_clipping_ancestor_clips_by_its_quad_not_its_bounds() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 300.0, 300.0));
        let clipper = add(&mut tree, Some(1), rect(50.0, 50.0, 100.0, 100.0));
        edit(&mut tree, clipper).set_clips_overflow(true);
        let c = std::f32::consts::FRAC_1_SQRT_2;
        tree.set_transform(clipper, Some([c, c, -c, c, 0.0, 0.0]), [0.5, 0.5]);
        let child = add(&mut tree, Some(2), rect(0.0, 0.0, 200.0, 200.0));
        tree.append_child(root, clipper);
        tree.append_child(clipper, child);
        tree.set_root(root);
        let scroll = ScrollState::default();
        // 60px past the clipper's right edge: inside its rotated bounds, outside its padding box.
        let outside = 100.0 + 60.0 * c;
        let hit = hit_test(&tree, point(outside, outside), &scroll).and_then(|r| r.node_id);
        assert_eq!(hit, Some(node(0)));
        let inside = hit_test(&tree, point(100.0, 100.0), &scroll).and_then(|r| r.node_id);
        assert_eq!(inside, Some(node(2)));
    }

    #[test]
    fn boxless_node_has_no_rects_when_text_is_evicted() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, Some(0), rect(0.0, 0.0, 200.0, 200.0));
        let evicted = tree.alloc_fragment(
            fragment(Some(1), rect(0.0, 0.0, 100.0, 20.0))
                .payload(FragmentPayload::EvictedInline { line_count: 1 }),
        );
        tree.append_child(root, evicted);
        tree.set_root(root);
        assert!(tree.has_evicted());
        let scroll = ScrollState::default();
        assert_eq!(
            node_rects(&tree, node(2), &scroll),
            Vec::<PhysicalRect>::new()
        );
        assert_eq!(
            node_rects(&tree, node(1), &scroll),
            vec![rect(0.0, 0.0, 100.0, 20.0)]
        );
    }
}
