// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

const SWAR_H: u64 = 0x8080_8080_8080_8080;
const SWAR_ONES: u64 = 0x0101_0101_0101_0101;
const SWAR16_H: u64 = 0x8000_8000_8000_8000;
const SWAR16_ONES: u64 = 0x0001_0001_0001_0001;

#[rustfmt::skip]
fn load_u64(chunk: &[u8]) -> u64 {
    let mut buffer = [0u8; 8]; buffer.copy_from_slice(chunk); u64::from_le_bytes(buffer)
}
#[inline(always)]
#[rustfmt::skip]
fn swar_stop<const HIGH: bool>(word: u64) -> u64 {
    let q = word ^ (u64::from(b'"') * SWAR_ONES); let b = word ^ (u64::from(b'\\') * SWAR_ONES);
    let stop = (q.wrapping_sub(SWAR_ONES) & !q) | (b.wrapping_sub(SWAR_ONES) & !b);
    if HIGH { (stop | word.wrapping_sub(0x2020_2020_2020_2020) | word) & SWAR_H }
    else { (stop | (word.wrapping_sub(0x2020_2020_2020_2020) & !word)) & SWAR_H }
}
#[inline]
#[rustfmt::skip]
fn swar16_eq(word: u64, value: u16) -> u64 {
    let x = word ^ (u64::from(value) * SWAR16_ONES);
    let nonzero = (x | SWAR16_H).wrapping_sub(SWAR16_ONES) & SWAR16_H;
    SWAR16_H & !nonzero & !x
}
#[inline]
#[rustfmt::skip]
fn swar16_lt20(word: u64) -> u64 {
    let ge = (word | SWAR16_H).wrapping_sub(0x0020_0020_0020_0020) & SWAR16_H;
    SWAR16_H & !ge & !word
}
#[inline]
#[rustfmt::skip]
fn swar16_stop(word: u64) -> u64 {
    let surrogate = swar16_eq(word & 0xF800_F800_F800_F800, 0xD800);
    swar16_eq(word, 0x22) | swar16_eq(word, 0x5C) | swar16_lt20(word) | surrogate
}
#[rustfmt::skip]
pub(super) fn scan_ascii_stop<const HIGH: bool>(bytes: &[u8]) -> usize {
    let mut offset = 0;
    for chunk in bytes.chunks_exact(8) {
        let stop = swar_stop::<HIGH>(load_u64(chunk));
        if stop != 0 { return offset + (stop.trailing_zeros() / 8) as usize; }
        offset += 8;
    }
    for &byte in &bytes[offset..] {
        if byte == b'"' || byte == b'\\' || byte < 0x20 || (HIGH && byte >= 0x80) { break; }
        offset += 1;
    }
    offset
}
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn swar_stop_ascii(word: u64) -> u64 {
    let q = word ^ (u64::from(b'"') * SWAR_ONES);
    let b = word ^ (u64::from(b'\\') * SWAR_ONES);
    let stop = (q.wrapping_sub(SWAR_ONES) & !q) | (b.wrapping_sub(SWAR_ONES) & !b);
    (stop | word.wrapping_sub(0x2020_2020_2020_2020)) & SWAR_H
}
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[rustfmt::skip]
pub(crate) fn scan_ascii_stop_ascii(bytes: &[u8]) -> usize {
    let mut offset = 0;
    for chunk in bytes.chunks_exact(8) {
        let stop = swar_stop_ascii(load_u64(chunk));
        if stop != 0 { return offset + (stop.trailing_zeros() / 8) as usize; }
        offset += 8;
    }
    for &byte in &bytes[offset..] {
        if byte == b'"' || byte == b'\\' || byte < 0x20 { break; }
        offset += 1;
    }
    offset
}
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[rustfmt::skip]
pub(crate) fn scan_ascii_stop_ascii(bytes: &[u8]) -> usize {
    use core::arch::wasm32::{
        i8x16_bitmask, i8x16_eq, u8x16_lt, u8x16_splat, u64x2, v128_any_true, v128_or,
    };
    let splat_20 = u8x16_splat(0x20);
    let splat_q = u8x16_splat(b'"');
    let splat_b = u8x16_splat(b'\\');
    let (chunks, tail) = bytes.as_chunks::<16>();
    let mut offset = 0;
    for chunk in chunks {
        let lo = u64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        let hi = u64::from_le_bytes([
            chunk[8], chunk[9], chunk[10], chunk[11], chunk[12], chunk[13], chunk[14], chunk[15],
        ]);
        let v = u64x2(lo, hi);
        let bad = v128_or(
            u8x16_lt(v, splat_20),
            v128_or(i8x16_eq(v, splat_q), i8x16_eq(v, splat_b)),
        );
        if v128_any_true(bad) {
            return offset + i8x16_bitmask(bad).trailing_zeros() as usize;
        }
        offset += 16;
    }
    for &byte in tail {
        if byte == b'"' || byte == b'\\' || byte < 0x20 { break; }
        offset += 1;
    }
    offset
}
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[rustfmt::skip]
pub(super) fn short_ascii_clean(w0: u64, w1: u64, len: u8) -> bool {
    use core::arch::wasm32::{i8x16_bitmask, i8x16_eq, u8x16_lt, u8x16_splat, u64x2, v128_or};
    let v = u64x2(w0, w1);
    let bad = v128_or(
        u8x16_lt(v, u8x16_splat(0x20)),
        v128_or(i8x16_eq(v, u8x16_splat(b'"')), i8x16_eq(v, u8x16_splat(b'\\'))),
    );
    (u32::from(i8x16_bitmask(bad)) & ((1u32 << len) - 1)) == 0
}
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
#[rustfmt::skip]
pub(super) fn short_ascii_clean(w0: u64, w1: u64, len: u8) -> bool {
    let pad = |w: u64, n: u8| -> u64 {
        if n >= 8 { w } else { w | (0x2020_2020_2020_2020u64 << (u32::from(n) * 8)) }
    };
    let m0 = swar_stop_ascii(pad(w0, len));
    let m1 = if len > 8 { swar_stop_ascii(pad(w1, len - 8)) } else { 0 };
    (m0 | m1) == 0
}
#[optimize(size)]
#[rustfmt::skip]
pub(super) fn scan_utf16_stop(units: &[u16]) -> usize {
    let mut offset = 0;
    for chunk in units.chunks_exact(4) {
        let word = u64::from(chunk[0]) | (u64::from(chunk[1]) << 16)
            | (u64::from(chunk[2]) << 32) | (u64::from(chunk[3]) << 48);
        let stop = swar16_stop(word);
        if stop != 0 { return offset + (stop.trailing_zeros() / 16) as usize; }
        offset += 4;
    }
    for &u in &units[offset..] {
        if u == 0x22 || u == 0x5C || u < 0x20 || (0xD800..=0xDFFF).contains(&u) { break; }
        offset += 1;
    }
    offset
}
#[optimize(size)]
#[rustfmt::skip]
pub(super) fn push_utf8_units(text: &str, out: &mut Vec<u16>) {
    for character in text.chars() {
        if (character as u32) <= 0x7F { out.push(character as u16); }
        else if let Some(u) = crate::parser::surrogate_placeholder_unit(character) { out.push(u); }
        else {
            let mut buffer = [0u16; 2]; out.extend_from_slice(character.encode_utf16(&mut buffer));
        }
    }
}
#[optimize(size)]
#[rustfmt::skip]
pub(super) fn simple_escape(byte: u8) -> Option<u16> {
    let index = b"\"\\/bfnrt".iter().position(|&b| b == byte)?;
    Some([0x22, 0x5C, 0x2F, 0x08, 0x0C, 0x0A, 0x0D, 0x09][index])
}
#[optimize(size)]
#[rustfmt::skip]
pub(super) fn hex_value(byte: u8) -> Option<u16> { char::from(byte).to_digit(16).map(|value| value as u16) }
