// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `u64` SWAR byte classification for short ASCII lexer runs.

use memchr::memchr;

const H: u64 = 0x8080_8080_8080_8080;
const ONES: u64 = 0x0101_0101_0101_0101;

#[inline]
fn load_u64(chunk: &[u8]) -> u64 {
    let mut buf = [0u8; 8];
    buf.copy_from_slice(chunk);
    u64::from_le_bytes(buf)
}

/// Loads 16 bytes as a `v128` from two safe `u64` loads; LLVM lowers it to `v128.load`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn load_v128(chunk: &[u8]) -> core::arch::wasm32::v128 {
    core::arch::wasm32::u64x2(load_u64(&chunk[..8]), load_u64(&chunk[8..16]))
}

#[inline]
fn eq_mask(w: u64, byte: u8) -> u64 {
    let v = w ^ (u64::from(byte) * ONES);
    let nonzero = (v | H).wrapping_sub(ONES) & H;
    H ^ nonzero
}

#[inline]
fn ge_ascii(w: u64, byte: u8) -> u64 {
    let add = u64::from(0x80u16 - u16::from(byte)) * ONES;
    w.wrapping_add(add) & H
}

#[inline]
fn le_ascii(w: u64, byte: u8) -> u64 {
    H ^ ge_ascii(w, byte.saturating_add(1))
}

#[inline]
fn ascii_ident_allowed(w: u64) -> u64 {
    let lower = w | 0x2020_2020_2020_2020;
    let digit = ge_ascii(w, b'0') & le_ascii(w, b'9');
    let alpha = ge_ascii(lower, b'a') & le_ascii(lower, b'z');
    let underscore = eq_mask(w, b'_');
    let dollar = eq_mask(w, b'$');
    digit | alpha | underscore | dollar
}

const fn build_ident_lut() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        if b.is_ascii_alphanumeric() || b == b'_' || b == b'$' {
            table[i] = 1;
        }
        i += 1;
    }
    table
}

static IDENT_CONTINUE: [u8; 256] = build_ident_lut();

fn scalar_ident_len(tail: &[u8]) -> usize {
    let mut i = 0;
    while i < tail.len() && IDENT_CONTINUE[tail[i] as usize] != 0 {
        i += 1;
    }
    i
}

fn swar_ident_len(bytes: &[u8]) -> usize {
    let mut offset = 0;
    for chunk in bytes.chunks_exact(8) {
        let w = load_u64(chunk);
        if w & H != 0 {
            return offset + scalar_ident_len(&bytes[offset..]);
        }
        let invalid = H ^ ascii_ident_allowed(w);
        if invalid != 0 {
            return offset + (invalid.trailing_zeros() / 8) as usize;
        }
        offset += 8;
    }
    offset + scalar_ident_len(&bytes[offset..])
}

/// Bytes consumed by clean 16-byte chunks, or the first invalid byte within them.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fn simd_ident_len(bytes: &[u8]) -> usize {
    use core::arch::wasm32::{
        i8x16_bitmask, u8x16_eq, u8x16_ge, u8x16_le, u8x16_splat, v128_and, v128_or,
    };
    let zero = u8x16_splat(b'0');
    let nine = u8x16_splat(b'9');
    let lower_a = u8x16_splat(b'a');
    let lower_z = u8x16_splat(b'z');
    let underscore = u8x16_splat(b'_');
    let dollar = u8x16_splat(b'$');
    let case_bit = u8x16_splat(0x20);
    let mut offset = 0;
    for chunk in bytes.chunks_exact(16) {
        let v = load_v128(chunk);
        let lower = v128_or(v, case_bit);
        let digit = v128_and(u8x16_ge(v, zero), u8x16_le(v, nine));
        let alpha = v128_and(u8x16_ge(lower, lower_a), u8x16_le(lower, lower_z));
        let allowed = v128_or(
            v128_or(digit, alpha),
            v128_or(u8x16_eq(v, underscore), u8x16_eq(v, dollar)),
        );
        let mask = i8x16_bitmask(allowed) as u32;
        if mask != 0xFFFF {
            return offset + ((!mask) & 0xFFFF).trailing_zeros() as usize;
        }
        offset += 16;
    }
    offset
}

/// Length of the leading ASCII `[A-Za-z0-9_$]` run, stopping before non-ASCII.
pub(crate) fn ascii_ident_continue_len(bytes: &[u8]) -> usize {
    let head = bytes.len().min(4);
    let mut offset = 0;
    while offset < head && IDENT_CONTINUE[bytes[offset] as usize] != 0 {
        offset += 1;
    }
    if offset < head {
        return offset;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        offset += simd_ident_len(&bytes[offset..]);
    }
    offset + swar_ident_len(&bytes[offset..])
}

