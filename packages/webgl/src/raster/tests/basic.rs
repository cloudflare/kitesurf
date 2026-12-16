// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

pub(super) const VS_BASIC: &str = r#"
precision highp float;
attribute vec2 a_pos;
void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

pub(super) const VS_VARY: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec4 a_color;
varying vec4 v_color;
void main() { v_color = a_color; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

pub(super) fn program(vs: &str, fs: &str) -> CompiledProgram {
    compile_and_link(vs, fs, GlApi::WebGl1, &[]).expect("program links")
}

/// `div_255` must equal the scalar `x as f32 / 255.0` on every byte value, which is what
/// keeps the SIMD alpha flush byte-identical to the scalar `blend_rgba` reference now that
/// it multiplies by a reciprocal instead of dividing.
#[test]
pub(super) fn div_255_matches_the_scalar_quotient_for_every_byte() {
    for b in 0..=255u8 {
        let x = Lane4::from_f32s(b as f32, b as f32, b as f32, b as f32);
        let want = b as f32 / 255.0;
        let got = div_255(x).to_f32s();
        assert_eq!(got, [want; 4], "byte {b}");
        assert_eq!(div_255_scalar(b as f32), want, "scalar byte {b}");
    }
}

/// Finite pack must match `pack_u8` on every lane of the `-1..=2` fast-blend range.
#[test]
pub(super) fn finite_pack_matches_pack_u8_on_bounded_values() {
    let values = [
        -1.0f32,
        -0.5,
        -0.0,
        0.0,
        1.0 / 255.0,
        0.5,
        0.75,
        1.0,
        1.5,
        2.0,
        0.1,
        0.9,
        0.333_333_34,
        1.999_999_9,
    ];
    for &v in &values {
        if v < 0.0 {
            continue;
        }
        let l = Lane4::splat_f32(v);
        let got = pack_rgba8_quad_finite(l, l, l, l);
        assert_eq!(got, [[pack_u8(v); 4]; 4], "v={v}");
    }
    let quads = [
        (0.0f32, 0.25, 0.5, 1.0),
        (1.0, 1.0, 1.0, 1.0),
        (1.5, 2.0, 0.5, 0.1),
    ];
    for (r, g, b, a) in quads {
        let scale = |v: f32| Lane4::from_f32s(v, v * 0.75, v * 0.5, v * 0.25);
        let (lr, lg, lb, la) = (scale(r), scale(g), scale(b), scale(a));
        let got = pack_rgba8_quad_finite(lr, lg, lb, la);
        let (rs, gs, bs, as_) = (lr.to_f32s(), lg.to_f32s(), lb.to_f32s(), la.to_f32s());
        for i in 0..4 {
            let want = [
                pack_u8(rs[i]),
                pack_u8(gs[i]),
                pack_u8(bs[i]),
                pack_u8(as_[i]),
            ];
            assert_eq!(got[i], want, "quad {:?} lane {i}", (r, g, b, a));
        }
    }
}

pub(super) fn fast_blend_kinds() -> [BlendFastKind; 18] {
    [
        BlendFastKind::SrcAlpha { alpha_one: false },
        BlendFastKind::SrcAlpha { alpha_one: true },
        BlendFastKind::SrcAlphaKeepAlpha,
        BlendFastKind::SrcAlphaAlphaReverse,
        BlendFastKind::Premult,
        BlendFastKind::OneOne,
        BlendFastKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::SrcAlpha,
        },
        BlendFastKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::One,
        },
        BlendFastKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::Keep,
        },
        BlendFastKind::Multiply,
        BlendFastKind::SubtractOneOne,
        BlendFastKind::ReverseSubtractOneOne,
        BlendFastKind::ConstantAlpha(0.55f32.to_bits()),
        BlendFastKind::SrcColorSubtractAlpha,
        BlendFastKind::ConstantColorReverseAlpha([0.3f32, 0.7, 0.5, 0.4].map(f32::to_bits)),
        BlendFastKind::Screen,
        BlendFastKind::Min,
        BlendFastKind::Max,
    ]
}

