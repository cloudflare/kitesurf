// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Attribute and uniform data conversion, half-float helpers, and lane fetches.

use super::prelude::*;

pub(super) fn type_size(ty: u32) -> Option<usize> {
    match ty {
        constants::BYTE | constants::UNSIGNED_BYTE => Some(1),
        constants::SHORT | constants::UNSIGNED_SHORT | constants::HALF_FLOAT => Some(2),
        constants::INT
        | constants::UNSIGNED_INT
        | constants::FLOAT
        | constants::INT_2_10_10_10_REV
        | constants::UNSIGNED_INT_2_10_10_10_REV => Some(4),
        _ => None,
    }
}

/// Matrix attribute column count (`1` for non-matrix types).
pub(super) fn attribute_columns(ty: GlType) -> usize {
    match ty {
        GlType::Mat2 | GlType::Mat2x3 | GlType::Mat2x4 => 2,
        GlType::Mat3 | GlType::Mat3x2 | GlType::Mat3x4 => 3,
        GlType::Mat4 | GlType::Mat4x2 | GlType::Mat4x3 => 4,
        _ => 1,
    }
}

/// f32 slots one uniform value (or one block-array element) occupies in its buffer.
pub(super) fn uniform_block_stride(uniform: &link::LinkedUniform) -> usize {
    let scalar = uniform.ty.scalar_count();
    if !uniform.is_std140 {
        return scalar;
    }
    let cols = attribute_columns(uniform.ty);
    // std140 pads every matrix vector to four floats; row-major matrices store rows as vectors.
    let element = if cols > 1 {
        let rows = scalar / cols;
        let vectors = if uniform.is_row_major { rows } else { cols };
        vectors * 4
    } else {
        scalar
    };
    if uniform.array_stride > 0 {
        uniform.array_stride as usize
    } else if uniform.array_len > 1 {
        element.div_ceil(4) * 4
    } else {
        element
    }
}

pub(super) fn read_u16(data: &[u8], base: usize) -> Option<u16> {
    let bytes = data.get(base..base.saturating_add(2))?;
    Some(u16::from_le_bytes([bytes[0], bytes[1]]))
}

pub(super) fn read_i16(data: &[u8], base: usize) -> Option<i16> {
    read_u16(data, base).map(|v| v as i16)
}

pub(super) fn read_u32(data: &[u8], base: usize) -> Option<u32> {
    let bytes = data.get(base..base.saturating_add(4))?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

pub(super) fn read_i32(data: &[u8], base: usize) -> Option<i32> {
    read_u32(data, base).map(|v| v as i32)
}

pub(super) fn read_f32(bytes: Option<&[u8]>) -> f32 {
    match bytes {
        Some(bytes) if bytes.len() == 4 => {
            f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
        }
        _ => 0.0,
    }
}

/// Decodes one 32-bit uniform-block lane into the VM's uniform slot encoding.
pub(super) fn read_ubo_lane(bytes: Option<&[u8]>, kind: UboLaneKind) -> f32 {
    let Some(bytes) = bytes.filter(|bytes| bytes.len() == 4) else {
        return 0.0;
    };
    let word = [bytes[0], bytes[1], bytes[2], bytes[3]];
    match kind {
        UboLaneKind::Float => f32::from_le_bytes(word),
        UboLaneKind::Int | UboLaneKind::Uint => f32::from_bits(u32::from_le_bytes(word)),
        UboLaneKind::Bool => bool_lane(if u32::from_le_bytes(word) != 0 {
            1.0
        } else {
            0.0
        }),
    }
}

pub(super) fn f16_to_f32(bits: u16) -> f32 {
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = (bits >> 10) & 0x1F;
    let mantissa = bits & 0x03FF;
    let magnitude = match exponent {
        0 => (mantissa as f32) * 2f32.powi(-24),
        31 => {
            if mantissa == 0 {
                f32::INFINITY
            } else {
                f32::NAN
            }
        }
        _ => (1.0 + mantissa as f32 / 1024.0) * 2f32.powi(exponent as i32 - 15),
    };
    sign * magnitude
}

/// Encodes `src` floats as little-endian binary16 bytes in `out` (2 bytes per float).
pub(super) fn f32_to_f16_slice(src: &[f32], out: &mut [u8]) {
    let count = src.len().min(out.len() / 2);
    let mut index = 0usize;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        const F16_FAST_MIN: f32 = f32::from_bits(0x3880_0000);
        const F16_FAST_MAX: f32 = f32::from_bits(0x477f_f000);
        const F16_FAST_ROUND_BIAS: i32 = 0x0fff - 0x3800_0000;
        while index + 4 <= count {
            let bits = f32x4(src[index], src[index + 1], src[index + 2], src[index + 3]);
            let abs = v128_and(bits, i32x4_splat(0x7fff_ffff));
            let normal = v128_and(
                f32x4_ge(abs, f32x4_splat(F16_FAST_MIN)),
                f32x4_lt(abs, f32x4_splat(F16_FAST_MAX)),
            );
            let valid = v128_or(normal, i32x4_eq(abs, i32x4_splat(0)));
            if i8x16_bitmask(valid) == 0xffff {
                let sign = i32x4_shl(u32x4_shr(bits, 31), 15);
                let round_bit = u32x4_shr(i32x4_shl(abs, 18), 31);
                let rounded =
                    i32x4_add(i32x4_add(abs, i32x4_splat(F16_FAST_ROUND_BIAS)), round_bit);
                let half = v128_or(sign, v128_and(u32x4_shr(rounded, 13), normal));
                let packed = u16x8_narrow_i32x4(half, half);
                let lo = i64x2_extract_lane::<0>(packed) as u64;
                out[index * 2..index * 2 + 8].copy_from_slice(&lo.to_le_bytes());
            } else {
                for lane in 0..4 {
                    let half = crate::texture::f32_to_f16(src[index + lane]);
                    let at = (index + lane) * 2;
                    out[at..at + 2].copy_from_slice(&half.to_le_bytes());
                }
            }
            index += 4;
        }
    }
    while index < count {
        let half = crate::texture::f32_to_f16(src[index]);
        let at = index * 2;
        out[at..at + 2].copy_from_slice(&half.to_le_bytes());
        index += 1;
    }
}

