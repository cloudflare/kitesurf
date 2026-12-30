// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fragment-to-viewport transforms and the matrix math behind them.

use crate::fragment::{Fragment, FragmentTree};
use crate::geometry::{PhysicalPoint, PhysicalRect};
use crate::style_extract::{mul_mat4, translate_mat4};
use crate::FragmentId;

use super::sticky::{anchor_scroll_shift, is_sticky, next_sticky_shift};
use super::{point, rect, ScrollState};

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
pub(super) enum RectTransform {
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

/// A fragment-to-viewport transform: affine, or projective when a perspective step ran.
enum ViewportTransform {
    Affine(Mat),
    Projective([f32; 16]),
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
    // Plain offsets are added to `pending` until a transform is met, which builds the
    // affine matrix once; the 4x4 matrix is built only when a perspective step runs.
    let has_transforms = tree.has_transforms();
    let root = tree.root();
    let mut affine: Option<Mat> = None;
    let mut pending = (0.0f32, 0.0f32);
    let mut matrix: Option<[f32; 16]> = None;
    let mut current = Some(frag_id);
    let mut loaded = current.and_then(|id| tree.get(id));
    let mut fixed_below = false;
    let mut sticky = None;
    let mut saw_perspective = false;
    while let Some(id) = current {
        let fragment = loaded?;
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
                let m = matrix.get_or_insert_with(mat4_identity);
                *m = mul_mat4(&step, m);
            } else if has_transforms {
                if let Some(transform) = tree.transform(id) {
                    let origin = tree.transform_origin_pct(id);
                    let step =
                        transform_about(transform, rect.width * origin[0], rect.height * origin[1]);
                    let m = matrix.get_or_insert_with(mat4_identity);
                    *m = mul_mat4(&mat4_from_affine(step), m);
                    let base = affine.get_or_insert_with(|| mat_translate(pending.0, pending.1));
                    *base = mat_mul(step, *base);
                }
            }
        } else if has_transforms {
            if let Some(transform) = tree.transform(id) {
                let origin = tree.transform_origin_pct(id);
                let rect = fragment.border_rect;
                let step =
                    transform_about(transform, rect.width * origin[0], rect.height * origin[1]);
                let base = affine.get_or_insert_with(|| mat_translate(pending.0, pending.1));
                *base = mat_mul(step, *base);
            }
        }
        let shift = match scroll {
            Some(scroll) if apply_sticky && is_sticky(fragment) => {
                next_sticky_shift(tree, id, scroll, &mut sticky)
            }
            Some(scroll) if apply_sticky && fragment.is_anchored() => {
                anchor_scroll_shift(tree, id, scroll)
            }
            _ => PhysicalPoint::default(),
        };
        let x = fragment.border_rect.x + shift.x;
        let y = fragment.border_rect.y + shift.y;
        if projective {
            let m = matrix.get_or_insert_with(mat4_identity);
            *m = mul_mat4(&translate_mat4(x, y, 0.0), m);
        }
        match &mut affine {
            Some(m) => {
                m[4] += x;
                m[5] += y;
            }
            None => {
                pending.0 += x;
                pending.1 += y;
            }
        }
        let mut scroll_step = |scroll_id: FragmentId| {
            let Some(scroll) = scroll else {
                return;
            };
            let offset = scroll.get(scroll_id);
            if projective {
                let m = matrix.get_or_insert_with(mat4_identity);
                *m = mul_mat4(&translate_mat4(-offset.x, -offset.y, 0.0), m);
            }
            match &mut affine {
                Some(m) => {
                    m[4] += -offset.x;
                    m[5] += -offset.y;
                }
                None => {
                    pending.0 += -offset.x;
                    pending.1 += -offset.y;
                }
            }
        };
        if id == frag_id && root == Some(id) && !fixed_below {
            scroll_step(id);
        }
        current = fragment.parent;
        loaded = current.and_then(|parent_id| tree.get(parent_id));
        if let (Some(parent_id), Some(parent)) = (current, loaded) {
            if (parent.clips_overflow() || root == Some(parent_id)) && !fixed_below {
                scroll_step(parent_id);
            }
        }
    }
    Some(if projective && saw_perspective {
        ViewportTransform::Projective(matrix.unwrap_or_else(mat4_identity))
    } else {
        ViewportTransform::Affine(affine.unwrap_or_else(|| mat_translate(pending.0, pending.1)))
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
        ViewportTransform::Projective(_) => None,
    }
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

pub(super) fn fragment_to_viewport_for_rect(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: Option<&ScrollState>,
) -> Option<RectTransform> {
    let projective = tree.has_perspective();
    match viewport_walk(tree, frag_id, scroll, true, projective)? {
        ViewportTransform::Affine(matrix) => Some(RectTransform::Affine(matrix)),
        ViewportTransform::Projective(matrix) => Some(RectTransform::Projective(matrix)),
    }
}

/// Applies the inverse of `transform` to a viewport point.
fn map_local(transform: RectTransform, x: f32, y: f32) -> Option<(f32, f32)> {
    let (lx, ly) = match transform {
        RectTransform::Affine(matrix) => {
            let inv = mat_invert(matrix)?;
            mat_apply(inv, x, y)
        }
        RectTransform::Projective(matrix) => {
            let inv = homography_inverse(&matrix)?;
            let w = inv[6] * f64::from(x) + inv[7] * f64::from(y) + inv[8];
            if w == 0.0 || !w.is_finite() {
                return None;
            }
            let lx = (inv[0] * f64::from(x) + inv[1] * f64::from(y) + inv[2]) / w;
            let ly = (inv[3] * f64::from(x) + inv[4] * f64::from(y) + inv[5]) / w;
            (lx as f32, ly as f32)
        }
    };
    (lx.is_finite() && ly.is_finite()).then_some((lx, ly))
}

/// Maps a viewport point into the local space of a fragment, inverting the projection that
/// bounding rects use.
pub(crate) fn viewport_to_local(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: Option<&ScrollState>,
    x: f32,
    y: f32,
) -> Option<(f32, f32)> {
    let transform = fragment_to_viewport_for_rect(tree, frag_id, scroll)?;
    map_local(transform, x, y)
}

/// Local bounding box of the 1x1 viewport pixel Chrome hit-tests at `(x, y)`.
pub(crate) fn viewport_pixel_to_local(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: Option<&ScrollState>,
    x: f32,
    y: f32,
) -> Option<PhysicalRect> {
    let transform = fragment_to_viewport_for_rect(tree, frag_id, scroll)?;
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for (px, py) in [(x, y), (x + 1.0, y), (x + 1.0, y + 1.0), (x, y + 1.0)] {
        let (lx, ly) = map_local(transform, px, py)?;
        min_x = min_x.min(lx);
        min_y = min_y.min(ly);
        max_x = max_x.max(lx);
        max_y = max_y.max(ly);
    }
    Some(rect(min_x, min_y, max_x - min_x, max_y - min_y))
}

fn homography_inverse(m: &[f32; 16]) -> Option<[f64; 9]> {
    let [a, b, c, d, e, f, g, h, i] =
        [m[0], m[4], m[12], m[1], m[5], m[13], m[3], m[7], m[15]].map(f64::from);
    let det2 = |x: f64, y: f64, z: f64, w: f64| x * w - y * z;
    let det = a * det2(e, f, h, i) - b * det2(d, f, g, i) + c * det2(d, e, g, h);
    if det == 0.0 || !det.is_finite() {
        return None;
    }
    let inv = [
        det2(e, f, h, i),
        det2(c, b, i, h),
        det2(b, c, e, f),
        det2(f, d, i, g),
        det2(a, c, g, i),
        det2(c, a, f, d),
        det2(d, e, g, h),
        det2(b, a, h, g),
        det2(a, b, d, e),
    ];
    Some(inv.map(|value| value / det))
}

pub(super) fn transform_client_rect(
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

pub(crate) fn origin(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: Option<&ScrollState>,
) -> Option<PhysicalPoint> {
    let matrix = raw_fragment_to_viewport(tree, frag_id, scroll)?;
    let (x, y) = mat_apply(matrix, 0.0, 0.0);
    Some(point(x, y))
}
