// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use super::clear::{fill_plane_f32, fill_rgba8_pattern, fill_rgba8_rect, PATTERN_COPY_MIN_BYTES};
use super::plane::to_u8;
use super::readback::{
    GL_FLOAT, GL_HALF_FLOAT, GL_HALF_FLOAT_OES, GL_INT, GL_RED, GL_RED_INTEGER, GL_RG, GL_RGBA,
    GL_RGBA_INTEGER, GL_UNSIGNED_BYTE, GL_UNSIGNED_INT,
};
use super::state::{blend_equation, blend_factor};

mod part1;
mod part2;

fn assert_close(actual: [f32; 4], expected: [f32; 4]) {
    for i in 0..4 {
        assert!(
            (actual[i] - expected[i]).abs() < 1e-6,
            "lane {i}: {} vs {}",
            actual[i],
            expected[i]
        );
    }
}

/// Exact (bitwise) comparison, including signed zero and NaN payloads.
fn assert_bits(actual: [f32; 4], expected: [f32; 4]) {
    for i in 0..4 {
        assert_eq!(
            actual[i].to_bits(),
            expected[i].to_bits(),
            "lane {i}: {:?} vs {:?}",
            actual[i],
            expected[i]
        );
    }
}

/// Test-only copy of the general blend path, used to prove the fast paths are exact.
fn general_blend(src: [f32; 4], dst: [f32; 4], state: &BlendState) -> [f32; 4] {
    if !state.enabled {
        return src;
    }
    let sf = blend_factor(state.src_rgb, src, dst, state.constant_color);
    let df = blend_factor(state.dst_rgb, src, dst, state.constant_color);
    let saf = blend_factor(state.src_alpha, src, dst, state.constant_color);
    let daf = blend_factor(state.dst_alpha, src, dst, state.constant_color);
    let rgb_minmax = matches!(state.eq_rgb, BlendEquation::Min | BlendEquation::Max);
    let rgb: [f32; 3] = core::array::from_fn(|i| {
        let (s, d) = if rgb_minmax {
            (src[i], dst[i])
        } else {
            (src[i] * sf[i], dst[i] * df[i])
        };
        blend_equation(state.eq_rgb, s, d)
    });
    let alpha_minmax = matches!(state.eq_alpha, BlendEquation::Min | BlendEquation::Max);
    let (s, d) = if alpha_minmax {
        (src[3], dst[3])
    } else {
        (src[3] * saf[3], dst[3] * daf[3])
    };
    [rgb[0], rgb[1], rgb[2], blend_equation(state.eq_alpha, s, d)]
}

fn fill(plane: &mut ColorPlane, colors: &[[f32; 4]]) {
    for (idx, color) in colors.iter().enumerate() {
        plane.write_rgba(idx, *color, [true; 4]);
    }
}

