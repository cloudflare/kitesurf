// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::shader::ir::FastShadowUnit;

/// Decodes a `GL_TEXTURE_COMPARE_FUNC` and applies ES 3.0 §3.8.14 Table 3.21:
/// the comparison is `D_ref op D_t`, so `ref_z` is the left operand and the
/// stored depth the right one (`LEQUAL` is lit when `ref_z <= depth`).
pub(super) fn compare_pass(func: u32, depth: f32, ref_z: f32) -> f32 {
    if depth.is_nan() {
        return 0.0;
    }
    let pass = match func {
        0x0200 => false,
        0x0201 => ref_z < depth,
        0x0202 => ref_z == depth,
        0x0203 => ref_z <= depth,
        0x0204 => ref_z > depth,
        0x0205 => ref_z != depth,
        0x0206 => ref_z >= depth,
        _ => true,
    };
    if pass {
        1.0
    } else {
        0.0
    }
}

/// Evaluates one shadow comparison sample on a bit-encoded depth source.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_shadow_compare<F: Fn(usize, usize) -> u32>(
    clamp: bool,
    y_flipped: bool,
    func: u32,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
    linear: bool,
    w: u32,
    h: u32,
    u_bits: u32,
    v_bits: u32,
    ref_bits: u32,
    depth_at: F,
) -> f32 {
    if w == 0 || h == 0 {
        return 0.0;
    }
    let ref_bits = if clamp {
        clamp_ref_bits(ref_bits)
    } else {
        ref_bits
    };
    let v_bits = if y_flipped {
        (1.0f32 - f32::from_bits(v_bits)).to_bits()
    } else {
        v_bits
    };
    if linear {
        let (x0, x1, fx_bits) = wrap_coord_bits(u_bits, w, wrap_s);
        let (y0, y1, fy_bits) = wrap_coord_bits(v_bits, h, wrap_t);
        let c00 = compare_depth_bits(func, depth_at(x0, y0), ref_bits, clamp);
        let c10 = compare_depth_bits(func, depth_at(x1, y0), ref_bits, clamp);
        let c01 = compare_depth_bits(func, depth_at(x0, y1), ref_bits, clamp);
        let c11 = compare_depth_bits(func, depth_at(x1, y1), ref_bits, clamp);
        pcf_bits(c00, c10, c01, c11, fx_bits, fy_bits)
    } else {
        let xi = wrap_nearest_bits(u_bits, w, wrap_s);
        let yi = wrap_nearest_bits(v_bits, h, wrap_t);
        compare_depth_bits(func, depth_at(xi, yi), ref_bits, clamp) as f32
    }
}

/// Evaluates one shadow-comparison sample on a level with an explicit filter.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_shadow_level_with_linear(
    level: &MipLevel,
    w: u32,
    h: u32,
    layer_offset: usize,
    state: &SamplerState,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
    linear: bool,
    u_bits: u32,
    v_bits: u32,
    ref_bits: u32,
) -> f32 {
    let func = if state.compare_mode == 0x884E {
        state.compare_func
    } else {
        0x0203
    };
    let wu = w as usize;
    sample_shadow_compare(
        !level.is_float_depth(),
        level.y_flipped(),
        func,
        wrap_s,
        wrap_t,
        linear,
        w,
        h,
        u_bits,
        v_bits,
        ref_bits,
        |x, y| {
            let index = layer_offset
                .saturating_add(y.saturating_mul(wu))
                .saturating_add(x);
            read_depth_bits(level, index)
        },
    )
}

/// Per-quad mip plan for an implicit-LOD shadow lookup.
#[derive(Clone, Copy)]
struct ShadowMipPlan {
    lo: usize,
    hi: usize,
    frac: f32,
    linear: bool,
}

impl ShadowMipPlan {
    fn new(state: &SamplerState, lod: f32, max: usize) -> Self {
        let mag = !lod.is_finite() || lod <= 0.0;
        let linear = if mag {
            state.mag_filter == FilterMode::Linear
        } else {
            state.min_filter == FilterMode::Linear
        };
        let (lo, hi, frac) = mip_levels(lod, state.mip_filter, max);
        Self {
            lo,
            hi,
            frac,
            linear,
        }
    }
}

/// True when state samples a multi-level mip chain for this shadow window.
#[inline(always)]
fn shadow_mip_active(state: &SamplerState, window: &[MipLevel]) -> bool {
    state.mip_filter != MipFilterMode::None && window.len() > 1
}

/// sampler2DShadow: one lane's comparison, with 2x2 PCF when the filter is LINEAR.
#[cfg(test)]
#[inline(never)]
pub(super) fn sample_shadow_lane(
    tex: &Texture,
    state: &SamplerState,
    u_bits: u32,
    v_bits: u32,
    ref_bits: u32,
) -> f32 {
    let Some((window, (w, h))) = tex.level_window(0, state) else {
        return 0.0;
    };
    let Some(level) = window.first() else {
        return 0.0;
    };
    let linear = state.min_filter == FilterMode::Linear || state.mag_filter == FilterMode::Linear;
    sample_shadow_level_with_linear(
        level,
        w,
        h,
        0,
        state,
        state.wrap_s,
        state.wrap_t,
        linear,
        u_bits,
        v_bits,
        ref_bits,
    )
}

