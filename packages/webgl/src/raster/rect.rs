// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Relative tolerance for the parallelogram identity `v0 + v1 = v2 + v3` proving that
/// the two triangles' depth and varyings extend one affine plane across the rect.
const RECT_COPLANAR_TOL: f64 = 1e-5;

impl PreparedTri {
    /// True when this triangle is a collapsed axis-aligned rect.
    #[inline(always)]
    pub(super) fn is_rect(&self) -> bool {
        self.inv_inv_w < 0.0
    }

    /// `1 / inv_w[0]` for an affine triangle, rect or not, else `0.0`.
    #[inline(always)]
    pub(super) fn affine_inv_inv_w(&self) -> f32 {
        self.inv_inv_w.abs()
    }
}

/// One projected triangle handed to the rect-pair check.
pub(super) struct RectTri<'a> {
    pub(super) tri: PreparedTri,
    /// Raw vertex slices in normalized `pos` order (after the winding swap).
    pub(super) vary: [&'a [f32]; 3],
    /// Raw third vertex slice, whose varying values flat slots take.
    pub(super) flat: &'a [f32],
}

/// True when this draw routes to the untested tile walkers that understand rects.
pub(super) fn can_collapse_rect(ctx: &DrawCtx<'_>) -> bool {
    let state = ctx.state;
    if !ctx.writes_color
        || ctx.color_outputs != 1
        || state.draw_buffers[0] != Some(0)
        || state.color_mask != [true; 4]
        || state.stencil.enabled
        || state.depth.test_enabled
        || ctx.frag_depth
        || ctx.uses_discard
        || state.sample_offset != [0.0, 0.0]
    {
        return false;
    }
    // Coarse VRS (mipmapped textures) relies on 4x4 super-quad lane spacing in `vrs_walk`;
    // skip rect collapse only when that packing actually runs. Explicit derivatives and
    // incompatible samplers disable VRS in `run.rs`, so those draws keep the fine rect path.
    let vrs_coarse = ctx.vrs_2x2
        && ctx.color_is_rgba8
        && ctx.fast_color.is_none()
        && (ctx.builtin_mask & FRAG_COORD_MASK) == 0
        && !ctx.program.fs.uses_explicit_derivatives()
        && !ctx.samplers.has_vrs_incompatible_sampler()
        && ctx.samplers.any_mip_or_dual_filter();
    if vrs_coarse {
        return false;
    }
    if ctx.color_is_rgba8 {
        if state.blend.enabled {
            blend_fast_kind(
                state,
                ctx.writes_color,
                ctx.color_outputs,
                ctx.color_is_rgba8,
            ) != BlendFastKind::None
        } else {
            ctx.fast_color.is_none()
        }
    } else if state.blend.enabled {
        is_one_one_add_blend(&state.blend)
    } else {
        ctx.fast_color.is_none()
    }
}

/// True when a collapsed rect covers a full 32x32 tile inside the clip and target.
pub(super) fn rect_covers_tile(
    tri: &PreparedTri,
    tile: Rect,
    clip: Rect,
    width: i32,
    height: i32,
) -> bool {
    if !tri.is_rect() || tile.w != TILE_SIZE || tile.h != TILE_SIZE {
        return false;
    }
    let x1 = tile.x + TILE_SIZE;
    let y1 = tile.y + TILE_SIZE;
    if tile.x < clip.x || tile.y < clip.y || x1 > clip.x + clip.w || y1 > clip.y + clip.h {
        return false;
    }
    if tile.x < 0 || tile.y < 0 || x1 > width || y1 > height {
        return false;
    }
    tri.min[0] <= tile.x && tri.min[1] <= tile.y && tri.max[0] >= x1 && tri.max[1] >= y1
}

/// Two floats agree within the relative tolerance used for rect coplanarity.
fn close(x: f64, y: f64) -> bool {
    let scale = 1.0f64.max(x.abs()).max(y.abs());
    (x - y).abs() <= RECT_COPLANAR_TOL * scale
}

/// True when `a1, b1, o1` agree with T0's plane `a0 + b0 - o0` on the shared corners.
fn plane_continuation(a0: f32, b0: f32, o0: f32, a1: f32, b1: f32, o1: f32) -> bool {
    let (a0, b0, o0) = (a0 as f64, b0 as f64, o0 as f64);
    let (a1, b1, o1) = (a1 as f64, b1 as f64, o1 as f64);
    if !close(a0, a1) || !close(b0, b1) {
        return false;
    }
    let scale = 1.0f64
        .max(a0.abs())
        .max(b0.abs())
        .max(o0.abs())
        .max(o1.abs());
    let err = (a0 + b0) - (o0 + o1);
    err.abs() <= RECT_COPLANAR_TOL * scale
}

/// Corner index `(cy << 1) | cx` of a projected vertex on the rect's four corners.
fn corner_index(p: [f32; 2], xmin: f32, xmax: f32, ymin: f32, ymax: f32) -> Option<u8> {
    let cx = if p[0] == xmax {
        1u8
    } else if p[0] == xmin {
        0
    } else {
        return None;
    };
    let cy = if p[1] == ymax {
        1u8
    } else if p[1] == ymin {
        0
    } else {
        return None;
    };
    Some((cy << 1) | cx)
}

/// Vertex index in a 3-corner triangle that sits at `corner`.
fn vertex_at(corners: [u8; 3], corner: u8) -> Option<usize> {
    (0..3).find(|&i| corners[i] == corner)
}

/// Raw varying value at `slot` for one normalized vertex, zero past the arena slice.
fn vary_at(vary: &[&[f32]; 3], avail: usize, vertex: usize, slot: usize) -> f32 {
    if slot >= avail {
        return 0.0;
    }
    vary[vertex]
        .get(CLIP_HEADER_FLOATS + slot)
        .copied()
        .unwrap_or(0.0)
}

