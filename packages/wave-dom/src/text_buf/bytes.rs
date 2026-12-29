// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Byte slice comparison helpers for interner probes.

use super::GROUP_WIDTH;

/// Bit mask of the bytes in `word` equal to `byte`, one bit per byte.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline]
fn swar_match_byte(word: u64, byte: u8) -> u8 {
    let x = word ^ (u64::from(byte) * 0x0101_0101_0101_0101);
    let high = x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080;
    ((high >> 7).wrapping_mul(0x0102_0408_1020_4080) >> 56) as u8
}

#[inline]
fn group_words(bytes: &[u8; 16]) -> (u64, u64) {
    let lo = u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]);
    let hi = u64::from_le_bytes([
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
    ]);
    (lo, hi)
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn match_words(words: (u64, u64), byte: u8) -> u16 {
    use core::arch::wasm32::{u64x2, u8x16_bitmask, u8x16_eq, u8x16_splat};
    u8x16_bitmask(u8x16_eq(u64x2(words.0, words.1), u8x16_splat(byte))) as u16
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline]
fn match_words(words: (u64, u64), byte: u8) -> u16 {
    u16::from(swar_match_byte(words.0, byte)) | (u16::from(swar_match_byte(words.1, byte)) << 8)
}

/// Bit mask of the slots in the group at `pos` whose control byte equals `byte`.
#[inline]
pub(super) fn match_byte(ctrl: &[u8], pos: usize, byte: u8) -> u16 {
    let Ok(bytes) = <&[u8; 16]>::try_from(&ctrl[pos..pos + GROUP_WIDTH]) else {
        return 0;
    };
    match_words(group_words(bytes), byte)
}

/// Whether `a` and `b` hold the same bytes.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub fn bytes_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    use core::arch::wasm32::{u64x2, u8x16_all_true, u8x16_eq};
    let mut i = 0;
    while i + 16 <= a.len() {
        let (Ok(aw), Ok(bw)) = (
            <&[u8; 16]>::try_from(&a[i..i + 16]),
            <&[u8; 16]>::try_from(&b[i..i + 16]),
        ) else {
            return false;
        };
        let (aw, bw) = (group_words(aw), group_words(bw));
        if !u8x16_all_true(u8x16_eq(u64x2(aw.0, aw.1), u64x2(bw.0, bw.1))) {
            return false;
        }
        i += 16;
    }
    bytes_eq_swar(&a[i..], &b[i..])
}

/// Whether `a` and `b` hold the same bytes.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub fn bytes_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && bytes_eq_swar(a, b)
}

/// Compare the tail in 8-byte words, then single bytes.
#[inline(always)]
fn bytes_eq_swar(a: &[u8], b: &[u8]) -> bool {
    let mut i = 0;
    while i + 8 <= a.len() {
        if word_le(a, i) != word_le(b, i) {
            return false;
        }
        i += 8;
    }
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

#[inline(always)]
fn word_le(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes([
        bytes[at],
        bytes[at + 1],
        bytes[at + 2],
        bytes[at + 3],
        bytes[at + 4],
        bytes[at + 5],
        bytes[at + 6],
        bytes[at + 7],
    ])
}

/// Whether `a` and `b` match under ASCII case folding.
#[inline(always)]
pub fn bytes_eq_ignore_ascii_case(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    if bytes_eq(a, b) {
        return true;
    }
    a.iter().zip(b).all(|(x, y)| x.eq_ignore_ascii_case(y))
}
