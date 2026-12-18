// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Clip-space position of one compact vertex.
#[inline]
pub(super) fn vert_clip(v: &[f32]) -> [f32; 4] {
    [
        v.first().copied().unwrap_or(0.0),
        v.get(1).copied().unwrap_or(0.0),
        v.get(2).copied().unwrap_or(0.0),
        v.get(3).copied().unwrap_or(0.0),
    ]
}

/// `gl_PointSize` of one compact vertex.
#[inline]
pub(super) fn vert_point_size(v: &[f32]) -> f32 {
    v.get(CLIP_HEADER_FLOATS - 1).copied().unwrap_or(1.0)
}

/// Varying `slot` of one compact vertex.
#[inline]
pub(super) fn vert_varying(v: &[f32], slot: usize) -> f32 {
    v.get(CLIP_HEADER_FLOATS + slot).copied().unwrap_or(0.0)
}

/// One of the three clip planes the triangle clipper cuts against.
#[derive(Clone, Copy)]
pub(super) enum ClipPlane {
    BehindEye,
    Near,
    Far,
}

/// Signed distance of one vertex to `plane`, preserving the original closure arithmetic.
#[inline(always)]
pub(super) fn clip_plane_distance(plane: ClipPlane, v: &[f32]) -> f32 {
    match plane {
        ClipPlane::BehindEye => v.get(3).copied().unwrap_or(0.0) - EYE_CLIP_W,
        ClipPlane::Near => v.get(2).copied().unwrap_or(0.0) + v.get(3).copied().unwrap_or(0.0),
        ClipPlane::Far => v.get(3).copied().unwrap_or(0.0) - v.get(2).copied().unwrap_or(0.0),
    }
}

/// Half-space clip of a convex polygon, interpolating clip-space attributes linearly.
#[inline(never)]
pub(super) fn clip_halfspace(
    poly: &ClipPoly,
    n: usize,
    stride: usize,
    out: &mut ClipPoly,
    plane: ClipPlane,
) -> usize {
    let mut m = 0usize;
    let n = n.min(MAX_CLIP_VERTS);
    for i in 0..n {
        let next = if i + 1 == n { 0 } else { i + 1 };
        let (Some(arow), Some(brow)) = (poly.get(i), poly.get(next)) else {
            continue;
        };
        let a = arow.get(..stride).unwrap_or(&[]);
        let b = brow.get(..stride).unwrap_or(&[]);
        let fa = clip_plane_distance(plane, a);
        let fb = clip_plane_distance(plane, b);
        if fa >= 0.0 {
            if let Some(dst) = out.get_mut(m) {
                for (d, &s) in dst.iter_mut().zip(a) {
                    *d = s;
                }
            }
            m += 1;
        }
        if (fa >= 0.0) != (fb >= 0.0) {
            let denom = fa - fb;
            if denom != 0.0 && m < MAX_CLIP_VERTS {
                if let Some(dst) = out.get_mut(m) {
                    lerp_vertex(a, b, fa / denom, dst);
                }
                m += 1;
            }
        }
        if m >= MAX_CLIP_VERTS {
            break;
        }
    }
    m
}

/// Interpolates every stored float of two vertices, clip position included.
pub(super) fn lerp_vertex(a: &[f32], b: &[f32], t: f32, out: &mut [f32]) {
    for (dst, (&av, &bv)) in out.iter_mut().zip(a.iter().zip(b.iter())) {
        *dst = av + (bv - av) * t;
    }
}

/// Projects one clip-space vertex, or `None` when it is not in front of the eye.
pub(super) fn project_clip(
    clip: [f32; 4],
    state: &DrawState,
    height: f32,
) -> Option<([f32; 2], f32, f32)> {
    let w = clip[3];
    if !w.is_finite() || w <= MIN_CLIP_W {
        return None;
    }
    let inv_w = 1.0 / w;
    let vp = state.viewport;
    let nx = clip[0] * inv_w;
    let ny = clip[1] * inv_w;
    let nz = clip[2] * inv_w;
    let sx = vp.x as f32 + (nx * 0.5 + 0.5) * vp.w as f32 - state.sample_offset[0];
    let sy_top = height - (vp.y as f32 + (ny * 0.5 + 0.5) * vp.h as f32) - state.sample_offset[1];
    let range = state.depth.range_far - state.depth.range_near;
    let sz = (nz * 0.5 + 0.5) * range + state.depth.range_near;
    Some(([sx, sy_top], sz, inv_w))
}

