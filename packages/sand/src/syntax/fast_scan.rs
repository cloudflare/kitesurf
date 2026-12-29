// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

//! Single-pass byte-level stylesheet scanner with zero token allocation.

use crate::limits::StyleLimits;

use super::Span;

#[derive(Clone, Debug)]
pub enum FastRule {
    LeafStyle {
        selector: Span,
        decls: Span,
    },
    NestedStyle {
        rule_span: Span,
    },
    At {
        name: Span,
        prelude: Span,
        block: Option<Span>,
        nested: Box<[FastRule]>,
    },
}

// Byte classification: 0 ordinary, 1 {, 2 }, 3 ;, 4 (, 5 [, 6 quote, 7 /, 8 \.
const SPECIAL: [u8; 256] = {
    let mut table = [0u8; 256];
    table[b'{' as usize] = 1;
    table[b'}' as usize] = 2;
    table[b';' as usize] = 3;
    table[b'(' as usize] = 4;
    table[b'[' as usize] = 5;
    table[b'"' as usize] = 6;
    table[b'\'' as usize] = 6;
    table[b'/' as usize] = 7;
    table[b'\\' as usize] = 8;
    table
};

// Balanced-group byte classes: 0 ordinary, 1 '(', 2 ')', 3 '[', 4 ']', 5 quote,
// comment or escape byte (scanned by skip_opaque), 6 '{', 7 '}'.
const BALANCED: [u8; 256] = {
    let mut table = [0u8; 256];
    table[b'(' as usize] = 1;
    table[b')' as usize] = 2;
    table[b'[' as usize] = 3;
    table[b']' as usize] = 4;
    table[b'"' as usize] = 5;
    table[b'\'' as usize] = 5;
    table[b'/' as usize] = 5;
    table[b'\\' as usize] = 5;
    table[b'{' as usize] = 6;
    table[b'}' as usize] = 7;
    table
};

/// Builds a 256-byte stop table holding a 1 at each byte of `stops`.
const fn make_stop_table(stops: &[u8]) -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut k = 0;
    while k < stops.len() {
        table[stops[k] as usize] = 1;
        k += 1;
    }
    table
}

// Stop tables of the plain-byte fast path: the 4-byte loop skips a chunk that
// holds no byte with a 1 entry, so SPECIAL and BALANCED serve as stop tables
// directly and the remaining tables cover the quote and comment scans.
const STAR_STOPS: [u8; 256] = make_stop_table(b"*");
const DQUOTE_STOPS: [u8; 256] = make_stop_table(b"\"\\\n\r\x0c");
const OPAQUE_STARTS: [u8; 256] = make_stop_table(b"\"'/\\");
const GROUP_STOPS: [u8; 256] = make_stop_table(b",()[\"'/\\");
const SQUOTE_STOPS: [u8; 256] = make_stop_table(b"'\\\n\r\x0c");

const DECL_AT: [&str; 8] = [
    "property",
    "keyframes",
    "-webkit-keyframes",
    "font-face",
    "page",
    "counter-style",
    "font-palette-values",
    "viewport",
];

const fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b >= 0x80
}

/// Nonzero for every byte that cannot be part of an identifier without an escape.
const NON_IDENT: [u8; 256] = {
    let mut table = [0u8; 256];
    let mut byte = 0usize;
    while byte < 256 {
        table[byte] = !is_ident_byte(byte as u8) as u8;
        byte += 1;
    }
    table
};

/// Advances `i` over 4-byte chunks of `bytes[i..hi]` that hold no stop byte.
#[inline]
fn skip_plain_css_bytes(bytes: &[u8], mut i: usize, hi: usize, stops: &[u8; 256]) -> usize {
    let end = hi.min(bytes.len());
    for chunk in bytes.get(i..end).unwrap_or(&[]).chunks_exact(4) {
        let Ok(c) = <[u8; 4]>::try_from(chunk) else {
            break;
        };
        let hit = stops[c[0] as usize]
            | stops[c[1] as usize]
            | stops[c[2] as usize]
            | stops[c[3] as usize];
        if hit != 0 {
            break;
        }
        i += 4;
    }
    i
}

#[cold]
fn is_valid_escape(bytes: &[u8], i: usize, hi: usize) -> bool {
    i + 1 < hi
        && bytes.get(i) == Some(&b'\\')
        && bytes
            .get(i + 1)
            .is_some_and(|&c| !matches!(c, b'\n' | b'\r' | 0x0c))
}

#[cold]
fn escape_end(bytes: &[u8], i: usize, hi: usize) -> usize {
    if !is_valid_escape(bytes, i, hi) {
        return (i + 1).min(hi);
    }
    let mut j = i + 1;
    if !bytes.get(j).is_some_and(u8::is_ascii_hexdigit) {
        return (j + 1).min(hi);
    }
    let mut n = 0usize;
    while n < 6 && j < hi && bytes.get(j).is_some_and(u8::is_ascii_hexdigit) {
        j += 1;
        n += 1;
    }
    if bytes
        .get(j)
        .is_some_and(|&c| matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0c))
    {
        j += 1;
        if bytes.get(j - 1) == Some(&b'\r') && bytes.get(j) == Some(&b'\n') {
            j += 1;
        }
    }
    j.min(hi)
}

pub(crate) fn starts_ident(bytes: &[u8], i: usize, hi: usize) -> bool {
    if i >= hi {
        return false;
    }
    match bytes.get(i).copied() {
        Some(b'a'..=b'z' | b'A'..=b'Z' | b'_' | 0x80..=0xFF) => true,
        Some(b'-') => {
            let after = bytes.get(i + 1).copied();
            i + 1 < hi
                && (after.is_some_and(|b| is_ident_byte(b) && !b.is_ascii_digit())
                    || is_valid_escape(bytes, i + 1, hi))
        }
        Some(b'\\') => is_valid_escape(bytes, i, hi),
        _ => false,
    }
}

pub(crate) fn scan_ident(bytes: &[u8], mut i: usize, hi: usize) -> usize {
    while i < hi {
        let Some(&b) = bytes.get(i) else {
            break;
        };
        if is_ident_byte(b) {
            i += 1;
        } else if b == b'\\' && is_valid_escape(bytes, i, hi) {
            i = escape_end(bytes, i, hi);
        } else {
            break;
        }
    }
    i.min(hi)
}

fn at_rule(name: Span, prelude: Span, block: Option<Span>, nested: Box<[FastRule]>) -> FastRule {
    FastRule::At {
        name,
        prelude,
        block,
        nested,
    }
}