/// Flat varying value at `slot`, matching the third vertex's provoking value.
fn flat_at(flat: &[f32], avail: usize, slot: usize) -> f32 {
    if slot >= avail {
        return 0.0;
    }
    flat.get(CLIP_HEADER_FLOATS + slot).copied().unwrap_or(0.0)
}

/// Integer pixel range along one axis where a side edge accepts pixel centres.
fn axis_range(edge: Edge, lo: i32, hi: i32, vertical: bool) -> Option<(i32, i32)> {
    let coeff = if vertical { edge.a } else { edge.b };
    if coeff == 0.0 || !coeff.is_finite() || !edge.c.is_finite() {
        return None;
    }
    let th = edge_threshold(edge.top_left);
    let eval = |p: i32| -> f32 {
        let center = p as f32 + 0.5;
        let ax = if vertical {
            edge.a * center
        } else {
            0.0f32 * center
        };
        let ey = if vertical {
            0.0f32 * center + edge.c
        } else {
            edge.b * center + edge.c
        };
        ax + ey
    };
    if coeff > 0.0 {
        let (mut l, mut r) = (lo, hi);
        while l < r {
            let m = l + (r - l) / 2;
            if eval(m) >= th {
                r = m;
            } else {
                l = m + 1;
            }
        }
        Some((l, hi))
    } else {
        let (mut l, mut r) = (lo, hi);
        while l < r {
            let m = l + (r - l) / 2;
            if eval(m) >= th {
                l = m + 1;
            } else {
                r = m;
            }
        }
        Some((lo, l))
    }
}

/// Exact covered integer pixel bounds `[x0, y0, x1, y1)` of the two triangles' union,
/// intersected with `clip`, from the four axis-aligned side edges' fill rules.
fn rect_pixel_bounds(p0: &PreparedTri, p1: &PreparedTri, clip: Rect) -> Option<[i32; 4]> {
    let mut x0 = clip.x;
    let mut x1 = clip.x + clip.w;
    let mut y0 = clip.y;
    let mut y1 = clip.y + clip.h;
    let mut sides = 0u32;
    for tri in [p0, p1] {
        for i in 0..3 {
            let e = tri.edge(i);
            if e.a == 0.0 && e.b == 0.0 {
                return None;
            }
            if e.a == 0.0 {
                let (lo, hi) = axis_range(e, y0, y1, false)?;
                y0 = y0.max(lo);
                y1 = y1.min(hi);
                sides += 1;
            } else if e.b == 0.0 {
                let (lo, hi) = axis_range(e, x0, x1, true)?;
                x0 = x0.max(lo);
                x1 = x1.min(hi);
                sides += 1;
            }
        }
    }
    if sides != 4 || x0 >= x1 || y0 >= y1 {
        return None;
    }
    Some([x0, y0, x1, y1])
}

