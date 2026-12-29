// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Byte-level prescan helpers for the zero-AST preparser.
//! They skip comments, strings, templates and regexps without touching the lexer.

use memchr::{memchr, memchr2};
use crate::collections::FxHashMap;
use smallvec::SmallVec;

use super::super::expr::{ArrowCache, ParenArrow};
use super::super::lexer::{find_block_comment_end, swar_prescan_skip, swar_string_stop_len};
use super::super::skip_scan::is_immediately_invoked;

#[optimize(size)]
fn find_block_comment_start(bytes: &[u8], star_pos: usize) -> Option<usize> {
    let mut j = star_pos;
    while j >= 2 {
        if bytes[j - 2] == b'/' && bytes[j - 1] == b'*' {
            return Some(j - 2);
        }
        j -= 1;
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PrevPunct {
    Immediate,
    NumericColon,
    ColonOrComma,
    Other,
}

fn skip_trivia_back(bytes: &[u8], mut i: usize) -> usize {
    while i > 0 {
        match bytes[i - 1] {
            b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c => i -= 1,
            b'/' if i >= 2 && bytes[i - 2] == b'*' => {
                let Some(open) = find_block_comment_start(bytes, i - 2) else {
                    break;
                };
                i = open;
            }
            _ => break,
        }
    }
    i
}

fn find_webpack_string_open(bytes: &[u8], close: usize, quote: u8) -> Option<usize> {
    let floor = close.saturating_sub(256);
    let mut k = close;
    while k > floor {
        k -= 1;
        let b = bytes[k];
        if b == b'\n' || b == b'\r' {
            return None;
        }
        if b == quote && (k == 0 || bytes[k - 1] != b'\\') {
            let inner = &bytes[k + 1..close];
            return (inner.starts_with(b"./") || inner.starts_with(b"../")).then_some(k);
        }
    }
    None
}

#[optimize(size)]
fn is_webpack_prop_before_colon(bytes: &[u8], colon: usize) -> bool {
    let end = skip_trivia_back(bytes, colon);
    if end == 0 {
        return false;
    }
    let key_start = match bytes[end - 1] {
        b'0'..=b'9' => {
            let mut k = end;
            while k > 0 && bytes[k - 1].is_ascii_digit() {
                k -= 1;
            }
            k
        }
        q @ (b'"' | b'\'') => {
            let Some(open) = find_webpack_string_open(bytes, end - 1, q) else {
                return false;
            };
            open
        }
        _ => return false,
    };
    let before = skip_trivia_back(bytes, key_start);
    before > 0 && matches!(bytes[before - 1], b'{' | b',')
}

#[cfg(test)]
pub(super) fn preceded_by_webpack_prop_colon(source: &str, start: u32) -> bool {
    let bytes = source.as_bytes();
    let i = skip_trivia_back(bytes, start as usize);
    if i == 0 || bytes[i - 1] != b':' {
        return false;
    }
    is_webpack_prop_before_colon(bytes, i - 1)
}

pub(super) fn prev_punct_before_fn(source: &str, start: u32) -> PrevPunct {
    let bytes = source.as_bytes();
    let mut i = start as usize;
    while i > 0 {
        i -= 1;
        match bytes[i] {
            b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c => continue,
            b'/' if i > 0 && bytes[i - 1] == b'*' => {
                let Some(open) = find_block_comment_start(bytes, i - 1) else {
                    return PrevPunct::Other;
                };
                i = open;
            }
            b'(' | b'!' => return PrevPunct::Immediate,
            b',' => return PrevPunct::ColonOrComma,
            b':' => {
                return if is_webpack_prop_before_colon(bytes, i) {
                    PrevPunct::NumericColon
                } else {
                    PrevPunct::ColonOrComma
                };
            }
            _ => return PrevPunct::Other,
        }
    }
    PrevPunct::Other
}

#[cfg(test)]
/// Returns true when the token at `start` is immediately preceded by `(` (skipping whitespace).
pub(crate) fn preceded_by_lparen(source: &str, start: u32) -> bool {
    prev_punct_before_fn(source, start) == PrevPunct::Immediate
}

#[inline]
fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80
}

#[inline]
fn is_regex_keyword(word: &[u8]) -> bool {
    matches!(
        word,
        b"return"
            | b"case"
            | b"throw"
            | b"typeof"
            | b"void"
            | b"delete"
            | b"in"
            | b"instanceof"
            | b"new"
            | b"else"
            | b"do"
            | b"of"
            | b"yield"
            | b"await"
    )
}

fn skip_string_bytes(bytes: &[u8], start: usize) -> usize {
    let quote = bytes[start];
    let mut pos = start + 1;
    while pos < bytes.len() {
        pos += swar_string_stop_len(&bytes[pos..], quote);
        if pos >= bytes.len() {
            break;
        }
        match bytes[pos] {
            b'\\' => pos = (pos + 2).min(bytes.len()),
            b if b == quote || b == b'\n' || b == b'\r' => return pos + 1,
            _ => pos += 1,
        }
    }
    bytes.len()
}

#[optimize(size)]
fn prev_byte_allows_regex(bytes: &[u8], start: usize, i: usize) -> bool {
    match bytes[i] {
        b')' | b']' | b'\'' | b'"' | b'`' | b'0'..=b'9' => false,
        b'+' | b'-' if i > start && bytes[i - 1] == bytes[i] => false,
        b if is_ident_byte(b) => {
            let mut lo = i;
            while lo > start && is_ident_byte(bytes[lo - 1]) {
                lo -= 1;
            }
            if lo > start && bytes[lo - 1] == b'.' {
                return false;
            }
            is_regex_keyword(&bytes[lo..=i])
        }
        _ => true,
    }
}

#[optimize(size)]
#[cold]
#[inline(never)]
fn slash_starts_regex(bytes: &[u8], start: usize, pos: usize) -> bool {
    let mut i = pos;
    while i > start {
        i -= 1;
        match bytes[i] {
            b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c => continue,
            b'/' if i > start && bytes[i - 1] == b'*' => {
                let Some(open) = find_block_comment_start(bytes, i - 1).filter(|&o| o >= start)
                else {
                    return true;
                };
                i = open;
            }
            _ => return prev_byte_allows_regex(bytes, start, i),
        }
    }
    true
}

#[optimize(size)]
#[cold]
#[inline(never)]
fn skip_regex_bytes(bytes: &[u8], pos: usize) -> usize {
    let mut i = pos + 1;
    let mut in_cc = false;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i = (i + 2).min(bytes.len()),
            b'[' => {
                in_cc = true;
                i += 1;
            }
            b']' => {
                in_cc = false;
                i += 1;
            }
            b'/' if !in_cc => return i + 1,
            b'\n' | b'\r' => return pos + 1,
            _ => i += 1,
        }
    }
    pos + 1
}