#[cold]
fn opaque_eof(hi: usize) -> Option<usize> {
    Some(hi)
}

/// End of the escape, string or comment at `i`, or `None` when none starts there.
#[inline(always)]
pub(crate) fn skip_opaque(bytes: &[u8], i: usize, hi: usize) -> Option<usize> {
    let &b = bytes.get(i)?;
    if OPAQUE_STARTS[b as usize] == 0 {
        return None;
    }
    skip_opaque_token(bytes, i, hi, b)
}

/// First `stop`, a comma or closing parenthesis, at or after `start` that is outside
/// strings, comments, escapes and nested groups.
pub(crate) fn find_outside_groups(bytes: &[u8], start: usize, stop: u8) -> Option<usize> {
    let mut index = start;
    loop {
        index = skip_plain_css_bytes(bytes, index, bytes.len(), &GROUP_STOPS);
        let rest = bytes.get(index..)?;
        index += rest.iter().position(|&b| GROUP_STOPS[b as usize] != 0)?;
        let &byte = bytes.get(index)?;
        if byte == stop {
            return Some(index);
        }
        index = match byte {
            b'(' | b'[' => skip_balanced(bytes, index, bytes.len(), byte),
            b'\\' if bytes.get(index + 1).is_some_and(u8::is_ascii_punctuation) => index + 2,
            _ => skip_opaque(bytes, index, bytes.len()).unwrap_or(index + 1),
        };
    }
}

/// Whether `bytes` may hold an escape, string or comment.
pub(crate) fn has_opaque_start(bytes: &[u8]) -> bool {
    let plain_end = skip_plain_css_bytes(bytes, 0, bytes.len(), &OPAQUE_STARTS);
    bytes
        .get(plain_end..)
        .is_some_and(|rest| rest.iter().any(|&b| OPAQUE_STARTS[b as usize] != 0))
}

#[inline(never)]
fn skip_opaque_token(bytes: &[u8], i: usize, hi: usize, b: u8) -> Option<usize> {
    if b == b'\\' {
        return Some(escape_end(bytes, i, hi));
    }
    if b == b'"' || b == b'\'' {
        let stops: &[u8; 256] = if b == b'"' {
            &DQUOTE_STOPS
        } else {
            &SQUOTE_STOPS
        };
        let mut j = i + 1;
        while j < hi {
            let Some(&c) = bytes.get(j) else {
                break;
            };
            if c == b {
                return Some((j + 1).min(hi));
            }
            if c == b'\\' {
                let next = bytes.get(j + 1).copied();
                if next.is_some_and(|b| b.is_ascii_hexdigit()) {
                    j = escape_end(bytes, j, hi);
                } else if next == Some(b'\r') && bytes.get(j + 2) == Some(&b'\n') {
                    j = (j + 3).min(hi);
                } else {
                    j = (j + 2).min(hi);
                }
            } else if matches!(c, b'\n' | b'\r' | 0x0c) {
                return Some(j);
            } else {
                let next = skip_plain_css_bytes(bytes, j, hi, stops);
                j = if next > j { next } else { j + 1 };
            }
        }
        return opaque_eof(hi);
    }
    if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
        let mut j = i + 2;
        while j + 1 < hi {
            let Some(&c) = bytes.get(j) else {
                break;
            };
            if c == b'*' && bytes.get(j + 1) == Some(&b'/') {
                return Some(j + 2);
            }
            let next = skip_plain_css_bytes(bytes, j, hi - 1, &STAR_STOPS);
            j = if next > j { next } else { j + 1 };
        }
        return opaque_eof(hi);
    }
    None
}

fn ident_start_before(bytes: &[u8], open: usize, hi: usize) -> usize {
    let mut s = open;
    while s > 0 {
        let b = bytes[s - 1];
        if is_ident_byte(b) || (b == b'\\' && is_valid_escape(bytes, s - 1, hi)) {
            s -= 1;
            continue;
        }
        if !matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0c) {
            let mut slashes = 0usize;
            let mut k = s - 1;
            while k > 0 && bytes.get(k - 1) == Some(&b'\\') {
                slashes += 1;
                k -= 1;
            }
            if slashes % 2 == 1 {
                s = k;
                continue;
            }
            break;
        }
        let mut ws = s - 1;
        if b == b'\n' && ws > 0 && bytes[ws - 1] == b'\r' {
            ws -= 1;
        }
        let mut p = ws;
        let mut hex = 0usize;
        while hex < 6 && p > 0 && bytes[p - 1].is_ascii_hexdigit() {
            p -= 1;
            hex += 1;
        }
        let bs = if hex > 0 && p > 0 && bytes[p - 1] == b'\\' {
            p - 1
        } else if hex == 0 && ws > 0 && bytes[ws - 1] == b'\\' {
            ws - 1
        } else {
            break;
        };
        let mut slashes = 0usize;
        let mut k = bs;
        while k > 0 && bytes[k - 1] == b'\\' {
            slashes += 1;
            k -= 1;
        }
        if slashes % 2 == 1 || !is_valid_escape(bytes, bs, hi) || escape_end(bytes, bs, hi) != s {
            break;
        }
        s = bs;
    }
    s
}

fn ident_is_url(bytes: &[u8], start: usize, open: usize) -> bool {
    let Some(raw) = bytes.get(start..open) else {
        return false;
    };
    if !raw.contains(&b'\\') {
        return raw.eq_ignore_ascii_case(b"url");
    }
    let Ok(raw) = std::str::from_utf8(raw) else {
        return false;
    };
    crate::ascii::eq_ci(&super::tokenizer::unescape_css(raw), "url")
}

/// End of the unquoted `url(` token whose parenthesis is at `open`, or `None` for other groups.
#[inline(always)]
pub(crate) fn unquoted_url_end(bytes: &[u8], open: usize, hi: usize) -> Option<usize> {
    if !may_name_url(bytes, open) {
        return None;
    }
    unquoted_url_token_end(bytes, open, hi)
}

/// Cheap test that the name before `open` may be `url`: it ends in `l`, or in an escape
/// of it, which takes at most nine bytes.
#[inline(always)]
fn may_name_url(bytes: &[u8], open: usize) -> bool {
    let last = open.checked_sub(1).and_then(|at| bytes.get(at));
    let Some(&last) = last else {
        return false;
    };
    if last | 0x20 == b'l' {
        return true;
    }
    (last.is_ascii_hexdigit() || last.is_ascii_whitespace())
        && bytes
            .get(open.saturating_sub(9)..open)
            .is_some_and(|tail| tail.contains(&b'\\'))
}