/// Decodes binary16 bit patterns in `src` to f32 values in `out`.
#[allow(dead_code)]
pub(super) fn f16_to_f32_slice(src: &[u16], out: &mut [f32]) {
    let count = src.len().min(out.len());
    let mut index = 0usize;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        while index + 4 <= count {
            let raw = u64::from(src[index])
                | (u64::from(src[index + 1]) << 16)
                | (u64::from(src[index + 2]) << 32)
                | (u64::from(src[index + 3]) << 48);
            let lanes = u32x4_extend_low_u16x8(i64x2(raw as i64, 0));
            let abs = v128_and(lanes, i32x4_splat(0x7fff));
            let exp = u32x4_shr(abs, 10);
            let zero = i32x4_splat(0);
            let is_zero = i32x4_eq(abs, zero);
            let valid = v128_or(
                v128_and(i32x4_ne(exp, zero), i32x4_lt(exp, i32x4_splat(31))),
                is_zero,
            );
            if i8x16_bitmask(valid) == 0xffff {
                let sign = i32x4_shl(v128_and(lanes, i32x4_splat(0x8000)), 16);
                let normal = v128_or(
                    sign,
                    i32x4_add(i32x4_shl(abs, 13), i32x4_splat(0x3800_0000)),
                );
                let result = v128_bitselect(sign, normal, is_zero);
                let lo = i64x2_extract_lane::<0>(result) as u64;
                let hi = i64x2_extract_lane::<1>(result) as u64;
                out[index] = f32::from_bits(lo as u32);
                out[index + 1] = f32::from_bits((lo >> 32) as u32);
                out[index + 2] = f32::from_bits(hi as u32);
                out[index + 3] = f32::from_bits((hi >> 32) as u32);
            } else {
                for lane in 0..4 {
                    out[index + lane] = crate::texture::f16_to_f32(src[index + lane]);
                }
            }
            index += 4;
        }
    }
    while index < count {
        out[index] = crate::texture::f16_to_f32(src[index]);
        index += 1;
    }
}

/// One integer attribute component: raw lane bits for exact integer inputs, otherwise the
/// normalized or plain float value.
fn integer_component(value: i64, denom: f32, normalized: bool, exact_integer: bool) -> f32 {
    if exact_integer {
        return f32::from_bits(value as u32);
    }
    if normalized {
        return (value as f32 / denom).max(-1.0);
    }
    value as f32
}

pub(super) fn read_attrib_component(
    data: &[u8],
    base: usize,
    ty: u32,
    normalized: bool,
    exact_integer: bool,
) -> f32 {
    let integer =
        |value: i64, denom: f32| integer_component(value, denom, normalized, exact_integer);
    match ty {
        constants::BYTE => integer(i64::from(data.get(base).map_or(0, |&b| b as i8)), 127.0),
        constants::UNSIGNED_BYTE => integer(i64::from(data.get(base).map_or(0, |&b| b)), 255.0),
        constants::SHORT => integer(i64::from(read_i16(data, base).unwrap_or(0)), 32767.0),
        constants::UNSIGNED_SHORT => integer(i64::from(read_u16(data, base).unwrap_or(0)), 65535.0),
        constants::INT => read_i32(data, base).map_or(0.0, |value| {
            if exact_integer {
                f32::from_bits(value as u32)
            } else {
                value as f32
            }
        }),
        constants::UNSIGNED_INT => read_u32(data, base).map_or(0.0, |value| {
            if exact_integer {
                f32::from_bits(value)
            } else {
                value as f32
            }
        }),
        constants::HALF_FLOAT => read_u16(data, base).map_or(0.0, f16_to_f32),
        constants::FLOAT => read_f32(data.get(base..base.saturating_add(4))),
        _ => 0.0,
    }
}