#[optimize(size)]
#[inline(never)]
fn skip_slash_bytes(bytes: &[u8], open_brace: usize, pos: usize) -> usize {
    match bytes.get(pos + 1) {
        Some(&b'/') => {
            let rest = &bytes[pos + 2..];
            pos + 2 + memchr2(b'\n', b'\r', rest).unwrap_or(rest.len())
        }
        Some(&b'*') => {
            let body = &bytes[pos + 2..];
            find_block_comment_end(body).map_or(bytes.len(), |rel| pos + 2 + rel + 2)
        }
        _ if slash_starts_regex(bytes, open_brace, pos) => skip_regex_bytes(bytes, pos),
        _ => pos + 1,
    }
}

#[optimize(size)]
#[cold]
#[inline(never)]
fn prescan_template(
    bytes: &[u8],
    mut pos: usize,
    depth: &mut u32,
    tpl_mask: &mut u64,
    in_tpl: &mut bool,
) -> Option<usize> {
    while pos < bytes.len() {
        match bytes[pos] {
            b'\\' => pos = (pos + 2).min(bytes.len()),
            b'`' => {
                *in_tpl = false;
                return Some(pos + 1);
            }
            b'$' if bytes.get(pos + 1) == Some(&b'{') => {
                if *depth >= 64 {
                    return None;
                }
                *tpl_mask |= 1u64 << *depth;
                *depth += 1;
                *in_tpl = false;
                return Some(pos + 2);
            }
            _ => pos += 1,
        }
    }
    Some(bytes.len())
}