/// Leading ASCII bytes that are not `quote`, backslash, or ASCII line terminators.
pub(crate) fn swar_string_stop_len(bytes: &[u8], quote: u8) -> usize {
    let mut offset = 0;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{i8x16_bitmask, u8x16_eq, u8x16_splat, v128_or};
        let quote_v = u8x16_splat(quote);
        let backslash = u8x16_splat(b'\\');
        let newline = u8x16_splat(b'\n');
        let carriage = u8x16_splat(b'\r');
        for chunk in bytes.chunks_exact(16) {
            let v = load_v128(chunk);
            let stops = v128_or(
                v128_or(u8x16_eq(v, quote_v), u8x16_eq(v, backslash)),
                v128_or(u8x16_eq(v, newline), u8x16_eq(v, carriage)),
            );
            let mask = (i8x16_bitmask(stops) | i8x16_bitmask(v)) as u32;
            if mask != 0 {
                return offset + mask.trailing_zeros() as usize;
            }
            offset += 16;
        }
    }
    for chunk in bytes[offset..].chunks_exact(8) {
        let w = load_u64(chunk);
        let stop =
            eq_mask(w, quote) | eq_mask(w, b'\\') | eq_mask(w, b'\n') | eq_mask(w, b'\r') | (w & H);
        if stop != 0 {
            return offset + (stop.trailing_zeros() / 8) as usize;
        }
        offset += 8;
    }
    for &b in &bytes[offset..] {
        if b == quote || b == b'\\' || b == b'\n' || b == b'\r' || b >= 0x80 {
            break;
        }
        offset += 1;
    }
    offset
}

/// Leading ASCII bytes without backtick, dollar, backslash, or non-ASCII.
pub(crate) fn swar_template_stop_len(bytes: &[u8]) -> usize {
    let mut offset = 0;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{i8x16_bitmask, u8x16_eq, u8x16_splat, v128_or};
        let backtick = u8x16_splat(b'`');
        let dollar = u8x16_splat(b'$');
        let backslash = u8x16_splat(b'\\');
        for chunk in bytes.chunks_exact(16) {
            let v = load_v128(chunk);
            let stops = v128_or(
                v128_or(u8x16_eq(v, backtick), u8x16_eq(v, dollar)),
                u8x16_eq(v, backslash),
            );
            let mask = (i8x16_bitmask(stops) | i8x16_bitmask(v)) as u32;
            if mask != 0 {
                return offset + mask.trailing_zeros() as usize;
            }
            offset += 16;
        }
    }
    for chunk in bytes[offset..].chunks_exact(8) {
        let w = load_u64(chunk);
        let stop = eq_mask(w, b'`') | eq_mask(w, b'$') | eq_mask(w, b'\\') | (w & H);
        if stop != 0 {
            return offset + (stop.trailing_zeros() / 8) as usize;
        }
        offset += 8;
    }
    for &b in &bytes[offset..] {
        if b == b'`' || b == b'$' || b == b'\\' || b >= 0x80 {
            break;
        }
        offset += 1;
    }
    offset
}

/// Length of the leading run of ASCII space (`0x20`) bytes.
pub(crate) fn swar_skip_spaces(bytes: &[u8]) -> usize {
    let mut offset = 0;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{i8x16_bitmask, u8x16_eq, u8x16_splat};
        let space = u8x16_splat(b' ');
        for chunk in bytes.chunks_exact(16) {
            let mask = i8x16_bitmask(u8x16_eq(load_v128(chunk), space)) as u32;
            if mask != 0xFFFF {
                return offset + ((!mask) & 0xFFFF).trailing_zeros() as usize;
            }
            offset += 16;
        }
    }
    for chunk in bytes[offset..].chunks_exact(8) {
        let diff = load_u64(chunk) ^ 0x2020_2020_2020_2020;
        if diff != 0 {
            return offset + (diff.trailing_zeros() / 8) as usize;
        }
        offset += 8;
    }
    while offset < bytes.len() && bytes[offset] == b' ' {
        offset += 1;
    }
    offset
}

/// Byte index of the first U+2028 or U+2029 in `bytes`, if any.
pub(crate) fn find_ls_ps(bytes: &[u8]) -> Option<usize> {
    let mut offset = 0;
    while offset < bytes.len() {
        let idx = memchr(0xE2, &bytes[offset..])? + offset;
        let tail = &bytes[idx..];
        if tail.len() >= 3 && tail[1] == 0x80 && (tail[2] == 0xA8 || tail[2] == 0xA9) {
            return Some(idx);
        }
        offset = idx + 1;
    }
    None
}

/// Returns `true` when `bytes` contains any ECMAScript line terminator.
pub(crate) fn has_line_terminator(bytes: &[u8]) -> bool {
    memchr::memchr2(b'\n', b'\r', bytes).is_some() || find_ls_ps(bytes).is_some()
}

#[cfg(test)]
mod tests {
    use super::swar_skip_spaces;

    #[test]
    fn skip_spaces_handles_short_and_simd_runs() {
        assert_eq!(swar_skip_spaces(b""), 0);
        assert_eq!(swar_skip_spaces(b" "), 1);
        assert_eq!(swar_skip_spaces(b"       "), 7);
        assert_eq!(swar_skip_spaces(b"        "), 8);
        assert_eq!(swar_skip_spaces(b"                "), 16);
        let mut long = vec![b' '; 35];
        long.push(b'x');
        assert_eq!(swar_skip_spaces(&long), 35);
    }
}