/// Reads one lane of a packed `2_10_10_10_REV` vertex attribute.
pub(super) fn read_packed_attrib_component(
    data: &[u8],
    base: usize,
    ty: u32,
    comp: usize,
    normalized: bool,
) -> f32 {
    let Some(word) = read_u32(data, base) else {
        return 0.0;
    };
    let (bits, shift) = if comp == 3 {
        (2u32, 30u32)
    } else {
        (10, 10 * comp as u32)
    };
    let raw = (word >> shift) & ((1u32 << bits) - 1);
    if ty != constants::INT_2_10_10_10_REV {
        if normalized {
            let denom = if bits == 2 { 3.0 } else { 1023.0 };
            return raw as f32 / denom;
        }
        return raw as f32;
    }
    let value = if raw & (1u32 << (bits - 1)) != 0 {
        raw as i32 - (1i32 << bits)
    } else {
        raw as i32
    };
    if normalized {
        let denom = if bits == 2 { 1.0 } else { 511.0 };
        return (value as f32 / denom).clamp(-1.0, 1.0);
    }
    value as f32
}

/// Reads `N` tightly packed `f32` values; out-of-bounds reads are `0.0` like
/// `read_attrib_component`.
fn read_floats_n<const N: usize>(data: &[u8], base: usize) -> [f32; N] {
    let mut out = [0.0f32; N];
    if let Some(bytes) = data.get(base..base.saturating_add(N * 4)) {
        for (slot, word) in out.iter_mut().zip(bytes.as_chunks::<4>().0) {
            *slot = f32::from_le_bytes(*word);
        }
        return out;
    }
    for (index, slot) in out.iter_mut().enumerate() {
        let at = base.saturating_add(index * 4);
        *slot = read_f32(data.get(at..at.saturating_add(4)));
    }
    out
}

/// Mutable view of one attribute slot's four 16-lane input vectors.
#[inline]
pub(super) fn input_quad_mut(
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
    slot: usize,
) -> Option<&mut [Lane16; 4]> {
    inputs
        .get_mut(slot..slot.saturating_add(4))?
        .try_into()
        .ok()
}

/// Reads one float element as four components, filling WebGL defaults for missing components.
#[inline(never)]
pub(super) fn read_float_element(
    attrib: &ResolvedAttrib,
    data: &[u8],
    base: usize,
) -> (f32, f32, f32, f32) {
    match attrib.size {
        1 => (read_floats_n::<1>(data, base)[0], 0.0, 0.0, 1.0),
        2 => {
            let value = read_floats_n::<2>(data, base);
            (value[0], value[1], 0.0, 1.0)
        }
        3 => {
            let value = read_floats_n::<3>(data, base);
            (value[0], value[1], value[2], 1.0)
        }
        _ => {
            let value = read_floats_n::<4>(data, base);
            (value[0], value[1], value[2], value[3])
        }
    }
}

/// Reads one 4-byte-aligned float element, or `None` when unaligned or out of bounds.
#[inline(always)]
pub(super) fn read_float_element_aligned(
    attrib: &ResolvedAttrib,
    floats: &[[u8; 4]],
    base: usize,
) -> Option<(f32, f32, f32, f32)> {
    if base & 3 != 0 {
        return None;
    }
    let size = attrib.size.clamp(1, 4);
    let start = base >> 2;
    let mut value = [0.0f32; 4];
    for (slot, word) in value.iter_mut().zip(floats.get(start..start + size)?) {
        *slot = f32::from_le_bytes(*word);
    }
    let w = if size < 4 { 1.0 } else { value[3] };
    Some((value[0], value[1], value[2], w))
}

/// Reads one float element from an aligned slice, falling back to the byte-wise path.
#[inline(always)]
pub(super) fn read_float_element_fast(
    attrib: &ResolvedAttrib,
    data: &[u8],
    base: usize,
) -> (f32, f32, f32, f32) {
    if attrib.offset & 3 == 0 && attrib.stride & 3 == 0 {
        let (floats, _) = data.as_chunks::<4>();
        if let Some(value) = read_float_element_aligned(attrib, floats, base) {
            return value;
        }
    }
    read_float_element(attrib, data, base)
}

/// Splats one 4-component value into all 16 lanes of `quad`.
#[inline(always)]
fn splat_quad(quad: &mut [Lane16; 4], value: (f32, f32, f32, f32)) {
    quad[0] = Lane16::splat_f32(value.0);
    quad[1] = Lane16::splat_f32(value.1);
    quad[2] = Lane16::splat_f32(value.2);
    quad[3] = Lane16::splat_f32(value.3);
}

/// Byte-wise fallback of `write_float_element` for unaligned or short elements.
#[inline(never)]
pub(super) fn write_float_element_slow(
    attrib: &ResolvedAttrib,
    data: &[u8],
    base: usize,
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    let value = read_float_element(attrib, data, base);
    if let Some(quad) = input_quad_mut(inputs, attrib.slot) {
        splat_quad(quad, value);
    }
}

/// Splats one float element, used when every lane shares the same instance element.
pub(super) fn write_float_element(
    attrib: &ResolvedAttrib,
    data: &[u8],
    base: usize,
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    if attrib.offset & 3 == 0 && attrib.stride & 3 == 0 {
        let (floats, _) = data.as_chunks::<4>();
        if let Some(value) = read_float_element_aligned(attrib, floats, base) {
            if let Some(quad) = input_quad_mut(inputs, attrib.slot) {
                splat_quad(quad, value);
            }
            return;
        }
    }
    write_float_element_slow(attrib, data, base, inputs);
}