/// Selects a prepared layer index for one sampler2DArrayShadow lane.
#[inline(always)]
fn array_shadow_layer(l: f32, layers: u32) -> usize {
    let max_layer = (layers.max(1) - 1) as f32;
    if l.is_finite() {
        (l + 0.5).floor().clamp(0.0, max_layer) as usize
    } else {
        0
    }
}

/// Per-lane dfdx and dfdy of one 2x2 quad varying, laid out like Lane4::dfdx.
#[inline(always)]
fn quad_direction_derivatives(c: [f32; 4]) -> ([f32; 4], [f32; 4]) {
    let dx = [c[1] - c[0], c[1] - c[0], c[3] - c[2], c[3] - c[2]];
    let dy = [c[0] - c[2], c[1] - c[3], c[0] - c[2], c[1] - c[3]];
    (dx, dy)
}

/// Implicit mip LOD for one cube lane, projecting the quad's direction derivatives onto
/// the lane's own face tangent plane, as tcu computeCubeLodFromDerivates does.
/// Face-local s/t jump across a cube edge, so differentiating them picks a wrong mip.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn cube_shadow_lane_lod(
    state: &SamplerState,
    face: usize,
    coord: [f32; 3],
    ddx: [f32; 3],
    ddy: [f32; 3],
    w: u32,
    h: u32,
) -> f32 {
    // Face axes order matches cube_face: X faces use (x, z, y), Y (y, x, z), Z (z, x, y).
    let (ma_i, s_i, t_i) = match face {
        0 | 1 => (0usize, 2usize, 1usize),
        2 | 3 => (1, 0, 2),
        _ => (2, 0, 1),
    };
    let ma = coord[ma_i].abs();
    let rho = if ma == 0.0 || !ma.is_finite() {
        0.0
    } else {
        let ma2 = ma * ma;
        let (sc, tc) = (coord[s_i], coord[t_i]);
        let (madx, mady) = (ddx[ma_i].abs(), ddy[ma_i].abs());
        let dudx = (w as f32) * 0.5 * (ddx[s_i] * ma - sc * madx) / ma2;
        let dvdx = (h as f32) * 0.5 * (ddx[t_i] * ma - tc * madx) / ma2;
        let dudy = (w as f32) * 0.5 * (ddy[s_i] * ma - sc * mady) / ma2;
        let dvdy = (h as f32) * 0.5 * (ddy[t_i] * ma - tc * mady) / ma2;
        (dudx * dudx + dvdx * dvdx).max(dudy * dudy + dvdy * dvdy)
    };
    state.clamp_lod(fast_log2_f32(rho) * 0.5 + state.lod_bias)
}

/// Samples one lane through the planned mip level(s) of a shadow window.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_shadow_window<F: Fn(&MipLevel) -> usize>(
    window: &[MipLevel],
    plan: Option<ShadowMipPlan>,
    state: &SamplerState,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
    offset: F,
    u_bits: u32,
    v_bits: u32,
    ref_bits: u32,
) -> f32 {
    let Some(plan) = plan else {
        let Some(level) = window.first() else {
            return 0.0;
        };
        let linear =
            state.min_filter == FilterMode::Linear || state.mag_filter == FilterMode::Linear;
        return sample_shadow_level_with_linear(
            level,
            level.width,
            level.height,
            offset(level),
            state,
            wrap_s,
            wrap_t,
            linear,
            u_bits,
            v_bits,
            ref_bits,
        );
    };
    let Some(level) = window.get(plan.lo) else {
        return 0.0;
    };
    let mut value = sample_shadow_level_with_linear(
        level,
        level.width,
        level.height,
        offset(level),
        state,
        wrap_s,
        wrap_t,
        plan.linear,
        u_bits,
        v_bits,
        ref_bits,
    );
    if plan.hi != plan.lo {
        if let Some(high) = window.get(plan.hi) {
            let high_value = sample_shadow_level_with_linear(
                high,
                high.width,
                high.height,
                offset(high),
                state,
                wrap_s,
                wrap_t,
                plan.linear,
                u_bits,
                v_bits,
                ref_bits,
            );
            value += (high_value - value) * plan.frac;
        }
    }
    value
}

/// Runs one per-lane closure over the live lanes of a 16-lane shadow batch.
#[inline(always)]
fn sample_shadow_quads<F: FnMut(usize, usize) -> f32>(active: &Lane16, mut sample: F) -> Lane16 {
    let mut out = [Lane4::zero(); 4];
    for (q, dst) in out.iter_mut().enumerate() {
        let act = active.0[q].to_f32s();
        let mut vals = [0.0f32; 4];
        for l in 0..4 {
            if act[l] != 0.0 {
                vals[l] = sample(q, l);
            }
        }
        *dst = Lane4::from_f32s(vals[0], vals[1], vals[2], vals[3]);
    }
    Lane16(out)
}

