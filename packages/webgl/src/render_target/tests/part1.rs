// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

#[test]
fn blit_1to1_row_copy_matches_per_pixel_reference() {
    let cases = [
        (4, 3, [0, 0, 4, 3], [0, 0, 4, 3], None),
        (4, 3, [1, 1, 2, 2], [2, 0, 2, 2], None),
        (
            4,
            3,
            [0, 0, 3, 2],
            [1, 1, 3, 2],
            Some(Rect {
                x: 2,
                y: 1,
                w: 2,
                h: 2,
            }),
        ),
        (6, 5, [0, 0, 4, 3], [1, 1, 4, 3], None),
        // A rect that leaves the target keeps the clipped per-pixel path.
        (4, 3, [0, 0, 4, 3], [2, 0, 4, 3], None),
    ];
    for (dw, dh, src_rect, dst_rect, scissor) in cases {
        let (actual, expected) = blit_pair(dw, dh, src_rect, dst_rect, false, scissor);
        assert_eq!(
            actual.primary_rgba8().unwrap(),
            expected.primary_rgba8().unwrap(),
            "case {src_rect:?} -> {dst_rect:?} scissor {scissor:?}"
        );
    }
}

#[test]
fn blit_flip_and_linear_keep_per_pixel_reference() {
    let cases = [
        ([0, 3, 4, -3], [0, 0, 4, 3], false),
        ([0, 0, 4, 3], [0, 0, 4, 3], true),
    ];
    for (src_rect, dst_rect, linear) in cases {
        let (actual, expected) = blit_pair(4, 3, src_rect, dst_rect, linear, None);
        assert_eq!(
            actual.primary_rgba8().unwrap(),
            expected.primary_rgba8().unwrap(),
            "case {src_rect:?} -> {dst_rect:?} linear {linear}"
        );
    }
}

#[test]
fn blit_scaled_rgba8_fast_paths_match_reference() {
    let cases = [
        (4, 3, 8, 6, [0, 0, 4, 3], [0, 0, 8, 6], false, None),
        (4, 3, 8, 6, [0, 0, 4, 3], [0, 0, 8, 6], true, None),
        (5, 4, 9, 7, [0, 0, 5, 4], [0, 0, 9, 7], false, None),
        (5, 4, 9, 7, [0, 0, 5, 4], [0, 0, 9, 7], true, None),
        (4, 3, 8, 6, [0, 3, 4, -3], [0, 0, 8, 6], false, None),
        (4, 3, 8, 6, [0, 3, 4, -3], [0, 0, 8, 6], true, None),
        (4, 3, 8, 6, [0, 0, 4, 3], [0, 6, 8, -6], false, None),
        (4, 3, 8, 6, [0, 0, 4, 3], [0, 6, 8, -6], true, None),
        (
            4,
            3,
            8,
            6,
            [0, 0, 4, 3],
            [0, 0, 8, 6],
            false,
            Some(Rect {
                x: 2,
                y: 1,
                w: 5,
                h: 3,
            }),
        ),
        (
            4,
            3,
            8,
            6,
            [0, 0, 4, 3],
            [0, 0, 8, 6],
            true,
            Some(Rect {
                x: 2,
                y: 1,
                w: 5,
                h: 3,
            }),
        ),
        (4, 3, 6, 5, [0, 0, 4, 3], [1, 1, 4, 3], true, None),
        (4, 3, 4, 3, [0, 0, 4, 3], [2, 0, 4, 3], true, None),
        (4, 3, 8, 6, [1, 0, 5, 3], [0, 0, 8, 6], true, None),
        (4, 3, 8, 6, [1, 0, 5, 3], [0, 0, 8, 6], false, None),
        (4, 3, 10, 8, [0, 0, 4, 3], [0, 0, 8, 6], true, None),
    ];
    for (sw, sh, dw, dh, src_rect, dst_rect, linear, scissor) in cases {
        let (actual, expected) =
            blit_sized_pair(sw, sh, dw, dh, src_rect, dst_rect, linear, scissor);
        let tolerance = u8::from(linear);
        assert_rgba8_within(
            actual.primary_rgba8().unwrap(),
            expected.primary_rgba8().unwrap(),
            tolerance,
            &format!(
                "{sw}x{sh}->{dw}x{dh} {src_rect:?}->{dst_rect:?} linear {linear} scissor {scissor:?}"
            ),
        );
    }
}

#[test]
fn blit_exact_2x_matches_fixed_point_reference() {
    for (sw, sh) in [(1u32, 1u32), (2, 1), (1, 2), (2, 2), (3, 2), (5, 4)] {
        let src = seeded_rgba8(sw, sh);
        let mut actual = RenderTarget::new(sw * 2, sh * 2, false, false).unwrap();
        actual.clear_color_attachment(0, [0.5, 0.5, 0.5, 1.0], [true; 4], None);
        actual.blit_color_from(
            &src,
            0,
            0,
            [0, 0, sw as i32, sh as i32],
            [0, 0, (sw * 2) as i32, (sh * 2) as i32],
            true,
            None,
        );
        let src_bytes = src.primary_rgba8().unwrap();
        let dst_bytes = actual.primary_rgba8().unwrap();
        let texel = |x: i32, y: i32| -> [u8; 4] {
            let x = x.clamp(0, sw as i32 - 1);
            let y = y.clamp(0, sh as i32 - 1);
            let at = (y as usize * sw as usize + x as usize) * 4;
            let px = &src_bytes[at..at + 4];
            [px[0], px[1], px[2], px[3]]
        };
        for py in 0..sh * 2 {
            for px in 0..sw * 2 {
                let wx1 = if px % 2 == 0 { 192 } else { 64 };
                let wy1 = if py % 2 == 0 { 192 } else { 64 };
                let x0 = if px % 2 == 0 {
                    px as i32 / 2 - 1
                } else {
                    px as i32 / 2
                };
                let y0 = if py % 2 == 0 {
                    py as i32 / 2 - 1
                } else {
                    py as i32 / 2
                };
                let c00 = texel(x0, y0);
                let c10 = texel(x0 + 1, y0);
                let c01 = texel(x0, y0 + 1);
                let c11 = texel(x0 + 1, y0 + 1);
                let at = (py as usize * (sw * 2) as usize + px as usize) * 4;
                for ch in 0..4 {
                    let top =
                        (u32::from(c00[ch]) * (256 - wx1) + u32::from(c10[ch]) * wx1 + 128) >> 8;
                    let bot =
                        (u32::from(c01[ch]) * (256 - wx1) + u32::from(c11[ch]) * wx1 + 128) >> 8;
                    let expected = ((top * (256 - wy1) + bot * wy1 + 128) >> 8) as u8;
                    assert_eq!(
                        dst_bytes[at + ch],
                        expected,
                        "{sw}x{sh} px ({px},{py}) ch {ch}"
                    );
                }
            }
        }
    }
}