#[inline(never)]
pub(super) fn prescan_should_preparse(
    source: &str,
    open_brace: usize,
    min: usize,
    can_be_iife: bool,
    cache: &mut FxHashMap<u32, u32>,
) -> bool {
    let bytes = source.as_bytes();
    if bytes.get(open_brace) != Some(&b'{') {
        return false;
    }
    if can_be_iife
        && !cache.is_empty()
        && let Some(&end) = cache.get(&(open_brace as u32))
    {
        let end = end as usize;
        return end - open_brace >= min && !is_immediately_invoked(source, end);
    }
    let limit = if can_be_iife {
        bytes.len()
    } else {
        bytes.len().min(open_brace.saturating_add(min))
    };
    let mut opens: SmallVec<[u32; 16]> = SmallVec::new();
    let (mut pos, mut depth, mut tpl_mask, mut in_tpl) = (open_brace + 1, 1u32, 0u64, false);
    while pos < limit {
        if in_tpl {
            let Some(next) = prescan_template(bytes, pos, &mut depth, &mut tpl_mask, &mut in_tpl)
            else {
                #[cfg(test)]
                super::add_prescan_bytes(pos - open_brace);
                return true;
            };
            pos = next;
            continue;
        }
        pos = swar_prescan_skip(bytes, pos, limit);
        if pos >= limit {
            break;
        }
        match bytes[pos] {
            b'{' => {
                depth += 1;
                // Only an unlimited scan can reach an inner body's end, so only it is cached.
                if can_be_iife {
                    opens.push(pos as u32);
                }
                if depth <= 64 {
                    tpl_mask &= !(1u64 << (depth - 1));
                }
                pos += 1;
            }
            b'}' => {
                depth -= 1;
                pos += 1;
                if depth == 0 {
                    #[cfg(test)]
                    super::add_prescan_bytes(pos - open_brace);
                    return pos - open_brace >= min
                        && !(can_be_iife && is_immediately_invoked(source, pos));
                }
                if depth < 64 && (tpl_mask & (1u64 << depth)) != 0 {
                    tpl_mask &= !(1u64 << depth);
                    in_tpl = true;
                } else if can_be_iife
                    && let Some(open) = opens.pop()
                    && pos - open as usize >= min
                {
                    cache.insert(open, pos as u32);
                }
            }
            b'\'' | b'"' => pos = skip_string_bytes(bytes, pos),
            b'`' => {
                in_tpl = true;
                pos += 1;
            }
            b'/' => pos = skip_slash_bytes(bytes, open_brace, pos),
            _ => pos += 1,
        }
    }
    #[cfg(test)]
    super::add_prescan_bytes(pos - open_brace);
    !can_be_iife
}

/// True when `bytes[start..start + count]` are all ASCII hex digits.
#[inline]
fn hex_span(bytes: &[u8], start: usize, count: usize) -> bool {
    bytes
        .get(start..start + count)
        .is_some_and(|s| s.iter().all(u8::is_ascii_hexdigit))
}

#[inline]
fn hex_digit(b: u8) -> u32 {
    match b {
        b'0'..=b'9' => u32::from(b - b'0'),
        b'a'..=b'f' => u32::from(b - b'a' + 10),
        _ => u32::from(b - b'A' + 10),
    }
}

#[inline(always)]
fn brace_unicode_escape(bytes: &[u8], i: usize) -> Option<usize> {
    let close = bytes.get(i + 2..).and_then(|r| memchr(b'}', r))?;
    let digits = &bytes[i + 2..i + 2 + close];
    if digits.is_empty() {
        return None;
    }
    let mut cp = 0u32;
    for &d in digits {
        if !d.is_ascii_hexdigit() {
            return None;
        }
        cp = cp.saturating_mul(16).saturating_add(hex_digit(d));
    }
    if cp > 0x10FFFF {
        return None;
    }
    Some(close)
}

/// Validates string/template escapes without allocating; invalid escapes bail out.
pub(super) fn valid_escapes(bytes: &[u8], strict: bool) -> bool {
    let mut i = 0;
    while let Some(rel) = memchr(b'\\', &bytes[i..]) {
        i += rel + 1;
        let Some(&b) = bytes.get(i) else { return false };
        match b {
            b'x' => {
                if !hex_span(bytes, i + 1, 2) {
                    return false;
                }
                i += 3;
            }
            b'u' => {
                if bytes.get(i + 1) == Some(&b'{') {
                    let Some(close) = brace_unicode_escape(bytes, i) else {
                        return false;
                    };
                    i += close + 3;
                } else {
                    if !hex_span(bytes, i + 1, 4) {
                        return false;
                    }
                    i += 5;
                }
            }
            b'0' if strict && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) => return false,
            b'1'..=b'9' if strict => return false,
            b'\r' if bytes.get(i + 1) == Some(&b'\n') => i += 2,
            _ => i += 1,
        }
    }
    true
}