/// samplerCubeShadow: projects each active direction to its cube face and compares depth.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_cube_shadow_16_impl(
    tex: &Texture,
    state: &SamplerState,
    x: &Lane16,
    y: &Lane16,
    z: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
) -> Lane16 {
    let mip = state.mip_filter != MipFilterMode::None;
    let mut out = [Lane4::zero(); 4];
    for (q, dst) in out.iter_mut().enumerate() {
        let act = active.0[q].to_f32s();
        let xs = x.0[q].to_f32s();
        let ys = y.0[q].to_f32s();
        let zs = z.0[q].to_f32s();
        let rs = ref_z.0[q].to_f32s();
        let mut faces = [0usize; 4];
        let mut ss = [0.5f32; 4];
        let mut ts = [0.5f32; 4];
        for l in 0..4 {
            let (face, s, t) = cube_face(xs[l], ys[l], zs[l]);
            faces[l] = face;
            ss[l] = s;
            ts[l] = t;
        }
        let (x_dx, x_dy) = quad_direction_derivatives(xs);
        let (y_dx, y_dy) = quad_direction_derivatives(ys);
        let (z_dx, z_dy) = quad_direction_derivatives(zs);
        let mut vals = [0.0f32; 4];
        for l in 0..4 {
            if act[l] == 0.0 {
                continue;
            }
            let Some((window, (w, h))) = tex.level_window(faces[l], state) else {
                continue;
            };
            let plan = (mip && window.len() > 1 && w != 0 && h != 0).then(|| {
                let lod = cube_shadow_lane_lod(
                    state,
                    faces[l],
                    [xs[l], ys[l], zs[l]],
                    [x_dx[l], y_dx[l], z_dx[l]],
                    [x_dy[l], y_dy[l], z_dy[l]],
                    w,
                    h,
                );
                ShadowMipPlan::new(state, lod, window.len() - 1)
            });
            vals[l] = sample_shadow_window(
                window,
                plan,
                state,
                WrapMode::ClampToEdge,
                WrapMode::ClampToEdge,
                |_| 0,
                ss[l].to_bits(),
                ts[l].to_bits(),
                rs[l].to_bits(),
            );
        }
        *dst = Lane4::from_f32s(vals[0], vals[1], vals[2], vals[3]);
    }
    Lane16(out)
}

/// Batched 2D or 2D-array shadow comparison over the sampler's reachable mip window.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_shadow_2d_batch(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    layer: Option<&Lane16>,
    ref_z: &Lane16,
    active: &Lane16,
) -> Lane16 {
    let Some((window, (w, h))) = tex.level_window(0, state) else {
        return Lane16::zero();
    };
    if w == 0 || h == 0 {
        return Lane16::zero();
    }
    let mip = shadow_mip_active(state, window);
    let max = window.len() - 1;
    let plans: [Option<ShadowMipPlan>; 4] = core::array::from_fn(|q| {
        (mip && active.0[q].any_true())
            .then(|| ShadowMipPlan::new(state, state.implicit_lod(u.0[q], v.0[q], w, h), max))
    });
    sample_shadow_quads(active, |q, l| {
        let (u_bits, v_bits, ref_bits) = (
            lane_f32(u.0[q], l).to_bits(),
            lane_f32(v.0[q], l).to_bits(),
            lane_f32(ref_z.0[q], l).to_bits(),
        );
        let layer_value = layer.map_or(0.0, |l16| lane_f32(l16.0[q], l));
        let offset = |level: &MipLevel| {
            if layer.is_none() {
                return 0;
            }
            let idx = array_shadow_layer(layer_value, level.depth);
            let stride = (level.width as usize).saturating_mul(level.height as usize);
            idx.saturating_mul(stride)
        };
        sample_shadow_window(
            window,
            plans[q],
            state,
            state.wrap_s,
            state.wrap_t,
            offset,
            u_bits,
            v_bits,
            ref_bits,
        )
    })
}

/// Batched sampler2DShadow comparison over the sampler's reachable mip window.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_shadow_16_impl(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
) -> Lane16 {
    sample_shadow_2d_batch(tex, state, u, v, None, ref_z, active)
}

/// Batched sampler2DArrayShadow comparison selecting each lane's layer.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_array_shadow_16_impl(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    layer: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
) -> Lane16 {
    sample_shadow_2d_batch(tex, state, u, v, Some(layer), ref_z, active)
}

/// Hoisted float splats for one `CLAMP_TO_EDGE` nearest axis.
#[derive(Clone, Copy)]
pub(super) struct ClampNearestAxis {
    size_f: Lane4,
    max_f: Lane4,
    zero: Lane4,
}