/// Reads one `size`-component element from aligned words, zero-filling a short slice.
#[inline(always)]
fn read_elem(words: &[[u8; 4]], at: usize, size: usize) -> [f32; 4] {
    let mut out = [0.0f32; 4];
    let Some(chunk) = words.get(at..at + size) else {
        return out;
    };
    for (slot, word) in out.iter_mut().zip(chunk) {
        *slot = f32::from_le_bytes(*word);
    }
    out
}

/// Fills the first `size` quads from the per-lane word bases; missing components keep the
/// zero fill and the caller splats the WebGL defaults for the unwritten quads.
#[inline(never)]
fn fill_lane_quads(size: usize, words: &[[u8; 4]], bases: &[usize; 16], quad: &mut [Lane16; 4]) {
    let mut q = 0;
    while q < 4 {
        let lane = q * 4;
        let mut rows = [Lane4::zero(); 4];
        for (offset, row) in rows.iter_mut().enumerate() {
            let Some(&at) = bases.get(lane + offset) else {
                return;
            };
            let Some(chunk) = words.get(at..at + size) else {
                return;
            };
            let mut value = [0.0f32; 4];
            for (slot, word) in value.iter_mut().zip(chunk) {
                *slot = f32::from_le_bytes(*word);
            }
            *row = Lane4::from_f32s(value[0], value[1], value[2], value[3]);
        }
        let rows = Lane4::transpose4(rows);
        for (column, row) in quad.iter_mut().zip(rows).take(size) {
            column.0[q] = row;
        }
        q += 1;
    }
}

/// Splats the WebGL defaults for the components `size` leaves unwritten.
#[inline(always)]
fn fill_quad_defaults(size: usize, quad: &mut [Lane16; 4]) {
    if size < 4 {
        quad[3] = Lane16::splat_f32(1.0);
    }
    if size < 3 {
        quad[2] = Lane16::splat_f32(0.0);
    }
    if size < 2 {
        quad[1] = Lane16::splat_f32(0.0);
    }
}

/// Reads two 8-lane runs of fixed stride from validated spans, filling quads 0-1 from `start0`
/// and quads 2-3 from `start1`, with constant offsets so every access is bounds-check-free.
#[inline(never)]
fn fill_strided_halves<const STEP: usize, const SIZE: usize, const LEN: usize>(
    floats: &[[u8; 4]],
    start0: usize,
    start1: usize,
    quad: &mut [Lane16; 4],
) -> bool {
    let Some(span0) = floats.get(start0..start0 + LEN) else {
        return false;
    };
    let Some(span1) = floats.get(start1..start1 + LEN) else {
        return false;
    };
    let (chunks0, _) = span0.as_chunks::<LEN>();
    let (chunks1, _) = span1.as_chunks::<LEN>();
    let Some(w0) = chunks0.first() else {
        return false;
    };
    let Some(w1) = chunks1.first() else {
        return false;
    };
    macro_rules! lane4 {
        ($w:ident, $q:literal, $comp:literal) => {
            Lane4::from_f32s(
                f32::from_le_bytes($w[($q * 4) * STEP + $comp]),
                f32::from_le_bytes($w[($q * 4 + 1) * STEP + $comp]),
                f32::from_le_bytes($w[($q * 4 + 2) * STEP + $comp]),
                f32::from_le_bytes($w[($q * 4 + 3) * STEP + $comp]),
            )
        };
    }
    macro_rules! set_col {
        ($col:literal, $comp:literal) => {
            quad[$col].0[0] = lane4!(w0, 0, $comp);
            quad[$col].0[1] = lane4!(w0, 1, $comp);
            quad[$col].0[2] = lane4!(w1, 0, $comp);
            quad[$col].0[3] = lane4!(w1, 1, $comp);
        };
    }
    if SIZE < 4 {
        quad[3] = Lane16::splat_f32(1.0);
    }
    if SIZE < 3 {
        quad[2] = Lane16::splat_f32(0.0);
    }
    if SIZE < 2 {
        quad[1] = Lane16::splat_f32(0.0);
    }
    set_col!(0, 0);
    if SIZE > 1 {
        set_col!(1, 1);
    }
    if SIZE > 2 {
        set_col!(2, 2);
    }
    if SIZE > 3 {
        set_col!(3, 3);
    }
    true
}

/// Splats one aligned element into all 16 lanes of `quad`.
#[inline(always)]
pub(super) fn write_uniform_lane(
    words: &[[u8; 4]],
    at: usize,
    size: usize,
    quad: &mut [Lane16; 4],
) {
    let value = read_elem(words, at, size);
    let w = if size < 4 { 1.0 } else { value[3] };
    splat_quad(quad, (value[0], value[1], value[2], w));
}

/// Component count of a vertex attribute pointer, clamped to 1..=4.
#[inline(always)]
fn attrib_size(size: usize) -> usize {
    match size {
        0 | 1 => 1,
        2 => 2,
        3 => 3,
        _ => 4,
    }
}