#[test]
fn new_rejects_oversized_and_allows_empty() {
    assert!(RenderTarget::new(MAX_TARGET_DIM + 1, 1, false, false).is_err());
    assert!(RenderTarget::new(1, MAX_TARGET_DIM + 1, false, false).is_err());
    let empty = RenderTarget::new(0, 0, true, true).unwrap();
    assert_eq!(empty.byte_size(), 0);
}

#[test]
fn clean_bitset_tracks_whole_plane_clears_only() {
    let mut t = RenderTarget::new(64, 48, true, true).unwrap();
    for ty in 0..2 {
        for tx in 0..2 {
            assert!(t.is_color0_tile_clean(tx, ty));
            assert!(t.is_depth_tile_clean(tx, ty));
            assert!(t.is_stencil_tile_clean(tx, ty));
        }
    }
    assert_eq!(t.clear_color0_val(), [0, 0, 0, 0]);
    assert_eq!(t.clear_depth_val(), 1.0);
    assert_eq!(t.clear_stencil_val(), 0);

    t.clear_color_attachment(0, [0.25, 0.5, 0.75, 1.0], [true; 4], None);
    assert!(t.is_color0_tile_clean(0, 0));
    assert_eq!(t.clear_color0_val(), [64, 128, 191, 255]);
    // A scissored or masked clear leaves no single value behind.
    t.clear_color_attachment(
        0,
        [1.0, 0.0, 0.0, 1.0],
        [true; 4],
        Some(Rect {
            x: 0,
            y: 0,
            w: 8,
            h: 8,
        }),
    );
    assert!(!t.is_color0_tile_clean(0, 0));
    t.clear_color_attachment(0, [0.0, 1.0, 0.0, 1.0], [false, true, false, false], None);
    assert!(!t.is_color0_tile_clean(0, 0));

    t.clear_depth(0.25, true, None);
    assert!(t.is_depth_tile_clean(0, 0));
    assert_eq!(t.clear_depth_val(), 0.25);
    t.clear_depth(
        0.5,
        true,
        Some(Rect {
            x: 0,
            y: 0,
            w: 8,
            h: 8,
        }),
    );
    assert!(!t.is_depth_tile_clean(0, 0));

    t.clear_stencil(0xAB, 0xFF, None);
    assert!(t.is_stencil_tile_clean(0, 0));
    assert_eq!(t.clear_stencil_val(), 0xAB);
    t.clear_stencil(0xCD, 0x0F, None);
    assert!(!t.is_stencil_tile_clean(0, 0));

    t.invalidate_all_clean();
    assert!(!t.is_color0_tile_clean(0, 0));
    assert!(!t.is_depth_tile_clean(0, 0));
    assert!(!t.is_stencil_tile_clean(0, 0));
    // A resize reallocates every plane at its allocation value, so the bits return.
    t.resize(32, 32).unwrap();
    assert!(t.is_color0_tile_clean(0, 0));
    assert!(t.is_depth_tile_clean(0, 0));
    assert!(t.is_stencil_tile_clean(0, 0));
}

#[test]
fn hiz_starts_valid_and_follows_whole_plane_clears() {
    let mut t = RenderTarget::new(64, 48, true, false).unwrap();
    // Every tile of a fresh depth plane holds 1.0, so its bound is the clear value.
    assert_eq!(t.tile_hiz_max(0, 0), Some([1.0; 16]));
    assert_eq!(t.tile_hiz_max(1, 1), Some([1.0; 16]));
    t.clear_depth(0.25, true, None);
    assert_eq!(t.tile_hiz_max(1, 0), Some([0.25; 16]));
    // A scissored clear changes an unknown subset, so every bound is dropped.
    t.clear_depth(
        0.5,
        true,
        Some(Rect {
            x: 0,
            y: 0,
            w: 8,
            h: 8,
        }),
    );
    assert_eq!(t.tile_hiz_max(0, 0), None);
    assert_eq!(t.tile_hiz_max(1, 1), None);
    // A resize reallocates the depth plane at 1.0, so the bounds return valid.
    t.resize(32, 32).unwrap();
    assert_eq!(t.tile_hiz_max(0, 0), Some([1.0; 16]));
}

#[test]
fn hiz_helpers_store_and_drop_a_tile_bound() {
    let mut t = RenderTarget::new(64, 64, true, false).unwrap();
    // A clean tile always reports its exact clear value, so dirty both before storing.
    t.mark_depth_dirty(Rect {
        x: 0,
        y: 0,
        w: 64,
        h: 32,
    });
    assert!(!t.is_depth_tile_clean(0, 0));
    assert!(!t.is_depth_tile_clean(1, 0));
    // The fresh bound survives the dirty bit until a draw stores a tighter one.
    assert_eq!(t.tile_hiz_max(0, 0), Some([1.0; 16]));
    let blocks: [f32; 16] = core::array::from_fn(|i| i as f32 / 16.0);
    t.set_tile_hiz_max(0, 0, blocks);
    t.set_tile_hiz_max(1, 0, blocks);
    assert_eq!(t.tile_hiz_max(0, 0), Some(blocks));
    t.invalidate_tile_hiz(0, 0);
    assert_eq!(t.tile_hiz_max(0, 0), None);
    assert_eq!(t.tile_hiz_max(1, 0), Some(blocks));
    t.invalidate_hiz();
    assert_eq!(t.tile_hiz_max(1, 0), None);
}

#[test]
fn hiz_is_absent_without_a_depth_plane() {
    let t = RenderTarget::new(32, 32, false, false).unwrap();
    assert_eq!(t.tile_hiz_max(0, 0), None);
}

#[test]
fn byte_size_sums_planes() {
    let target = RenderTarget::new(2, 3, true, true).unwrap();
    assert_eq!(target.byte_size(), 24 + 24 + 6);
}

#[test]
fn resize_reallocates_existing_planes() {
    let mut target = RenderTarget::new(1, 1, true, true).unwrap();
    target.resize(4, 2).unwrap();
    assert_eq!(target.byte_size(), 4 * 2 * 4 + 4 * 2 * 4 + 4 * 2);
    assert!(target.resize(MAX_TARGET_DIM + 1, 2).is_err());
}

#[test]
fn gl_scissor_converts_and_clamps() {
    let target = RenderTarget::new(4, 4, false, false).unwrap();
    assert_eq!(
        target.gl_scissor_to_topdown(Some(Rect {
            x: 1,
            y: 1,
            w: 2,
            h: 2
        })),
        Rect {
            x: 1,
            y: 1,
            w: 2,
            h: 2
        }
    );
    assert_eq!(
        target.gl_scissor_to_topdown(Some(Rect {
            x: -2,
            y: -2,
            w: 3,
            h: 3
        })),
        Rect {
            x: 0,
            y: 3,
            w: 1,
            h: 1
        }
    );
    assert_eq!(
        target.gl_scissor_to_topdown(None),
        Rect {
            x: 0,
            y: 0,
            w: 4,
            h: 4
        }
    );
}

