// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::{
    i16x8_add, i16x8_shuffle, i16x8_splat, u16x8_extend_high_u8x16, u16x8_extend_low_u8x16,
    u16x8_shr, u64x2, u64x2_extract_lane, u8x16_narrow_i16x8, v128,
};

pub(super) fn blit(
    dst: &mut TexelData,
    dst_width: u32,
    src: &TexelData,
    src_width: u32,
    formats: (TexFormat, TexFormat),
    origin: (u32, u32),
    size: (u32, u32),
) {
    let (dst_format, src_format) = formats;
    let (x0, y0) = origin;
    let (w, h) = size;
    if w == 0 || h == 0 {
        return;
    }
    // Plain RGBA8-to-RGBA8 copies are row moves when both sides share an interpretation.
    let same_u8_kind = dst_format.is_u8_integer() == src_format.is_u8_integer()
        && (!dst_format.is_u8_integer()
            || dst_format.is_signed_integer() == src_format.is_signed_integer());
    if let (TexelData::U8(dst_bytes), TexelData::U8(src_bytes)) = (&mut *dst, src) {
        if same_u8_kind {
            let dw = dst_width as usize;
            let sw = src_width as usize;
            let row_bytes = (w as usize).saturating_mul(4);
            let src_needed = (h as usize - 1)
                .checked_mul(sw)
                .and_then(|v| v.checked_add(w as usize))
                .and_then(|v| v.checked_mul(4));
            let dst_needed = (y0 as usize)
                .checked_add(h as usize - 1)
                .and_then(|v| v.checked_mul(dw))
                .and_then(|v| v.checked_add(x0 as usize + w as usize))
                .and_then(|v| v.checked_mul(4));
            if src_needed.is_some_and(|n| n <= src_bytes.len())
                && dst_needed.is_some_and(|n| n <= dst_bytes.len())
            {
                let dst_bytes = Rc::make_mut(dst_bytes);
                for row in 0..h as usize {
                    let src_start = row * sw * 4;
                    let dst_start = ((y0 as usize + row) * dw + x0 as usize) * 4;
                    dst_bytes[dst_start..dst_start + row_bytes]
                        .copy_from_slice(&src_bytes[src_start..src_start + row_bytes]);
                }
                return;
            }
        }
    }
    if let TexelData::F32(dst_floats) = dst {
        let dst_floats = Rc::make_mut(dst_floats);
        for row in 0..h as usize {
            for col in 0..w as usize {
                let rgba = read_texel_fmt(src, src_format, row * src_width as usize + col);
                let index = (y0 as usize + row) * dst_width as usize + x0 as usize + col;
                let base = index * 4;
                if let Some(slot) = dst_floats.get_mut(base..base + 4) {
                    slot.copy_from_slice(&rgba);
                }
            }
        }
        return;
    }
    for row in 0..h as usize {
        for col in 0..w as usize {
            let rgba = read_texel_fmt(src, src_format, row * src_width as usize + col);
            let index = (y0 as usize + row) * dst_width as usize + x0 as usize + col;
            write_texel_fmt(dst, dst_format, index, rgba);
        }
    }
}

/// Zeroed output for one downsampled mip, keeping `Rgba16F` in `F16` storage.
pub(super) fn zeroed_mip_target(
    width: u32,
    height: u32,
    depth: u32,
    format: TexFormat,
    src: &TexelData,
) -> TexelData {
    if format == TexFormat::R32F
        || format == TexFormat::Rg32F
        || format.stores_f16()
        || format.is_u8_integer()
    {
        return zeroed_for_format(width, height, depth, format);
    }
    zeroed_texels_depth(
        width,
        height,
        depth,
        src.stores_float() || format.is_float(),
    )
}

/// True when a linear U8 RGBA level can use the even-dimension SIMD box filter.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn even_u8_box_filter(format: TexFormat, src: &MipLevel, dw: u32, dh: u32) -> bool {
    format == TexFormat::Rgba8
        && matches!(&src.data, TexelData::U8(_))
        && dw.checked_mul(2) == Some(src.width)
        && dh.checked_mul(2) == Some(src.height)
}

/// Loads 16 bytes as one `v128`; LLVM folds the two `u64` reads into a single load.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn load_16(bytes: &[u8; 16]) -> v128 {
    let (words, _) = bytes.as_chunks::<8>();
    u64x2(u64::from_le_bytes(words[0]), u64::from_le_bytes(words[1]))
}

/// Averages two pairs of RGBA8 source pixels into two rounded RGBA8 output pixels.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn box_filter_pair_u16(top: v128, bot: v128) -> v128 {
    let top_lo = u16x8_extend_low_u8x16(top);
    let top_hi = u16x8_extend_high_u8x16(top);
    let bot_lo = u16x8_extend_low_u8x16(bot);
    let bot_hi = u16x8_extend_high_u8x16(bot);
    let vlo = i16x8_add(top_lo, bot_lo);
    let vhi = i16x8_add(top_hi, bot_hi);
    let lo_pairs = i16x8_shuffle::<0, 1, 2, 3, 8, 9, 10, 11>(vlo, vhi);
    let hi_pairs = i16x8_shuffle::<4, 5, 6, 7, 12, 13, 14, 15>(vlo, vhi);
    let sum = i16x8_add(i16x8_add(lo_pairs, hi_pairs), i16x8_splat(2));
    u16x8_shr(sum, 2)
}