/// The attribute's input quads when its pointer layout is 4-byte aligned.
fn aligned_quad<'a>(
    attrib: &ResolvedAttrib,
    inputs: &'a mut [Lane16; MAX_ATTRIB_SLOTS],
) -> Option<&'a mut [Lane16; 4]> {
    if attrib.offset & 3 != 0 || attrib.stride & 3 != 0 {
        return None;
    }
    input_quad_mut(inputs, attrib.slot)
}

/// Byte base of element `index`, `None` when the offset overflows.
fn lane_base(attrib: &ResolvedAttrib, index: u32) -> Option<usize> {
    (index as usize)
        .checked_mul(attrib.stride)
        .and_then(|value| value.checked_add(attrib.offset))
}

/// Fills 16 lanes from two 8-element runs for one of the common fixed (stride, size)
/// layouts; `None` when the layout has no constant-offset fill.
fn fill_strided_const(
    step: usize,
    size: usize,
    floats: &[[u8; 4]],
    start0: usize,
    start1: usize,
    quad: &mut [Lane16; 4],
) -> Option<bool> {
    macro_rules! arm {
        ($step:literal, $size:literal) => {
            if step == $step && size == $size {
                return Some(fill_strided_halves::<$step, $size, { 7 * $step + $size }>(
                    floats, start0, start1, quad,
                ));
            }
        };
    }
    arm!(1, 1);
    arm!(2, 2);
    arm!(3, 3);
    arm!(4, 4);
    arm!(6, 3);
    arm!(7, 3);
    arm!(8, 3);
    arm!(8, 2);
    arm!(7, 1);
    arm!(3, 2);
    arm!(4, 3);
    arm!(5, 3);
    None
}

/// Fills 16 sequential lanes at `start`, `false` when the stride cannot hold the span.
fn fill_sequential_lanes(
    step: usize,
    size: usize,
    floats: &[[u8; 4]],
    start: usize,
    quad: &mut [Lane16; 4],
) -> bool {
    if let Some(ok) = fill_strided_const(step, size, floats, start, start + 8 * step, quad) {
        return ok;
    }
    if floats.get(start..start + (15 * step + size)).is_none() {
        return false;
    }
    let bases = core::array::from_fn(|lane| start + lane * step);
    fill_lane_quads(size, floats, &bases, quad);
    fill_quad_defaults(size, quad);
    true
}

/// Reads 1-4 contiguous `f32` components per lane from a 4-byte-aligned buffer. Returns
/// false for unaligned layouts or lanes that read past `data`, so the caller falls back to
/// the byte-wise path that zero-fills the components a short element lacks.
pub(super) fn write_float_lanes_contiguous(
    attrib: &ResolvedAttrib,
    data: &[u8],
    bases: &[usize; 16],
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) -> bool {
    let Some(quad) = aligned_quad(attrib, inputs) else {
        return false;
    };
    let size = attrib_size(attrib.size);
    let (floats, _) = data.as_chunks::<4>();
    let first = bases[0];
    if first & 3 != 0 {
        return false;
    }
    let mut end = (first >> 2) + size;
    for &base in &bases[1..] {
        if base & 3 != 0 {
            return false;
        }
        end = end.max((base >> 2) + size);
    }
    if end > floats.len() {
        return false;
    }
    // One shared instance element splats all 16 lanes from a single read.
    if bases.iter().all(|&base| base == first) {
        write_uniform_lane(floats, first >> 2, size, quad);
        return true;
    }
    let step = attrib.stride >> 2;
    let sequential_end = attrib
        .stride
        .checked_mul(15)
        .and_then(|delta| first.checked_add(delta));
    let sequential = step >= size
        && sequential_end == Some(bases[15])
        && bases
            .iter()
            .enumerate()
            .skip(1)
            .all(|(lane, &base)| base == first + lane * attrib.stride);
    if sequential {
        return fill_sequential_lanes(step, size, floats, first >> 2, quad);
    }
    let word_bases = core::array::from_fn(|lane| bases[lane] >> 2);
    fill_lane_quads(size, floats, &word_bases, quad);
    fill_quad_defaults(size, quad);
    true
}

/// Fast path for 16 consecutive vertex indices, validating only the endpoints.
#[inline(never)]
pub(super) fn write_float_lanes_sequential(
    attrib: &ResolvedAttrib,
    data: &[u8],
    first_index: u32,
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) -> bool {
    let Some(quad) = aligned_quad(attrib, inputs) else {
        return false;
    };
    let size = attrib_size(attrib.size);
    let Some(last_index) = first_index.checked_add(15) else {
        return false;
    };
    let (Some(first_base), Some(last_base)) = (
        lane_base(attrib, first_index),
        lane_base(attrib, last_index),
    ) else {
        return false;
    };
    if first_base & 3 != 0 {
        return false;
    }
    let (floats, _) = data.as_chunks::<4>();
    if (last_base >> 2) + size > floats.len() {
        return false;
    }
    let start = first_base >> 2;
    let step = attrib.stride >> 2;
    if step == 0 {
        write_uniform_lane(floats, start, size, quad);
        return true;
    }
    if step < size {
        return false;
    }
    fill_sequential_lanes(step, size, floats, start, quad)
}

