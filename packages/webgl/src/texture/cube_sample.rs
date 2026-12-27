// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Seamless cube-map sampling: face selection, analytic direction-space implicit LOD, and
//! GLES 3.0 §3.8.10 cross-face remapping of bilinear taps.

use super::*;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::{u32x4_extend_high_u16x8, u64x2};

// Our storage face order is `[+X, -X, +Y, -Y, +Z, -Z]`, while the canonical remap table uses
// `[-X, +X, -Y, +Y, -Z, +Z]`. `face ^ 1` swaps opposite faces 0<->1, 2<->3, 4<->5, so mapping
// in either direction is the same operation.

/// Projects one direction onto face-local `(sc, tc, ma)` for `face`, with no zero terms.
/// Face order matches `cube_face`: `+X, -X, +Y, -Y, +Z, -Z`.
fn face_project(face: usize, rx: f32, ry: f32, rz: f32) -> (f32, f32, f32) {
    match face {
        0 => (-rz, -ry, rx),
        1 => (rz, -ry, -rx),
        2 => (rx, rz, ry),
        3 => (rx, -rz, -ry),
        4 => (rx, -ry, rz),
        _ => (-rx, -ry, -rz),
    }
}

/// Analytic squared texel footprint `rho^2` of a same-face cube quad (`GLES 3.0 §8.14.1`
/// derivative form), sanitized to `0.0` for non-finite or zero-major-axis lanes.
pub(super) fn cube_face_analytic_rho_sq_quad(
    face: usize,
    width: u32,
    height: u32,
    x: Lane4,
    y: Lane4,
    z: Lane4,
) -> Lane4 {
    let (sc, tc, ma) = match face {
        0 => (z.neg(), y.neg(), x),
        1 => (z, y.neg(), x.neg()),
        2 => (x, z, y),
        3 => (x, z.neg(), y.neg()),
        4 => (x, y.neg(), z),
        _ => (x.neg(), y.neg(), z.neg()),
    };
    let dsc_x = sc.dfdx();
    let dtc_x = tc.dfdx();
    let dma_x = ma.dfdx();
    let dsc_y = sc.dfdy();
    let dtc_y = tc.dfdy();
    let dma_y = ma.dfdy();
    let inv_ma2 = Lane4::splat_f32(0.5).div(ma.mul(ma));
    let su = inv_ma2.mul(Lane4::splat_f32(width as f32));
    let tv = if width == height {
        su
    } else {
        inv_ma2.mul(Lane4::splat_f32(height as f32))
    };
    let dudx = su.mul(dsc_x.mul(ma).sub(sc.mul(dma_x)));
    let dvdx = tv.mul(dtc_x.mul(ma).sub(tc.mul(dma_x)));
    let dudy = su.mul(dsc_y.mul(ma).sub(sc.mul(dma_y)));
    let dvdy = tv.mul(dtc_y.mul(ma).sub(tc.mul(dma_y)));
    let rho_x = dudx.mul(dudx).add(dvdx.mul(dvdx));
    let rho_y = dudy.mul(dudy).add(dvdy.mul(dvdy));
    let rho_sq = max_num(rho_x, rho_y);
    let zero = Lane4::zero();
    let finite = |v: Lane4| v.sub(v).eq(zero);
    let valid = ma
        .ne(zero)
        .and(finite(ma))
        .and(finite(sc))
        .and(finite(tc))
        .and(finite(rho_sq))
        .and(rho_sq.ge(zero));
    Lane4::select(valid, rho_sq, zero)
}