/// Four output pixels from 32 bytes of each source row, as one 16-byte store.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn box_filter_4px(top: &[u8; 32], bot: &[u8; 32]) -> [u8; 16] {
    let (top_halves, _) = top.as_chunks::<16>();
    let (bot_halves, _) = bot.as_chunks::<16>();
    let lo = box_filter_pair_u16(load_16(&top_halves[0]), load_16(&bot_halves[0]));
    let hi = box_filter_pair_u16(load_16(&top_halves[1]), load_16(&bot_halves[1]));
    let packed = u8x16_narrow_i16x8(lo, hi);
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&u64x2_extract_lane::<0>(packed).to_le_bytes());
    out[8..].copy_from_slice(&u64x2_extract_lane::<1>(packed).to_le_bytes());
    out
}

/// Two output pixels from 16 bytes of each source row.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn box_filter_2px(top: &[u8; 16], bot: &[u8; 16]) -> [u8; 8] {
    let sum = box_filter_pair_u16(load_16(top), load_16(bot));
    let packed = u8x16_narrow_i16x8(sum, sum);
    u64x2_extract_lane::<0>(packed).to_le_bytes()
}

/// One output pixel from the last 8 bytes of each source row.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn box_filter_1px(top: &[u8; 8], bot: &[u8; 8]) -> [u8; 4] {
    let top_v = u64x2(u64::from_le_bytes(*top), 0);
    let bot_v = u64x2(u64::from_le_bytes(*bot), 0);
    let sum = box_filter_pair_u16(top_v, bot_v);
    let packed = u8x16_narrow_i16x8(sum, sum);
    (u64x2_extract_lane::<0>(packed) as u32).to_le_bytes()
}

/// 2x2 box filter of one even-sized RGBA8 plane into `dst`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fn box_filter_rgba8_plane(src: &[u8], sw: usize, dh: usize, dst: &mut [u8]) {
    let src_row_bytes = sw * 4;
    let pair_rows_bytes = src_row_bytes * 2;
    let dst_row_bytes = src_row_bytes / 2;
    let src = &src[..pair_rows_bytes * dh];
    let dst = &mut dst[..dst_row_bytes * dh];
    for (pair, dst_row) in src
        .chunks_exact(pair_rows_bytes)
        .zip(dst.chunks_exact_mut(dst_row_bytes))
    {
        let (row0, row1) = pair.split_at(src_row_bytes);
        let (top_chunks, top_rem) = row0.as_chunks::<32>();
        let (bot_chunks, bot_rem) = row1.as_chunks::<32>();
        let (dst_chunks, dst_rem) = dst_row.as_chunks_mut::<16>();
        for ((top, bot), out) in top_chunks
            .iter()
            .zip(bot_chunks.iter())
            .zip(dst_chunks.iter_mut())
        {
            *out = box_filter_4px(top, bot);
        }
        let (top16, top8) = top_rem.as_chunks::<16>();
        let (bot16, bot8) = bot_rem.as_chunks::<16>();
        if dst_rem.len() >= 8 {
            let (dst2, dst1) = dst_rem.split_at_mut(8);
            if let (Some(top), Some(bot)) = (top16.first(), bot16.first()) {
                dst2.copy_from_slice(&box_filter_2px(top, bot));
            }
            let (top8, _) = top8.as_chunks::<8>();
            let (bot8, _) = bot8.as_chunks::<8>();
            if let (Some(top), Some(bot)) = (top8.first(), bot8.first()) {
                dst1.copy_from_slice(&box_filter_1px(top, bot));
            }
        } else {
            let (top8, _) = top_rem.as_chunks::<8>();
            let (bot8, _) = bot_rem.as_chunks::<8>();
            if let (Some(top), Some(bot)) = (top8.first(), bot8.first()) {
                dst_rem.copy_from_slice(&box_filter_1px(top, bot));
            }
        }
    }
}

/// IEC 61966-2-1 sRGB transfer function from linear light to an encoded channel.
pub(super) fn linear_to_srgb_channel(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// Encodes RGB channels back to sRGB after a linear-space mip filter; alpha stays linear.
#[inline(always)]
fn encode_srgb_avg(avg: &mut [f32; 4]) {
    avg[0] = linear_to_srgb_channel(avg[0]);
    avg[1] = linear_to_srgb_channel(avg[1]);
    avg[2] = linear_to_srgb_channel(avg[2]);
}

/// Decodes one `U8` texel through the sRGB LUT: RGB linear, alpha linear.
#[inline(always)]
fn decode_srgb_u8_pixel(px: [u8; 4]) -> [f32; 4] {
    [
        SRGB_TO_LINEAR[px[0] as usize],
        SRGB_TO_LINEAR[px[1] as usize],
        SRGB_TO_LINEAR[px[2] as usize],
        from_u8(px[3]),
    ]
}

/// Encodes one averaged RGBA texel to sRGB bytes with the table encoder; alpha stays linear.
#[inline(always)]
fn encode_srgb_u8_pixel(avg: [f32; 4]) -> [u8; 4] {
    [
        crate::target::Rgba8Bytes::encode_srgb_channel(avg[0]),
        crate::target::Rgba8Bytes::encode_srgb_channel(avg[1]),
        crate::target::Rgba8Bytes::encode_srgb_channel(avg[2]),
        to_u8(avg[3]),
    ]
}

/// 2x2 sRGB `U8` box filter: averages four decoded texels and re-encodes without `powf`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn downsample_srgb_u8_plane(
    src: &[[u8; 4]],
    sw: usize,
    sh: usize,
    dst: &mut [[u8; 4]],
    dw: usize,
    dh: usize,
) {
    for y in 0..dh {
        let y0 = (y * 2).min(sh - 1);
        let y1 = (y * 2 + 1).min(sh - 1);
        let dst_row = &mut dst[y * dw..(y + 1) * dw];
        for (x, out_px) in dst_row.iter_mut().enumerate() {
            let x0 = (x * 2).min(sw - 1);
            let x1 = (x * 2 + 1).min(sw - 1);
            let a = decode_srgb_u8_pixel(src[y0 * sw + x0]);
            let b = decode_srgb_u8_pixel(src[y0 * sw + x1]);
            let c = decode_srgb_u8_pixel(src[y1 * sw + x0]);
            let d = decode_srgb_u8_pixel(src[y1 * sw + x1]);
            let mut avg = [0.0f32; 4];
            for (i, slot) in avg.iter_mut().enumerate() {
                *slot = (a[i] + b[i] + c[i] + d[i]) * 0.25;
            }
            *out_px = encode_srgb_u8_pixel(avg);
        }
    }
}

