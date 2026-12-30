// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared non-inlined ASCII case comparison helpers and FNV-1a hashing.

#![forbid(unsafe_code)]

/// FNV-1a 64-bit offset basis.
pub(crate) const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

/// FNV-1a 64-bit prime.
pub(crate) const FNV_PRIME: u64 = 0x0000_0100_0000_01B3;

/// Continues an FNV-1a hash over `bytes`.
#[inline]
pub(crate) fn fnv_bytes(seed: u64, bytes: &[u8]) -> u64 {
    let mut hash = seed;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Continues an FNV-1a hash over `bytes`, ASCII-lowercasing each byte.
#[inline]
pub(crate) fn fnv_bytes_lower(seed: u64, bytes: &[u8]) -> u64 {
    let mut hash = seed;
    for &byte in bytes {
        hash ^= u64::from(byte.to_ascii_lowercase());
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Case-insensitive ASCII equality without inlining the byte loop.
#[inline(never)]
pub(crate) fn eq_ci(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// True when `s` matches any item in `list`, ignoring ASCII case.
#[inline(never)]
pub(crate) fn eq_ci_any(s: &str, list: &[&str]) -> bool {
    list.iter().any(|&item| s.eq_ignore_ascii_case(item))
}

/// Clamp `v` to `[lo, hi]` without pulling in `core::fmt::float` debug panic paths.
#[inline]
pub(crate) fn clamp_f64(v: f64, lo: f64, hi: f64) -> f64 {
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

/// Clamp `v` to `[lo, hi]` without pulling in `core::fmt::float` debug panic paths.
#[inline]
pub(crate) fn clamp_f32(v: f32, lo: f32, hi: f32) -> f32 {
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

const POW10: [f64; 23] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16,
    1e17, 1e18, 1e19, 1e20, 1e21, 1e22,
];

/// Parse a CSS number into `f64` without pulling in `core::num::dec2flt`.
pub(crate) fn parse_css_f64(s: &str) -> Option<f64> {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut neg = false;
    match bytes.first() {
        Some(b'-') => {
            neg = true;
            i = 1;
        }
        Some(b'+') => i = 1,
        _ => {}
    }
    let mut mantissa: u64 = 0;
    let mut sig: u32 = 0;
    let mut exp: i32 = 0;
    let mut saw_digit = false;
    let mut frac = false;
    let mut saw_dot = false;
    while let Some(&b) = bytes.get(i) {
        match b {
            b'0'..=b'9' => {
                saw_digit = true;
                let d = u64::from(b - b'0');
                let leading_zero = mantissa == 0 && d == 0;
                let stored = !leading_zero && sig < 19;
                if stored {
                    mantissa = mantissa * 10 + d;
                    sig += 1;
                }
                if frac && (leading_zero || stored) {
                    exp = exp.saturating_sub(1);
                } else if !stored && !leading_zero && !frac {
                    exp = exp.saturating_add(1);
                }
                i += 1;
            }
            b'.' => {
                if saw_dot {
                    return None;
                }
                saw_dot = true;
                frac = true;
                i += 1;
            }
            b'e' | b'E' => break,
            _ => return None,
        }
    }
    if !saw_digit {
        return None;
    }
    if matches!(bytes.get(i).copied(), Some(b'e' | b'E')) {
        i += 1;
        let mut exp_neg = false;
        match bytes.get(i).copied() {
            Some(b'-') => {
                exp_neg = true;
                i += 1;
            }
            Some(b'+') => i += 1,
            _ => {}
        }
        let start = i;
        let mut digits: i32 = 0;
        while let Some(&b) = bytes.get(i) {
            if !b.is_ascii_digit() {
                break;
            }
            if digits < 100_000 {
                digits = digits * 10 + i32::from(b - b'0');
            }
            i += 1;
        }
        if i == start {
            return None;
        }
        let signed = if exp_neg { -digits } else { digits };
        exp = exp.saturating_add(signed);
    }
    if i != bytes.len() {
        return None;
    }
    if mantissa == 0 {
        return Some(if neg { -0.0 } else { 0.0 });
    }
    if exp > 308 {
        return Some(if neg {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        });
    }
    if exp < -400 {
        return Some(if neg { -0.0 } else { 0.0 });
    }
    let mut value = mantissa as f64;
    let mut e = exp;
    while e > 22 {
        value *= POW10[22];
        e -= 22;
    }
    if e > 0 {
        value *= POW10[e as usize];
    }
    while e < -22 {
        value /= POW10[22];
        e += 22;
    }
    if e < 0 {
        value /= POW10[(-e) as usize];
    }
    Some(if neg { -value } else { value })
}

/// Parse a CSS number into `f32` through the shared `f64` parser.
pub(crate) fn parse_css_f32(s: &str) -> Option<f32> {
    parse_css_f64(s).map(|v| v as f32)
}