/// Checks if `bytes[pos..]` starts with `=>` after horizontal whitespace; `None` needs `peek()`.
#[inline]
pub(super) fn ident_is_arrow(bytes: &[u8], mut pos: usize) -> Option<bool> {
    while let Some(&b) = bytes.get(pos) {
        match b {
            b' ' | b'\t' | 0x0B | 0x0C => pos += 1,
            b'\n' | b'\r' => return Some(false),
            b'=' => return Some(bytes.get(pos + 1) == Some(&b'>')),
            b'/' | 0x80..=0xFF => return None,
            _ => return Some(false),
        }
    }
    Some(false)
}

/// Checks if `bytes[pos..]` starts with `:` after whitespace; `None` needs `peek()`.
#[inline]
pub(super) fn ident_followed_by_colon(bytes: &[u8], mut pos: usize) -> Option<bool> {
    while let Some(&b) = bytes.get(pos) {
        match b {
            b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C => pos += 1,
            b':' => return Some(true),
            b'/' | 0x80..=0xFF => return None,
            _ => return Some(false),
        }
    }
    Some(false)
}

#[optimize(size)]
#[cold]
#[inline(never)]
fn skip_single_line_block_comment(bytes: &[u8], pos: usize) -> Option<usize> {
    let mut i = pos + 2;
    while i + 1 < bytes.len() {
        match bytes[i] {
            b'\n' | b'\r' | 0x80..=0xFF => return None,
            b'*' if bytes[i + 1] == b'/' => return Some(i + 2),
            _ => i += 1,
        }
    }
    None
}

#[optimize(size)]
#[cold]
#[inline(never)]
fn skip_template_bytes(bytes: &[u8], start_tick: usize) -> Option<usize> {
    let (mut pos, mut depth, mut tpl_mask, mut in_tpl) = (start_tick + 1, 0u32, 0u64, true);
    while pos < bytes.len() {
        if in_tpl {
            let next = prescan_template(bytes, pos, &mut depth, &mut tpl_mask, &mut in_tpl)?;
            if !in_tpl && depth == 0 {
                return Some(next);
            }
            pos = next;
            continue;
        }
        match bytes[pos] {
            b'{' => {
                depth += 1;
                if depth <= 64 {
                    tpl_mask &= !(1u64 << (depth - 1));
                }
                pos += 1;
            }
            b'}' => {
                depth = depth.checked_sub(1)?;
                pos += 1;
                if depth < 64 && (tpl_mask & (1u64 << depth)) != 0 {
                    tpl_mask &= !(1u64 << depth);
                    in_tpl = true;
                }
            }
            b'\'' | b'"' => pos = skip_string_bytes(bytes, pos),
            b'`' => {
                in_tpl = true;
                pos += 1;
            }
            b'/' => pos = skip_slash_bytes(bytes, start_tick, pos),
            _ => pos += 1,
        }
    }
    None
}

#[inline(always)]
fn arrow_after_close_paren(bytes: &[u8], mut pos: usize) -> Option<bool> {
    while let Some(&w) = bytes.get(pos) {
        match w {
            b' ' | b'\t' | 0x0b | 0x0c => pos += 1,
            b'\n' | b'\r' => return Some(false),
            b'=' => return Some(bytes.get(pos + 1) == Some(&b'>')),
            b'/' if bytes.get(pos + 1) == Some(&b'*') => {
                let Some(end) = skip_single_line_block_comment(bytes, pos) else {
                    return Some(false);
                };
                pos = end;
            }
            b'/' => return Some(false),
            0x80..=0xFF => return None,
            _ => return Some(false),
        }
    }
    Some(false)
}

