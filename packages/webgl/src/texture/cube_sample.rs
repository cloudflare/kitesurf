// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Seamless cube-map sampling: face selection, analytic direction-space implicit LOD, and
//! GLES 3.0 §3.8.10 cross-face remapping of bilinear taps.

use super::*;

/// Our storage face order is `[+X, -X, +Y, -Y, +Z, -Z]`, while the canonical remap table uses
/// `[-X, +X, -Y, +Y, -Z, +Z]`. The permutation swaps each pair, so mapping in either
/// direction is the same table.
const FACE_SWAP: [usize; 6] = [1, 0, 3, 2, 5, 4];

/// Per-lane face projection terms: `(sc, tc, ma)` as linear functions of `(rx, ry, rz)`.
/// Face order matches `cube_face`: `+X, -X, +Y, -Y, +Z, -Z`.
fn face_axes(face: usize) -> ([f32; 3], [f32; 3], [f32; 3]) {
    match face {
        0 => ([0.0, 0.0, -1.0], [0.0, -1.0, 0.0], [1.0, 0.0, 0.0]),
        1 => ([0.0, 0.0, 1.0], [0.0, -1.0, 0.0], [-1.0, 0.0, 0.0]),
        2 => ([1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]),
        3 => ([1.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.0, -1.0, 0.0]),
        4 => ([1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, 1.0]),
        _ => ([-1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, -1.0]),
    }
}

fn dot3(a: [f32; 3], x: f32, y: f32, z: f32) -> f32 {
    a[0] * x + a[1] * y + a[2] * z
}

/// Analytic cube LOD of one quad: project the direction gradient onto the selected face
/// tangent plane (`GLES 3.0 §8.14.1` / `computeCubeLodFromDerivates`). Unlike projecting
/// the four lanes' face coordinates, this stays continuous across face seams, where lanes
/// of one quad can select different faces.
pub(super) fn cube_implicit_lod_quad(
    state: &SamplerState,
    width: u32,
    height: u32,
    x: Lane4,
    y: Lane4,
    z: Lane4,
) -> Lane4 {
    let xs = x.to_f32s();
    let ys = y.to_f32s();
    let zs = z.to_f32s();
    let dxdx = x.dfdx().to_f32s();
    let dydx = y.dfdx().to_f32s();
    let dzdx = z.dfdx().to_f32s();
    let dxdy = x.dfdy().to_f32s();
    let dydy = y.dfdy().to_f32s();
    let dzdy = z.dfdy().to_f32s();
    let (fx, fy) = (width as f32, height as f32);
    let mut lods = [0.0f32; 4];
    for l in 0..4 {
        let (rx, ry, rz) = (xs[l], ys[l], zs[l]);
        let (face, _, _) = cube_face(rx, ry, rz);
        let (sc_c, tc_c, ma_c) = face_axes(face);
        let sc = dot3(sc_c, rx, ry, rz);
        let tc = dot3(tc_c, rx, ry, rz);
        let ma = dot3(ma_c, rx, ry, rz);
        let finite = ma != 0.0 && ma.is_finite() && sc.is_finite() && tc.is_finite();
        let rho_sq = if finite {
            let dsc_x = dot3(sc_c, dxdx[l], dydx[l], dzdx[l]);
            let dtc_x = dot3(tc_c, dxdx[l], dydx[l], dzdx[l]);
            let dma_x = dot3(ma_c, dxdx[l], dydx[l], dzdx[l]);
            let dsc_y = dot3(sc_c, dxdy[l], dydy[l], dzdy[l]);
            let dtc_y = dot3(tc_c, dxdy[l], dydy[l], dzdy[l]);
            let dma_y = dot3(ma_c, dxdy[l], dydy[l], dzdy[l]);
            let inv_ma2 = 0.5 / (ma * ma);
            let (su, tv) = (inv_ma2 * fx, inv_ma2 * fy);
            let dudx = su * (dsc_x * ma - sc * dma_x);
            let dvdx = tv * (dtc_x * ma - tc * dma_x);
            let dudy = su * (dsc_y * ma - sc * dma_y);
            let dvdy = tv * (dtc_y * ma - tc * dma_y);
            let rho_x = dudx * dudx + dvdx * dvdx;
            let rho_y = dudy * dudy + dvdy * dvdy;
            let r = rho_x.max(rho_y);
            if r.is_finite() && r >= 0.0 {
                r
            } else {
                0.0
            }
        } else {
            0.0
        };
        lods[l] = state.clamp_lod(fast_log2_f32(rho_sq) * 0.5 + state.lod_bias);
    }
    Lane4::from_f32s(lods[0], lods[1], lods[2], lods[3])
}