impl ClampNearestAxis {
    #[inline(always)]
    pub(super) fn new(max: i32) -> Self {
        Self {
            size_f: Lane4::splat_f32((max + 1) as f32),
            max_f: Lane4::splat_f32(max as f32),
            zero: Lane4::splat_f32(0.0),
        }
    }

    /// Nearest taps for one `CLAMP_TO_EDGE` axis, matching `wrap_index`'s clamp bit for bit.
    #[inline(always)]
    pub(super) fn taps(self, c: Lane4) -> Tap4 {
        let x = c.mul(self.size_f);
        // `pmax(zero, x)` maps NaN and negatives to 0; `pmin` then caps infinity at `max`.
        let clamped = self.max_f.min(self.zero.max(x));
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            crate::math::trunc_i32_bounded_v128(clamped.0)
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            let fs = clamped.to_f32s();
            tap4_from_array(core::array::from_fn(|l| fs[l] as i32 as usize))
        }
    }
}

/// Nearest taps for one `CLAMP_TO_EDGE` axis, matching `wrap_index`'s clamp bit for bit.
#[inline(always)]
pub(super) fn clamp_nearest_taps(c: Lane4, max: i32) -> Tap4 {
    ClampNearestAxis::new(max).taps(c)
}

/// Bilinear taps for one `CLAMP_TO_EDGE` axis, matching `wrap_coord`'s clamp bit for bit.
#[inline(always)]
pub(super) fn clamp_linear_taps(c: Lane4, max: i32) -> QuadAxis {
    let x = c
        .mul(Lane4::splat_f32((max + 1) as f32))
        .sub(Lane4::splat_f32(0.5));
    let fl = x.floor();
    let fr = x.sub(fl);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let zero = Lane4::splat_f32(0.0);
        let max_f = Lane4::splat_f32(max as f32);
        let i0f = max_f.min(zero.max(fl));
        let i0 = crate::math::trunc_i32_bounded_v128(i0f.0);
        let i1_next = i32x4_min(i32x4_add(i0, i32x4_splat(1)), i32x4_splat(max));
        // Scalar `fl as i64` saturates at +2^63; its `wrapping_add(1)` wraps to 0.
        let huge = fl.ge(Lane4::splat_f32(9_223_372_036_854_775_808.0));
        let zero_i = i32x4_splat(0);
        let i1 = lane_select_i32(zero_i, i1_next, fl.lt(zero).or(huge).0);
        (i0, i1, fr)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let fs = fl.to_f32s();
        let mut t0 = [0usize; 4];
        let mut t1 = [0usize; 4];
        for l in 0..4 {
            let i0 = fs[l] as i64;
            let i1 = i0.wrapping_add(1);
            t0[l] = i0.clamp(0, max as i64) as usize;
            t1[l] = i1.clamp(0, max as i64) as usize;
        }
        (tap4_from_array(t0), tap4_from_array(t1), fr)
    }
}

/// Resolves a bound unit to the compact depth shadow kernel a tap run can reuse.
/// Conditions mirror the `CompareRefToTexture`, matching-filter, clamp-to-edge,
/// base-level-zero subset; anything else keeps the general shadow path.
pub(super) fn resolve_fast_shadow<'a>(
    tex: &'a Texture,
    state: &SamplerState,
) -> Option<FastShadowUnit<'a>> {
    if tex.target != TextureTarget::Tex2D || state.base_level != 0 {
        return None;
    }
    if state.wrap_s != WrapMode::ClampToEdge || state.wrap_t != WrapMode::ClampToEdge {
        return None;
    }
    if state.compare_mode != 0x884E || state.min_filter != state.mag_filter {
        return None;
    }
    let func = state.compare_func;
    if func != 0x0201 && func != 0x0203 {
        return None;
    }
    let (window, dims) = tex.level_window(0, state)?;
    if shadow_mip_active(state, window) {
        return None;
    }
    let level = window.first()?;
    let (w, h) = dims;
    if w == 0 || h == 0 {
        return None;
    }
    // Floating-point depth compares operands unclamped, so it keeps the general path.
    if level.is_float_depth() {
        return None;
    }
    let TexelData::Depth(data) = &level.data else {
        return None;
    };
    let count = (w as usize).saturating_mul(h as usize);
    if count == 0 || data.len() < count {
        return None;
    }
    Some(FastShadowUnit {
        depth: data.get(..count)?,
        width: w,
        height: h,
        y_flipped: level.y_flipped(),
        linear: state.min_filter == FilterMode::Linear,
        func,
    })
}