#[inline(never)]
fn unquoted_url_token_end(bytes: &[u8], open: usize, hi: usize) -> Option<usize> {
    let start = ident_start_before(bytes, open, hi);
    if start >= open || !ident_is_url(bytes, start, open) {
        return None;
    }
    if start > 0 && matches!(bytes.get(start - 1), Some(b'#' | b'@')) {
        return None;
    }
    let mut j = open + 1;
    while bytes.get(j).is_some_and(|b| b.is_ascii_whitespace()) {
        j += 1;
    }
    if matches!(bytes.get(j), Some(b'"' | b'\'')) {
        return None;
    }
    while j < hi && bytes.get(j) != Some(&b')') {
        let b = bytes.get(j).copied().unwrap_or(0);
        j = if b == b'\\' && is_valid_escape(bytes, j, hi) {
            escape_end(bytes, j, hi)
        } else {
            j + 1
        };
    }
    Some((j + 1).min(hi))
}

// Balanced-group nesting stack: two bits per open delimiter, paren=0, bracket=1, brace=2.
// A group past 32 levels goes to skip_deep_group instead.
#[derive(Clone, Copy, Default)]
struct GroupStack {
    bits: u64,
    depth: u32,
}

impl GroupStack {
    #[inline]
    fn is_full(self) -> bool {
        self.depth >= 32
    }

    #[inline]
    fn is_flat(self) -> bool {
        self.depth == 0
    }

    #[inline]
    fn push(&mut self, kind: u8) {
        self.bits = (self.bits << 2) | u64::from(kind);
        self.depth += 1;
    }

    #[inline]
    fn close(&mut self, kind: u8) -> bool {
        if self.depth == 0 || (self.bits & 3) != u64::from(kind) {
            return false;
        }
        self.bits >>= 2;
        self.depth -= 1;
        self.depth == 0
    }
}

/// Returns the end of the group opened at `open`, whatever its depth.
#[cold]
#[inline(never)]
fn skip_deep_group(bytes: &[u8], open: usize, hi: usize) -> usize {
    let mut closers: Vec<u8> = Vec::new();
    let mut i = open;
    while let Some(&byte) = bytes.get(i).filter(|_| i < hi) {
        let mut next = i + 1;
        match byte {
            b'(' => match unquoted_url_end(bytes, i, hi) {
                Some(end) => next = end,
                None => closers.push(b')'),
            },
            b'[' => closers.push(b']'),
            b'{' => closers.push(b'}'),
            b'"' | b'\'' | b'\\' | b'/' => next = skip_opaque(bytes, i, hi).unwrap_or(next),
            _ if closers.last() == Some(&byte) => {
                closers.pop();
            }
            _ => {}
        }
        if closers.is_empty() {
            return next;
        }
        i = next;
    }
    hi
}

#[inline(never)]
pub(crate) fn skip_balanced(bytes: &[u8], i: usize, hi: usize, open: u8) -> usize {
    if open == b'(' {
        if let Some(end) = unquoted_url_end(bytes, i, hi) {
            return end;
        }
    }
    let mut stack = GroupStack::default();
    stack.push(if open == b'[' { 1 } else { 0 });
    let mut scan = i.saturating_add(1);
    'scan: while scan < hi {
        let base = skip_plain_css_bytes(bytes, scan, hi, &BALANCED);
        for (off, &byte) in bytes.get(base..hi).unwrap_or(&[]).iter().enumerate() {
            let class = BALANCED[byte as usize];
            if class == 0 {
                continue;
            }
            let pos = base + off;
            if class == 5 {
                scan = skip_opaque(bytes, pos, hi).unwrap_or(pos + 1);
                continue 'scan;
            }
            if stack.is_full() && matches!(byte, b'(' | b'[' | b'{') {
                scan = skip_deep_group(bytes, pos, hi);
                continue 'scan;
            }
            match byte {
                b'(' => {
                    if let Some(end) = unquoted_url_end(bytes, pos, hi) {
                        scan = end;
                        continue 'scan;
                    }
                    stack.push(0);
                }
                b')' if stack.close(0) => return pos + 1,
                b'[' => stack.push(1),
                b']' if stack.close(1) => return pos + 1,
                b'{' => stack.push(2),
                b'}' if stack.close(2) => return pos + 1,
                _ => {}
            }
        }
        return hi;
    }
    hi
}

// Finds the next byte in a SPECIAL class at or after i, below hi.
#[inline]
fn next_special(bytes: &[u8], i: usize, hi: usize) -> Option<(usize, u8)> {
    #[cfg(test)]
    crate::test_support::bump_work(1);
    let i = skip_plain_css_bytes(bytes, i, hi, &SPECIAL);
    let slice = bytes.get(i..hi).unwrap_or(&[]);
    for (off, &byte) in slice.iter().enumerate() {
        if SPECIAL[byte as usize] != 0 {
            return Some((i + off, byte));
        }
    }
    None
}

/// Finds the `{` or `;` that ends a prelude. `in_block` also stops at the `}` of the parent block.
/// `stop_at_semi` is false for qualified rules outside a style rule block.
#[inline(never)]
pub(crate) fn scan_statement(
    bytes: &[u8],
    mut i: usize,
    hi: usize,
    in_block: bool,
    stop_at_semi: bool,
) -> (usize, u8) {
    #[cfg(test)]
    crate::test_support::bump_work(1);
    while let Some((pos, byte)) = next_special(bytes, i, hi) {
        let class = SPECIAL[byte as usize];
        if class == 1 || (stop_at_semi && class == 3) || (in_block && class == 2) {
            return (pos, byte);
        }
        i = match class {
            4 => skip_balanced(bytes, pos, hi, b'('),
            5 => skip_balanced(bytes, pos, hi, b'['),
            _ => skip_opaque(bytes, pos, hi).unwrap_or(pos + 1),
        };
    }
    (hi, 0)
}

#[inline(never)]
pub(crate) fn scan_block_has_nested_brace(bytes: &[u8], mut i: usize, hi: usize) -> (usize, bool) {
    #[cfg(test)]
    crate::test_support::bump_work(1);
    let mut depth = 1u32;
    let mut has_inner = false;
    while let Some((pos, byte)) = next_special(bytes, i, hi) {
        i = match SPECIAL[byte as usize] {
            1 => {
                depth += 1;
                has_inner = true;
                pos + 1
            }
            2 => {
                depth -= 1;
                if depth == 0 {
                    return (pos, has_inner);
                }
                pos + 1
            }
            3 => pos + 1,
            4 => skip_balanced(bytes, pos, hi, b'('),
            5 => skip_balanced(bytes, pos, hi, b'['),
            _ => skip_opaque(bytes, pos, hi).unwrap_or(pos + 1),
        };
    }
    (hi, has_inner)
}