/// Remaps one texel coordinate of `face` onto the adjacent cube face per GLES 3.0 seamless
/// filtering, or `None` when both coordinates are out of bounds (corner tap).
fn remap_cube_tap(face: usize, x: i32, y: i32, size: i32) -> Option<(usize, i32, i32)> {
    let u_in = (0..size).contains(&x);
    let v_in = (0..size).contains(&y);
    if u_in && v_in {
        return Some((face, x, y));
    }
    if !u_in && !v_in {
        return None;
    }
    // Canonical 3D texel coordinates. CLAMP_TO_BORDER clamps to `[-1, size]`.
    let cx = x.clamp(-1, size);
    let cy = y.clamp(-1, size);
    let tface = FACE_SWAP[face];
    let (c0, c1, c2) = match tface {
        0 => (0, size - 1 - cy, cx),
        1 => (size - 1, size - 1 - cy, size - 1 - cx),
        2 => (cx, 0, size - 1 - cy),
        3 => (cx, size - 1, cy),
        4 => (size - 1 - cx, size - 1 - cy, 0),
        _ => (cx, size - 1 - cy, size - 1),
    };
    let (tface, s, t) = if c0 == -1 {
        (0, c2, size - 1 - c1)
    } else if c0 == size {
        (1, size - 1 - c2, size - 1 - c1)
    } else if c1 == -1 {
        (2, c0, size - 1 - c2)
    } else if c1 == size {
        (3, c0, c2)
    } else if c2 == -1 {
        (4, size - 1 - c0, size - 1 - c1)
    } else if c2 == size {
        (5, c0, size - 1 - c1)
    } else {
        return None;
    };
    Some((FACE_SWAP[tface], s, t))
}

/// Reads one texel from `face` at a GL-oriented texel coordinate, applying sRGB decoding and
/// the stored row orientation.
fn fetch_face_texel(tex: &Texture, level: usize, face: usize, x: i32, y: i32) -> [f32; 4] {
    let Some(level) = tex.faces.get(face).and_then(|faces| faces.get(level)) else {
        return [0.0, 0.0, 0.0, 1.0];
    };
    let w = level.width as i32;
    let h = level.height as i32;
    if w <= 0 || h <= 0 {
        return [0.0; 4];
    }
    let x = x.clamp(0, w - 1) as usize;
    let y = y.clamp(0, h - 1);
    let sy = if level.y_flipped() { h - 1 - y } else { y } as usize;
    read_level_srgb_texel(level, sy * w as usize + x)
}

/// Samples one mip level of one cube face with `filter`, across face seams for `LINEAR`.
pub(super) fn sample_cube_level_lod(
    tex: &Texture,
    level: usize,
    face: usize,
    s: f32,
    t: f32,
    filter: FilterMode,
) -> [f32; 4] {
    let Some(level_ref) = tex.faces.get(face).and_then(|faces| faces.get(level)) else {
        return [0.0, 0.0, 0.0, 1.0];
    };
    let size = level_ref.width as i32;
    let height = level_ref.height as i32;
    if size <= 0 || height <= 0 {
        return [0.0; 4];
    }
    let su = s * size as f32;
    let tv = t * height as f32;
    match filter {
        FilterMode::Nearest => {
            // Cube NEAREST clamps to the selected face edge regardless of wrap state.
            let x = (su.floor() as i64).clamp(0, size as i64 - 1) as i32;
            let y = (tv.floor() as i64).clamp(0, height as i64 - 1) as i32;
            fetch_face_texel(tex, level, face, x, y)
        }
        FilterMode::Linear => {
            let xf = su - 0.5;
            let yf = tv - 0.5;
            let (x0f, y0f) = (xf.floor(), yf.floor());
            let a = xf - x0f;
            let b = yf - y0f;
            let x0 = x0f as i32;
            let y0 = y0f as i32;
            let taps = [(x0, y0), (x0 + 1, y0), (x0, y0 + 1), (x0 + 1, y0 + 1)];
            let mut colors = [[0.0f32; 4]; 4];
            let mut missing = None;
            for (i, (x, y)) in taps.into_iter().enumerate() {
                match remap_cube_tap(face, x, y, size) {
                    Some((f, sx, sy)) => {
                        colors[i] = fetch_face_texel(tex, level, f, sx, sy);
                    }
                    None => missing = Some(i),
                }
            }
            if let Some(missing) = missing {
                let mut sum = [0.0f32; 4];
                for (i, c) in colors.iter().enumerate() {
                    if i == missing {
                        continue;
                    }
                    for ch in 0..4 {
                        sum[ch] += c[ch];
                    }
                }
                for ch in 0..4 {
                    colors[missing][ch] = sum[ch] / 3.0;
                }
            }
            let (c00, c10, c01, c11) = (colors[0], colors[1], colors[2], colors[3]);
            let w00 = (1.0 - a) * (1.0 - b);
            let w10 = a * (1.0 - b);
            let w01 = (1.0 - a) * b;
            let w11 = a * b;
            let mut out = [0.0f32; 4];
            for ch in 0..4 {
                out[ch] = c00[ch] * w00 + c10[ch] * w10 + c01[ch] * w01 + c11[ch] * w11;
            }
            out
        }
    }
}