#[test]
fn clear_color_respects_mask() {
    let mut target = RenderTarget::new(1, 1, false, false).unwrap();
    target.colors[0]
        .as_mut()
        .unwrap()
        .write_rgba(0, [0.2, 0.4, 0.6, 0.8], [true; 4]);
    target.clear_color_attachment(0, [1.0, 0.0, 0.0, 1.0], [true, false, false, false], None);
    let bytes = target.primary_rgba8().unwrap();
    assert_eq!(bytes, &[255, 102, 153, 204][..]);
}

#[test]
fn clear_color_scissor_is_bottom_left() {
    let mut target = RenderTarget::new(4, 4, false, false).unwrap();
    target.clear_color_attachment(0, [0.0, 0.0, 0.0, 1.0], [true; 4], None);
    target.clear_color_attachment(
        0,
        [1.0, 1.0, 1.0, 1.0],
        [true; 4],
        Some(Rect {
            x: 1,
            y: 1,
            w: 2,
            h: 2,
        }),
    );
    let bytes = target.primary_rgba8().unwrap();
    let pixel = |x: usize, y: usize| {
        let b = (y * 4 + x) * 4;
        [bytes[b], bytes[b + 1], bytes[b + 2], bytes[b + 3]]
    };
    assert_eq!(pixel(1, 1), [255, 255, 255, 255]);
    assert_eq!(pixel(2, 2), [255, 255, 255, 255]);
    assert_eq!(pixel(0, 0), [0, 0, 0, 255]);
    assert_eq!(pixel(1, 3), [0, 0, 0, 255]);
}

#[test]
fn clear_depth_honors_mask_and_scissor() {
    let mut target = RenderTarget::new(2, 2, true, false).unwrap();
    target.clear_depth(
        0.5,
        true,
        Some(Rect {
            x: 0,
            y: 0,
            w: 1,
            h: 1,
        }),
    );
    let depth = target.depth.as_ref().unwrap();
    assert_eq!(depth[2], 0.5);
    assert_eq!(depth[0], 1.0);
    target.clear_depth(0.0, false, None);
    assert_eq!(target.depth.as_ref().unwrap()[2], 0.5);
}

#[test]
fn deferred_depth_clear_writes_only_when_materialized() {
    let mut target = RenderTarget::new(64, 64, true, false).unwrap();
    target.clear_depth(0.25, true, None);
    assert!(target.is_depth_deferred());
    // Negative control: the backing plane still holds its allocation value.
    assert!(target.depth.as_ref().unwrap().iter().all(|d| *d == 1.0));
    target.materialize_depth();
    assert!(!target.is_depth_deferred());
    assert!(target.depth.as_ref().unwrap().iter().all(|d| *d == 0.25));
    // A second whole-plane clear replaces the value without touching the plane.
    target.clear_depth(0.75, true, None);
    assert!(target.depth.as_ref().unwrap().iter().all(|d| *d == 0.25));
    target.materialize_all();
    assert!(target.depth.as_ref().unwrap().iter().all(|d| *d == 0.75));
}

#[test]
fn deferred_stencil_clear_writes_only_when_materialized() {
    let mut target = RenderTarget::new(64, 64, false, true).unwrap();
    target.clear_stencil(0x5A, 0xFF, None);
    assert!(target.is_stencil_deferred());
    assert!(target.stencil.as_ref().unwrap().iter().all(|s| *s == 0));
    target.materialize_stencil();
    assert!(!target.is_stencil_deferred());
    assert!(target.stencil.as_ref().unwrap().iter().all(|s| *s == 0x5A));
}

#[test]
fn a_partial_clear_materializes_the_deferred_plane_first() {
    let mut target = RenderTarget::new(64, 64, true, true).unwrap();
    target.clear_depth(0.25, true, None);
    target.clear_stencil(0x11, 0xFF, None);
    target.clear_depth(
        0.75,
        true,
        Some(Rect {
            x: 0,
            y: 0,
            w: 4,
            h: 4,
        }),
    );
    target.clear_stencil(
        0x22,
        0xFF,
        Some(Rect {
            x: 0,
            y: 0,
            w: 4,
            h: 4,
        }),
    );
    assert!(!target.is_depth_deferred());
    assert!(!target.is_stencil_deferred());
    let depth = target.depth.as_ref().unwrap();
    assert_eq!(depth[60 * 64], 0.75);
    assert_eq!(depth[63], 0.25);
    let stencil = target.stencil.as_ref().unwrap();
    assert_eq!(stencil[60 * 64], 0x22);
    assert_eq!(stencil[63], 0x11);
}

#[test]
fn resize_drops_the_deferred_clear_flags() {
    let mut target = RenderTarget::new(8, 8, true, true).unwrap();
    target.clear_depth(0.25, true, None);
    target.clear_stencil(7, 0xFF, None);
    target.resize(16, 16).unwrap();
    assert!(!target.is_depth_deferred());
    assert!(!target.is_stencil_deferred());
    assert!(target.depth.as_ref().unwrap().iter().all(|d| *d == 1.0));
    assert!(target.stencil.as_ref().unwrap().iter().all(|s| *s == 0));
}

#[test]
fn clear_stencil_honors_write_mask() {
    let mut target = RenderTarget::new(1, 1, false, true).unwrap();
    target.clear_stencil(0xFF, 0xFF, None);
    target.clear_stencil(0x00, 0x0F, None);
    assert_eq!(target.stencil.as_ref().unwrap()[0], 0xF0);
}

#[test]
fn clear_color_full_fills_every_pixel() {
    let mut target = RenderTarget::new(3, 2, false, false).unwrap();
    target.clear_color_attachment(0, [0.0, 0.0, 0.0, 1.0], [true; 4], None);
    assert_eq!(target.primary_rgba8().unwrap(), [0u8, 0, 0, 255].repeat(6));
    target.clear_color_attachment(0, [1.0, 1.0, 1.0, 1.0], [true; 4], None);
    assert_eq!(target.primary_rgba8().unwrap(), [255u8; 4].repeat(6));
    // Non-uniform channels must take the per-pixel copy path.
    target.clear_color_attachment(0, [1.0, 0.5, 0.25, 1.0], [true; 4], None);
    assert_eq!(
        target.primary_rgba8().unwrap(),
        [255u8, 128, 64, 255].repeat(6)
    );
}