impl FastShadowUnit<'_> {
    /// Samples each live quad of a 16-lane batch, on the kernel
    /// sample_2d_shadow_16_impl would have reached for this resolved unit.
    #[inline(never)]
    pub fn sample_16(&self, u: &Lane16, v: &Lane16, ref_z: &Lane16, active: &Lane16) -> Lane16 {
        let (w, h) = (self.width, self.height);
        let wu = w as usize;
        let depth = self.depth;
        sample_shadow_quads(active, |q, l| {
            let (u_bits, v_bits, ref_bits) = (
                lane_f32(u.0[q], l).to_bits(),
                lane_f32(v.0[q], l).to_bits(),
                lane_f32(ref_z.0[q], l).to_bits(),
            );
            sample_shadow_compare(
                true,
                self.y_flipped,
                self.func,
                WrapMode::ClampToEdge,
                WrapMode::ClampToEdge,
                self.linear,
                w,
                h,
                u_bits,
                v_bits,
                ref_bits,
                |x, y| {
                    let idx = y.saturating_mul(wu).saturating_add(x);
                    depth.get(idx).copied().unwrap_or(0.0).to_bits()
                },
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shader::ir::TextureSampler;

    fn depth_texture(width: u32, height: u32, flipped: bool) -> Texture {
        let depths: Vec<f32> = (0..(width * height) as usize)
            .map(|i| ((i * 7) % 17) as f32 / 16.0)
            .collect();
        let mut tex = Texture::new(TextureTarget::Tex2D);
        if flipped {
            tex.install_depth_f32_topdown_shared(0, 0, width, height, Rc::new(depths));
        } else {
            tex.upload_depth_f32(0, 0, width, height, &depths)
                .expect("depth upload");
        }
        tex
    }

    fn clamp_shadow_state(filter: FilterMode, compare_func: u32) -> SamplerState {
        SamplerState {
            min_filter: filter,
            mag_filter: filter,
            mip_filter: MipFilterMode::None,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            compare_mode: 0x884E,
            compare_func,
            ..SamplerState::default()
        }
    }

    fn rotated_coords(coords: &[f32; 16], stride: usize) -> Lane16 {
        Lane16::from_array(core::array::from_fn(|i| {
            coords[(i * stride + 1) % coords.len()]
        }))
    }

    const COORDS: [f32; 16] = [
        -1.5,
        -0.25,
        0.0,
        0.0625,
        0.5,
        0.999,
        1.0,
        1.25,
        2.0,
        3.5,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        -0.0,
        1e30,
        -1e30,
    ];

    fn active_masks() -> [Lane16; 3] {
        [
            Lane16::all_ones(),
            Lane16([
                Lane4::all_ones(),
                Lane4::from_f32s(1.0, 0.0, 1.0, 0.0),
                Lane4::zero(),
                Lane4::from_f32s(0.0, 1.0, 0.0, 1.0),
            ]),
            Lane16::zero(),
        ]
    }

    #[test]
    fn fast_shadow_unit_matches_bound_shadow_16() {
        let u = rotated_coords(&COORDS, 1);
        let v = rotated_coords(&COORDS, 5);
        let refs = Lane16::from_array(core::array::from_fn(|i| match i % 4 {
            0 => 0.0,
            1 => 0.25,
            2 => 0.5,
            _ => 0.75,
        }));
        let masks = active_masks();
        for &(w, h) in &[(1u32, 1u32), (4, 4), (5, 3), (8, 8)] {
            for &flipped in &[false, true] {
                let tex = depth_texture(w, h, flipped);
                for filter in [FilterMode::Nearest, FilterMode::Linear] {
                    for func in [0x0201u32, 0x0203] {
                        let state = clamp_shadow_state(filter, func);
                        let mut bound = BoundSamplers::new();
                        assert!(bound.bind(0, &tex, state));
                        let unit = bound.fast_shadow_unit(0).expect("fast shadow unit");
                        for active in &masks {
                            let want = bound.sample_2d_shadow_16(0, &u, &v, &refs, active);
                            let got = unit.sample_16(&u, &v, &refs, active);
                            assert_eq!(
                                got.to_array().map(f32::to_bits),
                                want.to_array().map(f32::to_bits),
                                "{w}x{h} flipped={flipped} {filter:?} {func:#x}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// Fast shadow units keep their flip-specialized clamp kernels bit-exact to both the
    /// bound sampler and the scalar lane reference across wraps, compares, and edge values.
    #[test]
    fn fast_shadow_unit_clamp_and_repeat_match_scalar_edges() {
        let us = [
            [-0.25f32, 0.0, 0.999, 1.0],
            [1.25, 0.5, -1.5, 2.0],
            [0.5, 0.0, 0.25, 0.75],
            [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.125],
        ];
        let vs = [
            [0.0f32, 0.999, 1.0, -0.25],
            [0.25, 1.25, 0.5, -1.0],
            [1.0, 0.0, 0.75, 0.25],
            [0.5, 0.5, 0.5, 0.5],
        ];
        let refs = [
            [0.0f32, 0.25, 0.5, 0.75],
            [1.0, -0.0, 1.5, -0.5],
            [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.125],
            [0.5, 0.25, 0.75, 0.0],
        ];
        let active = Lane16([
            Lane4::all_ones(),
            Lane4::from_f32s(1.0, 0.0, 1.0, 0.0),
            Lane4::zero(),
            Lane4::from_f32s(0.0, 1.0, 0.0, 1.0),
        ]);
        let (u, v, rz) = (
            Lane16::from_array(core::array::from_fn(|i| us[(i / 4) % 4][i % 4])),
            Lane16::from_array(core::array::from_fn(|i| vs[(i / 4) % 4][i % 4])),
            Lane16::from_array(core::array::from_fn(|i| refs[(i / 4) % 4][i % 4])),
        );
        for (w, h) in [(8u32, 8u32), (5, 3)] {
            for flipped in [false, true] {
                let tex = depth_texture(w, h, flipped);
                for wrap in [WrapMode::ClampToEdge, WrapMode::Repeat] {
                    for filter in [FilterMode::Nearest, FilterMode::Linear] {
                        for func in [0x0201u32, 0x0203] {
                            let state = SamplerState {
                                wrap_s: wrap,
                                wrap_t: wrap,
                                ..clamp_shadow_state(filter, func)
                            };
                            let mut bound = BoundSamplers::new();
                            assert!(bound.bind(0, &tex, state));
                            let unit = bound.fast_shadow_unit(0);
                            let got = match &unit {
                                Some(unit) => unit.sample_16(&u, &v, &rz, &active),
                                None => bound.sample_2d_shadow_16(0, &u, &v, &rz, &active),
                            };
                            let want = bound.sample_2d_shadow_16(0, &u, &v, &rz, &active);
                            assert_eq!(
                                got.to_array().map(f32::to_bits),
                                want.to_array().map(f32::to_bits),
                                "{w}x{h} flipped={flipped} {wrap:?} {filter:?} {func:#x}"
                            );
                            let got = got.to_array();
                            for q in 0..4 {
                                for l in 0..4 {
                                    let uv = u.0[q].to_f32s()[l];
                                    let vv = v.0[q].to_f32s()[l];
                                    let rv = rz.0[q].to_f32s()[l];
                                    let live = active.0[q].to_f32s()[l] != 0.0;
                                    let scalar = if live {
                                        super::sample_shadow_lane(
                                            &tex,
                                            &state,
                                            uv.to_bits(),
                                            vv.to_bits(),
                                            rv.to_bits(),
                                        )
                                    } else {
                                        0.0
                                    };
                                    assert_eq!(
                                        got[q * 4 + l].to_bits(),
                                        scalar.to_bits(),
                                        "{w}x{h} flipped={flipped} {wrap:?} \
                                         {filter:?} {func:#x} q{q} l{l}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn fast_shadow_unit_applies_y_flip() {
        let u = Lane16::splat_f32(0.5);
        let v = Lane16::splat_f32(0.25);
        let refs = Lane16::splat_f32(0.75);
        let active = Lane16::all_ones();
        let state = clamp_shadow_state(FilterMode::Nearest, 0x0203);
        let mut plain = BoundSamplers::new();
        let plain_tex = depth_texture(4, 4, false);
        assert!(plain.bind(0, &plain_tex, state));
        let plain_out = plain
            .fast_shadow_unit(0)
            .expect("plain unit")
            .sample_16(&u, &v, &refs, &active);
        let mut flipped = BoundSamplers::new();
        let flipped_tex = depth_texture(4, 4, true);
        assert!(flipped.bind(0, &flipped_tex, state));
        let flipped_out = flipped
            .fast_shadow_unit(0)
            .expect("flipped unit")
            .sample_16(&u, &v, &refs, &active);
        assert_ne!(
            plain_out.to_array().map(f32::to_bits),
            flipped_out.to_array().map(f32::to_bits),
            "y_flipped must reach the fast kernel"
        );
    }

    #[test]
    fn fast_shadow_unit_rejects_non_clamp_compare_and_non_depth() {
        let tex = depth_texture(4, 4, false);
        let base = clamp_shadow_state(FilterMode::Linear, 0x0203);
        let mut bound = BoundSamplers::new();

        let mut repeat = base;
        repeat.wrap_s = WrapMode::Repeat;
        assert!(bound.bind(0, &tex, repeat));
        assert!(bound.fast_shadow_unit(0).is_none(), "REPEAT stays general");

        let mut no_compare = base;
        no_compare.compare_mode = 0;
        assert!(bound.bind(0, &tex, no_compare));
        assert!(
            bound.fast_shadow_unit(0).is_none(),
            "CompareMode::None stays general"
        );

        let mut rgba = Texture::new(TextureTarget::Tex2D);
        rgba.upload_rgba32f(0, 0, 4, 4, &[0.25; 64])
            .expect("rgba32f upload");
        assert!(bound.bind(0, &rgba, base));
        assert!(
            bound.fast_shadow_unit(0).is_none(),
            "non-depth storage stays general"
        );

        let mut greater = base;
        greater.compare_func = 0x0204;
        assert!(bound.bind(0, &tex, greater));
        assert!(bound.fast_shadow_unit(0).is_none(), "GREATER stays general");

        let mut dual = base;
        dual.mag_filter = FilterMode::Nearest;
        assert!(bound.bind(0, &tex, dual));
        assert!(
            bound.fast_shadow_unit(0).is_none(),
            "dual filter stays general"
        );

        let mut base_one = base;
        base_one.base_level = 1;
        assert!(bound.bind(0, &tex, base_one));
        assert!(
            bound.fast_shadow_unit(0).is_none(),
            "base_level 1 stays general"
        );

        assert!(bound.bind(0, &tex, base));
        let unit = bound.fast_shadow_unit(0).expect("clamp depth unit");
        let u = Lane16::splat_f32(0.5);
        let v = Lane16::splat_f32(0.5);
        let rz = Lane16::splat_f32(0.5);
        let active = Lane16::all_ones();
        assert_eq!(
            unit.sample_16(&u, &v, &rz, &active)
                .to_array()
                .map(f32::to_bits),
            bound
                .sample_2d_shadow_16(0, &u, &v, &rz, &active)
                .to_array()
                .map(f32::to_bits)
        );
    }

    fn depth_texture_with_gl_format(depth: f32, gl_internal_format: u32) -> Texture {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_depth_f32(0, 0, 1, 1, &[depth])
            .expect("depth upload");
        tex.set_level_gl_format(0, 0, gl_internal_format, 0x1406);
        tex
    }

    fn shadow_pass_lane(tex: &Texture, state: &SamplerState, ref_z: f32) -> f32 {
        let lane = sample_shadow_lane(
            tex,
            state,
            0.5f32.to_bits(),
            0.5f32.to_bits(),
            ref_z.to_bits(),
        );
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, tex, *state));
        let u = Lane16::splat_f32(0.5);
        let v = Lane16::splat_f32(0.5);
        let rz = Lane16::splat_f32(ref_z);
        let batch = bound
            .sample_2d_shadow_16(0, &u, &v, &rz, &Lane16::all_ones())
            .to_array()[0];
        assert_eq!(lane.to_bits(), batch.to_bits(), "scalar and batch differ");
        lane
    }

    /// Floating-point depth formats compare `D_t` and `D_ref` unclamped (ES 3.0 §3.8.15),
    /// while fixed-point formats and the default internal format clamp both into `[0, 1]`.
    #[test]
    fn float_depth_shadow_compare_does_not_clamp_operands() {
        // (depth, ref, LESS, LEQUAL, GREATER) for the unclamped compare; the four cases
        // separately distinguish clamping either operand below zero and above one.
        let cases = [
            (-0.1f32, -0.5f32, 1.0f32, 1.0f32, 0.0f32),
            (-0.5, -0.1, 0.0, 0.0, 1.0),
            (1.5, 1.1, 1.0, 1.0, 0.0),
            (1.1, 1.5, 0.0, 0.0, 1.0),
        ];
        for filter in [FilterMode::Nearest, FilterMode::Linear] {
            for &(depth, ref_z, less, lequal, greater) in &cases {
                for gl_format in [0x8CACu32, 0x8CAD] {
                    let tex = depth_texture_with_gl_format(depth, gl_format);
                    for (func, want) in [(0x0201u32, less), (0x0203, lequal), (0x0204, greater)] {
                        let state = clamp_shadow_state(filter, func);
                        assert_eq!(
                            shadow_pass_lane(&tex, &state, ref_z).to_bits(),
                            want.to_bits(),
                            "float {gl_format:#x} {filter:?} {func:#x} {depth}/{ref_z}"
                        );
                    }
                }
                // Fixed-point depth clamps both operands: every compare sees 0 vs 0 or 1 vs 1.
                for gl_format in [0x81A6u32, 0] {
                    let tex = depth_texture_with_gl_format(depth, gl_format);
                    for (func, want) in [(0x0201u32, 0.0f32), (0x0203, 1.0f32), (0x0204, 0.0f32)] {
                        let state = clamp_shadow_state(filter, func);
                        assert_eq!(
                            shadow_pass_lane(&tex, &state, ref_z).to_bits(),
                            want.to_bits(),
                            "fixed {gl_format:#x} {filter:?} {func:#x} {depth}/{ref_z}"
                        );
                    }
                }
            }
        }
    }

    /// Six cube depth levels: level 0 fails LEQUAL at ref 0.5, level 1 passes, and the
    /// coarser levels fail again so a wrong mip selection changes the compare result.
    fn cube_shadow_mip_texture() -> Texture {
        let mut tex = Texture::new(TextureTarget::CubeMap);
        let depths = [0.2f32, 0.8, 0.2, 0.2, 0.2, 0.2];
        let mut size = 32u32;
        for (level, &depth) in depths.iter().enumerate() {
            for face in 0..6 {
                let pixels = vec![depth; (size * size) as usize];
                tex.upload_depth_f32(face, level, size, size, &pixels)
                    .expect("cube depth upload");
            }
            size = (size / 2).max(1);
        }
        tex
    }

    fn cube_shadow_mip_state(min_filter: FilterMode, mip_filter: MipFilterMode) -> SamplerState {
        SamplerState {
            min_filter,
            mag_filter: FilterMode::Linear,
            mip_filter,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::Repeat,
            compare_mode: 0x884E,
            compare_func: 0x0203,
            ..SamplerState::default()
        }
    }

    fn sample_cube_shadow_quad(
        tex: &Texture,
        state: SamplerState,
        x: [f32; 4],
        y: [f32; 4],
        z: [f32; 4],
    ) -> [f32; 4] {
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, tex, state));
        let quad = |c: [f32; 4]| Lane16([Lane4::from_f32s(c[0], c[1], c[2], c[3]); 4]);
        let out = bound
            .sample_cube_shadow_16(
                0,
                &quad(x),
                &quad(y),
                &quad(z),
                &Lane16::splat_f32(0.5),
                &Lane16::all_ones(),
            )
            .to_array();
        [out[0], out[1], out[2], out[3]]
    }

    fn assert_close_lanes(got: [f32; 4], want: [f32; 4], ctx: &str) {
        for lane in 0..4 {
            assert!(
                (got[lane] - want[lane]).abs() < 1e-4,
                "{ctx} lane {lane}: got {}, want {}",
                got[lane],
                want[lane]
            );
        }
    }

    /// A cube-shadow quad straddling the +X/+Z edge takes each lane's own face-tangent
    /// LOD; face-local s/t jump across the edge and used to spike every lane to mip 5.
    #[test]
    fn cube_shadow_cross_face_mip_lod_uses_each_lane_face_tangent() {
        assert_eq!(cube_face(1.0, 0.0, 0.94).0, 0, "lane lands on +X");
        assert_eq!(cube_face(1.0, 0.0, 1.06).0, 4, "lane lands on +Z");
        let tex = cube_shadow_mip_texture();
        let x = [1.0f32; 4];
        let y = [0.0f32; 4];
        let z = [0.94f32, 1.06, 0.94, 1.06];
        let px_lod = (32.0f32 * 0.5 * 0.12).log2();
        let pz_lod = (32.0f32 * 0.5 * 0.12 / (1.06f32 * 1.06)).log2();
        for (min_filter, mip_filter, want) in [
            (
                FilterMode::Nearest,
                MipFilterMode::Nearest,
                [1.0f32, 1.0, 1.0, 1.0],
            ),
            (
                FilterMode::Linear,
                MipFilterMode::Nearest,
                [1.0f32, 1.0, 1.0, 1.0],
            ),
            (
                FilterMode::Nearest,
                MipFilterMode::Linear,
                [px_lod, pz_lod, px_lod, pz_lod],
            ),
        ] {
            let state = cube_shadow_mip_state(min_filter, mip_filter);
            let got = sample_cube_shadow_quad(&tex, state, x, y, z);
            assert_close_lanes(
                got,
                want,
                &format!("cross-face {min_filter:?} {mip_filter:?}"),
            );
        }
    }

    /// Negative control: an interior single-face quad keeps its exact mip and compare
    /// result, and a magnified quad stays on level 0.
    #[test]
    fn cube_shadow_single_face_mip_lod_matches_expected_level() {
        let tex = cube_shadow_mip_texture();
        let x = [1.0f32; 4];
        let y = [0.0f32; 4];
        // All lanes stay on +X; the same pixel step as the cross-face +X lane.
        let z = [0.86f32, 0.98, 0.86, 0.98];
        let lod = (32.0f32 * 0.5 * 0.12).log2();
        let cases = [
            (FilterMode::Nearest, MipFilterMode::Nearest, [1.0f32; 4]),
            (FilterMode::Linear, MipFilterMode::Nearest, [1.0f32; 4]),
            (FilterMode::Nearest, MipFilterMode::Linear, [lod; 4]),
        ];
        for (min_filter, mip_filter, want) in cases {
            let state = cube_shadow_mip_state(min_filter, mip_filter);
            let got = sample_cube_shadow_quad(&tex, state, x, y, z);
            assert_close_lanes(
                got,
                want,
                &format!("interior {min_filter:?} {mip_filter:?}"),
            );
        }
        // A magnified quad has LOD < 0, stays at level 0 (depth 0.2), and fails ref 0.5.
        let narrow = [0.90f32, 0.93, 0.90, 0.93];
        for mip_filter in [MipFilterMode::Nearest, MipFilterMode::Linear] {
            let state = cube_shadow_mip_state(FilterMode::Nearest, mip_filter);
            let got = sample_cube_shadow_quad(&tex, state, x, y, narrow);
            assert_close_lanes(got, [0.0f32; 4], &format!("magnified {mip_filter:?}"));
        }
    }
}
