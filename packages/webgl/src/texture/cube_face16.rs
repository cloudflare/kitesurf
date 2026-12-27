// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! 16-lane cube-map batches: sample every active quad with the per-quad scalar cube helper.

use super::*;

/// Implicit-LOD cube batch; every active quad goes through the per-quad scalar helper.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn cube_face16_implicit(
    tex: &Texture,
    state: &SamplerState,
    x: &Lane16,
    y: &Lane16,
    z: &Lane16,
    _lod: Option<&Lane16>,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    for q in 0..4 {
        if qm & (1 << q) != 0 {
            tex.sample_cube_quad_into(state, x.0[q], y.0[q], z.0[q], out, q);
        }
    }
    true
}

/// Explicit-LOD cube batch; every active quad goes through the per-quad scalar helper.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn cube_face16_lod(
    tex: &Texture,
    state: &SamplerState,
    x: &Lane16,
    y: &Lane16,
    z: &Lane16,
    lod: Option<&Lane16>,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let Some(lod) = lod else {
        return false;
    };
    if qm == 0 {
        return true;
    }
    if state.min_filter != state.mag_filter {
        let zero = Lane4::zero();
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            let l = lod.0[q];
            let finite = l.sub(l).eq(zero);
            let clamped = l
                .max(Lane4::splat_f32(state.min_lod))
                .min(Lane4::splat_f32(state.max_lod))
                .max(zero);
            let mag = Lane4::select(finite, clamped, zero).le(zero);
            if mag.mask_any() && !mag.mask_all() {
                return false;
            }
        }
    }
    for q in 0..4 {
        if qm & (1 << q) != 0 {
            tex.sample_cube_lod_quad_into(state, x, y, z, lod, out, q);
        }
    }
    true
}

/// One entry point for the implicit and explicit cube batches. Two entries per mode let a
/// runtime `qm` bit index the table so `wasm-opt -O3` cannot directize and inline the
/// batch bodies into `bound.rs`.
pub(super) type CubeFaceBatchFn = fn(
    &Texture,
    &SamplerState,
    &Lane16,
    &Lane16,
    &Lane16,
    Option<&Lane16>,
    u8,
    &mut [Lane16; 4],
) -> bool;

pub(super) static CUBE_FACE16_BATCH: [CubeFaceBatchFn; 4] = [
    cube_face16_implicit,
    cube_face16_implicit,
    cube_face16_lod,
    cube_face16_lod,
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Packed `Rgb8` (`kind == 0`) or `Rgb565` cube, one distinct color pattern per face.
    fn packed_cube(kind: u8, size: u32, levels: usize) -> Texture {
        let mut tex = Texture::new(TextureTarget::CubeMap);
        for face in 0..6usize {
            let (mut w, mut h) = (size, size);
            for level in 0..levels {
                let mut bytes = Vec::with_capacity((w * h * 4) as usize);
                for y in 0..h {
                    for x in 0..w {
                        let base = (x * 37 + y * 53 + face as u32 * 29 + level as u32 * 17) as u8;
                        bytes.extend_from_slice(&[
                            base,
                            base.wrapping_mul(3),
                            base.wrapping_add(91),
                            255,
                        ]);
                    }
                }
                tex.upload_2d(
                    face,
                    level,
                    w,
                    h,
                    TexFormat::Rgba8,
                    TexDataType::UnsignedByte,
                    Some(&bytes),
                    UnpackParams::default(),
                )
                .expect("packed cube upload");
                let lvl = &mut tex.faces[face][level];
                let TexelData::U8(u8s) = &lvl.data else {
                    panic!("packed cube upload should start as U8");
                };
                lvl.data = if kind == 0 {
                    let mut rgb = Vec::with_capacity(u8s.len() / 4 * 3 + 1);
                    for px in u8s.chunks_exact(4) {
                        rgb.extend_from_slice(&px[..3]);
                    }
                    rgb.push(0);
                    TexelData::Rgb8(rgb)
                } else {
                    TexelData::Rgb565(
                        u8s.chunks_exact(4)
                            .map(|px| pack565(px[0], px[1], px[2]))
                            .collect(),
                    )
                };
                w = (w / 2).max(1);
                h = (h / 2).max(1);
            }
        }
        tex
    }

    fn face_quad_dirs(face: usize, a: [f32; 4], b: [f32; 4]) -> ([f32; 4], [f32; 4], [f32; 4]) {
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
        (xs, ys, zs)
    }

    fn batch_lanes(quads: &[([f32; 4], [f32; 4], [f32; 4]); 4]) -> (Lane16, Lane16, Lane16) {
        let pick = |f: fn(&([f32; 4], [f32; 4], [f32; 4])) -> [f32; 4]| {
            Lane16(core::array::from_fn(|q| {
                let a = f(&quads[q]);
                Lane4::from_f32s(a[0], a[1], a[2], a[3])
            }))
        };
        (pick(|q| q.0), pick(|q| q.1), pick(|q| q.2))
    }

    fn bits(out: &[Lane16; 4]) -> [[[u32; 4]; 4]; 4] {
        core::array::from_fn(|c| core::array::from_fn(|q| out[c].0[q].to_bits()))
    }

    #[test]
    fn packed_cube_batches_match_per_quad() {
        for kind in [0u8, 1] {
            let tex = packed_cube(kind, 8, 2);
            for filter in [FilterMode::Linear, FilterMode::Nearest] {
                for mip in [MipFilterMode::None, MipFilterMode::Linear] {
                    let state = SamplerState {
                        min_filter: filter,
                        mag_filter: filter,
                        mip_filter: mip,
                        wrap_s: WrapMode::Repeat,
                        wrap_t: WrapMode::MirroredRepeat,
                        ..SamplerState::default()
                    };
                    let mut bound = BoundSamplers::new();
                    assert!(bound.bind(0, &tex, state));
                    let active = Lane16::all_ones();
                    for face in 0..6usize {
                        let quad = face_quad_dirs(
                            face,
                            [-0.25, 0.25, -0.25, 0.25],
                            [-0.25, -0.25, 0.25, 0.25],
                        );
                        let (x, y, z) = batch_lanes(&[quad; 4]);
                        let mut got = [Lane16::zero(); 4];
                        bound.sample_cube_16(0, &x, &y, &z, &active, &mut got);
                        let mut want = [Lane16::zero(); 4];
                        for q in 0..4 {
                            tex.sample_cube_quad_into(&state, x.0[q], y.0[q], z.0[q], &mut want, q);
                        }
                        assert_eq!(
                            bits(&got),
                            bits(&want),
                            "implicit kind {kind} {filter:?} {mip:?} face {face}"
                        );
                    }
                }
            }
        }
    }
}