/// Cached fast blend must equal the float fallback for every kind and edge alpha.
#[test]
pub(super) fn cached_fast_blend_matches_float_reference_across_kinds_and_edge_alphas() {
    let alphas = [0.0f32, 0.5, 1.0, 1.0 / 255.0];
    let colors = [
        [0.8f32, 0.1, 0.2],
        [0.0, 1.0, 0.5],
        [1.0, 1.0, 1.0],
        [0.3, 0.6, 0.9],
    ];
    let dst_sets = [
        [
            [0u8, 0, 0, 0],
            [1, 2, 3, 4],
            [127, 128, 129, 130],
            [255, 254, 253, 252],
        ],
        [
            [13, 38, 64, 255],
            [143, 46, 41, 194],
            [84, 125, 46, 161],
            [80, 188, 141, 156],
        ],
    ];
    for kind in fast_blend_kinds() {
        for alpha in alphas {
            for [r, g, b] in colors {
                let scale = |v: f32| Lane4::from_f32s(v, v * 0.75, v * 0.5, v * 0.25);
                let (sr, sg, sb) = (scale(r), scale(g), scale(b));
                let sa = Lane4::from_f32s(alpha, alpha * 0.75, alpha * 0.5, alpha * 0.25);
                for dst in dst_sets {
                    let fast = blend_cached_fast_quad(kind, false, sr, sg, sb, sa, dst);
                    let reference = blend_cached_float_quad(kind, sr, sg, sb, sa, dst);
                    let Some(fast) = fast else {
                        assert_eq!(kind, BlendFastKind::SrcAlphaAlphaReverse);
                        continue;
                    };
                    assert_eq!(
                        fast,
                        reference,
                        "{kind:?} alpha={alpha} color={:?}",
                        (r, g, b)
                    );
                    for force in [false, true] {
                        let alpha_or = if force { 0xFF00_0000 } else { 0 };
                        for i in 0..4 {
                            let f = or_packed_px(fast[i], alpha_or);
                            let r = or_packed_px(reference[i], alpha_or);
                            assert_eq!(f, r);
                            if force {
                                assert_eq!(f[3], 255);
                            }
                        }
                    }
                }
            }
        }
    }
    let dst = dst_sets[0];
    let one = Lane4::splat_f32(0.5);
    let bad = Lane4::from_f32s(1.5, 0.2, 0.3, 0.5);
    assert!(blend_cached_fast_quad(
        BlendFastKind::SrcAlpha { alpha_one: false },
        false,
        bad,
        one,
        one,
        one,
        dst,
    )
    .is_none());
    let bad_alpha = Lane4::from_f32s(1.3, 0.5, 0.5, 0.5);
    assert!(blend_cached_fast_quad(
        BlendFastKind::SrcAlpha { alpha_one: false },
        false,
        one,
        one,
        one,
        bad_alpha,
        dst,
    )
    .is_none());
}

/// Fixed-point `u16x8` blending must stay within one LSB of the float formula across
/// the fixed-point families and representative source, alpha and destination bytes.
#[test]
pub(super) fn fixed_point_blend_stays_within_one_lsb_of_float_reference() {
    for x in 0..=65025u32 {
        let want = (f64::from(x) / 255.0).round() as u32;
        assert_eq!(fp_div255_scalar(x), want, "x={x}");
    }
    let kinds = [
        (
            BlendFixedKind::SrcAlpha { alpha_one: false },
            BlendFastKind::SrcAlpha { alpha_one: false },
        ),
        (
            BlendFixedKind::SrcAlpha { alpha_one: true },
            BlendFastKind::SrcAlpha { alpha_one: true },
        ),
        (BlendFixedKind::Premult, BlendFastKind::Premult),
        (
            BlendFixedKind::SrcAlphaOne {
                alpha: SrcAlphaOneAlpha::SrcAlpha,
            },
            BlendFastKind::SrcAlphaOne {
                alpha: SrcAlphaOneAlpha::SrcAlpha,
            },
        ),
        (
            BlendFixedKind::SrcAlphaOne {
                alpha: SrcAlphaOneAlpha::One,
            },
            BlendFastKind::SrcAlphaOne {
                alpha: SrcAlphaOneAlpha::One,
            },
        ),
        (
            BlendFixedKind::SrcAlphaOne {
                alpha: SrcAlphaOneAlpha::Keep,
            },
            BlendFastKind::SrcAlphaOne {
                alpha: SrcAlphaOneAlpha::Keep,
            },
        ),
    ];
    let alphas = [0.0f32, 0.5, 1.0, 1.0 / 255.0];
    let colors = [
        [0.8f32, 0.1, 0.2],
        [0.0, 1.0, 0.5],
        [1.0, 1.0, 1.0],
        [0.3, 0.6, 0.9],
    ];
    let dst_sets = [
        [
            [0u8, 0, 0, 0],
            [1, 2, 3, 4],
            [127, 128, 129, 130],
            [255, 254, 253, 252],
        ],
        [
            [13, 38, 64, 255],
            [143, 46, 41, 194],
            [84, 125, 46, 161],
            [80, 188, 141, 156],
        ],
    ];
    for (fixed_kind, fast_kind) in kinds {
        assert_eq!(blend_fixed_kind(fast_kind), Some(fixed_kind));
        for alpha in alphas {
            for [r, g, b] in colors {
                let scale = |v: f32| Lane4::from_f32s(v, v * 0.75, v * 0.5, v * 0.25);
                let (sr, sg, sb) = (scale(r), scale(g), scale(b));
                let sa = Lane4::from_f32s(alpha, alpha * 0.75, alpha * 0.5, alpha * 0.25);
                let rs = sr.to_f32s();
                let gs = sg.to_f32s();
                let bs = sb.to_f32s();
                let as_ = sa.to_f32s();
                for dst in dst_sets {
                    let reference = blend_cached_float_quad(fast_kind, sr, sg, sb, sa, dst);
                    for i in 0..4 {
                        let src = [
                            pack_u8(rs[i]),
                            pack_u8(gs[i]),
                            pack_u8(bs[i]),
                            pack_u8(as_[i]),
                        ];
                        let got = blend_fixed_pixel(fixed_kind, src, dst[i]);
                        for c in 0..4 {
                            let diff = got[c].abs_diff(reference[i][c]);
                            assert!(
                                    diff <= 1,
                                    "{fixed_kind:?} alpha={alpha} color={:?} dst={:?} lane {i} ch {c}: {got:?} vs {:?}",
                                    (r, g, b),
                                    dst[i],
                                    reference[i]
                                );
                        }
                    }
                }
            }
        }
    }
}