/// Reference implementation of the clipped, clamped blit sampling contract.
fn blit_reference(
    dst: &mut RenderTarget,
    src: &RenderTarget,
    src_gl_rect: [i32; 4],
    dst_gl_rect: [i32; 4],
    linear: bool,
    gl_scissor: Option<Rect>,
) {
    let scissor = dst.gl_scissor_to_topdown(gl_scissor);
    let region = dst_topdown_region(dst.width, dst.height, dst_gl_rect).intersect(scissor);
    if region.is_empty() {
        return;
    }
    let sx_i = i64::from(src_gl_rect[0]);
    let sy_i = i64::from(src_gl_rect[1]);
    let sw_i = i64::from(src_gl_rect[2]);
    let sh_i = i64::from(src_gl_rect[3]);
    let (nx0, nx1) = (sx_i.min(sx_i + sw_i), sx_i.max(sx_i + sw_i));
    let (ny0, ny1) = (sy_i.min(sy_i + sh_i), sy_i.max(sy_i + sh_i));
    let clip_x0 = nx0.max(0);
    let clip_x1 = nx1.min(i64::from(src.width));
    let clip_y0 = ny0.max(0);
    let clip_y1 = ny1.min(i64::from(src.height));
    if clip_x0 >= clip_x1 || clip_y0 >= clip_y1 {
        return;
    }
    let col_min = clip_x0;
    let col_max = clip_x1 - 1;
    let row_min = i64::from(src.height) - clip_y1;
    let row_max = i64::from(src.height) - clip_y0 - 1;
    let (sx, sy, sw, sh) = (
        src_gl_rect[0] as f32,
        src_gl_rect[1] as f32,
        src_gl_rect[2] as f32,
        src_gl_rect[3] as f32,
    );
    let (dx, dy, dw, dh) = (
        dst_gl_rect[0] as f32,
        dst_gl_rect[1] as f32,
        dst_gl_rect[2] as f32,
        dst_gl_rect[3] as f32,
    );
    let (dst_width, dst_height) = (dst.width, dst.height);
    let src_width = src.width;
    let src_height = src.height;
    let src_plane = src.colors[0].as_ref().unwrap();
    let dst_plane = dst.colors[0].as_mut().unwrap();
    for py in region.y..region.y + region.h {
        let gl_y = dst_height as f32 - py as f32 - 0.5;
        let src_gl_y = sy + ((gl_y - dy) / dh) * sh;
        if src_gl_y < clip_y0 as f32 || src_gl_y >= clip_y1 as f32 {
            continue;
        }
        let td_y = src_height as f32 - src_gl_y;
        let cy = td_y - 0.5;
        let y0f = cy.floor();
        let fy = cy - y0f;
        let y0 = (y0f as i64).clamp(row_min, row_max);
        let y1 = (y0f as i64 + 1).clamp(row_min, row_max);
        for px in region.x..region.x + region.w {
            let gl_x = px as f32 + 0.5;
            let src_gl_x = sx + ((gl_x - dx) / dw) * sw;
            if src_gl_x < clip_x0 as f32 || src_gl_x >= clip_x1 as f32 {
                continue;
            }
            let rgba = if linear {
                let cx = src_gl_x - 0.5;
                let x0f = cx.floor();
                let fx = cx - x0f;
                let x0 = (x0f as i64).clamp(col_min, col_max);
                let x1 = (x0f as i64 + 1).clamp(col_min, col_max);
                let sample = |x: i64, y: i64| -> [f32; 4] {
                    src_plane.read_rgba(y as usize * src_width as usize + x as usize)
                };
                let c00 = sample(x0, y0);
                let c10 = sample(x1, y0);
                let c01 = sample(x0, y1);
                let c11 = sample(x1, y1);
                let top = [
                    c00[0] + (c10[0] - c00[0]) * fx,
                    c00[1] + (c10[1] - c00[1]) * fx,
                    c00[2] + (c10[2] - c00[2]) * fx,
                    c00[3] + (c10[3] - c00[3]) * fx,
                ];
                let bottom = [
                    c01[0] + (c11[0] - c01[0]) * fx,
                    c01[1] + (c11[1] - c01[1]) * fx,
                    c01[2] + (c11[2] - c01[2]) * fx,
                    c01[3] + (c11[3] - c01[3]) * fx,
                ];
                [
                    top[0] + (bottom[0] - top[0]) * fy,
                    top[1] + (bottom[1] - top[1]) * fy,
                    top[2] + (bottom[2] - top[2]) * fy,
                    top[3] + (bottom[3] - top[3]) * fy,
                ]
            } else {
                let col = src_gl_x.floor() as i64;
                let gl_row = src_gl_y.floor() as i64;
                let row = i64::from(src_height) - 1 - gl_row;
                src_plane.read_rgba(row as usize * src_width as usize + col as usize)
            };
            dst_plane.write_rgba(
                py as usize * dst_width as usize + px as usize,
                rgba,
                [true; 4],
            );
        }
    }
}

