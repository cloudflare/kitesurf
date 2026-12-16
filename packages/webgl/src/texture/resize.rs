// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

pub(super) fn blit(
    dst: &mut TexelData,
    dst_width: u32,
    src: &TexelData,
    src_width: u32,
    origin: (u32, u32),
    size: (u32, u32),
) {
    let (x0, y0) = origin;
    let (w, h) = size;
    if w == 0 || h == 0 {
        return;
    }
    // Plain RGBA8-to-RGBA8 copies are row moves; the scalar path handles short buffers.
    if let (TexelData::U8(dst_bytes), TexelData::U8(src_bytes)) = (&mut *dst, src) {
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
            for row in 0..h as usize {
                let src_start = row * sw * 4;
                let dst_start = ((y0 as usize + row) * dw + x0 as usize) * 4;
                dst_bytes[dst_start..dst_start + row_bytes]
                    .copy_from_slice(&src_bytes[src_start..src_start + row_bytes]);
            }
            return;
        }
    }
    for row in 0..h as usize {
        for col in 0..w as usize {
            let rgba = read_texel(src, row * src_width as usize + col);
            let index = (y0 as usize + row) * dst_width as usize + x0 as usize + col;
            write_texel(dst, index, rgba);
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
    if format == TexFormat::Rgba16F {
        let texels = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(depth.max(1) as usize);
        return TexelData::F16(vec![0; texels * 4]);
    }
    zeroed_texels_depth(width, height, depth, src.stores_float())
}

#[inline(never)]
pub(super) fn downsample(src: &MipLevel, dw: u32, dh: u32, format: TexFormat) -> TexelData {
    let sw = src.width as usize;
    let sh = src.height as usize;
    if sw == 0 || sh == 0 {
        return zeroed_for_format(dw, dh, 1, format);
    }
    let mut out = zeroed_mip_target(dw, dh, 1, format, &src.data);
    for y in 0..dh as usize {
        for x in 0..dw as usize {
            let x0 = (x * 2).min(sw - 1);
            let x1 = (x * 2 + 1).min(sw - 1);
            let y0 = (y * 2).min(sh - 1);
            let y1 = (y * 2 + 1).min(sh - 1);
            let a = read_level_texel(src, y0 * sw + x0);
            let b = read_level_texel(src, y0 * sw + x1);
            let c = read_level_texel(src, y1 * sw + x0);
            let d = read_level_texel(src, y1 * sw + x1);
            let mut avg = [0.0f32; 4];
            for (i, slot) in avg.iter_mut().enumerate() {
                *slot = (a[i] + b[i] + c[i] + d[i]) * 0.25;
            }
            write_texel(&mut out, y * dw as usize + x, avg);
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
                let a = read_level_texel(src, base + y0 * sw + x0);
                let b = read_level_texel(src, base + y0 * sw + x1);
                let c = read_level_texel(src, base + y1 * sw + x0);
                let d = read_level_texel(src, base + y1 * sw + x1);
                let mut avg = [0.0f32; 4];
                for (i, slot) in avg.iter_mut().enumerate() {
                    *slot = (a[i] + b[i] + c[i] + d[i]) * 0.25;
                }
                write_texel(&mut out, z * dst_layer + y * dw as usize + x, avg);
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
                    let a = read_level_texel(src, base + y0 * sw + x0);
                    let b = read_level_texel(src, base + y0 * sw + x1);
                    let c = read_level_texel(src, base + y1 * sw + x0);
                    let d = read_level_texel(src, base + y1 * sw + x1);
                    for (i, slot) in avg.iter_mut().enumerate() {
                        *slot += (a[i] + b[i] + c[i] + d[i]) * 0.125;
                    }
                }
                write_texel(&mut out, z * dst_layer + y * dw as usize + x, avg);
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