/// Fast path for two contiguous 8-lane runs, validating only the run endpoints.
#[inline(never)]
pub(super) fn write_float_lanes_halves(
    attrib: &ResolvedAttrib,
    data: &[u8],
    first_index: u32,
    second_index: u32,
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) -> bool {
    let Some(quad) = aligned_quad(attrib, inputs) else {
        return false;
    };
    let size = attrib_size(attrib.size);
    if first_index.checked_add(7).is_none() || second_index.checked_add(7).is_none() {
        return false;
    }
    let (Some(first_base), Some(second_base)) = (
        lane_base(attrib, first_index),
        lane_base(attrib, second_index),
    ) else {
        return false;
    };
    if first_base & 3 != 0 || second_base & 3 != 0 {
        return false;
    }
    let step = attrib.stride >> 2;
    if step < size {
        return false;
    }
    let (floats, _) = data.as_chunks::<4>();
    let start0 = first_base >> 2;
    let start1 = second_base >> 2;
    let Some(span) = step
        .checked_mul(7)
        .and_then(|value| value.checked_add(size))
    else {
        return false;
    };
    let (Some(end0), Some(end1)) = (start0.checked_add(span), start1.checked_add(span)) else {
        return false;
    };
    if end0 > floats.len() || end1 > floats.len() {
        return false;
    }
    fill_strided_const(step, size, floats, start0, start1, quad).unwrap_or(false)
}

/// Writes per-lane float components, selecting the component count once per attribute.
#[inline(never)]
pub(super) fn write_float_lanes(
    attrib: &ResolvedAttrib,
    data: &[u8],
    bases: &[usize; 16],
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    if write_float_lanes_contiguous(attrib, data, bases, inputs) {
        return;
    }
    write_float_lanes_slow(attrib, data, bases, inputs);
}

/// Reads one little-endian component, matching the byte-wise `read_floatN` fallback exactly.
#[inline(always)]
pub(super) fn read_float_component(data: &[u8], base: usize, comp: usize) -> f32 {
    let at = base.saturating_add(comp.saturating_mul(4));
    read_f32(data.get(at..at.saturating_add(4)))
}

/// Slow byte-wise fallback for unaligned or short float attributes.
#[inline(never)]
pub(super) fn write_float_lanes_slow(
    attrib: &ResolvedAttrib,
    data: &[u8],
    bases: &[usize; 16],
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    let Some(quad) = input_quad_mut(inputs, attrib.slot) else {
        return;
    };
    let size = attrib_size(attrib.size);
    fill_quad_defaults(size, quad);
    for q in 0..4 {
        let lane = q * 4;
        let (Some(&b0), Some(&b1), Some(&b2), Some(&b3)) = (
            bases.get(lane),
            bases.get(lane + 1),
            bases.get(lane + 2),
            bases.get(lane + 3),
        ) else {
            break;
        };
        let lane_bases = [b0, b1, b2, b3];
        for (comp, slot) in quad.iter_mut().take(size).enumerate() {
            let mut values = [0.0f32; 4];
            for (value, &base) in values.iter_mut().zip(&lane_bases) {
                *value = read_float_component(data, base, comp);
            }
            slot.0[q] = Lane4::from_f32s(values[0], values[1], values[2], values[3]);
        }
    }
}

/// Resolves the byte offset of the element a `divisor` attribute reads for one instance.
pub(super) fn instance_base(attrib: &ResolvedAttrib, instance: u32) -> usize {
    let element = match attrib.divisor {
        0 => 0,
        1 => instance,
        divisor => instance / divisor,
    };
    (element as usize)
        .saturating_mul(attrib.stride)
        .saturating_add(attrib.offset)
}

/// Which lanes of a 16-lane batch share one instance, classified once per batch.
#[derive(Clone, Copy)]
pub(super) enum InstanceLanes {
    /// Every lane uses the same instance.
    Same(u32),
    /// Lanes `0..8` use the first instance and `8..16` the second.
    Halves(u32, u32),
    /// Any other run layout.
    Mixed,
}

/// Classifies `instances` once so every per-instance attribute reuses the split.
pub(super) fn classify_instance_lanes(instances: &[u32; 16]) -> InstanceLanes {
    let first = instances[0];
    if instances.iter().all(|&instance| instance == first) {
        return InstanceLanes::Same(first);
    }
    let second = instances[8];
    let left = instances[..8].iter().all(|&instance| instance == first);
    let right = instances[8..].iter().all(|&instance| instance == second);
    if left && right {
        InstanceLanes::Halves(first, second)
    } else {
        InstanceLanes::Mixed
    }
}

/// Which lane runs a batch's vertex indices follow, classified once per lane pattern.
#[derive(Clone, Copy)]
pub(super) struct LaneRuns {
    /// Lane `lane` reads index `first + lane`, so one strided read fills the batch.
    pub(super) sequential: bool,
    /// Lanes `0..8` and `8..16` each read a consecutive run.
    pub(super) halves: bool,
}

