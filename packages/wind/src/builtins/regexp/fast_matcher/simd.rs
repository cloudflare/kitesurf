// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use super::AsciiSet;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::{
    i8x16_bitmask, i8x16_eq, i8x16_swizzle, u8x16_shr, u8x16_splat, v128, v128_and, v128_load,
};

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
const HI_LUT: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 0, 0, 0, 0, 0, 0, 0, 0];

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::cast_ptr_alignment)]
fn load_v128(ptr: *const u8) -> v128 {
    // SAFETY: callers pass at least 16 readable bytes; v128_load is unaligned.
    unsafe { v128_load(ptr.cast()) }
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fn lo_lut(set: &AsciiSet) -> [u8; 16] {
    let mut lut = [0u8; 16];
    for b in 0..128u8 {
        if set.contains(b) {
            lut[usize::from(b & 0x0f)] |= 1u8 << (b >> 4);
        }
    }
    lut
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn match_lanes(chunk: v128, lo_vec: v128, hi_vec: v128, mask0f: v128) -> v128 {
    let lo = v128_and(chunk, mask0f);
    let hi = u8x16_shr(chunk, 4);
    v128_and(i8x16_swizzle(lo_vec, lo), i8x16_swizzle(hi_vec, hi))
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) fn simd_find_first(set: &AsciiSet, bytes: &[u8], from: usize) -> Option<usize> {
    let tail = bytes.get(from..)?;
    let lo = lo_lut(set);
    let lo_vec = load_v128(lo.as_ptr());
    let hi_vec = load_v128(HI_LUT.as_ptr());
    let mask0f = u8x16_splat(0x0f);
    let zero = u8x16_splat(0);
    let mut i = 0usize;
    while i + 16 <= tail.len() {
        let chunk = load_v128(tail.as_ptr().wrapping_add(i));
        let matched = match_lanes(chunk, lo_vec, hi_vec, mask0f);
        let mask = !i8x16_bitmask(i8x16_eq(matched, zero));
        if mask != 0 {
            return Some(from + i + mask.trailing_zeros() as usize);
        }
        i += 16;
    }
    tail[i..]
        .iter()
        .position(|&b| set.contains(b))
        .map(|j| from + i + j)
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) fn simd_find_first_not(set: &AsciiSet, bytes: &[u8], from: usize, end: usize) -> usize {
    let end = end.min(bytes.len());
    if from >= end {
        return from;
    }
    let tail = &bytes[from..end];
    let lo = lo_lut(set);
    let lo_vec = load_v128(lo.as_ptr());
    let hi_vec = load_v128(HI_LUT.as_ptr());
    let mask0f = u8x16_splat(0x0f);
    let zero = u8x16_splat(0);
    let mut i = 0usize;
    while i + 16 <= tail.len() {
        let chunk = load_v128(tail.as_ptr().wrapping_add(i));
        let matched = match_lanes(chunk, lo_vec, hi_vec, mask0f);
        let mask = i8x16_bitmask(i8x16_eq(matched, zero));
        if mask != 0 {
            return from + i + mask.trailing_zeros() as usize;
        }
        i += 16;
    }
    let mut pos = from + i;
    while pos < end && set.contains(bytes[pos]) {
        pos += 1;
    }
    pos
}