/// Analytic cube LOD of a same-face quad directly in `Lane4` (`GLES 3.0 §8.14.1`
/// derivative form), adding the sampler bias and clamping to `[min_lod, max_lod]`.
pub(super) fn cube_face_analytic_lod_quad(
    state: &SamplerState,
    face: usize,
    width: u32,
    height: u32,
    x: Lane4,
    y: Lane4,
    z: Lane4,
) -> Lane4 {
    let rho_sq = cube_face_analytic_rho_sq_quad(face, width, height, x, y, z)
        .max(Lane4::splat_f32(f32::MIN_POSITIVE));
    let lod = rho_sq
        .log2()
        .mul(Lane4::splat_f32(0.5))
        .add(Lane4::splat_f32(state.lod_bias));
    lod.max(Lane4::splat_f32(state.min_lod))
        .min(Lane4::splat_f32(state.max_lod))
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
    let (face_lane, _, _) = cube_face_quad(x, y, z);
    let face0 = cube_face_index(face_lane);
    if face_lane.eq(Lane4::splat_f32(face0 as f32)).mask_all() {
        return cube_face_analytic_lod_quad(state, face0, width, height, x, y, z);
    }
    let xs = x.to_f32s();
    let ys = y.to_f32s();
    let zs = z.to_f32s();
    let dxdx = x.dfdx().to_f32s();
    let dydx = y.dfdx().to_f32s();
    let dzdx = z.dfdx().to_f32s();
    let dxdy = x.dfdy().to_f32s();
    let dydy = y.dfdy().to_f32s();
    let dzdy = z.dfdy().to_f32s();
    let faces = face_lane.to_f32s();
    let (fx, fy) = (width as f32, height as f32);
    let mut lods = [0.0f32; 4];
    for l in 0..4 {
        let (rx, ry, rz) = (xs[l], ys[l], zs[l]);
        let face = faces[l] as usize;
        let (sc, tc, ma) = face_project(face, rx, ry, rz);
        let finite = ma != 0.0 && ma.is_finite() && sc.is_finite() && tc.is_finite();
        let rho_sq = if finite {
            let (dsc_x, dtc_x, dma_x) = face_project(face, dxdx[l], dydx[l], dzdx[l]);
            let (dsc_y, dtc_y, dma_y) = face_project(face, dxdy[l], dydy[l], dzdy[l]);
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
pub(super) fn remap_cube_tap(face: usize, x: i32, y: i32, size: i32) -> Option<(usize, i32, i32)> {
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
    let tface = face ^ 1;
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
    Some((tface ^ 1, s, t))
}

/// Reads one tap from a resolved cube level at GL-oriented `(x, y)`, clamping to the level
/// and applying its stored row orientation.
#[inline(always)]
fn read_face_level_texel(level: &MipLevel, x: i32, y: i32) -> [f32; 4] {
    let w = level.width as i32;
    let h = level.height as i32;
    if w <= 0 || h <= 0 {
        return [0.0; 4];
    }
    let x = x.clamp(0, w - 1) as usize;
    let y = y.clamp(0, h - 1);
    let sy = if level.y_flipped() { h - 1 - y } else { y } as usize;
    read_cube_level_texel(level, sy * w as usize + x)
}

/// Reads one texel from `face` at a GL-oriented texel coordinate, applying sRGB decoding and
/// the stored row orientation.
fn fetch_face_texel(tex: &Texture, level: usize, face: usize, x: i32, y: i32) -> [f32; 4] {
    let Some(level) = tex.faces.get(face).and_then(|faces| faces.get(level)) else {
        return [0.0, 0.0, 0.0, 1.0];
    };
    read_face_level_texel(level, x, y)
}

/// Expands one RGB565 word to a normalized `Lane4` RGBA vector (`a = 1.0`).
#[inline(always)]
fn unpack_rgb565_lane4(word: u16) -> Lane4 {
    Lane4::from_f32s(
        from_u8(expand565_r(word)),
        from_u8(expand565_g(word)),
        from_u8(expand565_b(word)),
        1.0,
    )
}

/// Reads one texel of a non-sRGB `U8`, `F32`, or `Rgb565` cube level directly, falling back to
/// `read_level_srgb_texel` for sRGB, integer and other compact formats.
#[inline(always)]
fn read_cube_level_texel(level: &MipLevel, index: usize) -> [f32; 4] {
    if !level.is_srgb() {
        match &level.data {
            TexelData::U8(bytes) if !level.format.is_u8_integer() => {
                let base = index * 4;
                return match bytes.get(base..base + 4) {
                    Some(&[r, g, b, a]) => [from_u8(r), from_u8(g), from_u8(b), from_u8(a)],
                    _ => [0.0; 4],
                };
            }
            TexelData::F32(data) => {
                let base = index * 4;
                return match data.get(base..base + 4) {
                    Some(&[r, g, b, a]) => [r, g, b, a],
                    _ => [0.0; 4],
                };
            }
            TexelData::Rgb565(words) => {
                return match words.get(index) {
                    Some(&w) => [
                        from_u8(expand565_r(w)),
                        from_u8(expand565_g(w)),
                        from_u8(expand565_b(w)),
                        1.0,
                    ],
                    None => [0.0; 4],
                };
            }
            _ => {}
        }
    }
    read_level_srgb_texel(level, index)
}

/// Reads four cube-level texels, dispatching the storage format once for the whole quad.
#[inline(always)]
fn read_cube_level_taps(level: &MipLevel, indices: [usize; 4]) -> [[f32; 4]; 4] {
    if !level.is_srgb() {
        let mut out = [[0.0f32; 4]; 4];
        match &level.data {
            TexelData::U8(bytes) if !level.format.is_u8_integer() => {
                for (slot, index) in out.iter_mut().zip(indices) {
                    let base = index * 4;
                    if let Some(&[r, g, b, a]) = bytes.get(base..base + 4) {
                        *slot = [from_u8(r), from_u8(g), from_u8(b), from_u8(a)];
                    }
                }
                return out;
            }
            TexelData::F32(data) => {
                for (slot, index) in out.iter_mut().zip(indices) {
                    let base = index * 4;
                    if let Some(&[r, g, b, a]) = data.get(base..base + 4) {
                        *slot = [r, g, b, a];
                    }
                }
                return out;
            }
            TexelData::Rgb565(words) => {
                for (slot, index) in out.iter_mut().zip(indices) {
                    if let Some(&w) = words.get(index) {
                        *slot = [
                            from_u8(expand565_r(w)),
                            from_u8(expand565_g(w)),
                            from_u8(expand565_b(w)),
                            1.0,
                        ];
                    }
                }
                return out;
            }
            _ => {}
        }
    }
    indices.map(|index| read_level_srgb_texel(level, index))
}

/// Blends the four interior taps of a non-sRGB cube level in one 4-channel SIMD pass;
/// `None` for sRGB, integer or compact storage and short buffers.
#[inline(always)]
fn blend_cube_interior(
    level: &MipLevel,
    row0: usize,
    row1: usize,
    x0u: usize,
    w: usize,
    a: f32,
    b: f32,
) -> Option<[f32; 4]> {
    if level.is_srgb() {
        return None;
    }
    let i00 = row0 * w + x0u;
    let i10 = i00 + 1;
    let i01 = row1 * w + x0u;
    let i11 = i01 + 1;
    let max_idx = i00.max(i10).max(i01).max(i11);
    let a4 = Lane4::splat_f32(a);
    let b4 = Lane4::splat_f32(b);
    let blend = |c00: Lane4, c10: Lane4, c01: Lane4, c11: Lane4| {
        let top = c00.add(c10.sub(c00).mul(a4));
        let bot = c01.add(c11.sub(c01).mul(a4));
        top.add(bot.sub(top).mul(b4))
    };
    match &level.data {
        TexelData::U8(bytes) if !level.format.is_u8_integer() => {
            let pixels = bytes.as_chunks::<4>().0;
            if max_idx >= pixels.len() {
                return None;
            }
            // `i00`/`i10` and `i01`/`i11` are adjacent pixels, so each pair is one 8-byte load.
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            let (c00, c10, c01, c11) = {
                let pair = |lo: usize| -> v128 {
                    let p = &bytes[lo * 4..lo * 4 + 8];
                    let w = u64::from_le_bytes([p[0], p[1], p[2], p[3], p[4], p[5], p[6], p[7]]);
                    u16x8_extend_low_u8x16(u64x2(w, 0))
                };
                let (top, bot) = (pair(i00), pair(i01));
                let to_f32 = |u32s: v128| Lane4(f32x4_convert_u32x4(u32s));
                (
                    to_f32(u32x4_extend_low_u16x8(top)),
                    to_f32(u32x4_extend_high_u16x8(top)),
                    to_f32(u32x4_extend_low_u16x8(bot)),
                    to_f32(u32x4_extend_high_u16x8(bot)),
                )
            };
            #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
            let (c00, c10, c01, c11) = (
                Lane4::from_u8x4(pixels[i00]),
                Lane4::from_u8x4(pixels[i10]),
                Lane4::from_u8x4(pixels[i01]),
                Lane4::from_u8x4(pixels[i11]),
            );
            let out = blend(c00, c10, c01, c11);
            Some(out.mul(Lane4::splat_f32(INV_255)).to_f32s())
        }
        TexelData::F32(data) => {
            let pixels = data.as_chunks::<4>().0;
            let slice = pixels.get(..=max_idx)?;
            let load = |index: usize| {
                let p = slice.get(index).copied().unwrap_or([0.0; 4]);
                Lane4::from_f32s(p[0], p[1], p[2], p[3])
            };
            Some(blend(load(i00), load(i10), load(i01), load(i11)).to_f32s())
        }
        TexelData::Rgb565(words) => {
            let slice = words.get(..=max_idx)?;
            let load = |index: usize| unpack_rgb565_lane4(slice.get(index).copied().unwrap_or(0));
            Some(blend(load(i00), load(i10), load(i01), load(i11)).to_f32s())
        }
        _ => None,
    }
}

/// Blends one seamless linear pixel from a cube level's padded `(size + 2)` border grid;
/// `None` when `(x0, y0)` falls outside the padded grid.
#[inline(always)]
pub(super) fn blend_cube_bordered(
    border: &CubeBorder,
    size: usize,
    x0: i32,
    y0: i32,
    a: f32,
    b: f32,
) -> Option<[f32; 4]> {
    let limit = size as i32;
    if !(-1..limit).contains(&x0) || !(-1..limit).contains(&y0) {
        return None;
    }
    let stride = size + 2;
    let i00 = (y0 + 1) as usize * stride + (x0 + 1) as usize;
    let i10 = i00 + 1;
    let i01 = i00 + stride;
    let i11 = i01 + 1;
    let a4 = Lane4::splat_f32(a);
    let b4 = Lane4::splat_f32(b);
    let blend = |c00: Lane4, c10: Lane4, c01: Lane4, c11: Lane4| {
        let top = c00.add(c10.sub(c00).mul(a4));
        let bot = c01.add(c11.sub(c01).mul(a4));
        top.add(bot.sub(top).mul(b4))
    };
    match border {
        CubeBorder::U8(texels) => {
            let slice = texels.get(..=i11)?;
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            let (c00, c10, c01, c11) = {
                let pair = |lo: usize| -> v128 {
                    let p0 = slice[lo];
                    let p1 = slice[lo + 1];
                    let w = u64::from(u32::from_le_bytes(p0))
                        | (u64::from(u32::from_le_bytes(p1)) << 32);
                    u16x8_extend_low_u8x16(u64x2(w, 0))
                };
                let (top, bot) = (pair(i00), pair(i01));
                let to_f32 = |u32s: v128| Lane4(f32x4_convert_u32x4(u32s));
                (
                    to_f32(u32x4_extend_low_u16x8(top)),
                    to_f32(u32x4_extend_high_u16x8(top)),
                    to_f32(u32x4_extend_low_u16x8(bot)),
                    to_f32(u32x4_extend_high_u16x8(bot)),
                )
            };
            #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
            let (c00, c10, c01, c11) = (
                Lane4::from_u8x4(slice[i00]),
                Lane4::from_u8x4(slice[i10]),
                Lane4::from_u8x4(slice[i01]),
                Lane4::from_u8x4(slice[i11]),
            );
            Some(
                blend(c00, c10, c01, c11)
                    .mul(Lane4::splat_f32(INV_255))
                    .to_f32s(),
            )
        }
        CubeBorder::Rgb565(words) => {
            let slice = words.get(..=i11)?;
            let load = |index: usize| unpack_rgb565_lane4(slice[index]);
            Some(blend(load(i00), load(i10), load(i01), load(i11)).to_f32s())
        }
    }
}

/// Seamless linear blend against a level's padded grid; `None` for y-flipped levels.
#[inline(always)]
fn blend_cube_bordered_level(
    border: Option<&CubeBorder>,
    y_flipped: bool,
    size: i32,
    x0: i32,
    y0: i32,
    a: f32,
    b: f32,
) -> Option<[f32; 4]> {
    if y_flipped {
        return None;
    }
    blend_cube_bordered(border?, size as usize, x0, y0, a, b)
}

/// Converts one RGBA tap into a 4-channel `Lane4` for blending.
#[inline(always)]
fn tap_lane4(c: [f32; 4]) -> Lane4 {
    Lane4::from_f32s(c[0], c[1], c[2], c[3])
}

/// Replaces the missing-corner tap with the average of the other three taps.
#[inline(always)]
fn average_cube_corner(colors: &mut [[f32; 4]; 4], missing: usize) {
    let mut sum = Lane4::zero();
    for (i, c) in colors.iter().enumerate() {
        if i == missing {
            continue;
        }
        sum = sum.add(tap_lane4(*c));
    }
    let avg = sum.div(Lane4::splat_f32(3.0)).to_f32s();
    if let Some(slot) = colors.get_mut(missing) {
        *slot = avg;
    }
}

/// Neighbour face along `(-1,0), (1,0), (0,-1), (0,1)` for each face of a 1x1 cube level.
const CUBE_1X1_NEIGHBOR: [[usize; 4]; 6] = [
    [4, 5, 2, 3],
    [5, 4, 2, 3],
    [1, 0, 5, 4],
    [1, 0, 4, 5],
    [1, 0, 2, 3],
    [0, 1, 2, 3],
];

/// Linear seam taps of a cube face: in-bounds taps read `base_level` directly, out-of-bounds
/// taps remap onto adjacent faces, and a missing corner averages its three neighbours.
#[cold]
#[inline(never)]
fn sample_cube_seam_taps(
    tex: &Texture,
    level: usize,
    face: usize,
    size: i32,
    x0: i32,
    y0: i32,
) -> [[f32; 4]; 4] {
    let base_level = tex.faces.get(face).and_then(|faces| faces.get(level));
    let mut colors = [[0.0f32; 4]; 4];
    let mut missing = None;
    for (i, slot) in colors.iter_mut().enumerate() {
        let x = x0 + (i & 1) as i32;
        let y = y0 + (i >> 1) as i32;
        if (0..size).contains(&x) && (0..size).contains(&y) {
            if let Some(level_ref) = base_level {
                *slot = read_face_level_texel(level_ref, x, y);
            } else {
                *slot = [0.0, 0.0, 0.0, 1.0];
            }
        } else if let Some((f, sx, sy)) = remap_cube_tap(face, x, y, size) {
            *slot = fetch_face_texel(tex, level, f, sx, sy);
        } else {
            missing = Some(i);
        }
    }
    if let Some(missing) = missing {
        average_cube_corner(&mut colors, missing);
    }
    colors
}

/// Linear taps of a 1x1 cube level: self and its two edge neighbours plus their average for
/// the out-of-bounds corner tap. `x0` and `y0` are `-1` or `0`.
#[cold]
#[inline(never)]
fn sample_cube_1x1_taps(
    tex: &Texture,
    level: usize,
    face: usize,
    x0: i32,
    y0: i32,
) -> [[f32; 4]; 4] {
    let nbr = CUBE_1X1_NEIGHBOR.get(face).copied().unwrap_or([face; 4]);
    let self_c = fetch_face_texel(tex, level, face, 0, 0);
    let h_face = if x0 < 0 { nbr[0] } else { nbr[1] };
    let v_face = if y0 < 0 { nbr[2] } else { nbr[3] };
    let h_c = fetch_face_texel(tex, level, h_face, 0, 0);
    let v_c = fetch_face_texel(tex, level, v_face, 0, 0);
    let mut out = [[0.0f32; 4]; 4];
    let mut missing = None;
    for (i, slot) in out.iter_mut().enumerate() {
        let x = x0 + (i & 1) as i32;
        let y = y0 + (i >> 1) as i32;
        match (x, y) {
            (0, 0) => *slot = self_c,
            (0, _) => *slot = v_c,
            (_, 0) => *slot = h_c,
            _ => missing = Some(i),
        }
    }
    if let Some(missing) = missing {
        average_cube_corner(&mut out, missing);
    }
    out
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
    let flipped = level_ref.y_flipped();
    match filter {
        FilterMode::Nearest => {
            // Cube NEAREST clamps to the selected face edge regardless of wrap state.
            let x = (su.floor() as i64).clamp(0, size as i64 - 1) as i32;
            let y = (tv.floor() as i64).clamp(0, height as i64 - 1) as i32;
            let sy = if flipped { height - 1 - y } else { y } as usize;
            read_cube_level_texel(level_ref, sy * size as usize + x as usize)
        }
        FilterMode::Linear => {
            let xf = su - 0.5;
            let yf = tv - 0.5;
            let (x0f, y0f) = (xf.floor(), yf.floor());
            let a = xf - x0f;
            let b = yf - y0f;
            let x0 = x0f as i32;
            let y0 = y0f as i32;
            if let Some(out) =
                blend_cube_bordered_level(tex.cube_border(face, level), flipped, size, x0, y0, a, b)
            {
                return out;
            }
            let colors = if x0 >= 0 && x0 < size - 1 && y0 >= 0 && y0 < height - 1 {
                let (x0u, x1u) = (x0 as usize, x0 as usize + 1);
                let (y0u, y1u) = (y0 as usize, y0 as usize + 1);
                let (row0, row1) = if flipped {
                    (height as usize - 1 - y0u, height as usize - 1 - y1u)
                } else {
                    (y0u, y1u)
                };
                let w = size as usize;
                if let Some(out) = blend_cube_interior(level_ref, row0, row1, x0u, w, a, b) {
                    return out;
                }
                let indices = [
                    row0 * w + x0u,
                    row0 * w + x1u,
                    row1 * w + x0u,
                    row1 * w + x1u,
                ];
                read_cube_level_taps(level_ref, indices)
            } else if size == 1 && height == 1 && matches!(x0, -1 | 0) && matches!(y0, -1 | 0) {
                sample_cube_1x1_taps(tex, level, face, x0, y0)
            } else {
                sample_cube_seam_taps(tex, level, face, size, x0, y0)
            };
            let a4 = Lane4::splat_f32(a);
            let b4 = Lane4::splat_f32(b);
            let c00 = tap_lane4(colors[0]);
            let c10 = tap_lane4(colors[1]);
            let c01 = tap_lane4(colors[2]);
            let c11 = tap_lane4(colors[3]);
            let top = c00.add(c10.sub(c00).mul(a4));
            let bot = c01.add(c11.sub(c01).mul(a4));
            top.add(bot.sub(top).mul(b4)).to_f32s()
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
            let frac = lod - (lo - base) as f32;
            if hi == lo || frac == 0.0 {
                return a;
            }
            let b = sample_cube_level_lod(tex, hi, face, s, t, state.min_filter);
            lerp4(a, b, frac)
        }
    }
}

/// Projects one quad's four directions to `(faces, s, t)` arrays.
pub(super) fn cube_face_lanes(x: Lane4, y: Lane4, z: Lane4) -> ([usize; 4], [f32; 4], [f32; 4]) {
    if let Some((face_lane, s, t)) = cube_project_uniform(x, y, z) {
        let face = cube_face_index(face_lane);
        return ([face; 4], s.to_f32s(), t.to_f32s());
    }
    // Mixed faces: branchless 4-lane projection, same bits as scalar `cube_face` (which
    // already selects face 0 at the face centre for zero, NaN and infinite major axes).
    let (face_lane, s, t) = cube_face_quad(x, y, z);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let faces = tap_array(crate::math::trunc_i32_bounded_v128(face_lane.0));
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    let faces = face_lane.to_f32s().map(|f| f as usize);
    (faces, s.to_f32s(), t.to_f32s())
}

/// Blends one interior linear lane directly from a resolved cube level; `None` for seam,
/// sRGB, compact or short buffers that need the general path.
#[inline(always)]
fn sample_cube_lane_interior(level_ref: &MipLevel, s: f32, t: f32) -> Option<[f32; 4]> {
    let size = level_ref.width as i32;
    let height = level_ref.height as i32;
    if size <= 1 || height <= 1 {
        return None;
    }
    let su = s * size as f32;
    let tv = t * height as f32;
    let xf = su - 0.5;
    let yf = tv - 0.5;
    let (x0f, y0f) = (xf.floor(), yf.floor());
    let x0 = x0f as i32;
    let y0 = y0f as i32;
    let interior = (0..size - 1).contains(&x0) && (0..height - 1).contains(&y0);
    if !interior {
        return None;
    }
    let (a, b) = (xf - x0f, yf - y0f);
    let (x0u, y0u) = (x0 as usize, y0 as usize);
    let y1u = y0u + 1;
    let (row0, row1) = if level_ref.y_flipped() {
        let h = height as usize;
        (h - 1 - y0u, h - 1 - y1u)
    } else {
        (y0u, y1u)
    };
    blend_cube_interior(level_ref, row0, row1, x0u, size as usize, a, b)
}

/// Samples one linear cube lane from the cached padded border grid when available.
#[inline(always)]
fn sample_cube_lane_bordered(
    tex: &Texture,
    lvl: usize,
    face: usize,
    level_ref: &MipLevel,
    s: f32,
    t: f32,
) -> Option<[f32; 4]> {
    let border = tex.cube_border(face, lvl)?;
    if level_ref.y_flipped() {
        return None;
    }
    let size = level_ref.width as i32;
    let height = level_ref.height as i32;
    if size <= 0 || height <= 0 {
        return None;
    }
    let xf = s * size as f32 - 0.5;
    let yf = t * height as f32 - 0.5;
    let (x0f, y0f) = (xf.floor(), yf.floor());
    blend_cube_bordered(
        border,
        size as usize,
        x0f as i32,
        y0f as i32,
        xf - x0f,
        yf - y0f,
    )
}

/// Samples one linear lane at `lvl`, taking the direct bordered blend when available.
#[inline(always)]
fn sample_cube_lane_linear(tex: &Texture, lvl: usize, face: usize, s: f32, t: f32) -> [f32; 4] {
    if let Some(level_ref) = tex.faces.get(face).and_then(|f| f.get(lvl)) {
        if let Some(c) = sample_cube_lane_bordered(tex, lvl, face, level_ref, s, t) {
            return c;
        }
        if let Some(c) = sample_cube_lane_interior(level_ref, s, t) {
            return c;
        }
    }
    sample_cube_level_lod(tex, lvl, face, s, t, FilterMode::Linear)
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
    let n_levels = tex.faces.first().map_or(0, |f| f.len());
    let linear = state.min_filter == FilterMode::Linear && state.mag_filter == FilterMode::Linear;
    let uniform = linear
        && matches!(
            state.mip_filter,
            MipFilterMode::None | MipFilterMode::Nearest
        )
        && n_levels > 0
        && (0..6).all(|f| tex.faces.get(f).is_some_and(|l| l.len() == n_levels));
    if uniform {
        let (base, max) = state.level_range(n_levels);
        let last = max - base;
        let mip_none = state.mip_filter == MipFilterMode::None;
        for lane in 0..4 {
            let face = faces[lane];
            let lod = if ls[lane].is_finite() {
                state.clamp_lod(ls[lane]).max(0.0)
            } else {
                0.0
            };
            let lvl = if lod <= 0.0 || mip_none {
                base
            } else {
                base + nearest_level(lod.min(last as f32), last)
            };
            let c = sample_cube_lane_linear(tex, lvl, face, ss[lane], ts[lane]);
            out[0][lane] = c[0];
            out[1][lane] = c[1];
            out[2][lane] = c[2];
            out[3][lane] = c[3];
        }
        return lanes_from(out);
    }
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

    fn face_lanes(face: usize, a: [f32; 4], b: [f32; 4]) -> (Lane4, Lane4, Lane4) {
        let mut xs = [0.0f32; 4];
        let mut ys = [0.0f32; 4];
        let mut zs = [0.0f32; 4];
        for lane in 0..4 {
            let (x, y, z) = match face {
                0 => (1.0, a[lane], b[lane]),
                1 => (-1.0, a[lane], b[lane]),
                2 => (a[lane], 1.0, b[lane]),
                3 => (a[lane], -1.0, b[lane]),
                4 => (a[lane], b[lane], 1.0),
                _ => (a[lane], b[lane], -1.0),
            };
            xs[lane] = x;
            ys[lane] = y;
            zs[lane] = z;
        }
        (
            Lane4::from_f32s(xs[0], xs[1], xs[2], xs[3]),
            Lane4::from_f32s(ys[0], ys[1], ys[2], ys[3]),
            Lane4::from_f32s(zs[0], zs[1], zs[2], zs[3]),
        )
    }

    #[test]
    fn analytic_face_lod_matches_quad_lod_across_faces_and_degenerate_inputs() {
        let states = [
            SamplerState::default(),
            SamplerState {
                min_lod: -5.0,
                max_lod: 5.0,
                lod_bias: -1.0,
                mip_filter: MipFilterMode::Linear,
                ..SamplerState::default()
            },
        ];
        let a = [-0.25, 0.125, 0.5, -0.5];
        let b = [-0.5, 0.25, -0.125, 0.375];
        for state in states {
            for face in 0..6 {
                let (x, y, z) = face_lanes(face, a, b);
                let got = cube_face_analytic_lod_quad(&state, face, 8, 4, x, y, z);
                let want = cube_implicit_lod_quad(&state, 8, 4, x, y, z);
                assert_eq!(got.to_bits(), want.to_bits(), "face {face} state {state:?}");
            }
            let zero = Lane4::zero();
            let zero_lod = cube_implicit_lod_quad(&state, 8, 8, zero, zero, zero);
            for face in 0..6 {
                let got = cube_face_analytic_lod_quad(&state, face, 8, 8, zero, zero, zero);
                assert_eq!(got.to_bits(), zero_lod.to_bits(), "zero face {face}");
            }
            // A face whose major axis is zero has ma == 0 and must collapse to the
            // same zero-rho LOD as the all-zero direction.
            for face in 0..6 {
                let mut dir = [0.5f32, 0.25, -0.75];
                dir[face / 2] = 0.0;
                let (x, y, z) = (
                    Lane4::splat_f32(dir[0]),
                    Lane4::splat_f32(dir[1]),
                    Lane4::splat_f32(dir[2]),
                );
                let got = cube_face_analytic_lod_quad(&state, face, 8, 8, x, y, z);
                assert_eq!(got.to_bits(), zero_lod.to_bits(), "ma==0 face {face}");
            }
            let nan = Lane4::splat_f32(f32::NAN);
            let nan_lod = cube_implicit_lod_quad(&state, 8, 8, nan, nan, nan);
            for face in 0..6 {
                let got = cube_face_analytic_lod_quad(&state, face, 8, 8, nan, nan, nan);
                assert_eq!(got.to_bits(), nan_lod.to_bits(), "NaN face {face}");
            }
            let (mut x, y, z) = face_lanes(0, a, b);
            let mut xs = x.to_f32s();
            xs[2] = f32::NAN;
            x = Lane4::from_f32s(xs[0], xs[1], xs[2], xs[3]);
            let got = cube_face_analytic_lod_quad(&state, 0, 8, 8, x, y, z).to_f32s();
            let want = cube_implicit_lod_quad(&state, 8, 8, x, y, z).to_f32s();
            for lane in 0..4 {
                let ok = (got[lane] - want[lane]).abs() <= 1e-4
                    || (got[lane].is_nan() && want[lane].is_nan());
                assert!(ok, "mixed NaN lane {lane}: {} vs {}", got[lane], want[lane]);
            }
        }
    }

    fn assert_cube_face_lanes_match_scalar(x: Lane4, y: Lane4, z: Lane4, ctx: &str) {
        let xs = x.to_f32s();
        let ys = y.to_f32s();
        let zs = z.to_f32s();
        let (faces, ss, ts) = cube_face_lanes(x, y, z);
        for lane in 0..4 {
            let (want_face, want_s, want_t) = cube_face(xs[lane], ys[lane], zs[lane]);
            assert_eq!(faces[lane], want_face, "{ctx} lane {lane} face");
            assert!(
                (ss[lane] - want_s).abs() <= 1e-5 || (ss[lane].is_nan() && want_s.is_nan()),
                "{ctx} lane {lane} s: {} vs {want_s}",
                ss[lane]
            );
            assert!(
                (ts[lane] - want_t).abs() <= 1e-5 || (ts[lane].is_nan() && want_t.is_nan()),
                "{ctx} lane {lane} t: {} vs {want_t}",
                ts[lane]
            );
        }
    }

    #[test]
    fn cube_face_lanes_uniform_fast_path_matches_scalar_and_falls_back() {
        let a = [-0.25, 0.125, 0.5, -0.5];
        let b = [-0.5, 0.25, -0.125, 0.375];
        for face in 0..6 {
            let (x, y, z) = face_lanes(face, a, b);
            assert!(cube_project_uniform(x, y, z).is_some(), "face {face}");
            assert_cube_face_lanes_match_scalar(x, y, z, &format!("face {face}"));
            let scale = Lane4::splat_f32(3.7);
            let (sx, sy, sz) = (x.mul(scale), y.mul(scale), z.mul(scale));
            assert!(cube_project_uniform(sx, sy, sz).is_some(), "scaled {face}");
            assert_cube_face_lanes_match_scalar(sx, sy, sz, &format!("scaled face {face}"));
        }
        let mixed = (
            Lane4::from_f32s(1.0, -1.0, 0.2, 0.2),
            Lane4::from_f32s(0.2, 0.2, 1.0, -1.0),
            Lane4::from_f32s(0.1, 0.1, 0.1, 0.1),
        );
        assert!(cube_project_uniform(mixed.0, mixed.1, mixed.2).is_none());
        assert_cube_face_lanes_match_scalar(mixed.0, mixed.1, mixed.2, "mixed faces");
        let zero = Lane4::zero();
        assert!(cube_project_uniform(zero, zero, zero).is_none());
        assert_cube_face_lanes_match_scalar(zero, zero, zero, "zero");
        let nan = Lane4::from_f32s(f32::NAN, 0.0, 1.0, -1.0);
        assert!(cube_project_uniform(nan, nan, nan).is_none());
        assert_cube_face_lanes_match_scalar(nan, nan, nan, "NaN");
        let ties = [
            [1.0f32, 1.0, 0.5],
            [1.0, 0.5, 1.0],
            [0.5, 1.0, 1.0],
            [1.0, 1.0, 1.0],
        ];
        let (tx, ty, tz) = (
            Lane4::from_f32s(ties[0][0], ties[1][0], ties[2][0], ties[3][0]),
            Lane4::from_f32s(ties[0][1], ties[1][1], ties[2][1], ties[3][1]),
            Lane4::from_f32s(ties[0][2], ties[1][2], ties[2][2], ties[3][2]),
        );
        assert_cube_face_lanes_match_scalar(tx, ty, tz, "ties");
    }

    #[test]
    fn cube_face_lanes_mixed_quad_matches_scalar_bits() {
        // Quads covering all six faces, axis ties, negative zero, zero and NaN.
        let quads: [[[f32; 4]; 3]; 4] = [
            [
                [1.0, -1.0, 0.2, 0.2],
                [0.2, 0.2, 1.0, -1.0],
                [0.1, 0.1, 0.1, 0.1],
            ],
            [
                [0.2, -0.2, 0.1, -0.1],
                [0.1, 0.1, 0.2, -0.2],
                [1.0, 1.0, -1.0, -1.0],
            ],
            [
                [1.0, 1.0, 0.5, -0.0],
                [1.0, 0.5, 1.0, -0.0],
                [0.5, 1.0, 1.0, -0.0],
            ],
            [
                [0.0, -0.0, f32::NAN, f32::INFINITY],
                [0.0, 0.0, 0.5, 0.0],
                [0.0, -0.0, 1.0, 0.0],
            ],
        ];
        for (q, [xs, ys, zs]) in quads.iter().enumerate() {
            let x = Lane4::from_f32s(xs[0], xs[1], xs[2], xs[3]);
            let y = Lane4::from_f32s(ys[0], ys[1], ys[2], ys[3]);
            let z = Lane4::from_f32s(zs[0], zs[1], zs[2], zs[3]);
            let (faces, ss, ts) = cube_face_lanes(x, y, z);
            for lane in 0..4 {
                let (wf, ws, wt) = cube_face(xs[lane], ys[lane], zs[lane]);
                assert_eq!(faces[lane], wf, "quad {q} lane {lane} face");
                let s_ok = ss[lane].to_bits() == ws.to_bits() || (ss[lane].is_nan() && ws.is_nan());
                let t_ok = ts[lane].to_bits() == wt.to_bits() || (ts[lane].is_nan() && wt.is_nan());
                assert!(s_ok, "quad {q} lane {lane} s: {} vs {ws}", ss[lane]);
                assert!(t_ok, "quad {q} lane {lane} t: {} vs {wt}", ts[lane]);
            }
        }
    }

    fn gradient_u8_face(size: u32) -> Vec<u8> {
        let mut bytes = Vec::with_capacity((size * size * 4) as usize);
        for y in 0..size {
            for x in 0..size {
                bytes.extend_from_slice(&[
                    (x * 29 + y * 7 + 11) as u8,
                    (x * 13 + y * 31 + 5) as u8,
                    (x * 17 + y * 23 + 3) as u8,
                    (200 + (x + y) % 41) as u8,
                ]);
            }
        }
        bytes
    }

    fn gradient_f32_face(size: u32) -> Vec<f32> {
        let mut vals = Vec::with_capacity((size * size * 4) as usize);
        for y in 0..size {
            for x in 0..size {
                vals.extend_from_slice(&[
                    (x as f32 * 0.03 + y as f32 * 0.011) - 0.2,
                    (x as f32 * 0.017 - y as f32 * 0.025) + 0.4,
                    ((x * y) as f32) * 0.001 - 0.5,
                    (x as f32 + y as f32) * 0.02 + 0.1,
                ]);
            }
        }
        vals
    }

    #[test]
    fn interior_linear_cube_level_blend_matches_bilinear_weights() {
        let size = 8u32;
        let (s, t) = (0.34375f32, 0.484375f32);
        let mut u8_tex = Texture::new(TextureTarget::CubeMap);
        u8_tex
            .upload_2d(
                0,
                0,
                size,
                size,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(&gradient_u8_face(size)),
                UnpackParams::default(),
            )
            .expect("u8 cube upload");
        let mut f32_tex = Texture::new(TextureTarget::CubeMap);
        f32_tex
            .upload_rgba32f(0, 0, size, size, &gradient_f32_face(size))
            .expect("f32 cube upload");
        let xf = s * size as f32 - 0.5;
        let yf = t * size as f32 - 0.5;
        let (x0f, y0f) = (xf.floor(), yf.floor());
        let (a, b) = (xf - x0f, yf - y0f);
        let (x0u, y0u) = (x0f as usize, y0f as usize);
        assert!(x0f >= 0.0 && x0f < (size - 1) as f32);
        assert!(y0f >= 0.0 && y0f < (size - 1) as f32);
        let w00 = (1.0 - a) * (1.0 - b);
        let w10 = a * (1.0 - b);
        let w01 = (1.0 - a) * b;
        let w11 = a * b;
        let row_index = |level: &MipLevel| {
            if level.y_flipped() {
                (size as usize - 1 - y0u, size as usize - 2 - y0u)
            } else {
                (y0u, y0u + 1)
            }
        };
        let col_index = |row: usize, col: usize| row * size as usize + col;
        let u8_level = &u8_tex.faces[0][0];
        let (row0, row1) = row_index(u8_level);
        assert!(blend_cube_interior(u8_level, row0, row1, x0u, size as usize, a, b).is_some());
        let got = sample_cube_level_lod(&u8_tex, 0, 0, s, t, FilterMode::Linear);
        let TexelData::U8(bytes) = &u8_level.data else {
            panic!("u8 storage");
        };
        let pixels = bytes.as_chunks::<4>().0;
        let corners = [
            pixels[col_index(row0, x0u)],
            pixels[col_index(row0, x0u + 1)],
            pixels[col_index(row1, x0u)],
            pixels[col_index(row1, x0u + 1)],
        ];
        for ch in 0..4 {
            let want = from_u8(corners[0][ch]) * w00
                + from_u8(corners[1][ch]) * w10
                + from_u8(corners[2][ch]) * w01
                + from_u8(corners[3][ch]) * w11;
            assert!(
                (got[ch] - want).abs() <= 1e-5,
                "u8 ch{ch}: {} vs {want}",
                got[ch]
            );
        }
        let f32_level = &f32_tex.faces[0][0];
        let (row0, row1) = row_index(f32_level);
        assert!(blend_cube_interior(f32_level, row0, row1, x0u, size as usize, a, b).is_some());
        let got = sample_cube_level_lod(&f32_tex, 0, 0, s, t, FilterMode::Linear);
        let TexelData::F32(data) = &f32_level.data else {
            panic!("f32 storage");
        };
        let pixels = data.as_chunks::<4>().0;
        let corners = [
            pixels[col_index(row0, x0u)],
            pixels[col_index(row0, x0u + 1)],
            pixels[col_index(row1, x0u)],
            pixels[col_index(row1, x0u + 1)],
        ];
        for ch in 0..4 {
            let want = corners[0][ch] * w00
                + corners[1][ch] * w10
                + corners[2][ch] * w01
                + corners[3][ch] * w11;
            assert!(
                (got[ch] - want).abs() <= 1e-5,
                "f32 ch{ch}: {} vs {want}",
                got[ch]
            );
        }
    }

    #[test]
    fn cube_1x1_neighbor_table_matches_remap_cube_tap() {
        let dirs = [(-1, 0), (1, 0), (0, -1), (0, 1)];
        for (face, row) in CUBE_1X1_NEIGHBOR.iter().enumerate() {
            for (&nbr, (dx, dy)) in row.iter().zip(dirs) {
                assert_eq!(
                    remap_cube_tap(face, dx, dy, 1),
                    Some((nbr, 0, 0)),
                    "face {face} direction ({dx}, {dy})"
                );
            }
        }
    }

    fn reference_cube_seam_taps(tex: &Texture, face: usize, x0: i32, y0: i32) -> [[f32; 4]; 4] {
        let mut colors = [[0.0f32; 4]; 4];
        let mut missing = None;
        for (i, color) in colors.iter_mut().enumerate() {
            let x = x0 + (i & 1) as i32;
            let y = y0 + (i >> 1) as i32;
            match remap_cube_tap(face, x, y, 1) {
                Some((f, sx, sy)) => *color = fetch_face_texel(tex, 0, f, sx, sy),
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
            if let Some(slot) = colors.get_mut(missing) {
                *slot = [sum[0] / 3.0, sum[1] / 3.0, sum[2] / 3.0, sum[3] / 3.0];
            }
        }
        colors
    }

    #[test]
    fn cube_1x1_taps_match_remapped_reference() {
        let tex = colored_cube(1);
        for face in 0..6usize {
            for &(x0, y0) in &[(-1, -1), (-1, 0), (0, -1), (0, 0)] {
                let got = sample_cube_1x1_taps(&tex, 0, face, x0, y0);
                let want = reference_cube_seam_taps(&tex, face, x0, y0);
                assert_eq!(got, want, "face {face} x0 {x0} y0 {y0}");
            }
        }
    }

    fn mixed_face_cube(rgb565: bool) -> Texture {
        let mut tex = Texture::new(TextureTarget::CubeMap);
        for face in 0..6usize {
            let mut size = 4u32;
            for level in 0..3usize {
                let mut bytes = Vec::with_capacity((size * size * 4) as usize);
                for y in 0..size {
                    for x in 0..size {
                        let r = (x * 31 + y * 17 + face as u32 * 43 + level as u32 * 19) as u8;
                        let g = (x * 11 + y * 29 + face as u32 * 7 + level as u32 * 13) as u8;
                        let b = (x * 23 + y * 5 + face as u32 * 37 + level as u32 * 11) as u8;
                        bytes.extend_from_slice(&[r, g, b, 255]);
                    }
                }
                tex.upload_2d(
                    face,
                    level,
                    size,
                    size,
                    TexFormat::Rgba8,
                    TexDataType::UnsignedByte,
                    Some(&bytes),
                    UnpackParams::default(),
                )
                .expect("mixed cube upload");
                if rgb565 {
                    let data = {
                        let TexelData::U8(u8s) = &tex.faces[face][level].data else {
                            panic!("mixed cube upload should be U8");
                        };
                        TexelData::Rgb565(
                            u8s.chunks_exact(4)
                                .map(|px| pack565(px[0], px[1], px[2]))
                                .collect(),
                        )
                    };
                    tex.faces[face][level].data = data;
                }
                size = (size / 2).max(1);
            }
        }
        tex.rebuild_cube_borders();
        tex
    }

    fn border_test_face(face: usize, size: u32) -> Vec<u8> {
        let mut bytes = Vec::with_capacity((size * size * 4) as usize);
        for y in 0..size {
            for x in 0..size {
                let r = (x * 23 + y * 11 + face as u32 * 41 + 7) as u8;
                let g = (x * 13 + y * 29 + face as u32 * 17 + 53) as u8;
                let b = (x * 31 + y * 19 + face as u32 * 37 + 101) as u8;
                let a = (128 + (x * 3 + y * 5 + face as u32 * 9) % 127) as u8;
                bytes.extend_from_slice(&[r, g, b, a]);
            }
        }
        bytes
    }

    fn border_test_cube(rgb565: bool) -> Texture {
        let size = 8u32;
        let mut tex = Texture::new(TextureTarget::CubeMap);
        for face in 0..6usize {
            let bytes = border_test_face(face, size);
            tex.upload_2d(
                face,
                0,
                size,
                size,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(&bytes),
                UnpackParams::default(),
            )
            .expect("border cube upload");
        }
        tex.generate_mipmaps();
        if rgb565 {
            for levels in &mut tex.faces {
                for level in levels {
                    let TexelData::U8(u8s) = &level.data else {
                        continue;
                    };
                    let words: Vec<u16> = u8s
                        .chunks_exact(4)
                        .map(|px| pack565(px[0], px[1], px[2]))
                        .collect();
                    level.data = TexelData::Rgb565(words);
                }
            }
            tex.rebuild_cube_borders();
        }
        tex
    }

    fn reference_cube_bilinear(
        tex: &Texture,
        level: usize,
        face: usize,
        s: f32,
        t: f32,
        size: i32,
    ) -> [f32; 4] {
        let xf = s * size as f32 - 0.5;
        let yf = t * size as f32 - 0.5;
        let (x0f, y0f) = (xf.floor(), yf.floor());
        let (a, b) = (xf - x0f, yf - y0f);
        let (x0, y0) = (x0f as i32, y0f as i32);
        let mut colors = [[0.0f32; 4]; 4];
        let mut missing = None;
        for (i, color) in colors.iter_mut().enumerate() {
            let x = x0 + (i & 1) as i32;
            let y = y0 + (i >> 1) as i32;
            match remap_cube_tap(face, x, y, size) {
                Some((f, sx, sy)) => *color = fetch_face_texel(tex, level, f, sx, sy),
                None => missing = Some(i),
            }
        }
        if let Some(missing) = missing {
            average_cube_corner(&mut colors, missing);
        }
        let c00 = tap_lane4(colors[0]);
        let c10 = tap_lane4(colors[1]);
        let c01 = tap_lane4(colors[2]);
        let c11 = tap_lane4(colors[3]);
        let a4 = Lane4::splat_f32(a);
        let b4 = Lane4::splat_f32(b);
        let top = c00.add(c10.sub(c00).mul(a4));
        let bot = c01.add(c11.sub(c01).mul(a4));
        top.add(bot.sub(top).mul(b4)).to_f32s()
    }

    #[test]
    fn bordered_cube_blend_matches_remap_reference_across_sizes_and_formats() {
        let coords = [
            (0.37f32, 0.61f32),
            (0.5, 0.5),
            (0.0, 0.4),
            (1.0, 0.6),
            (0.3, 0.0),
            (0.7, 1.0),
            (0.0, 0.0),
            (0.0, 1.0),
            (1.0, 0.0),
            (1.0, 1.0),
            (0.25 / 8.0, 0.25 / 8.0),
            (1.0 - 0.25 / 8.0, 1.0 - 0.25 / 8.0),
        ];
        for rgb565 in [false, true] {
            let tex = border_test_cube(rgb565);
            let base = tex.cube_border(0, 0).expect("level 0 border");
            assert!(blend_cube_bordered(base, 8, -2, 0, 0.5, 0.5).is_none());
            assert!(blend_cube_bordered(base, 8, 8, 0, 0.5, 0.5).is_none());
            assert!(blend_cube_bordered(base, 8, 0, 8, 0.5, 0.5).is_none());
            for level in 0..4usize {
                let size = 8u32 >> level;
                for face in 0..6usize {
                    let Some(border) = tex.cube_border(face, level) else {
                        panic!("missing border rgb565={rgb565} face={face} level={level}");
                    };
                    for &(s, t) in &coords {
                        let xf = s * size as f32 - 0.5;
                        let yf = t * size as f32 - 0.5;
                        let (x0f, y0f) = (xf.floor(), yf.floor());
                        let got = blend_cube_bordered(
                            border,
                            size as usize,
                            x0f as i32,
                            y0f as i32,
                            xf - x0f,
                            yf - y0f,
                        )
                        .expect("sample stays inside the padded grid");
                        let want = reference_cube_bilinear(&tex, level, face, s, t, size as i32);
                        let (x0, y0) = (x0f as i32, y0f as i32);
                        let last = size as i32 - 1;
                        let corner = (x0 == -1 || x0 == last) && (y0 == -1 || y0 == last);
                        let tol = match (rgb565, corner) {
                            (false, false) => 1e-5,
                            (false, true) => 1.0 / 255.0,
                            (true, false) => 1e-6,
                            (true, true) => 0.03,
                        };
                        for ch in 0..4 {
                            let ok = (got[ch] - want[ch]).abs() <= tol
                                || (got[ch].is_nan() && want[ch].is_nan());
                            assert!(
                                ok,
                                "rgb565={rgb565} size={size} face={face} s={s} t={t} ch{ch}: \
                                 {} vs {} (tol {tol})",
                                got[ch], want[ch]
                            );
                        }
                        let sampled =
                            sample_cube_level_lod(&tex, level, face, s, t, FilterMode::Linear);
                        for ch in 0..4 {
                            assert!(
                                (sampled[ch] - got[ch]).abs() <= 1e-6,
                                "sampler rgb565={rgb565} size={size} face={face} s={s} t={t} \
                                 ch{ch}: {} vs {}",
                                sampled[ch],
                                got[ch]
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn cube_lod_from_lanes_mixed_faces_fast_path_matches_scalar() {
        let faces = [0usize, 4, 2, 1];
        let ss = [0.5f32, 0.0, 0.6, 0.5];
        let ts = [0.5f32, 0.5, 0.6, 0.0];
        let lods = [0.0f32, 0.6, 4.0, 0.6];
        for rgb565 in [false, true] {
            let tex = mixed_face_cube(rgb565);
            for mip_filter in [MipFilterMode::None, MipFilterMode::Nearest] {
                let state = SamplerState {
                    min_filter: FilterMode::Linear,
                    mag_filter: FilterMode::Linear,
                    mip_filter,
                    ..SamplerState::default()
                };
                let got = sample_cube_lod_from_lanes(&tex, &state, faces, ss, ts, lods);
                for lane in 0..4 {
                    let want =
                        sample_cube_lod(&tex, &state, faces[lane], ss[lane], ts[lane], lods[lane]);
                    for (ch, channel) in got.iter().enumerate() {
                        let v = channel.to_f32s()[lane];
                        assert!(
                            (v - want[ch]).abs() <= 1e-5 || (v.is_nan() && want[ch].is_nan()),
                            "rgb565={rgb565} {mip_filter:?} lane {lane} ch {ch}: {v} vs {}",
                            want[ch]
                        );
                    }
                }
            }
        }
    }
}