/// Seeds a target whose pixels vary per index, so copies cannot alias by luck.
fn seeded(width: u32, height: u32) -> RenderTarget {
    let mut target = RenderTarget::new(width, height, false, false).unwrap();
    let plane = target.colors[0].as_mut().unwrap();
    for idx in 0..(width * height) as usize {
        let v = (idx % 5) as f32 / 5.0;
        plane.write_rgba(idx, [v, 1.0 - v, 0.25, 1.0], [true; 4]);
    }
    target
}

fn blit_pair(
    dst_width: u32,
    dst_height: u32,
    src_rect: [i32; 4],
    dst_rect: [i32; 4],
    linear: bool,
    scissor: Option<Rect>,
) -> (RenderTarget, RenderTarget) {
    let src = seeded(4, 3);
    let mut expected = RenderTarget::new(dst_width, dst_height, false, false).unwrap();
    let mut actual = expected.clone();
    for target in [&mut expected, &mut actual] {
        target.clear_color_attachment(0, [0.5, 0.5, 0.5, 1.0], [true; 4], None);
    }
    blit_reference(&mut expected, &src, src_rect, dst_rect, linear, scissor);
    actual.blit_color_from(&src, 0, 0, src_rect, dst_rect, linear, scissor);
    (actual, expected)
}

fn seeded_rgba8(width: u32, height: u32) -> RenderTarget {
    let mut target = RenderTarget::new(width, height, false, false).unwrap();
    if let Some(ColorPlane::Rgba8(bytes)) = target.colors[0].as_mut() {
        for (i, px) in bytes.bytes.chunks_exact_mut(4).enumerate() {
            let k = i as u32;
            px[0] = (k.wrapping_mul(37) % 256) as u8;
            px[1] = (k.wrapping_mul(73).wrapping_add(11) % 256) as u8;
            px[2] = (255 - k.wrapping_mul(29) % 256) as u8;
            px[3] = (k.wrapping_mul(17).wrapping_add(200) % 256) as u8;
        }
    }
    target
}

#[allow(clippy::too_many_arguments)]
fn blit_sized_pair(
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    src_rect: [i32; 4],
    dst_rect: [i32; 4],
    linear: bool,
    scissor: Option<Rect>,
) -> (RenderTarget, RenderTarget) {
    let src = seeded_rgba8(src_w, src_h);
    let mut expected = RenderTarget::new(dst_w, dst_h, false, false).unwrap();
    let mut actual = expected.clone();
    for target in [&mut expected, &mut actual] {
        target.clear_color_attachment(0, [0.5, 0.5, 0.5, 1.0], [true; 4], None);
    }
    blit_reference(&mut expected, &src, src_rect, dst_rect, linear, scissor);
    actual.blit_color_from(&src, 0, 0, src_rect, dst_rect, linear, scissor);
    (actual, expected)
}

fn assert_rgba8_within(actual: &[u8], expected: &[u8], tolerance: u8, context: &str) {
    assert_eq!(actual.len(), expected.len(), "{context}: length");
    for (i, (a, e)) in actual.iter().zip(expected).enumerate() {
        assert!(
            a.abs_diff(*e) <= tolerance,
            "{context}: byte {i} differs: {a} vs {e}"
        );
    }
}

fn pixel_at(bytes: &[u8], width: usize, x: usize, y: usize) -> [u8; 4] {
    let b = (y * width + x) * 4;
    [bytes[b], bytes[b + 1], bytes[b + 2], bytes[b + 3]]
}

fn write_plane_bytes(target: &mut RenderTarget, pattern: impl Fn(usize) -> u8) {
    let Some(ColorPlane::Rgba8(plane)) = target.colors[0].as_mut() else {
        panic!("primary plane is not RGBA8");
    };
    for (index, byte) in plane.bytes.iter_mut().enumerate() {
        *byte = pattern(index);
    }
}