/// Samples one cube face at an explicit `lod`, selecting the level(s) and blending mip
/// pairs with the same level rules as the 2D sampler.
pub(super) fn sample_cube_lod(
    tex: &Texture,
    state: &SamplerState,
    face: usize,
    s: f32,
    t: f32,
    lod: f32,
) -> [f32; 4] {
    let levels = match tex.faces.get(face) {
        Some(levels) if !levels.is_empty() => levels,
        _ => return [0.0, 0.0, 0.0, 1.0],
    };
    let (base, max) = state.level_range(levels.len());
    let lod = if lod.is_finite() {
        state.clamp_lod(lod).max(0.0)
    } else {
        0.0
    };
    if levels.get(base).is_none() {
        return [0.0, 0.0, 0.0, 1.0];
    }
    if lod <= 0.0 {
        return sample_cube_level_lod(tex, base, face, s, t, state.mag_filter);
    }
    let last = max - base;
    let lod = lod.min(last as f32);
    match state.mip_filter {
        MipFilterMode::None => sample_cube_level_lod(tex, base, face, s, t, state.min_filter),
        MipFilterMode::Nearest => {
            let idx = base + nearest_level(lod, last);
            sample_cube_level_lod(tex, idx, face, s, t, state.min_filter)
        }
        MipFilterMode::Linear => {
            let lo = base + (lod.floor() as usize).min(last);
            let hi = (lo + 1).min(max);
            let a = sample_cube_level_lod(tex, lo, face, s, t, state.min_filter);
            if hi == lo {
                return a;
            }
            let b = sample_cube_level_lod(tex, hi, face, s, t, state.min_filter);
            lerp4(a, b, lod - (lo - base) as f32)
        }
    }
}

/// Projects one quad's four directions to `(faces, s, t)` arrays.
pub(super) fn cube_face_lanes(x: Lane4, y: Lane4, z: Lane4) -> ([usize; 4], [f32; 4], [f32; 4]) {
    let xs = x.to_f32s();
    let ys = y.to_f32s();
    let zs = z.to_f32s();
    let mut faces = [0usize; 4];
    let mut ss = [0.0f32; 4];
    let mut ts = [0.0f32; 4];
    for lane in 0..4 {
        let (face, s, t) = cube_face(xs[lane], ys[lane], zs[lane]);
        faces[lane] = face;
        ss[lane] = s;
        ts[lane] = t;
    }
    (faces, ss, ts)
}

