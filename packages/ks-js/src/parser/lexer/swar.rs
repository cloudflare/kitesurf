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

#[inline]
fn eq_mask(w: u64, byte: u8) -> u64 {
    let v = w ^ (u64::from(byte) * ONES);
    let nonzero = (v | H).wrapping_sub(ONES) & H;
    H & !nonzero
}

#[inline]
fn ge_mask(w: u64, byte: u8) -> u64 {
    (w | H).wrapping_sub(u64::from(byte) * ONES) & H
}

#[inline]
fn le_mask(w: u64, byte: u8) -> u64 {
    H & !ge_mask(w, byte.saturating_add(1))
}

#[inline]
fn ascii_ident_allowed(w: u64) -> u64 {
    let lower = w | 0x2020_2020_2020_2020;
    let digit = ge_mask(w, b'0') & le_mask(w, b'9');
    let alpha = ge_mask(lower, b'a') & le_mask(lower, b'z');
    let underscore = eq_mask(w, b'_');
    let dollar = eq_mask(w, b'$');
    digit | alpha | underscore | dollar
}

/// Length of the leading ASCII `[A-Za-z0-9_$]` run, stopping before non-ASCII.
pub(crate) fn ascii_ident_continue_len(bytes: &[u8]) -> usize {
    let mut offset = 0;
    for chunk in bytes.chunks_exact(8) {
        let w = load_u64(chunk);
        let invalid = (w & H) | (H & !ascii_ident_allowed(w));
        if invalid != 0 {
            return offset + (invalid.trailing_zeros() / 8) as usize;
        }
        offset += 8;
    }
    for &b in &bytes[offset..] {
        if b.is_ascii_alphanumeric() || b == b'_' || b == b'$' {
            offset += 1;
        } else {
            break;
        }
    }
    offset
}

/// Leading ASCII bytes that are not `quote`, backslash, or ASCII line terminators.
pub(crate) fn swar_string_stop_len(bytes: &[u8], quote: u8) -> usize {
    let mut offset = 0;
    for chunk in bytes.chunks_exact(8) {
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
    for chunk in bytes.chunks_exact(8) {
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