// Fast flat-paren scan avoids `SmallVec` overhead on the common case; nested `(`
// after an expression delegates to `paren_is_arrow_nested` to stay linear.
pub(super) fn paren_is_arrow(bytes: &[u8], open: usize, cache: &mut ArrowCache) -> Option<bool> {
    if let Some(cached) = cache.lookup_scan(open as u32) {
        match cached {
            ParenArrow::No => return Some(false),
            ParenArrow::Definite => return Some(true),
            ParenArrow::Maybe => {}
        }
    }
    if bytes.get(open) != Some(&b'(') {
        return Some(false);
    }
    let (mut pos, mut has_expr, mut saw_arrow) = (open + 1, false, false);
    while let Some(&b) = bytes.get(pos) {
        match b {
            b'(' => {
                if !has_expr {
                    #[cfg(test)]
                    super::super::expr::add_arrow_scan_bytes(pos + 1 - open);
                    return Some(false);
                }
                return paren_is_arrow_nested(bytes, open, pos, saw_arrow, cache);
            }
            b')' => {
                #[cfg(test)]
                super::super::expr::add_arrow_scan_bytes(pos + 1 - open);
                return arrow_after_close_paren(bytes, pos + 1);
            }
            b'"' | b'\'' => pos = skip_string_bytes(bytes, pos),
            b'.' if !has_expr => {
                if bytes.get(pos + 1) == Some(&b'.') && bytes.get(pos + 2) == Some(&b'.') {
                    pos += 3;
                } else if bytes.get(pos + 1).is_some_and(u8::is_ascii_digit) {
                    pos += 1;
                } else {
                    pos += 1;
                    break;
                }
            }
            b'=' => {
                if !has_expr && matches!(bytes.get(pos + 1), Some(b'=' | b'>')) {
                    pos += 1;
                    break;
                }
                if bytes.get(pos + 1) == Some(&b'>') {
                    saw_arrow = true;
                }
                has_expr = true;
                pos += 1;
            }
            b'[' => {
                has_expr = true;
                pos += 1;
            }
            b';' | b'?' | b'!' | b'~' | b'^' | b'&' | b'|' | b'<' | b'>' | b'+' | b'-' | b'*'
            | b'%'
                if !has_expr =>
            {
                pos += 1;
                break;
            }
            b'`' => {
                if !has_expr {
                    pos += 1;
                    break;
                }
                saw_arrow = true;
                let Some(next) = skip_template_bytes(bytes, pos) else {
                    #[cfg(test)]
                    super::super::expr::add_arrow_scan_bytes(pos - open);
                    return None;
                };
                pos = next;
            }
            b'/' => {
                if !has_expr && !matches!(bytes.get(pos + 1), Some(b'/' | b'*')) {
                    pos += 1;
                    break;
                }
                pos = skip_slash_bytes(bytes, open, pos);
            }
            _ => pos += 1,
        }
    }
    let _ = pos;
    #[cfg(test)]
    super::super::expr::add_arrow_scan_bytes(pos - open);
    Some(false)
}

// Entered only after `has_expr` is true, so all `!has_expr` bails are unreachable
// and inner opens are cached in `ArrowCache` to prevent quadratic re-scans.
#[cold]
#[inline(never)]
#[optimize(size)]
fn paren_is_arrow_nested(
    bytes: &[u8],
    open: usize,
    nested_open: usize,
    mut saw_arrow: bool,
    cache: &mut ArrowCache,
) -> Option<bool> {
    let mut opens: SmallVec<[u32; 16]> = SmallVec::new();
    opens.push(open as u32);
    opens.push(nested_open as u32);
    let mut inner: SmallVec<[(u32, ParenArrow); 8]> = SmallVec::new();
    let mut pos = nested_open + 1;
    let mut res = Some(false);
    let mut range_set = false;
    while let Some(&b) = bytes.get(pos) {
        match b {
            b'(' => {
                opens.push(pos as u32);
                pos += 1;
            }
            b')' => {
                let Some(inner_open) = opens.pop() else {
                    break;
                };
                pos += 1;
                let arrow = arrow_after_close_paren(bytes, pos);
                if opens.is_empty() {
                    if arrow == Some(false) && !saw_arrow {
                        cache.no_arrow_range = (open as u32, (pos - 1) as u32);
                        range_set = true;
                    }
                    res = arrow;
                    break;
                }
                match arrow {
                    Some(false) => inner.push((inner_open, ParenArrow::No)),
                    Some(true) => {
                        saw_arrow = true;
                        inner.push((inner_open, ParenArrow::Definite));
                    }
                    None => saw_arrow = true,
                }
            }
            b'"' | b'\'' => pos = skip_string_bytes(bytes, pos),
            b'=' => {
                if bytes.get(pos + 1) == Some(&b'>') {
                    saw_arrow = true;
                }
                pos += 1;
            }
            b'`' => {
                saw_arrow = true;
                let Some(next) = skip_template_bytes(bytes, pos) else {
                    res = None;
                    break;
                };
                pos = next;
            }
            b'/' => pos = skip_slash_bytes(bytes, open, pos),
            _ => pos += 1,
        }
    }
    let _ = pos;
    #[cfg(test)]
    super::super::expr::add_arrow_scan_bytes(pos - open);
    if !range_set {
        for (inner_open, tag) in inner {
            match tag {
                ParenArrow::No => cache.record_scan(inner_open, ParenArrow::No),
                _ => cache.record_inner(bytes, inner_open, tag),
            }
        }
        if res == Some(false) {
            for &inner_open in opens.iter().skip(1) {
                cache.record_scan(inner_open, ParenArrow::No);
            }
        }
    }
    res
}