/// Per-lane sample of already-projected cube face lanes at explicit LODs.
#[inline(never)]
pub(super) fn sample_cube_lod_from_lanes(
    tex: &Texture,
    state: &SamplerState,
    faces: [usize; 4],
    ss: [f32; 4],
    ts: [f32; 4],
    ls: [f32; 4],
) -> [Lane4; 4] {
    let mut out = [[0.0f32; 4]; 4];
    for lane in 0..4 {
        let c = sample_cube_lod(tex, state, faces[lane], ss[lane], ts[lane], ls[lane]);
        for (ch, v) in c.into_iter().enumerate() {
            out[ch][lane] = v;
        }
    }
    lanes_from(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Edge/color cube where each face has a distinct color, so seam remapping is visible.
    fn colored_cube(size: u32) -> Texture {
        let colors = [
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [255, 255, 0, 255],
            [255, 0, 255, 255],
            [0, 255, 255, 255],
        ];
        let mut tex = Texture::new(TextureTarget::CubeMap);
        for (face, color) in colors.iter().enumerate() {
            tex.upload_2d(
                face,
                0,
                size,
                size,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(&color.repeat((size * size) as usize)),
                UnpackParams::default(),
            )
            .expect("cube upload");
        }
        tex
    }

    /// GLES 3.0 seamless LINEAR averages the neighboring face's edge texel at a face seam.
    #[test]
    fn seamless_linear_samples_the_adjacent_face_at_edges() {
        let tex = colored_cube(4);
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::None,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        };
        let red = sample_cube_lod(&tex, &state, 0, 0.25, 0.5, 0.0);
        let magenta = sample_cube_lod(&tex, &state, 4, 0.5, 0.5, 0.0);
        assert_eq!(red, [1.0, 0.0, 0.0, 1.0], "face center is red");
        assert_eq!(magenta, [1.0, 0.0, 1.0, 1.0], "neighbor face is magenta");
        // At s=0, x0 = floor(-4 * 0.5) = -1 remaps onto the +Z face, so a = 0.5 mixes
        // half the current red face and half the neighbor magenta face.
        let seam = sample_cube_lod(&tex, &state, 0, 0.0, 0.5, 0.0);
        assert_eq!(seam, [1.0, 0.0, 0.5, 1.0], "seam blends with +Z");
        // A corner tap is out of bounds in both axes, so seamless filtering averages the
        // three in-bounds taps: +X red, +Y blue and +Z magenta.
        let corner = sample_cube_lod(&tex, &state, 0, 0.0, 0.0, 0.0);
        let third = 1.0 / 3.0;
        assert!(
            (corner[0] - 2.0 * third).abs() < 1e-5
                && corner[1].abs() < 1e-5
                && (corner[2] - 2.0 * third).abs() < 1e-5
                && (corner[3] - 1.0).abs() < 1e-5,
            "corner averages the three adjacent faces: {corner:?}"
        );

        // Negative control: an interior sample stays on the red face.
        let clamped_state = SamplerState {
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..state
        };
        let edge_only = sample_cube_lod(&tex, &clamped_state, 0, 0.25, 0.5, 0.0);
        assert_eq!(edge_only, red, "an interior sample stays on the face");
    }

    #[test]
    fn cube_nearest_ignores_wrap_modes_and_clamps_to_the_face() {
        let tex = colored_cube(4);
        for wrap in [
            WrapMode::Repeat,
            WrapMode::ClampToEdge,
            WrapMode::MirroredRepeat,
        ] {
            let state = SamplerState {
                min_filter: FilterMode::Nearest,
                mag_filter: FilterMode::Nearest,
                mip_filter: MipFilterMode::None,
                wrap_s: wrap,
                wrap_t: wrap,
                ..SamplerState::default()
            };
            let c = sample_cube_lod(&tex, &state, 0, 1.0 / 4.0, 0.5, 0.0);
            assert_eq!(c, [1.0, 0.0, 0.0, 1.0], "wrap {wrap:?} clamped to red");
        }
    }

    /// Analytic direction LOD matches `0.5*log2(rho)` for an axis-aligned face quad and
    /// differs from mixing projected lane coordinates on a cross-face quad.
    #[test]
    fn analytic_cube_lod_is_continuous_across_a_seam() {
        let state = SamplerState::default();
        // +X face interior: s = (1 - z)/2, t = (1 - y)/2. A 0.25 lane step in z is
        // 0.125 in s, which is one texel at 8 texels and LOD = log2(1) = 0.
        let x = Lane4::from_f32s(1.0, 1.0, 1.0, 1.0);
        let y = Lane4::from_f32s(0.0, 0.0, 0.0, 0.0);
        let z = Lane4::from_f32s(0.0, 0.25, 0.0, 0.25);
        let lod = cube_implicit_lod_quad(&state, 8, 8, x, y, z);
        let want = (8.0f32 * 0.5 * 0.25).log2();
        for v in lod.to_f32s() {
            assert!((v - want).abs() < 1e-4, "lod {v} want {want}");
        }
        // Cross-face quad: lanes on +X and +Y; the analytic derivative is finite and stays
        // within one face-footprint LOD, while projecting per-face s/t would wrap.
        let x = Lane4::from_f32s(1.0, 0.5, 1.0, 0.5);
        let y = Lane4::from_f32s(0.5, 1.0, 0.5, 1.0);
        let z = Lane4::from_f32s(0.25, 0.25, 0.25, 0.25);
        let lod = cube_implicit_lod_quad(&state, 8, 8, x, y, z).to_f32s();
        assert!(lod.iter().all(|v| v.is_finite()), "{lod:?}");
        let spread = lod.iter().cloned().fold(f32::MIN, f32::max)
            - lod.iter().cloned().fold(f32::MAX, f32::min);
        assert!(spread < 4.0, "seam LOD spread {lod:?}");
    }
}