fn skip_trivia_impl<const SKIP_SEMI: bool>(bytes: &[u8], mut i: usize, hi: usize) -> usize {
    loop {
        while i < hi {
            let Some(&b) = bytes.get(i) else {
                break;
            };
            if !b.is_ascii_whitespace() && !(SKIP_SEMI && b == b';') {
                break;
            }
            i += 1;
        }
        let Some(&b) = bytes.get(i) else {
            break;
        };
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            match skip_opaque(bytes, i, hi) {
                Some(next) => {
                    i = next;
                    continue;
                }
                None => break,
            }
        }
        break;
    }
    i
}

/// Skips whitespace and comments, leaving semicolons in a prelude.
#[inline(never)]
pub(crate) fn skip_trivia(bytes: &[u8], i: usize, hi: usize) -> usize {
    skip_trivia_impl::<false>(bytes, i, hi)
}

/// Skips whitespace, comments and semicolons between declarations.
#[inline(never)]
pub(crate) fn skip_decl_trivia(bytes: &[u8], i: usize, hi: usize) -> usize {
    skip_trivia_impl::<true>(bytes, i, hi)
}

/// Skips trivia at the top level of a stylesheet, where CDO and CDC are ignored.
#[inline(never)]
pub(crate) fn skip_top_level_trivia(bytes: &[u8], mut i: usize, hi: usize) -> usize {
    loop {
        i = skip_trivia(bytes, i, hi);
        if i + 4 <= hi && bytes.get(i..i + 4) == Some(&b"<!--"[..]) {
            i += 4;
        } else if i + 3 <= hi && bytes.get(i..i + 3) == Some(&b"-->"[..]) {
            i += 3;
        } else {
            return i;
        }
    }
}

#[inline(never)]
pub(crate) fn trim_span(bytes: &[u8], lo: usize, hi: usize) -> Span {
    let slice = bytes.get(lo..hi).unwrap_or(&[]);
    let mut start = 0;
    while let Some(&b) = slice.get(start) {
        if !b.is_ascii_whitespace() {
            break;
        }
        start += 1;
    }
    let mut end = slice.len();
    while end > start {
        let Some(&b) = slice.get(end - 1) else {
            break;
        };
        if !b.is_ascii_whitespace() {
            break;
        }
        end -= 1;
    }
    Span::new((lo + start) as u32, (lo + end) as u32)
}

/// One declaration scanned from bytes without token allocation.
pub(crate) struct DeclScan {
    pub(crate) has_block: bool,
    pub(crate) end: usize,
    pub(crate) name_span: Span,
    pub(crate) value_span: Option<Span>,
    pub(crate) important: bool,
    pub(crate) bad_bang: bool,
}

fn is_important_unit(bytes: &[u8], unit: Option<(usize, usize)>) -> bool {
    let Some((lo, hi)) = unit else {
        return false;
    };
    let Some(raw) = bytes.get(lo..hi) else {
        return false;
    };
    if raw.len() == 9 && raw.eq_ignore_ascii_case(b"important") {
        return true;
    }
    raw.contains(&b'\\')
        && std::str::from_utf8(raw)
            .is_ok_and(|t| super::tokenizer::unescape_css(t).eq_ignore_ascii_case("important"))
}

fn span_bounds(first: Option<usize>, last: Option<usize>, default: usize) -> Span {
    match (first, last) {
        (Some(first), Some(last)) => Span::new(first as u32, last as u32),
        _ => Span::new(default as u32, default as u32),
    }
}

// Declaration stop bytes: CSS whitespace plus top-level syntax delimiters.
const DECL_SPECIAL: [u8; 256] = {
    let mut table = [0u8; 256];
    table[b' ' as usize] = 1;
    table[b'\t' as usize] = 1;
    table[b'\n' as usize] = 1;
    table[b'\r' as usize] = 1;
    table[0x0c] = 1;
    table[b';' as usize] = 1;
    table[b'{' as usize] = 1;
    table[b'}' as usize] = 1;
    table[b':' as usize] = 1;
    table[b'(' as usize] = 1;
    table[b')' as usize] = 1;
    table[b'[' as usize] = 1;
    table[b']' as usize] = 1;
    table[b'!' as usize] = 1;
    table[b'"' as usize] = 1;
    table[b'\'' as usize] = 1;
    table[b'\\' as usize] = 1;
    table[b'/' as usize] = 1;
    table
};

#[inline]
fn is_decl_special(byte: u8) -> bool {
    DECL_SPECIAL[byte as usize] != 0
}

/// Steps over one group byte; `url(` skips to its close without nesting.
#[inline(never)]
fn step_group_byte(
    bytes: &[u8],
    i: usize,
    hi: usize,
    byte: u8,
    mut groups: GroupStack,
) -> (usize, GroupStack) {
    if groups.is_full() && matches!(byte, b'(' | b'[' | b'{') {
        return (skip_deep_group(bytes, i, hi), groups);
    }
    match byte {
        b'(' => {
            if let Some(end) = unquoted_url_end(bytes, i, hi) {
                return (end, groups);
            }
            groups.push(0);
        }
        b')' => {
            groups.close(0);
        }
        b'[' => groups.push(1),
        b']' => {
            groups.close(1);
        }
        b'{' => groups.push(2),
        b'}' => {
            groups.close(2);
        }
        _ => {}
    }
    (i + 1, groups)
}

/// Skips a comment in a declaration; unterminated comments swallow the rest.
#[cold]
#[inline(never)]
fn skip_decl_comment(bytes: &[u8], i: usize, hi: usize) -> usize {
    skip_opaque(bytes, i, hi).unwrap_or(hi)
}

/// Skips a string or escape sequence inside a declaration value.
#[inline(never)]
fn skip_decl_opaque(bytes: &[u8], i: usize, hi: usize) -> usize {
    skip_opaque(bytes, i, hi).unwrap_or(i + 1)
}

/// Strips a trailing `!important` unit from a declaration value.
#[inline(never)]
fn strip_important(
    bytes: &[u8],
    last: Option<(usize, usize)>,
    second: Option<(usize, usize)>,
    third: Option<(usize, usize)>,
    end: usize,
) -> (usize, bool, Option<(usize, usize)>) {
    let bang = second.filter(|(lo, hi)| *hi == *lo + 1 && bytes.get(*lo) == Some(&b'!'));
    match bang {
        Some((lo, _)) if is_important_unit(bytes, last) => (lo, true, third),
        _ => (end, false, last),
    }
}