/// VRS partial masks must touch only their covered lanes and honor forced alpha.
#[test]
pub(super) fn vrs_fast_blend_respects_partial_masks_and_force_alpha() {
    let make_cache = || {
        let mut cache = TileCache::default();
        cache.color = core::array::from_fn(|i| {
            [
                (i as u8).wrapping_mul(7),
                (i as u8).wrapping_mul(13),
                (i as u8).wrapping_mul(29),
                (i as u8).wrapping_add(64),
            ]
        });
        cache
    };
    let alphas = [0.0f32, 0.5, 1.0, 1.0 / 255.0];
    let colors = [
        [0.8f32, 0.1, 0.2],
        [0.0, 1.0, 0.5],
        [1.0, 1.0, 1.0],
        [0.3, 0.6, 0.9],
    ];
    let at_sets = [[160usize, 161, 192, 193], [1023, 0, 31, 32]];
    let masks = [0xFu32, 0x5, 0xA, 0x1, 0x8, 0x3, 0xC];
    for kind in fast_blend_kinds() {
        for alpha in alphas {
            for [r, g, b] in colors {
                for at in at_sets {
                    for force in [false, true] {
                        let alpha_or = if force { 0xFF00_0000 } else { 0 };
                        let base = make_cache();
                        let mut full = make_cache();
                        blend_fast_vrs_quad(
                            &mut full, kind, at[0], at[1], at[2], at[3], alpha_or, r, g, b, alpha,
                            0xF,
                        );
                        for qm in masks {
                            let mut partial = make_cache();
                            blend_fast_vrs_quad(
                                &mut partial,
                                kind,
                                at[0],
                                at[1],
                                at[2],
                                at[3],
                                alpha_or,
                                r,
                                g,
                                b,
                                alpha,
                                qm,
                            );
                            for i in 0..4 {
                                let idx = at[i] & TILE_MASK;
                                let want = if qm & (1 << i) != 0 {
                                    full.color[idx]
                                } else {
                                    base.color[idx]
                                };
                                assert_eq!(
                                    partial.color[idx],
                                    want,
                                    "{kind:?} alpha={alpha} color={:?} at={at:?} \
                                         qm={qm:#x} force={force} lane {i}",
                                    (r, g, b)
                                );
                                if force && qm & (1 << i) != 0 {
                                    assert_eq!(partial.color[idx][3], 255);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// `pack_u8x4` must be `pack_u8` on every lane, including NaN and both infinities: the
/// NaN select is what keeps `trunc_i32_bounded_v128` inside its exact range, and this runs
/// on the host fallback and on `wasm32-wasip1` with and without `+relaxed-simd`.
#[test]
pub(super) fn pack_u8x4_maps_nan_and_infinities_like_pack_u8() {
    let cases = [
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        -1.0,
        0.0,
        0.5,
        1.0,
        2.0,
        1e30,
        -0.0,
        0.999_999_94,
    ];
    for c in cases {
        assert_eq!(pack_u8x4([c; 4]), [pack_u8(c); 4], "channel {c}");
    }
    assert_eq!(
        pack_u8x4([f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.5]),
        [0, 255, 0, 128]
    );
    // A quad of NaN keeps the saturating pack's zero bytes, and one of `+inf` its 255s.
    let nan = Lane4::splat_f32(f32::NAN);
    let inf = Lane4::splat_f32(f32::INFINITY);
    assert_eq!(pack_rgba8_quad(nan, nan, nan, nan), [[0; 4]; 4]);
    assert_eq!(pack_rgba8_quad(inf, inf, inf, inf), [[255; 4]; 4]);
    let mixed = Lane4::from_f32s(f32::NEG_INFINITY, 0.0, 1.0, 0.5);
    let want = Lane4::pack_rgba8_quad(mixed, mixed, mixed, mixed);
    assert_eq!(pack_rgba8_quad(mixed, mixed, mixed, mixed), want);
}

/// The untiled linear-RGBA8 quad blend must match the scalar `blend_linear_px`
/// reference bit for bit for every blend family, edge alpha, and forced alpha.
#[test]
pub(super) fn rgba8_target_quad_blend_matches_scalar_reference() {
    fn quad<const KIND: u8>(src: [[f32; 4]; 4], dst: [[u8; 4]; 4], force: bool) -> [[u8; 4]; 4] {
        let sr = Lane4::from_f32s(src[0][0], src[1][0], src[2][0], src[3][0]);
        let sg = Lane4::from_f32s(src[0][1], src[1][1], src[2][1], src[3][1]);
        let sb = Lane4::from_f32s(src[0][2], src[1][2], src[2][2], src[3][2]);
        let sa = Lane4::from_f32s(src[0][3], src[1][3], src[2][3], src[3][3]);
        let alpha_or = if force { 0xFF00_0000 } else { 0 };
        let words = [
            u32::from_le_bytes(dst[0]),
            u32::from_le_bytes(dst[1]),
            u32::from_le_bytes(dst[2]),
            u32::from_le_bytes(dst[3]),
        ];
        blend_target_quad_kind::<KIND>(sr, sg, sb, sa, words, alpha_or).map(|w| w.to_le_bytes())
    }
    let kinds = [
        (0u8, None),
        (1, Some(LinearBlendKind::SrcAlpha)),
        (2, Some(LinearBlendKind::AlphaOne)),
        (3, Some(LinearBlendKind::KeepAlpha)),
        (4, Some(LinearBlendKind::Premult)),
        (5, Some(LinearBlendKind::OneOne)),
        (6, Some(LinearBlendKind::SrcAlphaOne)),
    ];
    let dst_sets = [
        [
            [0, 0, 0, 0],
            [1, 2, 3, 4],
            [127, 128, 129, 130],
            [255, 254, 253, 252],
        ],
        [
            [13, 38, 64, 255],
            [143, 46, 41, 194],
            [84, 125, 46, 161],
            [80, 188, 141, 156],
        ],
    ];
    let color_sets = [
        [
            [0.0, 0.5, 1.0, 0.0],
            [0.8, 0.1, 0.2, 0.5],
            [1.0, 1.0, 1.0, 1.0],
            [0.3, 0.6, 0.9, 1.0 / 255.0],
        ],
        [
            [0.25, 0.75, 0.125, 0.5],
            [0.9, 0.2, 0.4, 0.25],
            [0.1, 0.9, 0.8, 0.75],
            [0.5, 0.5, 0.5, 0.0],
        ],
        [
            [1.5, -0.2, 0.25, 0.75],
            [f32::NAN, 0.5, 0.5, 0.5],
            [f32::INFINITY, 0.25, 0.5, 0.5],
            [-1.0, 2.0, 0.5, 1.5],
        ],
        [
            [0.2, 0.4, 0.6, 0.8],
            [0.8, 0.6, 0.4, 0.2],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0, 0.5],
        ],
    ];
    for (code, kind) in kinds {
        for force in [false, true] {
            for src in color_sets {
                for dst in dst_sets {
                    let got = match code {
                        0 => quad::<0>(src, dst, force),
                        1 => quad::<1>(src, dst, force),
                        2 => quad::<2>(src, dst, force),
                        3 => quad::<3>(src, dst, force),
                        4 => quad::<4>(src, dst, force),
                        5 => quad::<5>(src, dst, force),
                        _ => quad::<6>(src, dst, force),
                    };
                    for i in 0..4 {
                        let want = match kind {
                            Some(kind) => {
                                force_alpha_packed(blend_linear_px(dst[i], src[i], kind), force)
                            }
                            None => force_alpha_packed(pack_u8x4(src[i]), force),
                        };
                        assert_eq!(
                            got[i], want,
                            "code={code} force={force} lane {i} src={:?} dst={:?}",
                            src[i], dst[i]
                        );
                    }
                }
            }
        }
    }
    for b in 0..=255u8 {
        let dst = [
            [b, b.wrapping_mul(3), b.wrapping_mul(7), b],
            [255 - b, b.wrapping_mul(5), b.wrapping_mul(11), 255 - b],
            [b, 255 - b, b, 255 - b],
            [
                b.wrapping_mul(13),
                b.wrapping_mul(17),
                b.wrapping_mul(19),
                b,
            ],
        ];
        let src = [[0.8, 0.1, 0.2, 0.5]; 4];
        let got = quad::<1>(src, dst, false);
        for i in 0..4 {
            let want = blend_linear_px(dst[i], src[i], LinearBlendKind::SrcAlpha);
            assert_eq!(got[i], want, "byte {b} lane {i}");
        }
    }
}

/// Negative control for the sanitize the bounded trunc depends on: with `+relaxed-simd`
/// the lane must already be a finite `0..=1` value, because `relaxed_trunc` is
/// implementation-defined for NaN and out-of-range inputs.
#[cfg(all(target_arch = "wasm32", target_feature = "relaxed-simd"))]
#[test]
pub(super) fn relaxed_pack_sanitizes_nan_and_infinities_before_the_trunc() {
    let v = Lane4::from_f32s(f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.5);
    assert_eq!(clamp_u8_lanes(v).to_f32s(), [0.0, 1.0, 0.0, 0.5]);
    let nan = clamp_u8_lanes(Lane4::splat_f32(f32::NAN)).to_f32s();
    assert!(
        nan.iter().all(|x| *x == 0.0),
        "NaN must be 0 before the trunc: {nan:?}"
    );
}

pub(super) fn program2(vs: &str, fs: &str) -> CompiledProgram {
    compile_and_link(vs, fs, GlApi::WebGl2, &[]).expect("program links")
}

pub(super) fn fs_const(c: [f32; 4]) -> String {
    let rgba = format!("vec4({:?}, {:?}, {:?}, {:?})", c[0], c[1], c[2], c[3]);
    format!("precision highp float;\nvoid main() {{ gl_FragColor = {rgba}; }}")
}

pub(super) fn target(w: u32, h: u32) -> RenderTarget {
    RenderTarget::new(w, h, true, true).expect("render target")
}

pub(super) fn state(w: u32, h: u32) -> DrawState {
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

pub(super) fn vertex(x: f32, y: f32, z: f32, w: f32) -> ClipVertex {
    ClipVertex {
        clip: [x, y, z, w],
        point_size: 1.0,
        varyings: [0.0; MAX_VARYING_SLOTS],
    }
}

/// Packs fixed-size test vertices into the compact stride `program`'s varyings need.
pub(super) fn compact_verts(verts: &[ClipVertex], program: &CompiledProgram) -> (Vec<f32>, usize) {
    let slots = (program.total_varying_slots as usize).min(MAX_VARYING_SLOTS);
    let stride = CLIP_HEADER_FLOATS + slots;
    let mut flat = Vec::with_capacity(verts.len().saturating_mul(stride));
    for v in verts {
        flat.extend_from_slice(&v.clip);
        flat.push(v.point_size);
        flat.extend_from_slice(&v.varyings[..slots]);
    }
    (flat, stride)
}

pub(super) fn varying(x: f32, y: f32, z: f32, w: f32, slots: &[f32]) -> ClipVertex {
    let mut v = vertex(x, y, z, w);
    v.varyings[..slots.len()].copy_from_slice(slots);
    v
}

pub(super) fn draw(
    mode: PrimitiveMode,
    verts: &[ClipVertex],
    prog: &CompiledProgram,
    st: &DrawState,
    t: &mut RenderTarget,
) {
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    raster.draw_primitives(mode, verts, prog, &[], &NullSampler, st, t, &mut vm);
}

pub(super) fn pixel(t: &RenderTarget, x: usize, y: usize) -> [u8; 4] {
    let bytes = t.primary_rgba8().expect("rgba8 attachment");
    let base = (y * t.width as usize + x) * 4;
    [
        bytes[base],
        bytes[base + 1],
        bytes[base + 2],
        bytes[base + 3],
    ]
}

pub(super) fn red() -> CompiledProgram {
    program(VS_BASIC, &fs_const([1.0, 0.0, 0.0, 1.0]))
}

#[test]
pub(super) fn triangle_covers_expected_pixels_only() {
    let prog = red();
    let mut t = target(8, 8);
    let st = state(8, 8);
    let verts = [
        vertex(-1.0, -1.0, 0.0, 1.0),
        vertex(1.0, -1.0, 0.0, 1.0),
        vertex(1.0, 1.0, 0.0, 1.0),
    ];
    draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
    assert_eq!(pixel(&t, 6, 6), [255, 0, 0, 255]);
    assert_eq!(pixel(&t, 7, 7), [255, 0, 0, 255]);
    assert_eq!(pixel(&t, 1, 1), [0, 0, 0, 0]);
    assert_eq!(pixel(&t, 0, 0), [0, 0, 0, 0]);
}

#[test]
pub(super) fn shared_diagonal_blends_exactly_once() {
    let prog = program(VS_BASIC, &fs_const([1.0, 0.0, 0.0, 0.5]));
    let mut t = target(8, 8);
    let mut st = state(8, 8);
    st.blend = BlendState {
        enabled: true,
        src_rgb: BlendFactor::SrcAlpha,
        dst_rgb: BlendFactor::OneMinusSrcAlpha,
        src_alpha: BlendFactor::One,
        dst_alpha: BlendFactor::OneMinusSrcAlpha,
        ..BlendState::default()
    };
    let verts = [
        vertex(-1.0, 1.0, 0.0, 1.0),
        vertex(1.0, 1.0, 0.0, 1.0),
        vertex(1.0, -1.0, 0.0, 1.0),
        vertex(-1.0, 1.0, 0.0, 1.0),
        vertex(1.0, -1.0, 0.0, 1.0),
        vertex(-1.0, -1.0, 0.0, 1.0),
    ];
    draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
    for y in 0..8usize {
        for x in 0..8usize {
            assert_eq!(pixel(&t, x, y), [128, 0, 0, 128], "pixel ({x}, {y})");
        }
    }
}

#[test]
pub(super) fn near_plane_clip_one_and_two_vertices() {
    let prog = red();
    let mut t = target(16, 16);
    t.clear_color([0.0, 0.0, 1.0, 1.0], [true; 4], None);
    let st = state(16, 16);
    let one = [
        vertex(-1.0, -1.0, 0.0, 1.0),
        vertex(1.0, -1.0, 0.0, 1.0),
        vertex(0.0, 1.0, -2.0, 1.0),
    ];
    draw(PrimitiveMode::Triangles, &one, &prog, &st, &mut t);
    assert_eq!(pixel(&t, 8, 12), [255, 0, 0, 255]);
    assert_eq!(pixel(&t, 8, 4), [0, 0, 255, 255]);
    assert_eq!(pixel(&t, 1, 9), [0, 0, 255, 255]);
    assert_clean(&t, [255, 0, 0, 255], [0, 0, 255, 255]);

    let mut t = target(16, 16);
    t.clear_color([0.0, 0.0, 1.0, 1.0], [true; 4], None);
    let two = [
        vertex(-1.0, -1.0, 0.0, 1.0),
        vertex(1.0, -1.0, -2.0, 1.0),
        vertex(1.0, 1.0, -2.0, 1.0),
    ];
    draw(PrimitiveMode::Triangles, &two, &prog, &st, &mut t);
    assert_eq!(pixel(&t, 6, 14), [255, 0, 0, 255]);
    assert_eq!(pixel(&t, 2, 9), [0, 0, 255, 255]);
    assert_eq!(pixel(&t, 8, 4), [0, 0, 255, 255]);
    assert_clean(&t, [255, 0, 0, 255], [0, 0, 255, 255]);
}

/// Three.js `Sky` writes `gl_Position.z = gl_Position.w` on a box around the camera, so
/// each side face is clipped at `w = 0`. A clipped vertex that rounded down to
/// `w <= MIN_CLIP_W` dropped the whole `-X` face and left a black band on the left edge.
#[test]
pub(super) fn sky_box_clipped_at_the_eye_plane_covers_every_pixel() {
    let prog = red();
    let mut t = target(64, 8);
    t.clear_color([0.0, 0.0, 1.0, 1.0], [true; 4], None);
    let st = state(64, 8);
    let h = 5000.0f32;
    // A 64x8 viewport sees 60 degrees across and 24 down: past the cube's 45 degree
    // corner, so the -X and +X faces each own a side band instead of a sliver.
    let (kx, ky) = (0.577f32, 4.62f32);
    let corner = |x: f32, y: f32, z: f32| vertex(kx * x, ky * y, -z, -z);
    let ring = [(-1.0f32, -1.0f32), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)];
    let mut verts = Vec::new();
    for axis in 0..3 {
        for sign in [-1.0f32, 1.0] {
            let mut quad = [vertex(0.0, 0.0, 0.0, 1.0); 4];
            for (slot, (u, v)) in quad.iter_mut().zip(ring) {
                let mut p = [0.0f32; 3];
                p[axis] = sign * h;
                p[(axis + 1) % 3] = u * h;
                p[(axis + 2) % 3] = v * h;
                *slot = corner(p[0], p[1], p[2]);
            }
            verts.extend_from_slice(&quad);
            verts.push(quad[0]);
            verts.push(quad[2]);
        }
    }
    draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
    // The camera sits inside a closed box, so every pixel, the x = 0 edge included, is red.
    for y in 0..8usize {
        for x in 0..64usize {
            assert_eq!(pixel(&t, x, y), [255, 0, 0, 255], "pixel ({x}, {y})");
        }
    }
}

/// Every pixel must be exactly one of the two expected colors (no NaN or inversion).
pub(super) fn assert_clean(t: &RenderTarget, drawn: [u8; 4], background: [u8; 4]) {
    for y in 0..t.height as usize {
        for x in 0..t.width as usize {
            let p = pixel(t, x, y);
            assert!(p == drawn || p == background, "pixel ({x}, {y}) = {p:?}");
        }
    }
}

#[test]
pub(super) fn backface_culling_follows_front_face() {
    let prog = red();
    let ccw = [
        vertex(0.0, 0.5, 0.0, 1.0),
        vertex(-0.5, -0.5, 0.0, 1.0),
        vertex(0.5, -0.5, 0.0, 1.0),
    ];
    let cw = [
        vertex(0.5, -0.5, 0.0, 1.0),
        vertex(-0.5, -0.5, 0.0, 1.0),
        vertex(0.0, 0.5, 0.0, 1.0),
    ];

    let mut st = state(8, 8);
    st.cull_mode = CullMode::Back;
    st.front_face = FrontFace::Ccw;
    let mut t = target(8, 8);
    draw(PrimitiveMode::Triangles, &cw, &prog, &st, &mut t);
    assert_eq!(pixel(&t, 4, 4), [0, 0, 0, 0]);
    draw(PrimitiveMode::Triangles, &ccw, &prog, &st, &mut t);
    assert_eq!(pixel(&t, 4, 4), [255, 0, 0, 255]);

    st.front_face = FrontFace::Cw;
    let mut t = target(8, 8);
    draw(PrimitiveMode::Triangles, &ccw, &prog, &st, &mut t);
    assert_eq!(pixel(&t, 4, 4), [0, 0, 0, 0]);
    draw(PrimitiveMode::Triangles, &cw, &prog, &st, &mut t);
    assert_eq!(pixel(&t, 4, 4), [255, 0, 0, 255]);
}

pub(super) fn depth_state() -> DepthState {
    DepthState {
        test_enabled: true,
        write_mask: true,
        func: CompareFunc::Less,
        ..DepthState::default()
    }
}

pub(super) fn left_half_quad() -> [ClipVertex; 6] {
    [
        vertex(-1.0, 1.0, 0.0, 1.0),
        vertex(0.0, 1.0, 0.0, 1.0),
        vertex(0.0, -1.0, 0.0, 1.0),
        vertex(-1.0, 1.0, 0.0, 1.0),
        vertex(0.0, -1.0, 0.0, 1.0),
        vertex(-1.0, -1.0, 0.0, 1.0),
    ]
}

pub(super) fn fullscreen(z: f32) -> [ClipVertex; 3] {
    [
        vertex(-1.0, -1.0, z, 1.0),
        vertex(3.0, -1.0, z, 1.0),
        vertex(-1.0, 3.0, z, 1.0),
    ]
}

#[test]
pub(super) fn depth_test_keeps_the_nearer_fragment() {
    let near = program(VS_BASIC, &fs_const([1.0, 0.0, 0.0, 1.0]));
    let far = program(VS_BASIC, &fs_const([0.0, 1.0, 0.0, 1.0]));
    let mut st = state(8, 8);
    st.depth = depth_state();

    let mut near_verts = left_half_quad();
    for v in &mut near_verts {
        v.clip[2] = -0.5;
    }
    let far_verts = fullscreen(0.0);

    let mut t = target(8, 8);
    draw(PrimitiveMode::Triangles, &near_verts, &near, &st, &mut t);
    draw(PrimitiveMode::Triangles, &far_verts, &far, &st, &mut t);
    assert_eq!(pixel(&t, 1, 4), [255, 0, 0, 255]);
    assert_eq!(pixel(&t, 6, 4), [0, 255, 0, 255]);

    let mut t = target(8, 8);
    draw(PrimitiveMode::Triangles, &far_verts, &far, &st, &mut t);
    draw(PrimitiveMode::Triangles, &near_verts, &near, &st, &mut t);
    assert_eq!(pixel(&t, 1, 4), [255, 0, 0, 255]);
    assert_eq!(pixel(&t, 6, 4), [0, 255, 0, 255]);
    let depth = t.depth.as_ref().expect("depth buffer");
    assert!((depth[4 * 8 + 1] - 0.25).abs() < 1e-6);
    assert!((depth[4 * 8 + 6] - 0.5).abs() < 1e-6);
}

/// WebGL 1 fragment shader writing `gl_FragDepthEXT` to a constant.
pub(super) fn fs_frag_depth(depth: f32, color: [f32; 4]) -> String {
    let rgba = format!(
        "vec4({:?}, {:?}, {:?}, {:?})",
        color[0], color[1], color[2], color[3]
    );
    format!(
        "#extension GL_EXT_frag_depth : enable\nprecision highp float;\n\
             void main() {{ gl_FragDepthEXT = {depth:?}; gl_FragColor = {rgba}; }}"
    )
}

#[test]
pub(super) fn frag_depth_overrides_the_interpolated_z() {
    let near = program(VS_BASIC, &fs_const([1.0, 0.0, 0.0, 1.0]));
    let mut st = state(8, 8);
    st.depth = depth_state();
    // Clip z 0.0 is window depth 0.5; clip z 0.6 is 0.8.
    let mut t = target(8, 8);
    draw(
        PrimitiveMode::Triangles,
        &fullscreen(0.0),
        &near,
        &st,
        &mut t,
    );
    assert_eq!(pixel(&t, 4, 4), [255, 0, 0, 255]);
    assert!((t.depth.as_ref().unwrap()[4 * 8 + 4] - 0.5).abs() < 1e-6);

    // The far triangle interpolates to 0.8 but writes 0.2, so it wins the LESS test.
    let writing = program(VS_BASIC, &fs_frag_depth(0.2, [0.0, 1.0, 0.0, 1.0]));
    assert!(writing.fs.reflection.writes_frag_depth);
    draw(
        PrimitiveMode::Triangles,
        &fullscreen(0.6),
        &writing,
        &st,
        &mut t,
    );
    assert_eq!(pixel(&t, 4, 4), [0, 255, 0, 255]);
    let depth = t.depth.as_ref().expect("depth buffer");
    assert!(
        (depth[4 * 8 + 4] - 0.2).abs() < 1e-6,
        "wrote {}",
        depth[4 * 8 + 4]
    );
    assert!(
        (depth[4 * 8 + 1] - 0.2).abs() < 1e-6,
        "wrote {}",
        depth[4 * 8 + 1]
    );
}

#[test]
pub(super) fn frag_depth_failing_less_keeps_color_and_depth() {
    let near = program(VS_BASIC, &fs_const([1.0, 0.0, 0.0, 1.0]));
    let mut st = state(8, 8);
    st.depth = depth_state();
    let mut t = target(8, 8);
    draw(
        PrimitiveMode::Triangles,
        &fullscreen(0.0),
        &near,
        &st,
        &mut t,
    );
    // Negative control: 0.9 is behind the stored 0.5, so nothing may change.
    let losing = program(VS_BASIC, &fs_frag_depth(0.9, [0.0, 1.0, 0.0, 1.0]));
    draw(
        PrimitiveMode::Triangles,
        &fullscreen(0.6),
        &losing,
        &st,
        &mut t,
    );
    assert_eq!(pixel(&t, 4, 4), [255, 0, 0, 255]);
    let depth = t.depth.as_ref().expect("depth buffer");
    assert!(
        (depth[4 * 8 + 4] - 0.5).abs() < 1e-6,
        "wrote {}",
        depth[4 * 8 + 4]
    );
}

#[test]
pub(super) fn frag_depth_clamps_out_of_range_values() {
    let mut st = state(8, 8);
    st.depth = depth_state();
    // A written depth above 1.0 clamps to 1.0 and loses to the cleared buffer.
    let high = program(VS_BASIC, &fs_frag_depth(4.0, [0.0, 1.0, 0.0, 1.0]));
    let mut t = target(8, 8);
    draw(
        PrimitiveMode::Triangles,
        &fullscreen(0.0),
        &high,
        &st,
        &mut t,
    );
    assert_eq!(pixel(&t, 4, 4), [0, 0, 0, 0]);
    assert_eq!(t.depth.as_ref().unwrap()[4 * 8 + 4], 1.0);
    // A negative depth clamps to 0.0 and writes.
    let low = program(VS_BASIC, &fs_frag_depth(-2.0, [0.0, 1.0, 0.0, 1.0]));
    draw(
        PrimitiveMode::Triangles,
        &fullscreen(0.0),
        &low,
        &st,
        &mut t,
    );
    assert_eq!(pixel(&t, 4, 4), [0, 255, 0, 255]);
    assert_eq!(t.depth.as_ref().unwrap()[4 * 8 + 4], 0.0);
}