/// 2x2x2 sRGB `U8` box filter: averages eight decoded texels and re-encodes without `powf`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn downsample_srgb_u8_3d(
    src: &[[u8; 4]],
    sw: usize,
    sh: usize,
    sd: usize,
    dst: &mut [[u8; 4]],
    dw: usize,
    dh: usize,
    dd: usize,
) {
    let src_layer = sw * sh;
    let dst_layer = dw * dh;
    for z in 0..dd {
        let z0 = (z * 2).min(sd - 1);
        let z1 = (z * 2 + 1).min(sd - 1);
        for y in 0..dh {
            let y0 = (y * 2).min(sh - 1);
            let y1 = (y * 2 + 1).min(sh - 1);
            for x in 0..dw {
                let x0 = (x * 2).min(sw - 1);
                let x1 = (x * 2 + 1).min(sw - 1);
                let mut avg = [0.0f32; 4];
                for base in [z0 * src_layer, z1 * src_layer] {
                    let a = decode_srgb_u8_pixel(src[base + y0 * sw + x0]);
                    let b = decode_srgb_u8_pixel(src[base + y0 * sw + x1]);
                    let c = decode_srgb_u8_pixel(src[base + y1 * sw + x0]);
                    let d = decode_srgb_u8_pixel(src[base + y1 * sw + x1]);
                    for (i, slot) in avg.iter_mut().enumerate() {
                        *slot += (a[i] + b[i] + c[i] + d[i]) * 0.125;
                    }
                }
                dst[z * dst_layer + y * dw + x] = encode_srgb_u8_pixel(avg);
            }
        }
    }
}