/// How a byte run splits into units: a declaration splits its name from its
/// value at the first top-level `:` and stops at `;` or `}`; a value neither.
#[derive(Clone, Copy, Eq, PartialEq)]
enum ScanMode {
    Declaration,
    Value,
}

/// Scans one declaration or value byte run from `start` to `hi`.
fn scan_decl_run(
    bytes: &[u8],
    start: usize,
    hi: usize,
    detect_block: bool,
    mode: ScanMode,
) -> DeclScan {
    let mut depth = GroupStack::default();
    let mut colon = match mode {
        ScanMode::Value => Some(start),
        ScanMode::Declaration => None,
    };
    let mut has_block = false;
    let (mut name_first, mut name_last) = (None, None);
    let mut value_first: Option<usize> = None;
    let mut last: Option<(usize, usize)> = None;
    let mut second: Option<(usize, usize)> = None;
    let mut third: Option<(usize, usize)> = None;
    let mut first_bang: Option<usize> = None;
    let mut i = start;
    while i < hi {
        let b = bytes.get(i).copied().unwrap_or(0);
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = skip_decl_comment(bytes, i, hi);
            continue;
        }
        let flat = depth.is_flat();
        if flat && mode == ScanMode::Declaration && (b == b';' || b == b'}') {
            break;
        }
        if flat && mode == ScanMode::Declaration && b == b'{' {
            let custom = name_first
                .zip(name_last)
                .is_some_and(|(lo, end)| bytes.get(lo..end).is_some_and(is_custom_name));
            if colon.is_none() || (detect_block && !custom) {
                has_block = true;
                break;
            }
        }
        if b == b':' && flat && colon.is_none() {
            colon = Some(i);
            i += 1;
            continue;
        }
        let unit_start = i;
        let unit_end;
        match b {
            b'(' | b')' | b'[' | b']' | b'{' | b'}' => {
                let (end, next) = step_group_byte(bytes, i, hi, b, depth);
                depth = next;
                unit_end = end;
            }
            b'<' if i + 4 <= hi && bytes.get(i..i + 4) == Some(b"<!--".as_slice()) => {
                unit_end = i + 4;
            }
            b'!' => {
                if colon.is_some() && flat && first_bang.is_none() {
                    first_bang = Some(i);
                }
                unit_end = i + 1;
            }
            b'"' | b'\'' => {
                unit_end = skip_decl_opaque(bytes, i, hi);
            }
            b'\\' => {
                unit_end = scan_ident(bytes, i, hi).max(i + 1);
            }
            b'/' => {
                unit_end = i + 1;
            }
            _ => {
                let limit = hi.min(bytes.len());
                let scan_from = skip_plain_css_bytes(bytes, i + 1, limit, &DECL_SPECIAL);
                let rest = bytes.get(scan_from..limit).unwrap_or(&[]);
                unit_end = match rest.iter().position(|&c| is_decl_special(c)) {
                    Some(off) => {
                        let stop = scan_from + off;
                        if bytes.get(stop) == Some(&b'\\') && is_valid_escape(bytes, stop, hi) {
                            scan_ident(bytes, stop, hi)
                        } else {
                            stop
                        }
                    }
                    None => hi,
                };
            }
        }
        i = unit_end;
        if colon.is_none() {
            if name_first.is_none() {
                name_first = Some(unit_start);
            }
            name_last = Some(unit_end);
        } else {
            if value_first.is_none() {
                value_first = Some(unit_start);
            }
            third = second;
            second = last;
            last = Some((unit_start, unit_end));
        }
    }
    let end = i;
    let (value_end, important, value_last) = if depth.is_flat() {
        strip_important(bytes, last, second, third, end)
    } else {
        (end, false, last)
    };
    let bad_bang = first_bang.is_some_and(|bang| bang < value_end);
    let name_span = span_bounds(name_first, name_last, start);
    let value_span = colon.map(|c| span_bounds(value_first, value_last.map(|(_, hi)| hi), c + 1));
    DeclScan {
        has_block,
        end,
        name_span,
        value_span,
        important,
        bad_bang,
    }
}

/// Scans one declaration at `start`, stopping at a top-level terminator.
pub(crate) fn scan_declaration(
    bytes: &[u8],
    start: usize,
    hi: usize,
    detect_block: bool,
) -> DeclScan {
    #[cfg(test)]
    crate::test_support::bump_work(1);
    scan_decl_run(bytes, start, hi, detect_block, ScanMode::Declaration)
}

/// Whether a declaration name is one CSS identifier, property or custom name.
pub(crate) fn is_valid_decl_name(bytes: &[u8], lo: usize, hi: usize) -> bool {
    if hi > bytes.len() || !starts_ident(bytes, lo, hi) {
        return false;
    }
    let plain_end = skip_plain_css_bytes(bytes, lo, hi, &NON_IDENT);
    scan_ident(bytes, plain_end, hi) == hi
}

/// Whether a raw declaration name is a custom property name after unescaping.
pub(crate) fn is_custom_name(raw: &[u8]) -> bool {
    raw.starts_with(b"--")
        || (raw.contains(&b'\\')
            && std::str::from_utf8(raw)
                .is_ok_and(|text| super::tokenizer::unescape_css(text).starts_with("--")))
}

/// Whether the token at `pos` is a custom property name, without scanning plain names.
pub(crate) fn starts_custom_name(bytes: &[u8], pos: usize, hi: usize) -> bool {
    if bytes.get(pos) == Some(&b'-') && bytes.get(pos + 1) == Some(&b'-') {
        return true;
    }
    bytes
        .get(pos..pos + 2)
        .is_some_and(|head| head.contains(&b'\\'))
        && bytes
            .get(pos..scan_ident(bytes, pos, hi))
            .is_some_and(is_custom_name)
}

/// Strips a trailing `!important` unit from a value and rejects any other bang.
pub(crate) fn strip_important_span(bytes: &[u8]) -> Option<Span> {
    let scan = scan_decl_run(bytes, 0, bytes.len(), false, ScanMode::Value);
    if scan.bad_bang {
        return None;
    }
    let span = scan.value_span?;
    (!span.is_empty()).then_some(span)
}

struct Scanner<'a> {
    src: &'a str,
    bytes: &'a [u8],
    limits: &'a StyleLimits,
    keep_at: &'a mut dyn FnMut(&str, &str, u16) -> bool,
    depth: u16,
}