#[test]
fn fill_rgba8_rect_matches_reference_on_odd_widths() {
    let patterns = [[0u8; 4], [7; 4], [13, 13, 26, 255], [1, 2, 3, 4]];
    for width in [0u32, 1, 3, 5, 7, 15, 17, 63, 64, 65] {
        for height in [0u32, 1, 3] {
            let len = width as usize * height as usize * 4;
            for packed in patterns {
                let mut buf = vec![0xA5u8; len];
                let rect = Rect {
                    x: 0,
                    y: 0,
                    w: width as i32,
                    h: height as i32,
                };
                fill_rgba8_rect(&mut buf, width, height, rect, packed);
                assert_eq!(buf.len(), len);
                for (i, byte) in buf.iter().enumerate() {
                    assert_eq!(
                        *byte,
                        packed[i % 4],
                        "width={width} height={height} packed={packed:?} byte={i}"
                    );
                }
            }
        }
    }
}

#[test]
fn fill_rgba8_rect_scissored_offset_matches_reference() {
    for width in [5u32, 7, 15, 17, 63, 64, 65] {
        let height = 4u32;
        let rects = [
            Rect {
                x: 1,
                y: 1,
                w: width as i32 - 2,
                h: 2,
            },
            Rect {
                x: 3,
                y: 0,
                w: width as i32 - 3,
                h: 1,
            },
            Rect {
                x: 0,
                y: 1,
                w: width as i32,
                h: 3,
            },
        ];
        for packed in [[9u8; 4], [13, 13, 26, 255], [1, 2, 3, 4]] {
            for rect in rects {
                let mut buf: Vec<u8> = (0..width as usize * height as usize * 4)
                    .map(|i| (i as u8).wrapping_mul(37).wrapping_add(11))
                    .collect();
                let before = buf.clone();
                fill_rgba8_rect(&mut buf, width, height, rect, packed);
                for y in 0..height as i32 {
                    for x in 0..width as i32 {
                        let base = (y as usize * width as usize + x as usize) * 4;
                        let inside = x >= rect.x
                            && x < rect.x + rect.w
                            && y >= rect.y
                            && y < rect.y + rect.h;
                        let want = if inside {
                            packed
                        } else {
                            [
                                before[base],
                                before[base + 1],
                                before[base + 2],
                                before[base + 3],
                            ]
                        };
                        assert_eq!(
                            &buf[base..base + 4],
                            &want,
                            "width={width} rect={rect:?} packed={packed:?} ({x},{y})"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn force_opaque_alpha_rect_only_touches_its_rows() {
    let mut target = RenderTarget::new(3, 2, false, false).unwrap();
    target.clear_color_attachment(0, [0.5, 0.5, 0.5, 0.0], [true; 4], None);
    // Top-down row 1 only, columns 0..2.
    target.force_opaque_alpha_rect(Rect {
        x: 0,
        y: 1,
        w: 2,
        h: 1,
    });
    let bytes = target.primary_rgba8().unwrap();
    assert_eq!(pixel_at(bytes, 3, 0, 0), [128, 128, 128, 0]);
    assert_eq!(pixel_at(bytes, 3, 1, 0), [128, 128, 128, 0]);
    assert_eq!(pixel_at(bytes, 3, 0, 1), [128, 128, 128, 255]);
    assert_eq!(pixel_at(bytes, 3, 1, 1), [128, 128, 128, 255]);
    assert_eq!(pixel_at(bytes, 3, 2, 1), [128, 128, 128, 0]);
    // An out-of-bounds rect is ignored.
    target.force_opaque_alpha_rect(Rect {
        x: 2,
        y: 0,
        w: 4,
        h: 1,
    });
    assert_eq!(
        pixel_at(target.primary_rgba8().unwrap(), 3, 2, 0),
        [128, 128, 128, 0]
    );
}

#[test]
fn force_opaque_alpha_sets_alpha_only_on_odd_widths() {
    for srgb in [false, true] {
        let formats = [if srgb {
            ColorFormat::Srgb8Alpha8
        } else {
            ColorFormat::Rgba8
        }];
        let mut target = RenderTarget::with_colors(5, 3, &formats, false, false).expect("target");
        write_plane_bytes(&mut target, |i| (i as u8).wrapping_mul(37).wrapping_add(11));
        let before = target.primary_rgba8().unwrap().to_vec();
        target.force_opaque_alpha();
        let after = target.primary_rgba8().unwrap();
        assert_eq!(after.len(), 5 * 3 * 4);
        assert_rgb_preserved(&before, after, 5, 3, |_, _| 255);
    }
}

#[test]
fn force_opaque_alpha_rect_sets_alpha_only_inside_an_odd_width_rect() {
    let mut target = RenderTarget::new(9, 3, false, false).unwrap();
    write_plane_bytes(&mut target, |i| (i as u8).wrapping_mul(53).wrapping_add(3));
    let before = target.primary_rgba8().unwrap().to_vec();
    // Rows 1..3, columns 1..8: 28 bytes per row, so one 16-byte step plus a tail.
    target.force_opaque_alpha_rect(Rect {
        x: 1,
        y: 1,
        w: 7,
        h: 2,
    });
    let after = target.primary_rgba8().unwrap();
    let inside = |x: usize, y: usize| (1..8).contains(&x) && (1..3).contains(&y);
    assert_rgb_preserved(&before, after, 9, 3, |x, y| {
        if inside(x, y) {
            255
        } else {
            before[(y * 9 + x) * 4 + 3]
        }
    });
}

#[test]
fn resize_zero_fills_alpha_so_callers_must_reforce_it() {
    let mut target = RenderTarget::new(2, 2, false, false).unwrap();
    target.force_opaque_alpha();
    assert!(target
        .primary_rgba8()
        .unwrap()
        .iter()
        .skip(3)
        .step_by(4)
        .all(|a| *a == 255));
    target.resize(4, 4).unwrap();
    // A resized plane is freshly zeroed, which is why `GlContext::resize` re-forces alpha.
    let resized = target.primary_rgba8().unwrap();
    assert_eq!(resized.len(), 4 * 4 * 4);
    assert!(resized.iter().skip(3).step_by(4).all(|a| *a == 0));
    target.force_opaque_alpha();
    assert!(target
        .primary_rgba8()
        .unwrap()
        .iter()
        .skip(3)
        .step_by(4)
        .all(|a| *a == 255));
}

#[test]
fn clear_color_scissor_fills_rows_only() {
    let mut target = RenderTarget::new(3, 3, false, false).unwrap();
    target.clear_color_attachment(0, [0.0, 0.0, 0.0, 1.0], [true; 4], None);
    // GL scissor y=1..3 maps to top-down rows 0..2, x=1..3.
    target.clear_color_attachment(
        0,
        [1.0, 1.0, 1.0, 1.0],
        [true; 4],
        Some(Rect {
            x: 1,
            y: 1,
            w: 2,
            h: 2,
        }),
    );
    let bytes = target.primary_rgba8().unwrap();
    assert_eq!(pixel_at(bytes, 3, 1, 0), [255; 4]);
    assert_eq!(pixel_at(bytes, 3, 2, 1), [255; 4]);
    assert_eq!(pixel_at(bytes, 3, 0, 0), [0, 0, 0, 255]);
    assert_eq!(pixel_at(bytes, 3, 0, 1), [0, 0, 0, 255]);
    assert_eq!(pixel_at(bytes, 3, 1, 2), [0, 0, 0, 255]);
    assert_eq!(pixel_at(bytes, 3, 2, 2), [0, 0, 0, 255]);

    // A non-uniform color inside the same scissor keeps the outside untouched.
    target.clear_color_attachment(
        0,
        [1.0, 0.5, 0.25, 1.0],
        [true; 4],
        Some(Rect {
            x: 1,
            y: 1,
            w: 2,
            h: 2,
        }),
    );
    let bytes = target.primary_rgba8().unwrap();
    assert_eq!(pixel_at(bytes, 3, 1, 0), [255, 128, 64, 255]);
    assert_eq!(pixel_at(bytes, 3, 2, 1), [255, 128, 64, 255]);
    assert_eq!(pixel_at(bytes, 3, 0, 0), [0, 0, 0, 255]);
    assert_eq!(pixel_at(bytes, 3, 2, 2), [0, 0, 0, 255]);
}

#[test]
fn clear_color_partial_mask_keeps_other_channels() {
    let mut target = RenderTarget::new(2, 1, false, false).unwrap();
    target.clear_color_attachment(0, [0.2, 0.4, 0.6, 0.8], [true; 4], None);
    let before = target.primary_rgba8().unwrap().to_vec();
    assert_eq!(pixel_at(&before, 2, 0, 0), [51, 102, 153, 204]);
    target.clear_color_attachment(0, [1.0, 0.0, 0.0, 1.0], [true, false, true, false], None);
    let bytes = target.primary_rgba8().unwrap();
    assert_eq!(pixel_at(bytes, 2, 0, 0), [255, 102, 0, 204]);
    assert_eq!(pixel_at(bytes, 2, 1, 0), [255, 102, 0, 204]);
    // An all-false mask is a no-op.
    let before = target.primary_rgba8().unwrap().to_vec();
    target.clear_color_attachment(0, [0.0; 4], [false; 4], None);
    assert_eq!(target.primary_rgba8().unwrap(), &before[..]);
}

#[test]
fn clear_color_matches_reference_for_mask_and_scissor() {
    let width = 5u32;
    let height = 4u32;
    let cases = [
        (None, [true; 4], [0.25, 0.5, 0.75, 1.0]),
        (None, [true, false, true, false], [0.1, 0.2, 0.3, 0.4]),
        (
            Some(Rect {
                x: 1,
                y: 1,
                w: 3,
                h: 2,
            }),
            [true; 4],
            [0.9, 0.8, 0.7, 0.6],
        ),
        (
            Some(Rect {
                x: 0,
                y: 0,
                w: 2,
                h: 2,
            }),
            [false, true, false, true],
            [0.3, 0.6, 0.2, 0.8],
        ),
    ];
    for (scissor, mask, rgba) in cases {
        let mut target = RenderTarget::new(width, height, false, false).unwrap();
        // Seed a deterministic pattern so partial-mask cases have channels to keep.
        {
            let plane = target.colors[0].as_mut().unwrap();
            for idx in 0..(width * height) as usize {
                let v = (idx % 7) as f32 / 7.0;
                plane.write_rgba(idx, [v, 1.0 - v, v * 0.5, 1.0], [true; 4]);
            }
        }
        let mut expected = target.primary_rgba8().unwrap().to_vec();
        let rect = target.gl_scissor_to_topdown(scissor);
        for y in rect.y..rect.y + rect.h {
            for x in rect.x..rect.x + rect.w {
                let base = (y as usize * width as usize + x as usize) * 4;
                for ch in 0..4 {
                    if mask[ch] {
                        expected[base + ch] = to_u8(rgba[ch]);
                    }
                }
            }
        }
        target.clear_color_attachment(0, rgba, mask, scissor);
        assert_eq!(target.primary_rgba8().unwrap(), &expected[..]);
    }
}

#[test]
fn write_rgba_full_mask_matches_per_channel_writes() {
    let colors = [[0.2, 0.4, 0.6, 0.8], [1.0, 0.0, 0.5, 0.25], [0.0; 4]];
    let mut full = RenderTarget::new(3, 1, false, false).unwrap();
    let mut per_channel = RenderTarget::new(3, 1, false, false).unwrap();
    for (idx, rgba) in colors.iter().enumerate() {
        full.colors[0]
            .as_mut()
            .unwrap()
            .write_rgba(idx, *rgba, [true; 4]);
        // Four masked writes take the per-channel path the fast path replaces.
        for ch in 0..4 {
            let mut mask = [false; 4];
            mask[ch] = true;
            per_channel.colors[0]
                .as_mut()
                .unwrap()
                .write_rgba(idx, *rgba, mask);
        }
    }
    assert_eq!(
        full.primary_rgba8().unwrap(),
        per_channel.primary_rgba8().unwrap()
    );
}

#[test]
fn clear_color_rgba32f_full_and_scissored() {
    let mut target = RenderTarget::new(2, 2, false, false).unwrap();
    target.colors[0] = Some(ColorPlane::new_rgba32f(2, 2));
    let color = [0.25, -2.0, 3.0, 1.5];
    target.clear_color_attachment(0, color, [true; 4], None);
    let plane = target.colors[0].as_ref().unwrap();
    assert_eq!(plane.read_rgba(0), color);
    assert_eq!(plane.read_rgba(3), color);

    // GL scissor y=1..2 in a 2-row target is top-down row 0, x=0..1.
    target.clear_color_attachment(
        0,
        [0.0; 4],
        [true; 4],
        Some(Rect {
            x: 0,
            y: 1,
            w: 1,
            h: 1,
        }),
    );
    let plane = target.colors[0].as_ref().unwrap();
    assert_eq!(plane.read_rgba(0), [0.0; 4]);
    assert_eq!(plane.read_rgba(1), color);
    assert_eq!(plane.read_rgba(2), color);
}

#[test]
fn clear_color_rgba32f_partial_mask() {
    let mut target = RenderTarget::new(2, 1, false, false).unwrap();
    target.colors[0] = Some(ColorPlane::new_rgba32f(2, 1));
    target.clear_color_attachment(0, [1.0, 2.0, 3.0, 4.0], [true; 4], None);
    target.clear_color_attachment(
        0,
        [-1.0, -2.0, -3.0, -4.0],
        [false, true, false, true],
        None,
    );
    let plane = target.colors[0].as_ref().unwrap();
    assert_eq!(plane.read_rgba(0), [1.0, -2.0, 3.0, -4.0]);
    assert_eq!(plane.read_rgba(1), [1.0, -2.0, 3.0, -4.0]);
}

#[test]
fn clear_color_rgba32f_masked_scissor_matches_reference() {
    let (width, height) = (5u32, 4u32);
    let scissor = Some(Rect {
        x: 1,
        y: 1,
        w: 3,
        h: 2,
    });
    let mask = [true, false, true, false];
    let rgba = [-0.5, 0.25, 3.0, 0.75];
    let mut target = RenderTarget::new(width, height, false, false).unwrap();
    target.colors[0] = Some(ColorPlane::new_rgba32f(width, height));
    {
        let plane = target.colors[0].as_mut().unwrap();
        for idx in 0..(width * height) as usize {
            let v = idx as f32;
            plane.write_rgba(idx, [v, -v, v * 0.5, 1.0], [true; 4]);
        }
    }
    let mut expected = target.clone();
    let rect = target.gl_scissor_to_topdown(scissor);
    {
        let plane = expected.colors[0].as_mut().unwrap();
        for y in rect.y..rect.y + rect.h {
            for x in rect.x..rect.x + rect.w {
                let idx = (y as u32 * width + x as u32) as usize;
                let mut px = plane.read_rgba(idx);
                for (ch, enabled) in mask.into_iter().enumerate() {
                    if enabled {
                        px[ch] = rgba[ch];
                    }
                }
                plane.write_rgba(idx, px, [true; 4]);
            }
        }
    }
    target.clear_color_attachment(0, rgba, mask, scissor);
    let actual = target.colors[0].as_ref().unwrap();
    let expected = expected.colors[0].as_ref().unwrap();
    for idx in 0..(width * height) as usize {
        assert_bits(actual.read_rgba(idx), expected.read_rgba(idx));
    }
}

#[test]
fn clear_color_rgba32f_zero_fill_preserves_signed_zero() {
    let (width, height) = (7u32, 5u32);
    let mut target =
        RenderTarget::with_colors(width, height, &[ColorFormat::Rgba32F], false, false).unwrap();
    // Negative zero is not the bulk zero fill: every channel bit must survive.
    target.clear_color_attachment(0, [-0.0, 0.0, 0.0, 0.0], [true; 4], None);
    let plane = target.colors[0].as_ref().unwrap();
    for idx in 0..(width * height) as usize {
        assert_bits(plane.read_rgba(idx), [-0.0, 0.0, 0.0, 0.0]);
    }
    // A positive-zero clear takes the bulk zero path and leaves +0.0 bits.
    target.clear_color_attachment(0, [0.0; 4], [true; 4], None);
    let plane = target.colors[0].as_ref().unwrap();
    for idx in 0..(width * height) as usize {
        assert_bits(plane.read_rgba(idx), [0.0; 4]);
    }
}

#[test]
fn clear_color_rgba32f_nonzero_fill_matches_reference_on_odd_widths() {
    let colors = [
        [0.25, -2.0, 3.0, 1.5],
        [f32::NAN, f32::INFINITY, -0.0, f32::NEG_INFINITY],
        [0.5; 4],
    ];
    for width in [1u32, 2, 3, 5, 7, 15, 16, 17, 33] {
        for height in [1u32, 2, 5] {
            for rgba in colors {
                let mut target =
                    RenderTarget::with_colors(width, height, &[ColorFormat::Rgba32F], false, false)
                        .unwrap();
                if let Some(buf) = target.colors[0].as_mut().and_then(ColorPlane::as_f32_mut) {
                    buf.fill(-7.5);
                }
                target.clear_color_attachment(0, rgba, [true; 4], None);
                let plane = target.colors[0].as_ref().unwrap();
                for idx in 0..(width * height) as usize {
                    assert_bits(plane.read_rgba(idx), rgba);
                }
            }
        }
    }
    let (width, height) = (17u32, 5u32);
    let rgba = [0.125, -3.5, 7.0, 0.5];
    let mut target =
        RenderTarget::with_colors(width, height, &[ColorFormat::Rgba32F], false, false).unwrap();
    if let Some(buf) = target.colors[0].as_mut().and_then(ColorPlane::as_f32_mut) {
        buf.fill(-7.5);
    }
    let scissor = Some(Rect {
        x: 2,
        y: 1,
        w: 13,
        h: 3,
    });
    target.clear_color_attachment(0, rgba, [true; 4], scissor);
    let rect = target.gl_scissor_to_topdown(scissor);
    let plane = target.colors[0].as_ref().unwrap();
    for y in 0..height {
        for x in 0..width {
            let inside = x >= rect.x as u32
                && x < (rect.x + rect.w) as u32
                && y >= rect.y as u32
                && y < (rect.y + rect.h) as u32;
            let expected = if inside { rgba } else { [-7.5; 4] };
            assert_bits(plane.read_rgba((y * width + x) as usize), expected);
        }
    }
}

#[test]
fn rgba32f_whole_clear_skips_when_clean_and_reclears_when_dirty() {
    let (width, height) = (64u32, 48u32);
    let mut target =
        RenderTarget::with_colors(width, height, &[ColorFormat::Rgba32F], false, false).unwrap();
    let clear = [0.25, -0.5, 1.5, 0.0];
    let bits = clear.map(f32::to_bits);
    target.clear_color_attachment(0, clear, [true; 4], None);
    assert!(target.clean.color0_all_clean_f32(width, height, bits));
    // Repeating the same whole clear keeps the clean state.
    target.clear_color_attachment(0, clear, [true; 4], None);
    assert!(target.clean.color0_all_clean_f32(width, height, bits));
    // A scissored clear drops the whole-plane clean value, so the next clear rewrites.
    target.clear_color_attachment(
        0,
        [9.0; 4],
        [true; 4],
        Some(Rect {
            x: 0,
            y: 0,
            w: 8,
            h: 8,
        }),
    );
    assert!(!target.clean.color0_all_clean_f32(width, height, bits));
    target.clear_color_attachment(0, clear, [true; 4], None);
    let plane = target.colors[0].as_ref().unwrap();
    for idx in 0..(width * height) as usize {
        assert_bits(plane.read_rgba(idx), clear);
    }
    // A masked clear also drops the whole-plane clean value.
    target.clear_color_attachment(0, [1.0, 2.0, 3.0, 4.0], [false, true, false, true], None);
    assert!(!target.clean.color0_all_clean_f32(width, height, bits));
    target.clear_color_attachment(0, clear, [true; 4], None);
    // Draw-style invalidation makes the next clear rewrite the plane.
    target.clear_color_attachment(0, [0.0; 4], [true; 4], None);
    target.invalidate_all_clean();
    assert!(!target.clean.color0_all_clean_f32(width, height, [0; 4]));
    target.clear_color_attachment(0, [0.0; 4], [true; 4], None);
    assert_bits(target.colors[0].as_ref().unwrap().read_rgba(0), [0.0; 4]);
    // A tile marked dirty must also force the next whole clear to rewrite.
    target.mark_color0_dirty(Rect {
        x: 0,
        y: 0,
        w: 8,
        h: 8,
    });
    assert!(!target.clean.color0_all_clean_f32(width, height, [0; 4]));
    if let Some(buf) = target.colors[0].as_mut().and_then(ColorPlane::as_f32_mut) {
        buf.fill(7.0);
    }
    target.clear_color_attachment(0, [0.0; 4], [true; 4], None);
    assert_bits(target.colors[0].as_ref().unwrap().read_rgba(0), [0.0; 4]);
    // force_opaque_alpha and force_opaque_alpha_rect both dirty the plane.
    target.clear_color_attachment(0, [0.25, 0.25, 0.25, 0.25], [true; 4], None);
    target.force_opaque_alpha();
    assert_bits(
        target.colors[0].as_ref().unwrap().read_rgba(0),
        [0.25, 0.25, 0.25, 1.0],
    );
    target.clear_color_attachment(0, [0.25, 0.25, 0.25, 0.25], [true; 4], None);
    assert_bits(
        target.colors[0].as_ref().unwrap().read_rgba(0),
        [0.25, 0.25, 0.25, 0.25],
    );
    target.force_opaque_alpha_rect(Rect {
        x: 0,
        y: 0,
        w: 4,
        h: 4,
    });
    assert_bits(
        target.colors[0].as_ref().unwrap().read_rgba(0),
        [0.25, 0.25, 0.25, 1.0],
    );
    target.clear_color_attachment(0, [0.25, 0.25, 0.25, 0.25], [true; 4], None);
    assert_bits(
        target.colors[0].as_ref().unwrap().read_rgba(0),
        [0.25, 0.25, 0.25, 0.25],
    );
}

#[test]
fn rgba32f_clear_after_blit_rewrites_dirty_plane() {
    let (width, height) = (8u32, 6u32);
    let mut target =
        RenderTarget::with_colors(width, height, &[ColorFormat::Rgba32F], false, false).unwrap();
    let mut src =
        RenderTarget::with_colors(width, height, &[ColorFormat::Rgba32F], false, false).unwrap();
    if let Some(buf) = src.colors[0].as_mut().and_then(ColorPlane::as_f32_mut) {
        buf.fill(1.0);
    }
    target.clear_color_attachment(0, [0.0; 4], [true; 4], None);
    target.blit_color_from(
        &src,
        0,
        0,
        [0, 0, width as i32, height as i32],
        [0, 0, width as i32, height as i32],
        false,
        None,
    );
    assert_bits(target.colors[0].as_ref().unwrap().read_rgba(0), [1.0; 4]);
    target.clear_color_attachment(0, [0.0; 4], [true; 4], None);
    assert_bits(target.colors[0].as_ref().unwrap().read_rgba(0), [0.0; 4]);
}

#[test]
fn rgba8_whole_clear_reclears_when_dirty() {
    let mut target = RenderTarget::new(64, 48, false, false).unwrap();
    let color = [0.25, 0.5, 0.75, 1.0];
    target.clear_color_attachment(0, color, [true; 4], None);
    if let Some(ColorPlane::Rgba8(px)) = target.colors[0].as_mut() {
        px.bytes.fill(0);
    }
    target.mark_color0_dirty(Rect {
        x: 0,
        y: 0,
        w: 8,
        h: 8,
    });
    target.clear_color_attachment(0, color, [true; 4], None);
    let bytes = target.primary_rgba8().unwrap();
    for chunk in bytes.chunks_exact(4) {
        assert_eq!(chunk, &[64, 128, 191, 255]);
    }
}

#[test]
fn blit_rgba32f_to_rgba8_1to1_matches_reference_on_odd_widths() {
    for (sw, sh) in [
        (1u32, 1u32),
        (2, 1),
        (3, 2),
        (4, 3),
        (5, 2),
        (7, 3),
        (8, 4),
        (9, 2),
        (17, 3),
    ] {
        let src = seeded_rgba32f(sw, sh);
        let mut actual = RenderTarget::new(sw, sh, false, false).unwrap();
        let mut expected = RenderTarget::new(sw, sh, false, false).unwrap();
        for target in [&mut actual, &mut expected] {
            target.clear_color_attachment(0, [0.5, 0.5, 0.5, 1.0], [true; 4], None);
        }
        let rect = [0, 0, sw as i32, sh as i32];
        blit_reference(&mut expected, &src, rect, rect, false, None);
        actual.blit_color_from(&src, 0, 0, rect, rect, false, None);
        assert_eq!(
            actual.primary_rgba8().unwrap(),
            expected.primary_rgba8().unwrap(),
            "size {sw}x{sh}"
        );
    }
}

#[test]
fn blit_rgba32f_to_rgba8_rects_scissors_flips_and_linear_match_reference() {
    let cases = [
        (
            6u32,
            5u32,
            6u32,
            5u32,
            [1, 1, 4, 3],
            [0, 0, 4, 3],
            false,
            None,
        ),
        (6, 5, 6, 5, [1, 1, 4, 3], [2, 0, 4, 3], false, None),
        (
            6,
            5,
            6,
            5,
            [0, 0, 4, 3],
            [1, 1, 4, 3],
            false,
            Some(Rect {
                x: 1,
                y: 0,
                w: 3,
                h: 2,
            }),
        ),
        (4, 3, 4, 3, [0, 3, 4, -3], [0, 0, 4, 3], false, None),
        (4, 3, 4, 3, [0, 0, 4, 3], [0, 3, 4, -3], false, None),
        (4, 3, 4, 3, [0, 0, 4, 3], [0, 0, 4, 3], true, None),
        (4, 3, 4, 3, [0, 0, 8, 4], [0, 0, 4, 4], false, None),
    ];
    for (sw, sh, dw, dh, src_rect, dst_rect, linear, scissor) in cases {
        let src = seeded_rgba32f(sw, sh);
        let mut actual = RenderTarget::new(dw, dh, false, false).unwrap();
        let mut expected = RenderTarget::new(dw, dh, false, false).unwrap();
        for target in [&mut actual, &mut expected] {
            target.clear_color_attachment(0, [0.5, 0.5, 0.5, 1.0], [true; 4], None);
        }
        blit_reference(&mut expected, &src, src_rect, dst_rect, linear, scissor);
        actual.blit_color_from(&src, 0, 0, src_rect, dst_rect, linear, scissor);
        assert_eq!(
            actual.primary_rgba8().unwrap(),
            expected.primary_rgba8().unwrap(),
            "{sw}x{sh}->{dw}x{dh} {src_rect:?}->{dst_rect:?} linear {linear} scissor {scissor:?}"
        );
    }
}

#[test]
fn blit_rgba32f_to_rgba32f_1to1_preserves_bits() {
    let src = seeded_rgba32f(7, 5);
    let mut actual =
        RenderTarget::with_colors(7, 5, &[ColorFormat::Rgba32F], false, false).unwrap();
    let mut expected =
        RenderTarget::with_colors(7, 5, &[ColorFormat::Rgba32F], false, false).unwrap();
    for target in [&mut actual, &mut expected] {
        if let Some(buf) = target.colors[0].as_mut().and_then(ColorPlane::as_f32_mut) {
            buf.fill(-9.0);
        }
    }
    blit_reference(&mut expected, &src, [1, 1, 5, 3], [0, 0, 5, 3], false, None);
    actual.blit_color_from(&src, 0, 0, [1, 1, 5, 3], [0, 0, 5, 3], false, None);
    for idx in 0..35usize {
        assert_bits(
            actual.colors[0].as_ref().unwrap().read_rgba(idx),
            expected.colors[0].as_ref().unwrap().read_rgba(idx),
        );
    }
}

#[test]
fn blit_1to1_offset_subrects_match_reference() {
    let src = seeded_rgba8(6, 4);
    let mut actual = RenderTarget::new(6, 4, false, false).unwrap();
    let mut expected = RenderTarget::new(6, 4, false, false).unwrap();
    for target in [&mut actual, &mut expected] {
        target.clear_color_attachment(0, [0.5, 0.5, 0.5, 1.0], [true; 4], None);
    }
    // Source and destination sub-rects overlap in coordinate space.
    blit_reference(&mut expected, &src, [1, 0, 4, 3], [0, 1, 4, 3], false, None);
    actual.blit_color_from(&src, 0, 0, [1, 0, 4, 3], [0, 1, 4, 3], false, None);
    assert_eq!(
        actual.primary_rgba8().unwrap(),
        expected.primary_rgba8().unwrap()
    );
}

#[test]
fn clear_stencil_masked_scissor_matches_reference() {
    let (width, height) = (4u32, 3u32);
    let scissor = Some(Rect {
        x: 1,
        y: 0,
        w: 2,
        h: 2,
    });
    let mut target = RenderTarget::new(width, height, false, true).unwrap();
    {
        let buf = target.stencil.as_mut().unwrap();
        for (i, s) in buf.iter_mut().enumerate() {
            *s = (i * 37) as u8;
        }
    }
    let mut expected = target.stencil.clone().unwrap();
    let rect = target.gl_scissor_to_topdown(scissor);
    for y in rect.y..rect.y + rect.h {
        for x in rect.x..rect.x + rect.w {
            let idx = (y as u32 * width + x as u32) as usize;
            expected[idx] = (expected[idx] & !0x3C) | (0xA5 & 0x3C);
        }
    }
    target.clear_stencil(0xA5, 0x3C, scissor);
    assert_eq!(target.stencil.as_ref().unwrap(), &expected);
}

#[test]
fn clear_depth_scissor_matches_reference() {
    let (width, height) = (5u32, 4u32);
    let mut target = RenderTarget::new(width, height, true, false).unwrap();
    let mut expected = target.depth.as_ref().unwrap().as_slice().to_vec();
    let rect = target.gl_scissor_to_topdown(Some(Rect {
        x: 2,
        y: 1,
        w: 2,
        h: 2,
    }));
    for y in rect.y..rect.y + rect.h {
        for x in rect.x..rect.x + rect.w {
            expected[(y as u32 * width + x as u32) as usize] = 0.5;
        }
    }
    target.clear_depth(
        0.5,
        true,
        Some(Rect {
            x: 2,
            y: 1,
            w: 2,
            h: 2,
        }),
    );
    assert_eq!(
        target.depth.as_ref().unwrap().as_slice(),
        expected.as_slice()
    );
    // A cleared full target starts from ones, so an all-fill case is exact.
    target.clear_depth(0.0, true, None);
    target.materialize_depth();
    assert!(target.depth.as_ref().unwrap().iter().all(|d| *d == 0.0));
}

#[test]
fn clear_stencil_full_mask_scissor_matches_reference() {
    let (width, height) = (5u32, 4u32);
    let mut target = RenderTarget::new(width, height, false, true).unwrap();
    target.stencil.as_mut().unwrap().fill(0xFF);
    let mut expected = target.stencil.clone().unwrap();
    let rect = target.gl_scissor_to_topdown(Some(Rect {
        x: 1,
        y: 0,
        w: 3,
        h: 2,
    }));
    for y in rect.y..rect.y + rect.h {
        for x in rect.x..rect.x + rect.w {
            expected[(y as u32 * width + x as u32) as usize] = 0x0F;
        }
    }
    target.clear_stencil(
        0x0F,
        0xFF,
        Some(Rect {
            x: 1,
            y: 0,
            w: 3,
            h: 2,
        }),
    );
    assert_eq!(target.stencil.as_ref().unwrap(), &expected);
}

#[test]
fn clear_depth_full_and_scissored() {
    let mut target = RenderTarget::new(3, 2, true, false).unwrap();
    target.clear_depth(2.0, true, None);
    target.materialize_depth();
    assert!(target.depth.as_ref().unwrap().iter().all(|d| *d == 1.0));
    // GL scissor y=1..2 is top-down row 0; columns 1..3.
    target.clear_depth(
        0.25,
        true,
        Some(Rect {
            x: 1,
            y: 1,
            w: 2,
            h: 1,
        }),
    );
    let depth = target.depth.as_ref().unwrap();
    assert_eq!(
        [depth[0], depth[1], depth[2], depth[3], depth[4]],
        [1.0, 0.25, 0.25, 1.0, 1.0]
    );
    target.clear_depth(0.0, false, None);
    assert_eq!(target.depth.as_ref().unwrap()[1], 0.25);
}

#[test]
fn clear_stencil_full_and_partial_mask() {
    let mut target = RenderTarget::new(2, 2, false, true).unwrap();
    target.clear_stencil(0xAB, 0xFF, None);
    target.materialize_stencil();
    assert!(target.stencil.as_ref().unwrap().iter().all(|s| *s == 0xAB));
    // GL scissor y=0..1 is top-down row 1, column 0.
    target.clear_stencil(
        0x00,
        0x0F,
        Some(Rect {
            x: 0,
            y: 0,
            w: 1,
            h: 1,
        }),
    );
    let stencil = target.stencil.as_ref().unwrap();
    assert_eq!(stencil[2], 0xA0);
    assert_eq!(stencil[0], 0xAB);
    assert_eq!(stencil[1], 0xAB);
    // A full write mask clears a scissored column outright.
    target.clear_stencil(
        0x0F,
        0xFF,
        Some(Rect {
            x: 1,
            y: 0,
            w: 1,
            h: 2,
        }),
    );
    let stencil = target.stencil.as_ref().unwrap();
    assert_eq!(
        [stencil[0], stencil[1], stencil[2], stencil[3]],
        [0xAB, 0x0F, 0xA0, 0x0F]
    );
    // A zero write mask is a no-op.
    target.clear_stencil(0xFF, 0x00, None);
    assert_eq!(target.stencil.as_ref().unwrap(), &[0xAB, 0x0F, 0xA0, 0x0F]);
}
