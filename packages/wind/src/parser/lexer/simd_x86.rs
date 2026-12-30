// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Baseline x86-64 SSE2 portable SIMD lexer scans, isolated from the Wasm build
//! so native builds scan 16 bytes per step while the `.wasm` stays identical.

use std::simd::cmp::{SimdPartialEq, SimdPartialOrd};
use std::simd::{i8x16, u8x16};

// Signed pcmpgtb checks each ASCII range in two SSE2 ops instead of pminub+pcmpeqb;
// non-ASCII bytes stay outside [-128, -103] and [-128, -119] after wrapping add.
#[inline(always)]
fn ident_invalid_mask(chunk: &[u8]) -> u32 {
    let values = i8x16::from_array(u8x16::from_slice(chunk).to_array().map(|b| b as i8));
    let lower = values | i8x16::splat(0x20);
    let alpha = (lower + i8x16::splat(0x1F)).simd_lt(i8x16::splat(-102));
    let digit = (values + i8x16::splat(0x50)).simd_lt(i8x16::splat(-118));
    let valid = alpha
        | digit
        | values.simd_eq(i8x16::splat(b'_' as i8))
        | values.simd_eq(i8x16::splat(b'$' as i8));
    !(valid.to_bitmask() as u32) & 0xFFFF
}

// Delegates the <16-byte EOF tail to the scalar SWAR scanner out of line so
// the hot lexer loop stays compact and avoids dead-code gating in ident.rs.
#[cold]
#[inline(never)]
fn scan_ident_tail(bytes: &[u8], prev: usize) -> (usize, bool) {
    super::ident::scan_ascii_ident_end(bytes, prev)
}

// Fast-exits one-byte identifiers, then scans 16 bytes per SSE2 step without
// length-dependent prefix branches that mispredict on medium and long names.
#[inline(always)]
pub(super) fn scan_ascii_ident_end(bytes: &[u8], start: usize) -> (usize, bool) {
    let len = bytes.len();
    let mut end = start + 1;
    if end >= len {
        return (end, false);
    }
    let c1 = bytes[end];
    if !super::ident::IDENT_CONT[c1 as usize] {
        return (end, c1 == b'\\' || c1 >= 0x80);
    }
    end += 1;
    while end + 16 <= len {
        let chunk = &bytes[end..end + 16];
        let invalid = ident_invalid_mask(chunk);
        if invalid != 0 {
            let lane = invalid.trailing_zeros() as usize & 15;
            let stop = chunk[lane];
            return (end + lane, stop == b'\\' || stop >= 0x80);
        }
        end += 16;
    }
    if end >= len {
        return (end, false);
    }
    scan_ident_tail(bytes, end - 1)
}

#[inline]
pub(super) fn ascii_ident_continue_len(bytes: &[u8]) -> usize {
    let mut offset = 0;
    while offset + 16 <= bytes.len() {
        let invalid = ident_invalid_mask(&bytes[offset..offset + 16]);
        if invalid != 0 {
            return offset + invalid.trailing_zeros() as usize;
        }
        offset += 16;
    }
    offset + super::swar::ascii_ident_continue_len(&bytes[offset..])
}

#[cfg(test)]
mod tests {
    use super::{ascii_ident_continue_len, scan_ascii_ident_end};

    const STOP_BYTES: [u8; 23] = [
        0x00, b' ', b'.', b'(', b';', b'/', b':', b'@', b'[', b'`', b'{', b'%', b'^', b'#', b'\\',
        0x7F, 0x80, 0xA0, 0xC2, 0xC3, 0xE2, 0xF0, 0xFF,
    ];

    fn is_ascii_ident_continue(b: u8) -> bool {
        b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
    }

    fn scalar_continue_len(bytes: &[u8]) -> usize {
        let mut i = 0;
        while i < bytes.len() && is_ascii_ident_continue(bytes[i]) {
            i += 1;
        }
        i
    }

    fn scalar_scan_ident_end(bytes: &[u8], start: usize) -> (usize, bool) {
        let mut i = start + 1;
        while i < bytes.len() {
            let c = bytes[i];
            if !is_ascii_ident_continue(c) {
                return (i, c == b'\\' || c >= 0x80);
            }
            i += 1;
        }
        (bytes.len(), false)
    }

    fn assert_ident_matches(buf: &[u8]) {
        assert_eq!(ascii_ident_continue_len(buf), scalar_continue_len(buf));
        assert_eq!(
            ascii_ident_continue_len(buf),
            super::super::swar::ascii_ident_continue_len(buf)
        );
        if !buf.is_empty() {
            assert_eq!(scan_ascii_ident_end(buf, 0), scalar_scan_ident_end(buf, 0));
            assert_eq!(
                scan_ascii_ident_end(buf, 0),
                super::super::ident::scan_ascii_ident_end(buf, 0)
            );
        }
        let mut prefixed = [0u8; 44];
        prefixed[..3].copy_from_slice(b"   ");
        prefixed[3..3 + buf.len()].copy_from_slice(buf);
        if !buf.is_empty() {
            assert_eq!(
                scan_ascii_ident_end(&prefixed, 3),
                scalar_scan_ident_end(&prefixed, 3)
            );
            assert_eq!(
                scan_ascii_ident_end(&prefixed, 3),
                super::super::ident::scan_ascii_ident_end(&prefixed, 3)
            );
        }
    }

    fn check_stops_at(base: &[u8], stop_pos: usize) {
        for &stop in &STOP_BYTES {
            let mut buf = [0u8; 40];
            buf[..base.len()].copy_from_slice(base);
            buf[stop_pos] = stop;
            assert_ident_matches(&buf[..base.len()]);
        }
    }

    #[test]
    fn ident_simd_matches_scalar_all_lengths_and_stops() {
        const FILLER: &[u8] = b"aAzZ09_$mN5_kQ$7";
        let mut base = [0u8; 40];
        for (i, slot) in base.iter_mut().enumerate() {
            *slot = FILLER[i % FILLER.len()];
        }
        for len in 0..=40 {
            assert_ident_matches(&base[..len]);
            for stop_pos in 0..len {
                check_stops_at(&base[..len], stop_pos);
            }
        }
    }

    #[test]
    fn ident_simd_all_256_bytes_in_every_lane() {
        for lane in 0..16 {
            for byte in 0u8..=255 {
                let mut buf = [b'a'; 20];
                buf[lane] = byte;
                assert_ident_matches(&buf);
                let mut buf = [b'a'; 20];
                buf[lane + 2] = byte;
                assert_ident_matches(&buf);
            }
        }
    }
}