#[inline(never)]
pub(super) fn downsample(src: &MipLevel, dw: u32, dh: u32, format: TexFormat) -> TexelData {
    let sw = src.width as usize;
    let sh = src.height as usize;
    if sw == 0 || sh == 0 {
        return zeroed_for_format(dw, dh, 1, format);
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if even_u8_box_filter(format, src, dw, dh) {
        if let TexelData::U8(bytes) = &src.data {
            let src_len = sw.saturating_mul(sh).saturating_mul(4);
            if bytes.len() >= src_len {
                let mut out = zeroed_mip_target(dw, dh, 1, format, &src.data);
                if let TexelData::U8(dst) = &mut out {
                    let dst = Rc::make_mut(dst);
                    box_filter_rgba8_plane(bytes, sw, dh as usize, dst);
                    return pack_decoded(out, format, dw, dh, 1);
                }
            }
        }
    }
    let mut out = zeroed_mip_target(dw, dh, 1, format, &src.data);
    if format.is_srgb() {
        if let TexelData::U8(bytes) = &src.data {
            if let TexelData::U8(dst) = &mut out {
                let dst = Rc::make_mut(dst);
                let src_count = sw.saturating_mul(sh);
                let dst_count = (dw as usize).saturating_mul(dh as usize);
                let (src_chunks, _) = bytes.as_chunks::<4>();
                let (dst_chunks, _) = dst.as_chunks_mut::<4>();
                if let (Some(src_px), Some(dst_px)) =
                    (src_chunks.get(..src_count), dst_chunks.get_mut(..dst_count))
                {
                    downsample_srgb_u8_plane(src_px, sw, sh, dst_px, dw as usize, dh as usize);
                    return pack_decoded(out, format, dw, dh, 1);
                }
            }
        }
    }
    let srgb = format.is_srgb();
    for y in 0..dh as usize {
        for x in 0..dw as usize {
            let x0 = (x * 2).min(sw - 1);
            let x1 = (x * 2 + 1).min(sw - 1);
            let y0 = (y * 2).min(sh - 1);
            let y1 = (y * 2 + 1).min(sh - 1);
            let a = read_level_srgb_texel(src, y0 * sw + x0);
            let b = read_level_srgb_texel(src, y0 * sw + x1);
            let c = read_level_srgb_texel(src, y1 * sw + x0);
            let d = read_level_srgb_texel(src, y1 * sw + x1);
            let mut avg = [0.0f32; 4];
            for (i, slot) in avg.iter_mut().enumerate() {
                *slot = (a[i] + b[i] + c[i] + d[i]) * 0.25;
            }
            if srgb {
                encode_srgb_avg(&mut avg);
            }
            write_texel_fmt(&mut out, format, y * dw as usize + x, avg);
        }
    }
    pack_decoded(out, format, dw, dh, 1)
}

/// 2x2 box filter of every layer independently, keeping the array layer count.
#[inline(never)]
pub(super) fn downsample_layers(src: &MipLevel, dw: u32, dh: u32, format: TexFormat) -> TexelData {
    let (sw, sh) = (src.width as usize, src.height as usize);
    let depth = src.depth.max(1) as usize;
    if sw == 0 || sh == 0 {
        return zeroed_for_format(dw, dh, depth as u32, format);
    }
    let src_layer = sw * sh;
    let dst_layer = dw as usize * dh as usize;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if even_u8_box_filter(format, src, dw, dh) {
        if let TexelData::U8(bytes) = &src.data {
            let src_plane = src_layer.saturating_mul(4);
            let needed = src_plane.saturating_mul(depth);
            if bytes.len() >= needed {
                let dst_plane = dst_layer.saturating_mul(4);
                let mut out = zeroed_mip_target(dw, dh, depth as u32, format, &src.data);
                if let TexelData::U8(dst) = &mut out {
                    let dst = Rc::make_mut(dst);
                    for (z, plane) in dst.chunks_exact_mut(dst_plane).enumerate() {
                        let start = z * src_plane;
                        box_filter_rgba8_plane(
                            &bytes[start..start + src_plane],
                            sw,
                            dh as usize,
                            plane,
                        );
                    }
                    return pack_decoded(out, format, dw, dh, depth as u32);
                }
            }
        }
    }
    let mut out = zeroed_mip_target(dw, dh, depth as u32, format, &src.data);
    if format.is_srgb() {
        if let TexelData::U8(bytes) = &src.data {
            if let TexelData::U8(dst) = &mut out {
                let dst = Rc::make_mut(dst);
                let src_needed = src_layer.saturating_mul(depth);
                let dst_needed = dst_layer.saturating_mul(depth);
                let (src_chunks, _) = bytes.as_chunks::<4>();
                let (dst_chunks, _) = dst.as_chunks_mut::<4>();
                if let (Some(src_px), Some(dst_px)) = (
                    src_chunks.get(..src_needed),
                    dst_chunks.get_mut(..dst_needed),
                ) {
                    for z in 0..depth {
                        let src_start = z * src_layer;
                        let dst_start = z * dst_layer;
                        downsample_srgb_u8_plane(
                            &src_px[src_start..src_start + src_layer],
                            sw,
                            sh,
                            &mut dst_px[dst_start..dst_start + dst_layer],
                            dw as usize,
                            dh as usize,
                        );
                    }
                    return pack_decoded(out, format, dw, dh, depth as u32);
                }
            }
        }
    }
    let srgb = format.is_srgb();
    for z in 0..depth {
        for y in 0..dh as usize {
            for x in 0..dw as usize {
                let x0 = (x * 2).min(sw - 1);
                let x1 = (x * 2 + 1).min(sw - 1);
                let y0 = (y * 2).min(sh - 1);
                let y1 = (y * 2 + 1).min(sh - 1);
                let base = z * src_layer;
                let a = read_level_srgb_texel(src, base + y0 * sw + x0);
                let b = read_level_srgb_texel(src, base + y0 * sw + x1);
                let c = read_level_srgb_texel(src, base + y1 * sw + x0);
                let d = read_level_srgb_texel(src, base + y1 * sw + x1);
                let mut avg = [0.0f32; 4];
                for (i, slot) in avg.iter_mut().enumerate() {
                    *slot = (a[i] + b[i] + c[i] + d[i]) * 0.25;
                }
                if srgb {
                    encode_srgb_avg(&mut avg);
                }
                write_texel_fmt(&mut out, format, z * dst_layer + y * dw as usize + x, avg);
            }
        }
    }
    pack_decoded(out, format, dw, dh, depth as u32)
}

/// 2x2x2 box filter across all three axes for a 3D level.
#[inline(never)]
pub(super) fn downsample_3d(
    src: &MipLevel,
    dw: u32,
    dh: u32,
    dd: u32,
    format: TexFormat,
) -> TexelData {
    let (sw, sh) = (src.width as usize, src.height as usize);
    let sd = src.depth.max(1) as usize;
    if sw == 0 || sh == 0 || sd == 0 {
        return zeroed_for_format(dw, dh, dd, format);
    }
    let mut out = zeroed_mip_target(dw, dh, dd, format, &src.data);
    let src_layer = sw * sh;
    let dst_layer = dw as usize * dh as usize;
    if format.is_srgb() {
        if let TexelData::U8(bytes) = &src.data {
            if let TexelData::U8(dst) = &mut out {
                let dst = Rc::make_mut(dst);
                let src_needed = src_layer.saturating_mul(sd);
                let dst_needed = dst_layer.saturating_mul(dd as usize);
                let (src_chunks, _) = bytes.as_chunks::<4>();
                let (dst_chunks, _) = dst.as_chunks_mut::<4>();
                if let (Some(src_px), Some(dst_px)) = (
                    src_chunks.get(..src_needed),
                    dst_chunks.get_mut(..dst_needed),
                ) {
                    downsample_srgb_u8_3d(
                        src_px,
                        sw,
                        sh,
                        sd,
                        dst_px,
                        dw as usize,
                        dh as usize,
                        dd as usize,
                    );
                    return pack_decoded(out, format, dw, dh, dd);
                }
            }
        }
    }
    let srgb = format.is_srgb();
    for z in 0..dd as usize {
        let z0 = (z * 2).min(sd - 1);
        let z1 = (z * 2 + 1).min(sd - 1);
        for y in 0..dh as usize {
            for x in 0..dw as usize {
                let x0 = (x * 2).min(sw - 1);
                let x1 = (x * 2 + 1).min(sw - 1);
                let y0 = (y * 2).min(sh - 1);
                let y1 = (y * 2 + 1).min(sh - 1);
                let mut avg = [0.0f32; 4];
                for dz in [z0, z1] {
                    let base = dz * src_layer;
                    let a = read_level_srgb_texel(src, base + y0 * sw + x0);
                    let b = read_level_srgb_texel(src, base + y0 * sw + x1);
                    let c = read_level_srgb_texel(src, base + y1 * sw + x0);
                    let d = read_level_srgb_texel(src, base + y1 * sw + x1);
                    for (i, slot) in avg.iter_mut().enumerate() {
                        *slot += (a[i] + b[i] + c[i] + d[i]) * 0.125;
                    }
                }
                if srgb {
                    encode_srgb_avg(&mut avg);
                }
                write_texel_fmt(&mut out, format, z * dst_layer + y * dw as usize + x, avg);
            }
        }
    }
    pack_decoded(out, format, dw, dh, dd)
}

pub(super) fn wrap_index(i: i64, size: u32, mode: WrapMode) -> usize {
    if size == 0 {
        return 0;
    }
    let n = size as i64;
    match mode {
        WrapMode::Repeat if size.is_power_of_two() => (i & (n - 1)) as usize,
        WrapMode::Repeat => i.rem_euclid(n) as usize,
        WrapMode::ClampToEdge => i.clamp(0, n - 1) as usize,
        WrapMode::MirroredRepeat => {
            let period = 2 * n;
            let m = i.rem_euclid(period);
            if m < n {
                m as usize
            } else {
                (period - 1 - m) as usize
            }
        }
    }
}

/// `wrap_index` over native `i32` integers; identical results for in-range operands.
#[inline(always)]
pub(super) fn wrap_index_i32(i: i32, size: u32, mode: WrapMode) -> usize {
    debug_assert!(size > 0, "wrap_index_i32 requires a non-zero size");
    let n = size as i32;
    match mode {
        WrapMode::Repeat if size.is_power_of_two() => (i & (n - 1)) as usize,
        WrapMode::Repeat => i.rem_euclid(n) as usize,
        WrapMode::ClampToEdge => i.clamp(0, n - 1) as usize,
        WrapMode::MirroredRepeat => {
            let period = 2 * n;
            let m = i.rem_euclid(period);
            if m < n {
                m as usize
            } else {
                (period - 1 - m) as usize
            }
        }
    }
}

/// Narrows to the `i32` fast path when both operands fit, else falls back to `wrap_index`.
#[inline(always)]
pub(super) fn wrap_index_narrow(i: i64, size: u32, mode: WrapMode) -> usize {
    if size == 0 || size > i32::MAX as u32 / 2 {
        return wrap_index(i, size, mode);
    }
    match i32::try_from(i) {
        Ok(v) => wrap_index_i32(v, size, mode),
        Err(_) => wrap_index(i, size, mode),
    }
}

/// `x - period * floor(x / period)`, the wrap every non-POT axis uses instead of `fmodf`.
/// The two fixups absorb division rounding so the result stays in `[0, period)`, as
/// `f32::rem_euclid` does; non-finite input stays NaN, also like `rem_euclid`.
#[inline(always)]
pub(super) fn wrap_floor(x: f32, period: f32) -> f32 {
    let m = x - (x / period).floor() * period;
    let m = if m < 0.0 { m + period } else { m };
    if m >= period {
        m - period
    } else {
        m
    }
}

/// Continuous-axis mapping returning `(left, right, frac)` tap indices.
#[inline(always)]
pub(super) fn wrap_coord(t: f32, size: u32, mode: WrapMode) -> (usize, usize, f32) {
    let n = size as f32;
    let x = t * n - 0.5;
    if size == 0 || size > i32::MAX as u32 / 2 || x.is_nan() || x.abs() >= 1e9 {
        return wrap_coord_slow(t, size, mode);
    }
    if let WrapMode::MirroredRepeat = mode {
        let period = 2.0 * n;
        let m = wrap_floor(x, period);
        let xm = if m < n { m } else { period - 1.0 - m };
        let fl = xm.floor();
        let frac = xm - fl;
        let i = fl as i32;
        let (a, b) = if size.is_power_of_two() {
            let pmask = (2 * size - 1) as i32;
            let max = (size - 1) as i32;
            let mirror = |p: i32| if p <= max { p } else { pmask - p };
            (mirror(i & pmask), mirror(i.wrapping_add(1) & pmask))
        } else {
            let period_i = (2 * size) as i32;
            let n_i = size as i32;
            let wrap = |v: i32| {
                let r = v % period_i;
                let m = if r < 0 { r + period_i } else { r };
                if m < n_i {
                    m
                } else {
                    period_i - 1 - m
                }
            };
            (wrap(i), wrap(i.wrapping_add(1)))
        };
        return (a as usize, b as usize, frac);
    }
    let fl = x.floor();
    let frac = x - fl;
    let i = fl as i32;
    match mode {
        WrapMode::Repeat if size.is_power_of_two() => {
            let mask = (size - 1) as i32;
            (
                (i & mask) as usize,
                (i.wrapping_add(1) & mask) as usize,
                frac,
            )
        }
        WrapMode::Repeat => {
            let n_i = size as i32;
            let wrap = |v: i32| {
                let r = v % n_i;
                (if r < 0 { r + n_i } else { r }) as usize
            };
            (wrap(i), wrap(i.wrapping_add(1)), frac)
        }
        WrapMode::ClampToEdge => {
            let max = (size - 1) as i32;
            (
                i.max(0).min(max) as usize,
                i.wrapping_add(1).max(0).min(max) as usize,
                frac,
            )
        }
        WrapMode::MirroredRepeat => unreachable!(),
    }
}

/// Exact [`wrap_coord`] for zero-sized axes and coordinates past the `i32` range.
#[cold]
#[inline(never)]
pub(super) fn wrap_coord_slow(t: f32, size: u32, mode: WrapMode) -> (usize, usize, f32) {
    wrap_coord_exact(t, size, mode)
}

/// Exact scalar axis mapping used when the fast `i32` path cannot apply.
pub(super) fn wrap_coord_exact(t: f32, size: u32, mode: WrapMode) -> (usize, usize, f32) {
    let n = size as f32;
    let x = t * n - 0.5;
    match mode {
        WrapMode::MirroredRepeat => {
            let period = 2.0 * n;
            let m = wrap_floor(x, period);
            let xm = if m < n { m } else { period - 1.0 - m };
            let i0 = xm.floor();
            let frac = xm - i0;
            let i0 = i0 as i64;
            (
                wrap_index_narrow(i0, size, mode),
                wrap_index_narrow(i0.wrapping_add(1), size, mode),
                frac,
            )
        }
        _ => {
            let i0 = x.floor();
            let frac = x - i0;
            let i0 = i0 as i64;
            (
                wrap_index_narrow(i0, size, mode),
                wrap_index_narrow(i0.wrapping_add(1), size, mode),
                frac,
            )
        }
    }
}

/// One axis' wrap mode resolved once per quad, so each tap skips the mode dispatch.
#[derive(Clone, Copy)]
pub(super) enum AxisWrap {
    /// Power-of-two repeat, holding `size - 1`: the tap is `i & mask`.
    PotRepeat(i32),
    /// Clamp to edge, holding `size - 1`: the tap is `i.clamp(0, max)`.
    Clamp(i32),
    /// Non-power-of-two repeat, holding `size`: the tap is `i.rem_euclid(size)`.
    NpotRepeat(i32),
    /// Mirrored repeat, holding `size`: mirrors in floats, so it keeps `wrap_coord`.
    Mirror(i32),
}

impl AxisWrap {
    #[inline(always)]
    pub(super) fn mode(self) -> WrapMode {
        match self {
            Self::PotRepeat(_) | Self::NpotRepeat(_) => WrapMode::Repeat,
            Self::Clamp(_) => WrapMode::ClampToEdge,
            Self::Mirror(_) => WrapMode::MirroredRepeat,
        }
    }
}

/// Resolves `mode` for a `size`-texel axis once per quad; `size` is at most `MAX_TEXTURE_DIM`.
#[inline(always)]
pub(super) fn axis_wrap(size: u32, mode: WrapMode) -> AxisWrap {
    let last = size.saturating_sub(1) as i32;
    match mode {
        WrapMode::Repeat if size.is_power_of_two() => AxisWrap::PotRepeat(last),
        WrapMode::Repeat => AxisWrap::NpotRepeat(last + 1),
        WrapMode::ClampToEdge => AxisWrap::Clamp(last),
        WrapMode::MirroredRepeat => AxisWrap::Mirror(last + 1),
    }
}

/// Bilinear tap pair and fraction for one axis, with no `i64` and no mode re-dispatch.
#[inline(always)]
pub(super) fn axis_taps(wrap: AxisWrap, t: f32, size: u32) -> (usize, usize, f32) {
    let x = t * size as f32 - 0.5;
    let floor = x.floor();
    let frac = x - floor;
    let i0 = floor as i32;
    let i1 = i0.wrapping_add(1);
    // NaN, infinities and coordinates past `i32` keep the exact scalar mapping.
    let fast = x.abs() < 1e9;
    match wrap {
        AxisWrap::PotRepeat(mask) if fast => ((i0 & mask) as usize, (i1 & mask) as usize, frac),
        AxisWrap::Clamp(max) if fast => {
            (i0.clamp(0, max) as usize, i1.clamp(0, max) as usize, frac)
        }
        AxisWrap::NpotRepeat(n) if fast => {
            (i0.rem_euclid(n) as usize, i1.rem_euclid(n) as usize, frac)
        }
        AxisWrap::Mirror(n) => wrap_coord(t, n as u32, WrapMode::MirroredRepeat),
        _ => wrap_coord(t, size, wrap.mode()),
    }
}

/// Nearest tap index for one axis, with no `i64` and no mode re-dispatch.
#[inline(always)]
pub(super) fn nearest_tap(wrap: AxisWrap, t: f32, size: u32) -> usize {
    let x = t * size as f32;
    let floor = x.floor();
    let i0 = floor as i32;
    let fast = x.abs() < 1e9;
    match wrap {
        AxisWrap::PotRepeat(mask) if fast => (i0 & mask) as usize,
        AxisWrap::Clamp(max) if fast => i0.clamp(0, max) as usize,
        AxisWrap::NpotRepeat(n) if fast => i0.rem_euclid(n) as usize,
        AxisWrap::Mirror(n) => wrap_index_narrow(floor as i64, n as u32, WrapMode::MirroredRepeat),
        _ => wrap_index_narrow(floor as i64, size, wrap.mode()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scalar_downsample(src: &MipLevel, dw: u32, dh: u32, format: TexFormat) -> TexelData {
        let sw = src.width as usize;
        let sh = src.height as usize;
        if sw == 0 || sh == 0 {
            return zeroed_for_format(dw, dh, 1, format);
        }
        let mut out = zeroed_mip_target(dw, dh, 1, format, &src.data);
        let srgb = format.is_srgb();
        for y in 0..dh as usize {
            for x in 0..dw as usize {
                let x0 = (x * 2).min(sw - 1);
                let x1 = (x * 2 + 1).min(sw - 1);
                let y0 = (y * 2).min(sh - 1);
                let y1 = (y * 2 + 1).min(sh - 1);
                let a = read_level_srgb_texel(src, y0 * sw + x0);
                let b = read_level_srgb_texel(src, y0 * sw + x1);
                let c = read_level_srgb_texel(src, y1 * sw + x0);
                let d = read_level_srgb_texel(src, y1 * sw + x1);
                let mut avg = [0.0f32; 4];
                for (i, slot) in avg.iter_mut().enumerate() {
                    *slot = (a[i] + b[i] + c[i] + d[i]) * 0.25;
                }
                if srgb {
                    encode_srgb_avg(&mut avg);
                }
                write_texel_fmt(&mut out, format, y * dw as usize + x, avg);
            }
        }
        pack_decoded(out, format, dw, dh, 1)
    }

    fn scalar_downsample_layers(src: &MipLevel, dw: u32, dh: u32, format: TexFormat) -> TexelData {
        let (sw, sh) = (src.width as usize, src.height as usize);
        let depth = src.depth.max(1) as usize;
        let mut out = zeroed_mip_target(dw, dh, depth as u32, format, &src.data);
        let src_layer = sw * sh;
        let dst_layer = dw as usize * dh as usize;
        for z in 0..depth {
            for y in 0..dh as usize {
                for x in 0..dw as usize {
                    let x0 = (x * 2).min(sw - 1);
                    let x1 = (x * 2 + 1).min(sw - 1);
                    let y0 = (y * 2).min(sh - 1);
                    let y1 = (y * 2 + 1).min(sh - 1);
                    let base = z * src_layer;
                    let a = read_level_srgb_texel(src, base + y0 * sw + x0);
                    let b = read_level_srgb_texel(src, base + y0 * sw + x1);
                    let c = read_level_srgb_texel(src, base + y1 * sw + x0);
                    let d = read_level_srgb_texel(src, base + y1 * sw + x1);
                    let mut avg = [0.0f32; 4];
                    for (i, slot) in avg.iter_mut().enumerate() {
                        *slot = (a[i] + b[i] + c[i] + d[i]) * 0.25;
                    }
                    if format.is_srgb() {
                        encode_srgb_avg(&mut avg);
                    }
                    write_texel_fmt(&mut out, format, z * dst_layer + y * dw as usize + x, avg);
                }
            }
        }
        pack_decoded(out, format, dw, dh, depth as u32)
    }

    fn patterned_rgba(w: u32, h: u32) -> Vec<u8> {
        let mut bytes = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let base = x.wrapping_mul(37).wrapping_add(y.wrapping_mul(91));
                for c in 0..4u32 {
                    let v = match (x, y, c) {
                        (0, 0, 0) => 0,
                        (1, 0, 0) => 255,
                        (0, 1, 0) => 255,
                        (1, 1, 0) => 0,
                        (0, 0, 1) => 255,
                        (1, 0, 1) => 254,
                        (0, 1, 1) => 0,
                        (1, 1, 1) => 1,
                        _ => ((base + c * 17 + (x ^ y) * 5 + 3) & 255) as u8,
                    };
                    bytes.push(v);
                }
            }
        }
        bytes
    }

    fn u8_level(w: u32, h: u32, format: TexFormat, bytes: Vec<u8>) -> MipLevel {
        MipLevel {
            width: w,
            height: h,
            depth: 1,
            format,
            data: TexelData::U8(Rc::new(bytes)),
            y_flipped: false,
            gl_internal_format: 0,
            gl_type: 0,
        }
    }

    fn assert_same(got: &TexelData, want: &TexelData, label: &str) {
        match (got, want) {
            (TexelData::U8(a), TexelData::U8(b)) => assert_eq!(a, b, "{label}"),
            (TexelData::Rgb8(a), TexelData::Rgb8(b)) => assert_eq!(a, b, "{label}"),
            (TexelData::F16(a), TexelData::F16(b)) => assert_eq!(a, b, "{label}"),
            (TexelData::F32(a), TexelData::F32(b)) => {
                let ab: Vec<u32> = a.iter().map(|v| v.to_bits()).collect();
                let bb: Vec<u32> = b.iter().map(|v| v.to_bits()).collect();
                assert_eq!(ab, bb, "{label}");
            }
            (TexelData::R32F(a), TexelData::R32F(b)) => {
                let ab: Vec<u32> = a.iter().map(|v| v.to_bits()).collect();
                let bb: Vec<u32> = b.iter().map(|v| v.to_bits()).collect();
                assert_eq!(ab, bb, "{label}");
            }
            (TexelData::Rg32F(a), TexelData::Rg32F(b)) => {
                let ab: Vec<u32> = a.iter().map(|v| v.to_bits()).collect();
                let bb: Vec<u32> = b.iter().map(|v| v.to_bits()).collect();
                assert_eq!(ab, bb, "{label}");
            }
            _ => panic!("unexpected texel storage for {label}"),
        }
    }

    #[test]
    fn even_rgba8_downsample_matches_scalar() {
        for (w, h) in [(2, 2), (4, 4), (8, 4), (64, 64), (256, 256)] {
            let src = u8_level(w, h, TexFormat::Rgba8, patterned_rgba(w, h));
            let (dw, dh) = (w / 2, h / 2);
            let got = downsample(&src, dw, dh, TexFormat::Rgba8);
            let want = scalar_downsample(&src, dw, dh, TexFormat::Rgba8);
            assert_same(&got, &want, &format!("rgba8 {w}x{h}"));
        }
    }

    #[test]
    fn npot_downsample_falls_back_like_scalar() {
        for (w, h, dw, dh) in [(17, 13, 8, 6), (17, 12, 8, 6), (16, 13, 8, 6), (5, 3, 2, 1)] {
            let src = u8_level(w, h, TexFormat::Rgba8, patterned_rgba(w, h));
            let got = downsample(&src, dw, dh, TexFormat::Rgba8);
            let want = scalar_downsample(&src, dw, dh, TexFormat::Rgba8);
            assert_same(&got, &want, &format!("npot {w}x{h}"));
        }
    }

    #[test]
    fn srgb_downsample_matches_scalar_without_lut() {
        for (w, h) in [(2, 2), (4, 4), (64, 64)] {
            let src = u8_level(w, h, TexFormat::Srgb8Alpha8, patterned_rgba(w, h));
            let (dw, dh) = (w / 2, h / 2);
            let got = downsample(&src, dw, dh, TexFormat::Srgb8Alpha8);
            let want = scalar_downsample(&src, dw, dh, TexFormat::Srgb8Alpha8);
            assert_same(&got, &want, &format!("srgb {w}x{h}"));
        }
        // Negative control: sRGB averages in linear space, so 1/4 red encodes to 137,
        // not the raw-byte average 64.
        let src = u8_level(
            2,
            2,
            TexFormat::Srgb8Alpha8,
            vec![255, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255],
        );
        let got = downsample(&src, 1, 1, TexFormat::Srgb8Alpha8);
        let TexelData::U8(bytes) = got else {
            panic!("expected U8 sRGB mip");
        };
        assert_eq!(bytes.as_slice(), &[137, 0, 0, 255]);
        assert_ne!(bytes[0], 64, "raw sRGB-byte averaging would give 64");
        // Alpha stays linear: averaging 1.0 and three 0.0 alphas gives byte 64.
        let alpha = u8_level(
            2,
            2,
            TexFormat::Srgb8Alpha8,
            vec![255, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        );
        let got = downsample(&alpha, 1, 1, TexFormat::Srgb8Alpha8);
        let TexelData::U8(bytes) = got else {
            panic!("expected U8 sRGB mip");
        };
        assert_eq!(bytes.as_slice(), &[137, 0, 0, 64]);
    }

    #[test]
    fn even_rgba8_layers_downsample_matches_scalar() {
        let (w, h, depth) = (4, 4, 2);
        let mut bytes = patterned_rgba(w, h);
        let layer = patterned_rgba(w, h);
        bytes.extend(layer.into_iter().map(|b| b.wrapping_add(37)));
        let mut src = u8_level(w, h, TexFormat::Rgba8, bytes);
        src.depth = depth;
        let got = downsample_layers(&src, 2, 2, TexFormat::Rgba8);
        let want = scalar_downsample_layers(&src, 2, 2, TexFormat::Rgba8);
        assert_same(&got, &want, "rgba8 layers");
    }

    #[test]
    fn srgb_layers_downsample_matches_scalar() {
        let (w, h, depth) = (4, 4, 2);
        let mut bytes = patterned_rgba(w, h);
        let layer = patterned_rgba(w, h);
        bytes.extend(layer.into_iter().map(|b| b.wrapping_add(37)));
        for format in [TexFormat::Srgb8Alpha8, TexFormat::Srgb8] {
            let mut src = u8_level(w, h, format, bytes.clone());
            src.depth = depth;
            let got = downsample_layers(&src, 2, 2, format);
            let want = scalar_downsample_layers(&src, 2, 2, format);
            assert_same(&got, &want, &format!("srgb layers {format:?}"));
        }
    }

    #[test]
    fn float_downsample_matches_scalar() {
        let f32_src = MipLevel {
            width: 4,
            height: 4,
            depth: 1,
            format: TexFormat::Rgba32F,
            data: TexelData::F32(Rc::new((0..64).map(|i| ((i % 17) as f32) / 16.0).collect())),
            y_flipped: false,
            gl_internal_format: 0,
            gl_type: 0,
        };
        let got = downsample(&f32_src, 2, 2, TexFormat::Rgba32F);
        let want = scalar_downsample(&f32_src, 2, 2, TexFormat::Rgba32F);
        assert_same(&got, &want, "rgba32f");

        let f16_src = MipLevel {
            width: 4,
            height: 4,
            depth: 1,
            format: TexFormat::Rgba16F,
            data: TexelData::F16(Rc::new((0..64).map(|i| (i * 257) as u16).collect())),
            y_flipped: false,
            gl_internal_format: 0,
            gl_type: 0,
        };
        let got = downsample(&f16_src, 2, 2, TexFormat::Rgba16F);
        let want = scalar_downsample(&f16_src, 2, 2, TexFormat::Rgba16F);
        assert_same(&got, &want, "rgba16f");
    }
}