/// Projects a clipped vertex after lifting `w` to the eye plane. `lerp_vertex` rounds at the
/// endpoints' magnitude, so an eye-plane vertex can land on or below `MIN_CLIP_W` and would
/// otherwise drop the whole polygon it belongs to.
pub(super) fn project_clipped_vertex(
    vertex: &[f32],
    state: &DrawState,
    height: f32,
) -> Option<([f32; 2], f32, f32)> {
    let mut clip = vert_clip(vertex);
    clip[3] = clip[3].max(EYE_CLIP_W);
    project_clip(clip, state, height)
}

/// Top-down pixel region covered by the viewport, target bounds, and scissor.
pub(super) fn clip_rect(state: &DrawState, target: &RenderTarget) -> Option<Rect> {
    let vp = state.viewport;
    if vp.w <= 0 || vp.h <= 0 {
        return None;
    }
    let w = i64::from(target.width);
    let h = i64::from(target.height);
    let vx0 = i64::from(vp.x);
    let vx1 = vx0 + i64::from(vp.w);
    let vy0 = i64::from(vp.y);
    let vy1 = vy0 + i64::from(vp.h);
    let x0 = vx0.clamp(0, w);
    let x1 = vx1.clamp(0, w);
    let y0 = (h - vy1).clamp(0, h);
    let y1 = (h - vy0).clamp(0, h);
    let view = Rect {
        x: x0 as i32,
        y: y0 as i32,
        w: (x1 - x0).max(0) as i32,
        h: (y1 - y0).max(0) as i32,
    };
    if view.is_empty() {
        return None;
    }
    // `gl_scissor_to_topdown(None)` is the full target, so intersecting is unconditional.
    let region = view.intersect(target.gl_scissor_to_topdown(state.scissor));
    if region.is_empty() {
        None
    } else {
        Some(region)
    }
}

/// Highest shader output that reaches an attached plane, so a single-attachment target
/// keeps the one-output fast paths even when the shader declares more outputs.
pub(super) fn effective_color_outputs(
    declared: usize,
    state: &DrawState,
    target: &RenderTarget,
) -> usize {
    let cap = declared.min(MAX_MRT_OUTPUTS);
    let mut outputs = 0;
    for (i, slot) in state.draw_buffers.iter().enumerate().take(cap) {
        let attached = match *slot {
            Some(att) => target.colors.get(att).is_some_and(Option::is_some),
            None => false,
        };
        if attached {
            outputs = i + 1;
        }
    }
    outputs.min(target.colors.len())
}

/// True when this draw can reach at least one color plane.
pub(super) fn writes_any_color(state: &DrawState, target: &RenderTarget) -> bool {
    if !state.color_mask.iter().any(|m| *m) {
        return false;
    }
    state
        .draw_buffers
        .iter()
        .flatten()
        .any(|att| target.colors.get(*att).is_some_and(Option::is_some))
}

pub(super) fn sanitize_depth(z: f32) -> f32 {
    if z.is_finite() {
        z.clamp(0.0, 1.0)
    } else {
        1.0
    }
}

/// Four-lane `sanitize_depth`: finite values clamp, NaN and infinities become 1.0.
/// A lane compare plus one select matches the scalar `is_finite` branch exactly.
#[inline(always)]
pub(super) fn sanitize_depth_lane(z: Lane4) -> Lane4 {
    let one = Lane4::splat_f32(1.0);
    let finite = z.abs().lt(Lane4::splat_f32(f32::INFINITY));
    let clamped = z.max(Lane4::zero()).min(one);
    Lane4::select(finite, clamped, one)
}