/// Collapses two coplanar axis-aligned screen-space triangles into one rect `PreparedTri`.
/// Returns `None` when the pair is not an axis-aligned affine rect or not exactly coplanar.
pub(super) fn try_collapse_rect_pair(
    ctx: &DrawCtx<'_>,
    t0: &RectTri<'_>,
    t1: &RectTri<'_>,
) -> Option<PreparedTri> {
    let p0 = &t0.tri;
    let p1 = &t1.tri;
    if p0.front_facing != p1.front_facing {
        return None;
    }
    let mut xmin = f32::INFINITY;
    let mut xmax = f32::NEG_INFINITY;
    let mut ymin = f32::INFINITY;
    let mut ymax = f32::NEG_INFINITY;
    for p in p0.pos.iter().chain(p1.pos.iter()) {
        if !(p[0].is_finite() && p[1].is_finite()) {
            return None;
        }
        xmin = xmin.min(p[0]);
        xmax = xmax.max(p[0]);
        ymin = ymin.min(p[1]);
        ymax = ymax.max(p[1]);
    }
    if !(xmin < xmax && ymin < ymax) {
        return None;
    }
    let mut c0 = [0u8; 3];
    let mut c1 = [0u8; 3];
    for i in 0..3 {
        c0[i] = corner_index(p0.pos[i], xmin, xmax, ymin, ymax)?;
        c1[i] = corner_index(p1.pos[i], xmin, xmax, ymin, ymax)?;
    }
    if c0[0] == c0[1] || c0[1] == c0[2] || c0[0] == c0[2] {
        return None;
    }
    if c1[0] == c1[1] || c1[1] == c1[2] || c1[0] == c1[2] {
        return None;
    }
    let m0 = (1u8 << c0[0]) | (1u8 << c0[1]) | (1u8 << c0[2]);
    let m1 = (1u8 << c1[0]) | (1u8 << c1[1]) | (1u8 << c1[2]);
    if m0 | m1 != 0b1111 {
        return None;
    }
    let shared = m0 & m1;
    if shared != 0b1001 && shared != 0b0110 {
        return None;
    }
    let opp1 = (!m0 & 0b1111).trailing_zeros() as u8;
    let opp0 = (!m1 & 0b1111).trailing_zeros() as u8;
    if opp0 ^ opp1 != 3 {
        return None;
    }
    let sa = shared.trailing_zeros() as u8;
    let sb = (shared & (shared - 1)).trailing_zeros() as u8;
    let t0_sa = vertex_at(c0, sa)?;
    let t0_sb = vertex_at(c0, sb)?;
    let t0_opp = vertex_at(c0, opp0)?;
    let t1_sa = vertex_at(c1, sa)?;
    let t1_sb = vertex_at(c1, sb)?;
    let t1_opp = vertex_at(c1, opp1)?;
    let iw = p0.inv_w[0];
    if !(iw >= f32::MIN_POSITIVE && iw.is_finite()) {
        return None;
    }
    if p0.inv_w[1] != iw
        || p0.inv_w[2] != iw
        || p1.inv_w[0] != iw
        || p1.inv_w[1] != iw
        || p1.inv_w[2] != iw
    {
        return None;
    }
    if !(p0.inv_area.is_finite() && p0.inv_area > 0.0) || p0.depth_bias != p1.depth_bias {
        return None;
    }
    let [bx0, by0, bx1, by1] = rect_pixel_bounds(p0, p1, ctx.clip)?;
    let mut z0 = [0.0f32; 4];
    let mut z1 = [0.0f32; 4];
    for i in 0..3 {
        z0[c0[i] as usize] = p0.z[i];
        z1[c1[i] as usize] = p1.z[i];
    }
    if !plane_continuation(
        z0[sa as usize],
        z0[sb as usize],
        z0[opp0 as usize],
        z1[sa as usize],
        z1[sb as usize],
        z1[opp1 as usize],
    ) {
        return None;
    }
    let slots = ctx.vary_stride;
    let min_len = |vary: &[&[f32]; 3]| {
        vary[0]
            .len()
            .min(vary[1].len())
            .min(vary[2].len())
            .saturating_sub(CLIP_HEADER_FLOATS)
            .min(slots)
    };
    let avail0 = min_len(&t0.vary);
    let avail1 = min_len(&t1.vary);
    for s in 0..slots {
        if ctx.is_flat(s) {
            if flat_at(t0.flat, avail0, s).to_bits() != flat_at(t1.flat, avail1, s).to_bits() {
                return None;
            }
            continue;
        }
        let ok = plane_continuation(
            vary_at(&t0.vary, avail0, t0_sa, s),
            vary_at(&t0.vary, avail0, t0_sb, s),
            vary_at(&t0.vary, avail0, t0_opp, s),
            vary_at(&t1.vary, avail1, t1_sa, s),
            vary_at(&t1.vary, avail1, t1_sb, s),
            vary_at(&t1.vary, avail1, t1_opp, s),
        );
        if !ok {
            return None;
        }
    }
    let mut tri = *p0;
    tri.min = [bx0, by0];
    tri.max = [bx1, by1];
    tri.inv_inv_w = -p0.affine_inv_inv_w();
    debug_assert!(tri.is_rect());
    Some(tri)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shader::compile_and_link;
    use crate::shader::ir::{GlApi, NullSampler, TextureSampler};
    use crate::texture::{
        BoundSamplers, FilterMode, MipFilterMode, SamplerState, TexDataType, TexFormat, Texture,
        TextureTarget, UnpackParams, WrapMode,
    };

    const SPRITE_VS: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_uv;
attribute vec4 a_color;
varying vec2 v_uv;
varying vec4 v_color;
void main() {
    v_uv = a_uv;
    v_color = a_color;
    gl_Position = vec4(a_pos, 0.0, 1.0);
}
"#;

    const SPRITE_FS: &str = r#"
#extension GL_OES_standard_derivatives : enable
precision highp float;
varying vec2 v_uv;
varying vec4 v_color;
uniform sampler2D u_sprite;
void main() {
    vec2 p = v_uv * 2.0 - 1.0;
    float r = length(p);
    float edge = max(fwidth(r), 0.001);
    float alpha = clamp((1.0 - r) / edge, 0.0, 1.0);
    vec4 tex = texture2D(u_sprite, v_uv);
    float glow = 0.8 + 0.2 * sin(gl_FragCoord.x * 0.05 + gl_FragCoord.y * 0.04);
    vec3 col = v_color.rgb * tex.rgb * glow;
    gl_FragColor = vec4(col, v_color.a) * alpha;
}
"#;

    const SPRITE_FS_NO_COORD: &str = r#"
#extension GL_OES_standard_derivatives : enable
precision highp float;
varying vec2 v_uv;
varying vec4 v_color;
uniform sampler2D u_sprite;
void main() {
    vec2 p = v_uv * 2.0 - 1.0;
    float r = length(p);
    float edge = max(fwidth(r), 0.001);
    float alpha = clamp((1.0 - r) / edge, 0.0, 1.0);
    vec4 tex = texture2D(u_sprite, v_uv);
    gl_FragColor = vec4(v_color.rgb * tex.rgb, v_color.a) * alpha;
}
"#;

    const MIP_FS: &str = r#"
precision highp float;
varying vec2 v_uv;
varying vec4 v_color;
uniform sampler2D u_sprite;
void main() { gl_FragColor = texture2D(u_sprite, v_uv) * v_color; }
"#;

    const VS_VARY: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec4 a_color;
varying vec4 v_color;
void main() { v_color = a_color; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

    const FS_VARY: &str = r#"
precision highp float;
varying vec4 v_color;
void main() { gl_FragColor = vec4(v_color.rgb, 1.0); }
"#;

    const FS_CONST: &str = r#"
precision highp float;
void main() { gl_FragColor = vec4(1.0, 0.0, 0.0, 1.0); }
"#;

    const FS_DISCARD: &str = r#"
precision highp float;
varying vec4 v_color;
void main() {
    if (v_color.a < 0.25) discard;
    gl_FragColor = vec4(v_color.rgb, 1.0);
}
"#;

    fn varying(x: f32, y: f32, z: f32, w: f32, c: [f32; 4]) -> ClipVertex {
        let mut v = ClipVertex {
            clip: [x, y, z, w],
            point_size: 1.0,
            varyings: [0.0; MAX_VARYING_SLOTS],
        };
        v.varyings[..4].copy_from_slice(&c);
        v
    }

    fn program(fs: &str) -> CompiledProgram {
        compile_and_link(VS_VARY, fs, GlApi::WebGl1, &[]).expect("program links")
    }

    fn state(w: u32, h: u32) -> DrawState {
        DrawState {
            viewport: Rect {
                x: 0,
                y: 0,
                w: w as i32,
                h: h as i32,
            },
            ..DrawState::default()
        }
    }

    /// Forces the uncollapsed generic path while keeping pixels unchanged.
    fn generic_state(mut st: DrawState) -> DrawState {
        st.stencil.enabled = true;
        st
    }

    fn clip_x(px: f32, w: u32) -> f32 {
        px / w as f32 * 2.0 - 1.0
    }

    fn clip_y(py: f32, h: u32) -> f32 {
        1.0 - py / h as f32 * 2.0
    }

    fn render(
        mode: PrimitiveMode,
        verts: &[ClipVertex],
        prog: &CompiledProgram,
        st: &DrawState,
        w: u32,
        h: u32,
    ) -> (RenderTarget, Rasterizer) {
        let mut t = RenderTarget::new(w, h, false, false).expect("target");
        let mut r = Rasterizer::new();
        let mut vm = ShaderVm::new();
        r.draw_primitives(mode, verts, prog, &[], &NullSampler, st, &mut t, &mut vm);
        (t, r)
    }

    fn assert_same(a: &RenderTarget, b: &RenderTarget, what: &str) {
        assert_eq!(a.width, b.width, "{what}");
        assert_eq!(a.height, b.height, "{what}");
        let pa = a.primary_rgba8().expect("rgba8 a");
        let pb = b.primary_rgba8().expect("rgba8 b");
        if pa != pb {
            let mut diffs = 0usize;
            let mut max_abs = 0u8;
            let mut first = None;
            for (i, (&x, &y)) in pa.iter().zip(pb.iter()).enumerate() {
                if x != y {
                    diffs += 1;
                    max_abs = max_abs.max(x.abs_diff(y));
                    if first.is_none() {
                        let px = i / 4;
                        first = Some((px % a.width as usize, px / a.width as usize, i % 4, x, y));
                    }
                }
            }
            panic!("{what}: {diffs} channel diffs, max_abs={max_abs}, first={first:?}");
        }
    }

    /// Two triangles covering the screen rect `[x0, x1] x [y0, y1]` in clip space.
    fn rect_quad(w: u32, h: u32, rect: [f32; 4], c: [[f32; 4]; 4]) -> [ClipVertex; 6] {
        let [x0, y0, x1, y1] = rect;
        let corner = |sx: f32, sy: f32, color: [f32; 4]| {
            varying(clip_x(sx, w), clip_y(sy, h), 0.0, 1.0, color)
        };
        [
            corner(x0, y0, c[0]),
            corner(x1, y0, c[1]),
            corner(x1, y1, c[2]),
            corner(x0, y0, c[0]),
            corner(x1, y1, c[2]),
            corner(x0, y1, c[3]),
        ]
    }

    fn vertex_slots(x: f32, y: f32, slots: &[f32]) -> ClipVertex {
        let mut v = ClipVertex {
            clip: [x, y, 0.0, 1.0],
            point_size: 1.0,
            varyings: [0.0; MAX_VARYING_SLOTS],
        };
        v.varyings[..slots.len()].copy_from_slice(slots);
        v
    }

    /// Sprite-batch corner order (bottom-left, bottom-right, top-right, ...), with `uv`
    /// spanning the screen rect and `color` constant across the quad.
    fn sprite_quad(w: u32, h: u32, rect: [f32; 4], color: [f32; 4]) -> [ClipVertex; 6] {
        let [x0, y0, x1, y1] = rect;
        let corner = |sx: f32, sy: f32| {
            let u = (sx - x0) / (x1 - x0);
            let v = (sy - y0) / (y1 - y0);
            vertex_slots(
                clip_x(sx, w),
                clip_y(sy, h),
                &[u, v, color[0], color[1], color[2], color[3]],
            )
        };
        [
            corner(x0, y1),
            corner(x1, y1),
            corner(x1, y0),
            corner(x0, y1),
            corner(x1, y0),
            corner(x0, y0),
        ]
    }

    fn sprite_texture(mips: bool) -> Texture {
        let mut bytes = Vec::with_capacity(32 * 32 * 4);
        for y in 0..32u32 {
            for x in 0..32u32 {
                bytes.extend_from_slice(&[
                    (x * 7 + y * 3) as u8,
                    (y * 5 + x) as u8,
                    ((x + y) * 4) as u8,
                    255,
                ]);
            }
        }
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d(
            0,
            0,
            32,
            32,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("texture upload");
        if mips {
            tex.generate_mipmaps();
        }
        tex
    }

    fn linear_sampler(mips: bool) -> SamplerState {
        SamplerState {
            min_filter: FilterMode::Linear,
            mip_filter: if mips {
                MipFilterMode::Linear
            } else {
                MipFilterMode::None
            },
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        }
    }

    fn premult_blend_state(mut st: DrawState) -> DrawState {
        st.blend = BlendState {
            enabled: true,
            src_rgb: BlendFactor::One,
            dst_rgb: BlendFactor::OneMinusSrcAlpha,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::OneMinusSrcAlpha,
            ..BlendState::default()
        };
        st
    }

    #[allow(clippy::too_many_arguments)]
    fn render_textured(
        verts: &[ClipVertex],
        prog: &CompiledProgram,
        st: &DrawState,
        samplers: &dyn TextureSampler,
        w: u32,
        h: u32,
        vrs: bool,
    ) -> (RenderTarget, Rasterizer) {
        let mut t = RenderTarget::new(w, h, false, false).expect("target");
        t.clear_color([0.05, 0.06, 0.1, 1.0], [true; 4], None);
        let mut r = Rasterizer::new();
        r.set_vrs_2x2(vrs);
        r.set_force_vm(true);
        r.set_front_to_back_sort(false);
        let mut vm = ShaderVm::new();
        r.draw_primitives(
            PrimitiveMode::Triangles,
            verts,
            prog,
            &[],
            samplers,
            st,
            &mut t,
            &mut vm,
        );
        (t, r)
    }

    fn bin_entries(r: &Rasterizer) -> usize {
        r.bin_tris.len()
    }

    #[test]
    fn fullscreen_quad_collapses_and_matches_reference() {
        let prog = program(FS_VARY);
        let (w, h) = (64u32, 64u32);
        let c = [
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 1.0],
        ];
        let verts = rect_quad(w, h, [0.0, 0.0, 64.0, 64.0], c);
        let st = state(w, h);
        let (fast, raster) = render(PrimitiveMode::Triangles, &verts, &prog, &st, w, h);
        assert_eq!(raster.tris.len(), 1, "quad must collapse to one rect");
        assert!(raster.tris[0].is_rect(), "triangle must be marked rect");
        assert_eq!(raster.tris[0].min, [0, 0]);
        assert_eq!(raster.tris[0].max, [64, 64]);
        let tiles_x = 2usize;
        for ty in 0..2usize {
            for tx in 0..2usize {
                let i = ty * tiles_x + tx;
                let start = raster.bin_offsets[i] as usize;
                let end = raster.bin_offsets[i + 1] as usize;
                assert_eq!(end - start, 1, "tile ({tx},{ty}) must hold one entry");
            }
        }
        let tile = Rect {
            x: 0,
            y: 0,
            w: TILE_SIZE,
            h: TILE_SIZE,
        };
        let clip = Rect {
            x: 0,
            y: 0,
            w: 64,
            h: 64,
        };
        assert!(rect_covers_tile(&raster.tris[0], tile, clip, 64, 64));
        assert!(opaque_untested_draw(
            &st,
            true,
            1,
            false,
            prog.fs.reflection.trivial
        ));
        let (reference, ref_raster) = render(
            PrimitiveMode::Triangles,
            &verts,
            &prog,
            &generic_state(st),
            w,
            h,
        );
        assert_eq!(ref_raster.tris.len(), 2, "reference stays two triangles");
        assert_same(&fast, &reference, "fullscreen quad rect vs two triangles");
    }

    #[test]
    fn strip_and_fan_quads_collapse_and_match_reference() {
        let prog = program(FS_VARY);
        let (w, h) = (64u32, 64u32);
        let st = state(w, h);
        let uv = |sx: f32, sy: f32| [sx / w as f32, sy / h as f32, 0.0, 1.0];
        let vert = |sx: f32, sy: f32| varying(clip_x(sx, w), clip_y(sy, h), 0.0, 1.0, uv(sx, sy));
        // Strip order zigzags so both triangles keep CCW facing.
        let strip = [
            vert(0.0, 64.0),
            vert(64.0, 64.0),
            vert(0.0, 0.0),
            vert(64.0, 0.0),
        ];
        let (fast, raster) = render(PrimitiveMode::TriangleStrip, &strip, &prog, &st, w, h);
        assert_eq!(raster.tris.len(), 1, "strip quad must collapse");
        assert!(raster.tris[0].is_rect());
        let (reference, ref_raster) = render(
            PrimitiveMode::TriangleStrip,
            &strip,
            &prog,
            &generic_state(st),
            w,
            h,
        );
        assert_eq!(ref_raster.tris.len(), 2);
        assert_same(&fast, &reference, "strip quad rect vs two triangles");

        let fan = [
            vert(0.0, 64.0),
            vert(64.0, 64.0),
            vert(64.0, 0.0),
            vert(0.0, 0.0),
        ];
        let (fast, raster) = render(PrimitiveMode::TriangleFan, &fan, &prog, &st, w, h);
        assert_eq!(raster.tris.len(), 1, "fan quad must collapse");
        assert!(raster.tris[0].is_rect());
        let (reference, ref_raster) = render(
            PrimitiveMode::TriangleFan,
            &fan,
            &prog,
            &generic_state(st),
            w,
            h,
        );
        assert_eq!(ref_raster.tris.len(), 2);
        assert_same(&fast, &reference, "fan quad rect vs two triangles");
    }

    #[test]
    fn partial_fractional_and_clipped_rects_match_reference() {
        let prog = program(FS_VARY);
        let red = [1.0, 0.0, 0.0, 1.0];
        let cases = [
            (37u32, 29u32, [0.0f32, 0.0, 37.0, 29.0]),
            (37, 29, [2.5, 1.5, 30.5, 25.5]),
            (40, 32, [1.25, 2.75, 33.75, 28.125]),
            (32, 24, [-5.0, -3.0, 50.0, 40.0]),
            (32, 32, [10.0, 7.0, 22.0, 19.0]),
            (64, 64, [8.0, 8.0, 40.0, 40.0]),
        ];
        for (w, h, rect) in cases {
            let verts = rect_quad(w, h, rect, [red; 4]);
            let st = state(w, h);
            let (fast, raster) = render(PrimitiveMode::Triangles, &verts, &prog, &st, w, h);
            assert_eq!(
                raster.tris.len(),
                1,
                "rect {rect:?} on {w}x{h} must collapse"
            );
            assert!(raster.tris[0].is_rect());
            let (reference, ref_raster) = render(
                PrimitiveMode::Triangles,
                &verts,
                &prog,
                &generic_state(st),
                w,
                h,
            );
            assert_eq!(ref_raster.tris.len(), 2);
            assert_same(&fast, &reference, &format!("rect {rect:?} on {w}x{h}"));
        }
    }

    #[test]
    fn reversed_winding_rect_matches_reference() {
        let prog = program(FS_VARY);
        let (w, h) = (37u32, 29u32);
        let red = [0.25, 0.5, 0.75, 1.0];
        let mut verts = rect_quad(w, h, [2.5, 1.5, 30.5, 25.5], [red; 4]);
        // Reverse each triangle's vertex order to flip the screen winding.
        verts.swap(1, 2);
        verts.swap(4, 5);
        let st = state(w, h);
        let (fast, raster) = render(PrimitiveMode::Triangles, &verts, &prog, &st, w, h);
        assert_eq!(raster.tris.len(), 1);
        assert!(raster.tris[0].is_rect());
        let (reference, ref_raster) = render(
            PrimitiveMode::Triangles,
            &verts,
            &prog,
            &generic_state(st),
            w,
            h,
        );
        assert_eq!(ref_raster.tris.len(), 2);
        assert_same(&fast, &reference, "reversed winding rect");
    }

    #[test]
    fn linear_varying_partial_rect_matches_reference() {
        let prog = program(FS_VARY);
        let (w, h) = (64u32, 64u32);
        let c = [
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 1.0],
        ];
        let verts = rect_quad(w, h, [8.0, 8.0, 40.0, 40.0], c);
        let st = state(w, h);
        let (fast, raster) = render(PrimitiveMode::Triangles, &verts, &prog, &st, w, h);
        assert_eq!(raster.tris.len(), 1);
        assert!(raster.tris[0].is_rect());
        let (reference, _) = render(
            PrimitiveMode::Triangles,
            &verts,
            &prog,
            &generic_state(st),
            w,
            h,
        );
        assert_same(&fast, &reference, "linear varying partial rect");
    }

    #[test]
    fn vrs_rect_collapses_and_queues_quad_centres() {
        let prog = program(FS_VARY);
        let (w, h) = (64u32, 64u32);
        let c = [
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 1.0],
        ];
        let verts = rect_quad(w, h, [0.0, 0.0, 64.0, 64.0], c);
        let st = state(w, h);
        let mut t = RenderTarget::new(w, h, false, false).expect("target");
        let mut r = Rasterizer::new();
        r.set_vrs_2x2(true);
        let mut vm = ShaderVm::new();
        r.draw_primitives(
            PrimitiveMode::Triangles,
            &verts,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert_eq!(r.tris.len(), 1, "VRS quad must collapse");
        assert!(r.tris[0].is_rect());
        assert!(r.vrs_quads_pushed > 0, "rect VRS must queue quad centres");
        assert!(t.primary_rgba8().expect("rgba8").iter().any(|&b| b != 0));
    }

    #[test]
    fn negative_controls_do_not_collapse() {
        let prog = program(FS_VARY);
        let (w, h) = (64u32, 64u32);
        let st = state(w, h);
        let base = rect_quad(
            w,
            h,
            [0.0, 0.0, 64.0, 64.0],
            [
                [0.0, 0.0, 0.0, 1.0],
                [1.0, 0.0, 0.0, 1.0],
                [1.0, 1.0, 0.0, 1.0],
                [0.0, 1.0, 0.0, 1.0],
            ],
        );

        // Non-coplanar varying: the fourth corner leaves the triangle-0 plane.
        let mut non_coplanar = base;
        non_coplanar[5].varyings[0] = 0.5;
        let (_, raster) = render(PrimitiveMode::Triangles, &non_coplanar, &prog, &st, w, h);
        assert_eq!(
            raster.tris.len(),
            2,
            "non-coplanar varyings must not collapse"
        );
        assert!(raster.tris.iter().all(|t| !t.is_rect()));

        // Mismatched inv_w: one corner carries w = 2 while the screen rect matches.
        let mut persp = base;
        persp[2].clip[0] *= 2.0;
        persp[2].clip[1] *= 2.0;
        persp[2].clip[3] = 2.0;
        persp[3].clip[0] *= 2.0;
        persp[3].clip[1] *= 2.0;
        persp[3].clip[3] = 2.0;
        persp[4].clip[0] *= 2.0;
        persp[4].clip[1] *= 2.0;
        persp[4].clip[3] = 2.0;
        let (_, raster) = render(PrimitiveMode::Triangles, &persp, &prog, &st, w, h);
        assert_eq!(raster.tris.len(), 2, "mismatched inv_w must not collapse");
        assert!(raster.tris.iter().all(|t| !t.is_rect()));

        // Non-axis-aligned quad: a rotated diamond splits into two triangles.
        let diamond = [
            varying(0.0, 1.0, 0.0, 1.0, [1.0, 0.0, 0.0, 1.0]),
            varying(1.0, 0.0, 0.0, 1.0, [1.0, 0.0, 0.0, 1.0]),
            varying(0.0, -1.0, 0.0, 1.0, [1.0, 0.0, 0.0, 1.0]),
            varying(0.0, 1.0, 0.0, 1.0, [1.0, 0.0, 0.0, 1.0]),
            varying(0.0, -1.0, 0.0, 1.0, [1.0, 0.0, 0.0, 1.0]),
            varying(-1.0, 0.0, 0.0, 1.0, [1.0, 0.0, 0.0, 1.0]),
        ];
        let (_, raster) = render(PrimitiveMode::Triangles, &diamond, &prog, &st, w, h);
        assert_eq!(
            raster.tris.len(),
            2,
            "non-axis-aligned quad must not collapse"
        );
        assert!(raster.tris.iter().all(|t| !t.is_rect()));

        // Opposite winding parity between the two triangles.
        let mut flipped = base;
        flipped.swap(4, 5);
        let (_, raster) = render(PrimitiveMode::Triangles, &flipped, &prog, &st, w, h);
        assert_eq!(raster.tris.len(), 2, "mixed facing must not collapse");
        assert!(raster.tris.iter().all(|t| !t.is_rect()));

        // Degenerate first triangle leaves the second as a plain triangle.
        let mut degenerate = base;
        degenerate[2] = degenerate[0];
        let (_, raster) = render(PrimitiveMode::Triangles, &degenerate, &prog, &st, w, h);
        assert_eq!(raster.tris.len(), 1);
        assert!(!raster.tris[0].is_rect());

        // Culling drops both back-facing triangles.
        let mut culled = st;
        culled.cull_mode = CullMode::Back;
        let (_, raster) = render(PrimitiveMode::Triangles, &base, &prog, &culled, w, h);
        assert!(raster.tris.is_empty(), "culled quad must bin nothing");

        // Depth test routes to the depth-tested walkers that do not handle rects.
        let mut depth_st = st;
        depth_st.depth.test_enabled = true;
        depth_st.depth.write_mask = true;
        depth_st.depth.func = CompareFunc::Lequal;
        let mut t = RenderTarget::new(w, h, true, false).expect("target");
        let mut r = Rasterizer::new();
        let mut vm = ShaderVm::new();
        r.draw_primitives(
            PrimitiveMode::Triangles,
            &base,
            &prog,
            &[],
            &NullSampler,
            &depth_st,
            &mut t,
            &mut vm,
        );
        assert_eq!(r.tris.len(), 2, "depth-tested quad must not collapse");
        assert!(r.tris.iter().all(|t| !t.is_rect()));

        // Discard and non-fast blends stay on the generic walkers.
        let discard_prog = program(FS_DISCARD);
        let (_, raster) = render(PrimitiveMode::Triangles, &base, &discard_prog, &st, w, h);
        assert_eq!(raster.tris.len(), 2, "discard must not collapse");
        let mut blend_st = st;
        blend_st.blend = BlendState {
            enabled: true,
            src_rgb: BlendFactor::DstColor,
            dst_rgb: BlendFactor::Zero,
            src_alpha: BlendFactor::SrcAlpha,
            dst_alpha: BlendFactor::OneMinusSrcAlpha,
            ..BlendState::default()
        };
        let (_, raster) = render(PrimitiveMode::Triangles, &base, &prog, &blend_st, w, h);
        assert_eq!(raster.tris.len(), 2, "non-fast blend must not collapse");

        // Constant-color shader uses the fast solid path, not the untested walker.
        let solid_prog = program(FS_CONST);
        let (_, raster) = render(PrimitiveMode::Triangles, &base, &solid_prog, &st, w, h);
        assert_eq!(
            raster.tris.len(),
            2,
            "solid trivial shader must not collapse"
        );
    }

    #[test]
    fn diagonal_triangle_skips_empty_tiles_and_keeps_coverage() {
        let prog = program(FS_VARY);
        let (w, h) = (128u32, 128u32);
        let red = [1.0, 0.0, 0.0, 1.0];
        // Screen triangle (0,128), (128,128), (0,0): the lower-left half y > x.
        let verts = [
            varying(clip_x(0.0, w), clip_y(128.0, h), 0.0, 1.0, red),
            varying(clip_x(128.0, w), clip_y(128.0, h), 0.0, 1.0, red),
            varying(clip_x(0.0, w), clip_y(0.0, h), 0.0, 1.0, red),
        ];
        let st = state(w, h);
        let (target, raster) = render(PrimitiveMode::Triangles, &verts, &prog, &st, w, h);
        assert_eq!(raster.tris.len(), 1);
        let tri = &raster.tris[0];
        assert!(!tri.is_rect());
        assert_eq!(bin_entries(&raster), 10, "6 empty corner tiles must drop");
        let tiles_x = 4usize;
        let mut covered = [[false; 4]; 4];
        let edges = tri.edges();
        let mut want = vec![0u8; (w * h * 4) as usize];
        for py in 0..h as usize {
            for px in 0..w as usize {
                let x = px as f32 + 0.5;
                let y = py as f32 + 0.5;
                let mut inside = true;
                for edge in &edges {
                    let ey = edge.b * y + edge.c;
                    let e = edge.a * x + ey;
                    let pass = if edge.top_left { e >= 0.0 } else { e > 0.0 };
                    if !pass {
                        inside = false;
                    }
                }
                if inside {
                    covered[py / TILE_SIZE as usize][px / TILE_SIZE as usize] = true;
                    let at = (py * w as usize + px) * 4;
                    want[at..at + 4].copy_from_slice(&[255, 0, 0, 255]);
                }
            }
        }
        for (ty, row) in covered.iter().enumerate() {
            for (tx, &hit) in row.iter().enumerate() {
                let i = ty * tiles_x + tx;
                let start = raster.bin_offsets[i] as usize;
                let end = raster.bin_offsets[i + 1] as usize;
                if hit {
                    assert_eq!(end - start, 1, "tile ({tx},{ty}) covers pixels");
                } else {
                    assert_eq!(end - start, 0, "empty tile ({tx},{ty}) must drop");
                }
            }
        }
        assert_eq!(target.primary_rgba8().expect("rgba8"), want.as_slice());
    }

    #[test]
    fn sprite_batch_like_fwidth_fragcoord_quads_collapse_to_rects() {
        let prog = compile_and_link(SPRITE_VS, SPRITE_FS, GlApi::WebGl1, &[]).expect("link");
        assert!(
            prog.fs.uses_explicit_derivatives(),
            "fwidth must be detected"
        );
        assert_ne!(
            prog.fs.reflection.builtin_mask & FRAG_COORD_XY_MASK,
            0,
            "gl_FragCoord.xy must be tracked"
        );
        let tex = sprite_texture(false);
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, linear_sampler(false)));
        assert!(!bound.any_mip_or_dual_filter());
        let (w, h) = (64u32, 64u32);
        let st = premult_blend_state(state(w, h));
        let verts = sprite_quad(w, h, [18.5, 11.25, 44.75, 33.5], [0.9, 0.55, 0.3, 0.65]);
        let (fast_exact, raster_exact) = render_textured(&verts, &prog, &st, &bound, w, h, false);
        assert_eq!(
            raster_exact.tris.len(),
            1,
            "exact sprite must collapse to one rect"
        );
        assert!(raster_exact.tris[0].is_rect());
        assert!(
            raster_exact.direct_affine_quads > 0,
            "exact collapsed sprite must take the direct affine strip path"
        );
        let (reference, ref_raster) =
            render_textured(&verts, &prog, &generic_state(st), &bound, w, h, false);
        assert_eq!(ref_raster.tris.len(), 2, "reference stays two triangles");
        assert_same(
            &fast_exact,
            &reference,
            "sprite-batch rect vs two triangles (exact)",
        );

        // Under balanced VRS mode, gl_FragCoord disables coarse VRS so the sprite still
        // collapses to one rect; the u16x8 cached blend stays within +/-1 LSB of float.
        let (fast_vrs, raster_vrs) = render_textured(&verts, &prog, &st, &bound, w, h, true);
        assert_eq!(
            raster_vrs.tris.len(),
            1,
            "fwidth + gl_FragCoord sprite must collapse to one rect under VRS"
        );
        assert!(raster_vrs.tris[0].is_rect());
        assert!(
            raster_vrs.direct_affine_quads > 0,
            "collapsed sprite must take the direct affine strip path"
        );
        let pa = fast_vrs.primary_rgba8().expect("rgba8 fast_vrs");
        let pb = reference.primary_rgba8().expect("rgba8 ref");
        let max_abs = pa
            .iter()
            .zip(pb.iter())
            .map(|(&a, &b)| a.abs_diff(b))
            .max()
            .unwrap_or(0);
        assert!(
            max_abs <= 1,
            "balanced sprite rect must stay within +/-1 LSB of float reference, got {max_abs}"
        );
        assert!(pa.iter().any(|&b| b != 0));
    }

    #[test]
    fn fwidth_disables_vrs_and_mipmap_without_frag_coord_keeps_coarse_vrs() {
        let (w, h) = (64u32, 64u32);
        let tex = sprite_texture(false);
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, linear_sampler(false)));
        let st = premult_blend_state(state(w, h));
        // A 30x30 quad inside one tile is wide enough for the coarse VRS walk.
        let verts = sprite_quad(w, h, [1.0, 1.0, 31.0, 31.0], [0.9, 0.55, 0.3, 0.65]);

        // fwidth without gl_FragCoord disables VRS, so the quad collapses like the fine path.
        let deriv =
            compile_and_link(SPRITE_VS, SPRITE_FS_NO_COORD, GlApi::WebGl1, &[]).expect("link");
        assert!(deriv.fs.uses_explicit_derivatives());
        assert_eq!(deriv.fs.reflection.builtin_mask & FRAG_COORD_MASK, 0);
        let (deriv_fast, deriv_raster) = render_textured(&verts, &deriv, &st, &bound, w, h, true);
        assert_eq!(
            deriv_raster.tris.len(),
            1,
            "fwidth-only quad must collapse once VRS is disabled"
        );
        assert!(deriv_raster.tris[0].is_rect());
        assert_eq!(
            deriv_raster.vrs_quads_pushed, 0,
            "fwidth-only draw must disable VRS 2x2"
        );
        let (deriv_reference, _) =
            render_textured(&verts, &deriv, &generic_state(st), &bound, w, h, false);
        assert_same(
            &deriv_fast,
            &deriv_reference,
            "fwidth-only rect vs two triangles",
        );

        // A mipmapped sampler without gl_FragCoord keeps coarse VRS.
        let mip_tex = sprite_texture(true);
        let mut mip_bound = BoundSamplers::new();
        assert!(mip_bound.bind(0, &mip_tex, linear_sampler(true)));
        assert!(mip_bound.any_mip_or_dual_filter());
        let mip = compile_and_link(SPRITE_VS, MIP_FS, GlApi::WebGl1, &[]).expect("link");
        assert_eq!(mip.fs.reflection.builtin_mask & FRAG_COORD_MASK, 0);
        let (_, mip_raster) = render_textured(&verts, &mip, &state(w, h), &mip_bound, w, h, true);
        assert_eq!(mip_raster.tris.len(), 2, "mipmapped quad must not collapse");
        assert!(mip_raster.tris.iter().all(|t| !t.is_rect()));
        assert!(
            mip_raster.vrs_quads_pushed > 0,
            "mipmapped draw must keep coarse VRS 2x2"
        );
    }

    #[test]
    fn overlapping_partial_tile_blended_rects_match_two_triangle_reference() {
        let prog = program(FS_VARY);
        let (w, h) = (70u32, 50u32);
        let st = premult_blend_state(state(w, h));
        // Coplanar corner colors so each rect pair collapses, with a per-rect gradient.
        let plane = |c0: [f32; 4], c1: [f32; 4], c2: [f32; 4]| {
            let mut c3 = [0.0f32; 4];
            for (i, out) in c3.iter_mut().enumerate() {
                *out = c0[i] + c2[i] - c1[i];
            }
            [c0, c1, c2, c3]
        };
        let quads = [
            (
                [3.5f32, 4.25, 18.5, 19.5],
                plane(
                    [0.9, 0.2, 0.1, 0.6],
                    [0.8, 0.3, 0.2, 0.55],
                    [0.7, 0.4, 0.3, 0.5],
                ),
            ),
            (
                [10.0, 8.0, 26.0, 24.0],
                plane(
                    [0.1, 0.8, 0.2, 0.5],
                    [0.2, 0.7, 0.3, 0.45],
                    [0.3, 0.6, 0.4, 0.4],
                ),
            ),
            (
                [15.25, 12.5, 34.75, 28.5],
                plane(
                    [0.2, 0.3, 0.9, 0.7],
                    [0.3, 0.4, 0.8, 0.65],
                    [0.4, 0.5, 0.7, 0.6],
                ),
            ),
            (
                [5.0, 18.0, 21.0, 36.0],
                plane(
                    [0.8, 0.7, 0.1, 0.4],
                    [0.7, 0.6, 0.2, 0.35],
                    [0.6, 0.5, 0.3, 0.3],
                ),
            ),
            (
                [22.5, 9.75, 41.25, 30.25],
                plane(
                    [0.3, 0.9, 0.8, 0.6],
                    [0.4, 0.8, 0.7, 0.55],
                    [0.5, 0.7, 0.6, 0.5],
                ),
            ),
        ];
        let mut verts = Vec::new();
        for (rect, colors) in quads {
            verts.extend_from_slice(&rect_quad(w, h, rect, colors));
        }
        let (fast, raster) = render_textured(&verts, &prog, &st, &NullSampler, w, h, false);
        assert_eq!(
            raster.tris.len(),
            quads.len(),
            "every partial quad must collapse to one rect"
        );
        assert!(raster.tris.iter().all(|t| t.is_rect()));
        assert!(raster.direct_affine_quads > 0);
        let (reference, ref_raster) =
            render_textured(&verts, &prog, &generic_state(st), &NullSampler, w, h, false);
        assert_eq!(ref_raster.tris.len(), quads.len() * 2);
        assert_same(
            &fast,
            &reference,
            "overlapping partial-tile rects vs two triangles",
        );
    }
}