impl Scanner<'_> {
    /// Scans the rules of a sheet or block and returns the block's closing brace, or `hi`.
    /// A `style_body` list (an `@scope` block) ends bare declarations at their semicolon.
    fn scan_list(
        &mut self,
        lo: usize,
        hi: usize,
        style_body: bool,
        emit: &mut dyn FnMut(FastRule),
    ) -> usize {
        let in_block = self.depth > 0;
        if self.depth >= self.limits.max_nesting_depth {
            return scan_block_has_nested_brace(self.bytes, lo, hi).0;
        }
        self.depth += 1;
        let mut pos = lo;
        while pos < hi {
            pos = if style_body {
                skip_decl_trivia(self.bytes, pos, hi)
            } else if in_block {
                skip_trivia(self.bytes, pos, hi)
            } else {
                skip_top_level_trivia(self.bytes, pos, hi)
            };
            if pos >= hi || (in_block && self.bytes.get(pos) == Some(&b'}')) {
                self.depth -= 1;
                return pos;
            }
            if self.bytes.get(pos) == Some(&b'@') && starts_ident(self.bytes, pos + 1, hi) {
                pos = self.scan_at_rule(pos, hi, emit);
                continue;
            }
            if style_body {
                let scan = scan_declaration(self.bytes, pos, hi, true);
                if !scan.has_block {
                    let end = scan.end.max(pos + 1);
                    let decl_end = scan.end.min(hi);
                    emit(FastRule::LeafStyle {
                        selector: Span::new(pos as u32, pos as u32),
                        decls: Span::new(pos as u32, decl_end as u32),
                    });
                    pos = end + usize::from(self.bytes.get(end) == Some(&b';'));
                    continue;
                }
            }
            pos = self.scan_style_rule(pos, hi, emit);
        }
        self.depth -= 1;
        scan_block_has_nested_brace(self.bytes, pos, hi).0
    }

    #[inline(never)]
    fn scan_style_rule(
        &mut self,
        start: usize,
        hi: usize,
        emit: &mut dyn FnMut(FastRule),
    ) -> usize {
        let (term, kind) = scan_statement(self.bytes, start, hi, self.depth > 1, false);
        if kind != b'{' {
            return if kind == b';' { term + 1 } else { term };
        }
        let selector = trim_span(self.bytes, start, term);
        let (close, has_inner) = scan_block_has_nested_brace(self.bytes, term + 1, hi);
        let next = (close + 1).min(hi);
        let full = Span::new(start as u32, next as u32);
        let decls = Span::new((term + 1) as u32, close as u32);
        let rule = if has_inner {
            FastRule::NestedStyle { rule_span: full }
        } else {
            FastRule::LeafStyle { selector, decls }
        };
        if !selector.is_empty() {
            emit(rule);
        }
        next
    }

    #[inline(never)]
    fn scan_at_rule(&mut self, start: usize, hi: usize, emit: &mut dyn FnMut(FastRule)) -> usize {
        let name_end = scan_ident(self.bytes, start + 1, hi);
        let name = Span::new((start + 1) as u32, name_end as u32);
        let (term, kind) = scan_statement(self.bytes, name_end, hi, self.depth > 1, true);
        let prelude = trim_span(self.bytes, name_end, term);
        if kind != b'{' {
            emit(at_rule(name, prelude, None, Vec::new().into_boxed_slice()));
            return if kind == b';' { term + 1 } else { term };
        }
        let name_str = name.slice(self.src);
        if !(self.keep_at)(
            name_str,
            prelude.slice(self.src),
            self.depth.saturating_sub(1),
        ) {
            let close = scan_block_has_nested_brace(self.bytes, term + 1, hi).0;
            return (close + 1).min(hi);
        }
        let decl_body = crate::ascii::eq_ci_any(name_str, &DECL_AT);
        let mut nested = Vec::new();
        let scope = crate::ascii::eq_ci(name_str, "scope");
        let close = if decl_body {
            scan_block_has_nested_brace(self.bytes, term + 1, hi).0
        } else {
            self.scan_list(term + 1, hi, scope, &mut |rule| nested.push(rule))
        };
        let next = (close + 1).min(hi);
        let block = Some(Span::new((term + 1) as u32, close as u32));
        emit(at_rule(name, prelude, block, nested.into_boxed_slice()));
        next
    }
}

/// Streams top-level rules to `visit`.
pub fn scan_stylesheet_fast_streaming(
    src: &str,
    limits: &StyleLimits,
    visit: impl FnMut(FastRule),
) {
    let mut keep_at = |_: &str, _: &str, _: u16| true;
    scan_stylesheet_fast_streaming_filtered(src, limits, &mut keep_at, visit)
}

/// Streams rules with the at-rule prefilter.
pub fn scan_stylesheet_fast_streaming_filtered(
    src: &str,
    limits: &StyleLimits,
    keep_at: &mut dyn FnMut(&str, &str, u16) -> bool,
    mut visit: impl FnMut(FastRule),
) {
    let mut scanner = Scanner {
        src,
        bytes: src.as_bytes(),
        limits,
        keep_at,
        depth: 0,
    };
    scanner.scan_list(0, src.len(), false, &mut visit);
}

/// Scans a stylesheet in one pass without tokenizing declaration bodies.
pub fn scan_stylesheet_fast(
    src: &str,
    limits: &StyleLimits,
    keep_at: &mut dyn FnMut(&str, &str) -> bool,
) -> Vec<FastRule> {
    let mut out = Vec::with_capacity((src.len() / 64).min(1024));
    let mut keep_at_depth = |name: &str, prelude: &str, _: u16| keep_at(name, prelude);
    scan_stylesheet_fast_streaming_filtered(src, limits, &mut keep_at_depth, |rule| out.push(rule));
    out
}