impl LaneRuns {
    /// A batch that follows neither run shape, which the general fetch path handles.
    pub(super) const GENERAL: Self = Self {
        sequential: false,
        halves: false,
    };

    /// Classifies `indices`; every test is branchless so a mixed batch costs no mispredict.
    pub(super) fn classify(indices: &[u32; 16]) -> Self {
        let first_index = indices[0];
        let sequential = indices
            .iter()
            .enumerate()
            .skip(1)
            .fold(true, |runs, (lane, &index)| {
                runs & (index == first_index.wrapping_add(lane as u32))
            });
        if sequential {
            return Self {
                sequential,
                halves: false,
            };
        }
        let second_index = indices[8];
        let left = indices[..8]
            .iter()
            .enumerate()
            .skip(1)
            .fold(true, |runs, (lane, &index)| {
                runs & (index == first_index.wrapping_add(lane as u32))
            });
        let right = indices[8..]
            .iter()
            .enumerate()
            .skip(1)
            .fold(true, |runs, (lane, &index)| {
                runs & (index == second_index.wrapping_add(lane as u32))
            });
        Self {
            sequential,
            halves: left && right,
        }
    }
}

/// Splats two 8-lane instance halves into the four quads.
#[inline(always)]
fn write_instance_halves(quad: &mut [Lane16; 4], a: (f32, f32, f32, f32), b: (f32, f32, f32, f32)) {
    let left = [a.0, a.1, a.2, a.3];
    let right = [b.0, b.1, b.2, b.3];
    for (slot, (x, y)) in quad.iter_mut().zip(left.iter().zip(right.iter())) {
        *slot = Lane16([
            Lane4::splat_f32(*x),
            Lane4::splat_f32(*x),
            Lane4::splat_f32(*y),
            Lane4::splat_f32(*y),
        ]);
    }
}

/// Byte-wise fallback of `fetch_float_instance_halves`.
#[inline(never)]
pub(super) fn fetch_float_instance_halves_slow(
    attrib: &ResolvedAttrib,
    data: &[u8],
    base_a: usize,
    base_b: usize,
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    let a = read_float_element(attrib, data, base_a);
    let b = read_float_element(attrib, data, base_b);
    if let Some(quad) = input_quad_mut(inputs, attrib.slot) {
        write_instance_halves(quad, a, b);
    }
}

/// Fills a per-instance float attribute split into two 8-lane instance halves.
#[inline(never)]
pub(super) fn fetch_float_instance_halves(
    attrib: &ResolvedAttrib,
    data: &[u8],
    first: u32,
    second: u32,
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    let base_a = instance_base(attrib, first);
    let base_b = instance_base(attrib, second);
    if attrib.offset & 3 == 0 && attrib.stride & 3 == 0 {
        let (floats, _) = data.as_chunks::<4>();
        let a = read_float_element_aligned(attrib, floats, base_a);
        let b = read_float_element_aligned(attrib, floats, base_b);
        if let (Some(a), Some(b)) = (a, b) {
            if let Some(quad) = input_quad_mut(inputs, attrib.slot) {
                write_instance_halves(quad, a, b);
            }
            return;
        }
    }
    fetch_float_instance_halves_slow(attrib, data, base_a, base_b, inputs);
}

/// Slow path of `fetch_float_instance`: a batch spanning several instance runs.
#[inline(never)]
pub(super) fn fetch_float_instance_runs(
    attrib: &ResolvedAttrib,
    data: &[u8],
    instances: &[u32; 16],
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    let Some(quad) = input_quad_mut(inputs, attrib.slot) else {
        return;
    };
    let mut lanes = [[0.0f32; 16]; 4];
    let mut last_inst = instances[0];
    let mut last = read_float_element_fast(attrib, data, instance_base(attrib, last_inst));
    for (lane, instance) in instances.iter().enumerate() {
        if *instance != last_inst {
            last_inst = *instance;
            last = read_float_element_fast(attrib, data, instance_base(attrib, last_inst));
        }
        lanes[0][lane] = last.0;
        lanes[1][lane] = last.1;
        lanes[2][lane] = last.2;
        lanes[3][lane] = last.3;
    }
    for (slot, values) in quad.iter_mut().zip(lanes) {
        for q in 0..4 {
            let lane = q * 4;
            slot.0[q] = Lane4::from_f32s(
                values[lane],
                values[lane + 1],
                values[lane + 2],
                values[lane + 3],
            );
        }
    }
}

/// Fetches a per-vertex float attribute with arbitrary lane indices.
#[inline(never)]
pub(super) fn fetch_float_vertex_general(
    attrib: &ResolvedAttrib,
    data: &[u8],
    indices: &[u32; 16],
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    let bases = core::array::from_fn(|lane| {
        (indices[lane] as usize)
            .saturating_mul(attrib.stride)
            .saturating_add(attrib.offset)
    });
    write_float_lanes(attrib, data, &bases, inputs);
}