/// Four-lane `resolve_frag_depth`: NaN keeps the sanitized interpolated depth, the
/// rest clamp to `0..=1`, matching the scalar branch and clamp bit for bit.
#[inline(always)]
pub(super) fn resolve_frag_depth_lane(written: Lane4, interpolated: Lane4) -> Lane4 {
    let clamped = written.max(Lane4::zero()).min(Lane4::splat_f32(1.0));
    Lane4::select(written.ne(written), interpolated, clamped)
}

/// Four-lane `sanitize_depth` plus a bitmask of non-finite input lanes.
#[inline(always)]
pub(super) fn sanitize_depth_lane_masked(z: Lane4) -> (Lane4, u32) {
    let one = Lane4::splat_f32(1.0);
    let finite = z.abs().lt(Lane4::splat_f32(f32::INFINITY));
    let clamped = z.max(Lane4::zero()).min(one);
    (
        Lane4::select(finite, clamped, one),
        (!finite.bitmask()) & 0xF,
    )
}

pub(super) fn stencil_face(state: &DrawState, front: bool) -> &StencilFace {
    if front {
        &state.stencil.front
    } else {
        &state.stencil.back
    }
}

/// True when any stencil face can change the buffer, so a tile must write it back.
pub(super) fn stencil_ops_write(state: &DrawState) -> bool {
    let writes = |f: &StencilFace| {
        f.fail != crate::target::StencilOp::Keep
            || f.zfail != crate::target::StencilOp::Keep
            || f.zpass != crate::target::StencilOp::Keep
    };
    writes(&state.stencil.front) || writes(&state.stencil.back)
}

/// Clips a segment's parameter interval against one half-space `fa + t * (fb - fa) >= 0`.
#[inline(always)]
pub(super) fn clip_segment_plane(fa: f32, fb: f32, t0: &mut f32, t1: &mut f32) -> bool {
    let a_in = fa >= 0.0;
    let b_in = fb >= 0.0;
    if !a_in && !b_in {
        return false;
    }
    if a_in != b_in {
        let denom = fa - fb;
        if denom != 0.0 {
            let t = fa / denom;
            if a_in {
                if t < *t1 {
                    *t1 = t;
                }
            } else if t > *t0 {
                *t0 = t;
            }
        }
    }
    true
}

/// One Liang-Barsky bound of a screen-space segment.
#[inline(always)]
pub(super) fn clip_segment_bound(p: f32, q: f32, t0: &mut f32, t1: &mut f32) -> bool {
    if p == 0.0 {
        if q < 0.0 {
            return false;
        }
        return true;
    }
    let r = q / p;
    if p < 0.0 {
        if r > *t1 {
            return false;
        }
        if r > *t0 {
            *t0 = r;
        }
    } else {
        if r < *t0 {
            return false;
        }
        if r < *t1 {
            *t1 = r;
        }
    }
    true
}

/// Liang-Barsky clip of a screen-space segment, returning clipped endpoints and parameters.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn clip_screen_segment(
    p0: [f32; 2],
    p1: [f32; 2],
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
) -> Option<([f32; 2], [f32; 2], f32, f32)> {
    let dx = p1[0] - p0[0];
    let dy = p1[1] - p0[1];
    let mut t0 = 0.0f32;
    let mut t1 = 1.0f32;
    if !clip_segment_bound(-dx, p0[0] - x0, &mut t0, &mut t1)
        || !clip_segment_bound(dx, x1 - p0[0], &mut t0, &mut t1)
        || !clip_segment_bound(-dy, p0[1] - y0, &mut t0, &mut t1)
        || !clip_segment_bound(dy, y1 - p0[1], &mut t0, &mut t1)
    {
        return None;
    }
    let a = [p0[0] + dx * t0, p0[1] + dy * t0];
    let b = [p0[0] + dx * t1, p0[1] + dy * t1];
    Some((a, b, t0, t1))
}