/// Returns the preludes of leading @namespace rules before any other rule.
pub fn scan_leading_namespaces(src: &str, _limits: &StyleLimits) -> Vec<Span> {
    let bytes = src.as_bytes();
    let hi = src.len();
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < hi {
        pos = skip_top_level_trivia(bytes, pos, hi);
        if pos >= hi || bytes.get(pos) != Some(&b'@') || !starts_ident(bytes, pos + 1, hi) {
            break;
        }
        let name_end = scan_ident(bytes, pos + 1, hi);
        let name = Span::new((pos + 1) as u32, name_end as u32).slice(src);
        let (term, kind) = scan_statement(bytes, name_end, hi, false, true);
        if kind == b'{' {
            break;
        }
        let prelude = trim_span(bytes, name_end, term);
        if crate::ascii::eq_ci(name, "namespace") {
            out.push(prelude);
        } else if !crate::ascii::eq_ci_any(name, &["charset", "import", "layer"]) {
            break;
        }
        pos = if kind == b';' { term + 1 } else { term };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrong_closer_in_a_deep_group_closes_nothing() {
        for depth in [63, 64, 65, 200] {
            let css = format!("{}]}}{} x", "(".repeat(depth), ")".repeat(depth));
            let end = skip_balanced(css.as_bytes(), 0, css.len(), b'(');
            assert_eq!(end, css.len() - 2, "depth {depth}");
        }
    }

    fn scan(src: &str) -> Vec<FastRule> {
        let mut keep = |_: &str, _: &str| true;
        scan_stylesheet_fast(src, &StyleLimits::default(), &mut keep)
    }

    fn leaf(rule: &FastRule) -> (Span, Span) {
        match *rule {
            FastRule::LeafStyle { selector, decls } => (selector, decls),
            _ => panic!("not a leaf"),
        }
    }

    fn at(rule: &FastRule) -> (Span, Span, Option<Span>, &[FastRule]) {
        match rule {
            FastRule::At {
                name,
                prelude,
                block,
                nested,
            } => (*name, *prelude, *block, &nested[..]),
            _ => panic!("not an at-rule"),
        }
    }

    #[test]
    fn leaf_rules_are_flat() {
        let src = ".a { color: red; } .b\\{c { margin: 0 }";
        let rules = scan(src);
        let (selector, decls) = leaf(&rules[0]);
        assert_eq!(selector.slice(src), ".a");
        assert_eq!(decls.slice(src), " color: red; ");
        assert_eq!(leaf(&rules[1]).0.slice(src), ".b\\{c");
    }

    #[test]
    fn semicolons_inside_strings_and_groups_stay_in_decls() {
        let src = ".a { color: red; content: \"};\"; grid: [a] 1fr; } .b { x: (;) }";
        let rules = scan(src);
        let (selector, decls) = leaf(&rules[0]);
        assert_eq!(selector.slice(src), ".a");
        assert_eq!(
            decls.slice(src),
            " color: red; content: \"};\"; grid: [a] 1fr; "
        );
        assert_eq!(leaf(&rules[1]).1.slice(src), " x: (;) ");
    }

    #[test]
    fn unterminated_quote_swallows_the_rest_of_the_sheet() {
        let src = ".c { content: \"open } .d { color: red }";
        let rules = scan(src);
        assert_eq!(rules.len(), 1);
        let (selector, decls) = leaf(&rules[0]);
        assert_eq!(selector.slice(src), ".c");
        assert_eq!(decls.slice(src), " content: \"open } .d { color: red }");
    }

    #[test]
    fn false_media_block_is_skipped() {
        let src = "@media screen { .a { color: red } } .b { color: blue }";
        let mut keep = |name: &str, prelude: &str| {
            assert!((name, prelude) == ("media", "screen"));
            false
        };
        let rules = scan_stylesheet_fast(src, &StyleLimits::default(), &mut keep);
        assert_eq!(leaf(&rules[0]).0.slice(src), ".b");
    }

    #[test]
    fn nested_at_rules_recurse_only_rule_lists() {
        let src = "@import url(x); @layer base { @scope (.x) { .a { color: red } } \
                   @property --p { syntax: \"<color>\"; } }";
        let rules = scan(src);
        let (name, prelude, block, nested) = at(&rules[0]);
        assert_eq!((name.slice(src), prelude.slice(src)), ("import", "url(x)"));
        assert!(block.is_none() && nested.is_empty());
        let (name, _, _, layer) = at(&rules[1]);
        assert_eq!(name.slice(src), "layer");
        let (name, _, _, scope) = at(&layer[0]);
        assert_eq!(name.slice(src), "scope");
        assert!(matches!(scope[0], FastRule::LeafStyle { .. }));
        let (name, _, block, nested) = at(&layer[1]);
        assert_eq!(name.slice(src), "property");
        assert!(nested.is_empty());
        assert_eq!(block.map(|s| s.slice(src)), Some(" syntax: \"<color>\"; "));
    }

    #[test]
    fn leading_escapes_strings_and_url_comments_keep_rules() {
        let escaped = scan("\\64 iv { color: red } .b { width: 1px }");
        assert_eq!(
            leaf(&escaped[0])
                .0
                .slice("\\64 iv { color: red } .b { width: 1px }"),
            "\\64 iv"
        );
        assert_eq!(
            leaf(&escaped[1])
                .0
                .slice("\\64 iv { color: red } .b { width: 1px }"),
            ".b"
        );
        let quoted = "\"bad\" div { color: red } div { width: 5px }";
        let rules = scan(quoted);
        assert_eq!(leaf(&rules[0]).0.slice(quoted), "\"bad\" div");
        let broken = ".a { content: \"x\n} .b { color: red }";
        let rules = scan(broken);
        assert_eq!(rules.len(), 2);
        assert_eq!(leaf(&rules[1]).0.slice(broken), ".b");
        let url = ".a { background: url(https://a.com/*b.png); } .b { color: red }";
        let rules = scan(url);
        assert_eq!(rules.len(), 2);
        assert_eq!(leaf(&rules[1]).0.slice(url), ".b");
    }

    #[test]
    fn nesting_falls_back_and_strings_comments_are_ignored() {
        let src = ".a { color: red; & .b { color: blue } } .c { content: \"}\"; \
                   /* { } */ color: red } .d { @media x { color: red } }";
        let rules = scan(src);
        assert!(matches!(&rules[0], FastRule::NestedStyle { rule_span }
            if rule_span.slice(src).starts_with(".a {") && rule_span.slice(src).ends_with("} }")));
        let (selector, decls) = leaf(&rules[1]);
        assert_eq!(selector.slice(src), ".c");
        assert_eq!(decls.slice(src), " content: \"}\"; /* { } */ color: red ");
        assert!(matches!(rules[2], FastRule::NestedStyle { .. }));
    }

    #[test]
    fn hash_url_does_not_escape_false_at_rule() {
        let src = "@media print { .a { x: #url(a\")\") .b {\n color: red } } .c { color: blue }";
        let mut keep = |_: &str, _: &str| false;
        let rules = scan_stylesheet_fast(src, &StyleLimits::default(), &mut keep);
        assert!(rules.is_empty());
    }

    #[test]
    fn escaped_url_ident_matches_tokenizer() {
        let src = "@media print { .a { x: \\75 rl(a\")\") .b {\n color: red } } .c { color: blue }";
        let mut keep = |_: &str, _: &str| false;
        let rules = scan_stylesheet_fast(src, &StyleLimits::default(), &mut keep);
        assert_eq!(rules.len(), 1);
        assert_eq!(leaf(&rules[0]).0.slice(src), ".c");
    }

    #[test]
    fn unquoted_url_and_top_level_rule_stay_exact() {
        let src = "@media print { .a { x: url(a\\)b) } } .c { color: blue }";
        let mut keep = |_: &str, _: &str| false;
        let rules = scan_stylesheet_fast(src, &StyleLimits::default(), &mut keep);
        assert_eq!(rules.len(), 1);
        assert_eq!(leaf(&rules[0]).0.slice(src), ".c");
    }

    #[test]
    fn backslash_newline_is_not_a_valid_escape() {
        let bytes = b"\\\n";
        assert!(!is_valid_escape(bytes, 0, bytes.len()));
        assert_eq!(scan_ident(b"a\\\nb", 0, 4), 1);
        assert_eq!(skip_opaque(b"\\\nb", 0, 3), Some(1));
        let src = ".a { x: \\\n} .b { color: red }";
        let rules = scan(src);
        assert_eq!(rules.len(), 2);
        assert_eq!(leaf(&rules[1]).0.slice(src), ".b");
    }

    fn stops_of(table: &[u8; 256]) -> Vec<u8> {
        (0..=255u8).filter(|&b| table[b as usize] != 0).collect()
    }

    fn assert_stops(table: &[u8; 256], expected: &[u8]) {
        let mut want = expected.to_vec();
        want.sort_unstable();
        assert_eq!(stops_of(table), want);
    }

    #[test]
    fn swar_stop_bytes_match_the_class_tables() {
        assert_stops(&SPECIAL, b"{};([\"'/\\");
        assert_stops(&BALANCED, b"()[]{}\"'/\\");
        assert_stops(&STAR_STOPS, b"*");
        assert_stops(&DQUOTE_STOPS, b"\"\\\n\r\x0c");
        assert_stops(&SQUOTE_STOPS, b"'\\\n\r\x0c");
    }

    #[test]
    fn long_plain_runs_stay_exact() {
        let src = ".a { background-color: rgba(1, 2, 3, 0.5); content: \"abcdefghij\"; } \
                   .b { margin: 0 }";
        let rules = scan(src);
        assert_eq!(rules.len(), 2);
        let (selector, decls) = leaf(&rules[0]);
        assert_eq!(selector.slice(src), ".a");
        assert_eq!(
            decls.slice(src),
            " background-color: rgba(1, 2, 3, 0.5); content: \"abcdefghij\"; "
        );
        assert_eq!(leaf(&rules[1]).1.slice(src), " margin: 0 ");
    }

    #[test]
    fn string_hex_escape_newline_terminator_matches_tokenizer() {
        let limits = StyleLimits::default();
        for src in ["\"\\41\nx\"", "\"\\41\r\nx\"", "\"plain\""] {
            let tokens = crate::syntax::tokenize(src, &limits);
            let token_end = tokens[0].span.end as usize;
            let scan_end = skip_opaque(src.as_bytes(), 0, src.len()).unwrap_or(0);
            assert_eq!(scan_end, token_end, "src: {src:?}");
        }
        let src = ".a { content: \"\\41\n}\"; color: red }";
        let rules = scan(src);
        assert!(leaf(&rules[0]).1.slice(src).contains("color: red"));
    }

    #[test]
    fn escaped_non_ident_before_url_does_not_break_string() {
        let src = r#".x { foo: a\:url(x " ) } .injected { display: block !important; } /* " ); }"#;
        let rules = scan(src);
        assert_eq!(rules.len(), 1, "string contents must not emit a rule");
        assert_eq!(leaf(&rules[0]).0.slice(src), ".x");
        assert_eq!(unquoted_url_end(b"a\\:url(", 6, 7), None);
        assert_eq!(unquoted_url_end(b"a\\\\:url(", 7, 8), Some(8));
        assert_eq!(unquoted_url_end(b"url(", 3, 4), Some(4));
    }

    #[test]
    fn semicolon_does_not_split_qualified_rule_preludes() {
        let src = "invalid; .evil { display: block !important; }";
        let rules = scan(src);
        assert_eq!(rules.len(), 1);
        assert_eq!(leaf(&rules[0]).0.slice(src), "invalid; .evil");
        let media = "@media screen { invalid; .evil { color: red } }";
        let rules = scan(media);
        let (_, _, _, nested) = at(&rules[0]);
        assert_eq!(nested.len(), 1);
        assert_eq!(leaf(&nested[0]).0.slice(media), "invalid; .evil");
        let rules = scan("@import url(x); .a { color: red }");
        assert_eq!(rules.len(), 2);
        assert!(at(&rules[0]).2.is_none());
    }

    #[test]
    fn at_number_does_not_split_following_rule() {
        let src = "@-1; .evil { color: red; }";
        let rules = scan(src);
        assert_eq!(rules.len(), 1);
        assert_eq!(leaf(&rules[0]).0.slice(src), "@-1; .evil");
        let sheet = crate::syntax::parser::parse_stylesheet(src, &StyleLimits::default());
        assert_eq!(sheet.rules.len(), 1);
        let dashed = "@-x; .evil { color: red }";
        let rules = scan(dashed);
        assert_eq!(rules.len(), 2);
        assert_eq!(at(&rules[0]).0.slice(dashed), "-x");
    }
    #[test]
    fn scope_bare_declaration_does_not_eat_next_rule() {
        let src = "@scope (.card) { color: red; .child { color: blue; } }";
        let rules = scan(src);
        let (name, _, _, nested) = at(&rules[0]);
        assert_eq!(name.slice(src), "scope");
        assert_eq!(nested.len(), 2);
        assert!(matches!(&nested[0], FastRule::LeafStyle { selector, .. } if selector.is_empty()));
        assert!(
            matches!(&nested[1], FastRule::LeafStyle { selector, .. } if selector.slice(src) == ".child")
        );
    }

    #[test]
    fn unclosed_group_does_not_strip_important() {
        let scan = |src: &[u8]| scan_declaration(src, 0, src.len(), false);
        assert!(!scan(b"--x: (!important").important);
        assert!(scan(b"--x: !important").important);
        assert!(scan(b"color: red!imp\\6frtant").important);
        assert!(!scan(b"color: red!imp\\6frtantx").important);
    }
}