/// Fetches a per-vertex float attribute, one element per lane index.
pub(super) fn fetch_float_vertex(
    attrib: &ResolvedAttrib,
    data: &[u8],
    indices: &[u32; 16],
    sequential: bool,
    halves: bool,
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    if sequential {
        if write_float_lanes_sequential(attrib, data, indices[0], inputs) {
            return;
        }
    } else if halves && write_float_lanes_halves(attrib, data, indices[0], indices[8], inputs) {
        return;
    }
    fetch_float_vertex_general(attrib, data, indices, inputs);
}

/// Reads one generic component through a pointer, keeping call results off the JIT stack.
#[inline(never)]
pub(super) fn read_generic_component_into(
    attrib: &ResolvedAttrib,
    data: &[u8],
    base: usize,
    comp: usize,
    out: &mut f32,
) {
    *out = generic_component(attrib, data, base, comp);
}

/// Fetches a per-instance non-float attribute, reading each run of equal instances once.
#[inline(never)]
pub(super) fn fetch_generic_instance(
    attrib: &ResolvedAttrib,
    data: &[u8],
    instances: &[u32; 16],
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    let Some(&first) = instances.first() else {
        return;
    };
    let Some(quad) = input_quad_mut(inputs, attrib.slot) else {
        return;
    };
    // One shared instance reads each component once and splats it into all 16 lanes.
    let shared = instances.iter().all(|&instance| instance == first);
    let first_base = instance_base(attrib, first);
    for (comp, slot) in quad.iter_mut().enumerate() {
        let mut values = [0.0f32; 16];
        if shared {
            read_generic_component_into(attrib, data, first_base, comp, &mut values[0]);
            let value = values[0];
            values.fill(value);
        } else {
            for (lane, value) in values.iter_mut().enumerate() {
                let base = instance_base(attrib, instances[lane]);
                read_generic_component_into(attrib, data, base, comp, value);
            }
        }
        *slot = Lane16::from_array(values);
    }
}

/// Fetches a per-vertex non-float attribute with the same conversion as `read_attrib_component`.
#[inline(never)]
pub(super) fn fetch_generic_vertex(
    attrib: &ResolvedAttrib,
    data: &[u8],
    indices: &[u32; 16],
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    let mut components = [[0.0f32; 16]; 4];
    for (lane, &vertex_index) in indices.iter().enumerate() {
        let base = (vertex_index as usize)
            .saturating_mul(attrib.stride)
            .saturating_add(attrib.offset);
        for (comp, values) in components.iter_mut().enumerate() {
            if let Some(entry) = values.get_mut(lane) {
                *entry = generic_component(attrib, data, base, comp);
            }
        }
    }
    if let Some(quad) = input_quad_mut(inputs, attrib.slot) {
        quad[0] = Lane16::from_array(components[0]);
        quad[1] = Lane16::from_array(components[1]);
        quad[2] = Lane16::from_array(components[2]);
        quad[3] = Lane16::from_array(components[3]);
    }
}

/// Reads one generic component, returning the WebGL default for missing components.
pub(super) fn generic_component(
    attrib: &ResolvedAttrib,
    data: &[u8],
    base: usize,
    comp: usize,
) -> f32 {
    if comp < attrib.size {
        if matches!(
            attrib.ty,
            constants::INT_2_10_10_10_REV | constants::UNSIGNED_INT_2_10_10_10_REV
        ) {
            return read_packed_attrib_component(data, base, attrib.ty, comp, attrib.normalized);
        }
        read_attrib_component(
            data,
            base.saturating_add(comp * attrib.comp_size),
            attrib.ty,
            attrib.normalized,
            attrib.integer_input,
        )
    } else if attrib.integer_input {
        if comp == 3 {
            f32::from_bits(1)
        } else {
            f32::from_bits(0)
        }
    } else if comp == 3 {
        1.0
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fetch_float_instance_runs_matches_per_lane_reads() {
        let attrib = ResolvedAttrib {
            stride: 16,
            divisor: 1,
            ..ResolvedAttrib::default()
        };
        let mut data = [0u8; 16 * 6];
        for (i, chunk) in data.chunks_mut(16).enumerate() {
            for (c, word) in chunk.chunks_mut(4).enumerate() {
                let bits = 0x3f80_0000 + ((i * 4 + c) as u32) * 0x1_0000;
                word.copy_from_slice(&bits.to_le_bytes());
            }
        }
        let instances = [0u32, 0, 0, 1, 1, 2, 2, 2, 3, 0, 0, 4, 4, 4, 4, 5];
        let mut inputs = [Lane16([Lane4::splat_f32(0.0); 4]); MAX_ATTRIB_SLOTS];
        fetch_float_instance_runs(&attrib, &data, &instances, &mut inputs);
        for (lane, instance) in instances.iter().enumerate() {
            let (x, y, z, w) =
                read_float_element_fast(&attrib, &data, instance_base(&attrib, *instance));
            let q = lane / 4;
            let i = lane % 4;
            let got = [
                inputs[0].0[q].to_f32s()[i],
                inputs[1].0[q].to_f32s()[i],
                inputs[2].0[q].to_f32s()[i],
                inputs[3].0[q].to_f32s()[i],
            ];
            assert_eq!(
                got.map(f32::to_bits),
                [x, y, z, w].map(f32::to_bits),
                "lane {lane}"
            );
        }
    }
}