/// Asserts every RGB channel survived and each alpha matched `expected_alpha`.
fn assert_rgb_preserved(
    before: &[u8],
    after: &[u8],
    width: usize,
    height: usize,
    expected_alpha: impl Fn(usize, usize) -> u8,
) {
    for y in 0..height {
        for x in 0..width {
            let base = (y * width + x) * 4;
            assert_eq!(
                &after[base..base + 3],
                &before[base..base + 3],
                "({x},{y}) RGB"
            );
            assert_eq!(after[base + 3], expected_alpha(x, y), "({x},{y}) alpha");
        }
    }
}

fn seeded_rgba32f(width: u32, height: u32) -> RenderTarget {
    let mut target =
        RenderTarget::with_colors(width, height, &[ColorFormat::Rgba32F], false, false).unwrap();
    if let Some(buf) = target.colors[0].as_mut().and_then(ColorPlane::as_f32_mut) {
        let special = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            -0.0,
            0.0,
            1.0,
            2.0,
            -1.0,
            0.5 / 255.0,
            1.5 / 255.0,
            254.5 / 255.0,
            1e30,
            -1e30,
            f32::MIN_POSITIVE,
        ];
        for (i, slot) in buf.iter_mut().enumerate() {
            let k = i as u32;
            *slot = if k.is_multiple_of(7) {
                special[(k as usize / 7) % special.len()]
            } else {
                f32::from_bits(k.wrapping_mul(0x9E37_79B9).wrapping_add(0x1234_5678))
            };
        }
    }
    target
}

fn solid_rgba8(width: u32, height: u32, px: [u8; 4]) -> RenderTarget {
    let mut target = RenderTarget::new(width, height, false, false).expect("target");
    if let Some(ColorPlane::Rgba8(bytes)) = target.colors[0].as_mut() {
        for chunk in bytes.chunks_exact_mut(4) {
            chunk.copy_from_slice(&px);
        }
    }
    // The direct byte write bypasses `write_rgba`, so drop the fresh clean bits too.
    target.mark_color0_dirty(Rect {
        x: 0,
        y: 0,
        w: width as i32,
        h: height as i32,
    });
    target
}

fn srgb_target(width: u32, height: u32) -> RenderTarget {
    RenderTarget::with_colors(width, height, &[ColorFormat::Srgb8Alpha8], false, false)
        .expect("srgb target")
}

fn srgb_bytes(target: &RenderTarget) -> &[u8] {
    match target.colors[0].as_ref().expect("plane") {
        ColorPlane::Rgba8(px) => px.as_bytes(),
        ColorPlane::Rgba16F(_) | ColorPlane::Rgba32F(_) => panic!("expected an 8-bit plane"),
    }
}

/// Depth and stencil planes seeded so every texel is `row * width + column`, top-down.
fn seeded_depth(width: u32, height: u32) -> RenderTarget {
    let mut target = RenderTarget::new(width, height, true, true).expect("target");
    if let Some(depth) = crate::target::depth_plane_mut(&mut target.depth) {
        for (idx, d) in depth.iter_mut().enumerate() {
            *d = idx as f32;
        }
    }
    if let Some(stencil) = target.stencil.as_mut() {
        for (idx, s) in stencil.iter_mut().enumerate() {
            *s = idx as u8;
        }
    }
    target
}

/// Depth/stencil planes pre-filled with a sentinel, so untouched texels are unambiguous.
fn sentinel_depth(width: u32, height: u32) -> RenderTarget {
    let mut target = RenderTarget::new(width, height, true, true).expect("target");
    if let Some(depth) = crate::target::depth_plane_mut(&mut target.depth) {
        depth.fill(99.0);
    }
    if let Some(stencil) = target.stencil.as_mut() {
        stencil.fill(99);
    }
    target
}

fn float_target(colors: &[[f32; 4]]) -> RenderTarget {
    let formats = [ColorFormat::Rgba32F];
    let mut target = RenderTarget::with_colors(colors.len() as u32, 1, &formats, false, false)
        .expect("float target");
    for (idx, color) in colors.iter().enumerate() {
        target.colors[0]
            .as_mut()
            .unwrap()
            .write_rgba(idx, *color, [true; 4]);
    }
    target
}

fn f32s(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}
