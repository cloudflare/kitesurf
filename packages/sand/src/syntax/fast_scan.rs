// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

//! Single-pass byte-level stylesheet scanner with zero token allocation.

use crate::limits::StyleLimits;

use super::Span;

#[rustfmt::skip]
#[derive(Clone, Debug)]
pub enum FastRule {
    LeafStyle { selector: Span, decls: Span },
    NestedStyle { rule_span: Span },
    At { name: Span, prelude: Span, block: Option<Span>, nested: Box<[FastRule]> },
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
// comment or escape byte (scanned by skip_opaque).
#[rustfmt::skip]
const BALANCED: [u8; 256] = {
    let mut table = [0u8; 256];
    table[b'(' as usize] = 1; table[b')' as usize] = 2;
    table[b'[' as usize] = 3; table[b']' as usize] = 4;
    table[b'"' as usize] = 5; table[b'\'' as usize] = 5;
    table[b'/' as usize] = 5; table[b'\\' as usize] = 5;
    table
};

// Stop bytes of the SPECIAL and BALANCED tables: the SWAR fast paths skip an
// 8-byte chunk that holds none of them.
const SPECIAL_STOPS: [u8; 9] = *b"{};([\"'/\\";
const BALANCED_STOPS: [u8; 8] = *b"()[]\"'/\\";

#[rustfmt::skip]
const DECL_AT: [&str; 8] = [
    "property", "keyframes", "-webkit-keyframes", "font-face",
    "page", "counter-style", "font-palette-values", "viewport",
];

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b >= 0x80
}

/// Mycroft's has-zero test for byte `b`: zero guarantees no byte of `w` equals
/// `b`; a non-zero result may be a false positive.
#[inline(always)]
fn has_byte(w: u64, b: u8) -> u64 {
    let x = w ^ (0x0101_0101_0101_0101 * b as u64);
    x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080
}

/// True when no byte of `w` equals any of `stops`; a false positive just falls
/// back to the byte loop.
#[inline(always)]
fn chunk_is_plain<const N: usize>(w: u64, stops: [u8; N]) -> bool {
    let mut hit = 0u64;
    for stop in stops {
        hit |= has_byte(w, stop);
    }
    hit == 0
}

/// Advances `i` over 8-byte chunks of `bytes[i..hi]` that hold none of `stops`.
#[inline]
fn skip_plain_css_bytes<const N: usize>(
    bytes: &[u8],
    mut i: usize,
    hi: usize,
    stops: [u8; N],
) -> usize {
    let end = hi.min(bytes.len());
    for chunk in bytes.get(i..end).unwrap_or(&[]).chunks_exact(8) {
        let Ok(word) = <[u8; 8]>::try_from(chunk) else {
            break;
        };
        if !chunk_is_plain(u64::from_ne_bytes(word), stops) {
            break;
        }
        i += 8;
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
        Some(b'a'..=b'z' | b'A'..=b'Z' | b'_' | b'-' | 0x80..=0xFF) => true,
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

#[rustfmt::skip]
fn at_rule(
    name: Span,
    prelude: Span,
    block: Option<Span>,
    nested: Box<[FastRule]>,
) -> FastRule {
    FastRule::At { name, prelude, block, nested }
}

#[cold]
fn opaque_eof(hi: usize) -> Option<usize> {
    Some(hi)
}

#[inline(never)]
pub(crate) fn skip_opaque(bytes: &[u8], i: usize, hi: usize) -> Option<usize> {
    let &b = bytes.get(i)?;
    if b == b'\\' {
        return Some(escape_end(bytes, i, hi));
    }
    if b == b'"' || b == b'\'' {
        let stops = [b, b'\\', b'\n', b'\r', 0x0c];
        let mut j = i + 1;
        while j < hi {
            let Some(&c) = bytes.get(j) else {
                break;
            };
            if c == b {
                return Some((j + 1).min(hi));
            }
            if c == b'\\' {
                let skip = if bytes.get(j + 1) == Some(&b'\r') && bytes.get(j + 2) == Some(&b'\n') {
                    3
                } else {
                    2
                };
                j = (j + skip).min(hi);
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
            let next = skip_plain_css_bytes(bytes, j, hi - 1, *b"*");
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

pub(crate) fn unquoted_url_end(bytes: &[u8], open: usize, hi: usize) -> Option<usize> {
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

fn skip_balanced(bytes: &[u8], mut i: usize, hi: usize, open: u8) -> usize {
    if open == b'(' {
        if let Some(end) = unquoted_url_end(bytes, i, hi) {
            return end;
        }
    }
    let (open_class, close_class) = if open == b'(' { (1u8, 2u8) } else { (3u8, 4u8) };
    let mut depth = 0u32;
    'scan: while i < hi {
        let base = skip_plain_css_bytes(bytes, i, hi, BALANCED_STOPS);
        for (off, &byte) in bytes.get(base..hi).unwrap_or(&[]).iter().enumerate() {
            let class = BALANCED[byte as usize];
            if class == 0 {
                continue;
            }
            if class == open_class {
                depth += 1;
            } else if class == close_class {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return base + off + 1;
                }
            } else if class == 5 {
                i = skip_opaque(bytes, base + off, hi).unwrap_or(base + off + 1);
                continue 'scan;
            }
        }
        return hi;
    }
    hi
}

// Finds the next byte in a SPECIAL class at or after i, below hi.
#[inline]
fn next_special(bytes: &[u8], i: usize, hi: usize) -> Option<(usize, u8)> {
    let i = skip_plain_css_bytes(bytes, i, hi, SPECIAL_STOPS);
    let slice = bytes.get(i..hi).unwrap_or(&[]);
    for (off, &byte) in slice.iter().enumerate() {
        if SPECIAL[byte as usize] != 0 {
            return Some((i + off, byte));
        }
    }
    None
}

/// Finds the `{` or `;` that ends a prelude. `in_block` also stops at the `}` of the parent block.
#[inline(never)]
pub(crate) fn scan_statement(bytes: &[u8], mut i: usize, hi: usize, in_block: bool) -> (usize, u8) {
    while let Some((pos, byte)) = next_special(bytes, i, hi) {
        let class = SPECIAL[byte as usize];
        if matches!(class, 1 | 3) || (in_block && class == 2) {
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

#[inline(never)]
pub(crate) fn skip_trivia(bytes: &[u8], mut i: usize, hi: usize) -> usize {
    loop {
        while i < hi {
            let Some(&b) = bytes.get(i) else {
                break;
            };
            if !b.is_ascii_whitespace() && b != b';' {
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
        if b == b'<' && i + 4 <= hi && bytes.get(i..i + 4) == Some(&b"<!--"[..]) {
            i += 4;
            continue;
        }
        if b == b'-' && i + 3 <= hi && bytes.get(i..i + 3) == Some(&b"-->"[..]) {
            i += 3;
            continue;
        }
        break;
    }
    i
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
    if hi.saturating_sub(lo) != 9 {
        return false;
    }
    bytes
        .get(lo..hi)
        .is_some_and(|unit| unit.eq_ignore_ascii_case(b"important"))
}

fn span_bounds(first: Option<usize>, last: Option<usize>, default: usize) -> Span {
    match (first, last) {
        (Some(first), Some(last)) => Span::new(first as u32, last as u32),
        _ => Span::new(default as u32, default as u32),
    }
}

// Declaration stop bytes: CSS whitespace plus top-level syntax delimiters.
#[rustfmt::skip]
const DECL_SPECIAL: [u8; 256] = {
    let mut table = [0u8; 256];
    table[b' ' as usize] = 1; table[b'\t' as usize] = 1;
    table[b'\n' as usize] = 1; table[b'\r' as usize] = 1;
    table[0x0c] = 1; table[b';' as usize] = 1; table[b'{' as usize] = 1;
    table[b'}' as usize] = 1; table[b':' as usize] = 1; table[b'(' as usize] = 1;
    table[b')' as usize] = 1; table[b'[' as usize] = 1; table[b']' as usize] = 1;
    table[b'!' as usize] = 1; table[b'"' as usize] = 1; table[b'\'' as usize] = 1;
    table[b'\\' as usize] = 1; table[b'/' as usize] = 1;
    table
};

#[inline]
fn is_decl_special(byte: u8) -> bool {
    DECL_SPECIAL[byte as usize] != 0
}

/// Scans one declaration at `start`, stopping at a top-level terminator.
pub(crate) fn scan_declaration(
    bytes: &[u8],
    start: usize,
    hi: usize,
    detect_block: bool,
) -> DeclScan {
    let (mut paren, mut bracket, mut brace) = (0u32, 0u32, 0u32);
    let mut colon: Option<usize> = None;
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
            i = skip_opaque(bytes, i, hi).unwrap_or(hi);
            continue;
        }
        let flat = paren == 0 && bracket == 0 && brace == 0;
        if flat && (b == b';' || b == b'}') {
            break;
        }
        if flat && detect_block && b == b'{' {
            has_block = true;
            break;
        }
        if b == b':' && flat && colon.is_none() {
            colon = Some(i);
            i += 1;
            continue;
        }
        let unit_start = i;
        let unit_end;
        match b {
            b'(' => {
                if let Some(end) = unquoted_url_end(bytes, i, hi) {
                    unit_end = end;
                } else {
                    paren = paren.saturating_add(1);
                    unit_end = i + 1;
                }
            }
            b')' => {
                paren = paren.saturating_sub(1);
                unit_end = i + 1;
            }
            b'[' => {
                bracket = bracket.saturating_add(1);
                unit_end = i + 1;
            }
            b']' => {
                bracket = bracket.saturating_sub(1);
                unit_end = i + 1;
            }
            b'{' => {
                brace = brace.saturating_add(1);
                unit_end = i + 1;
            }
            b'}' => {
                brace = brace.saturating_sub(1);
                unit_end = i + 1;
            }
            b'!' => {
                if colon.is_some() && flat && first_bang.is_none() {
                    first_bang = Some(i);
                }
                unit_end = i + 1;
            }
            b'"' | b'\'' | b'\\' => {
                unit_end = skip_opaque(bytes, i, hi).unwrap_or(i + 1);
            }
            b'/' => {
                unit_end = i + 1;
            }
            _ => {
                let limit = hi.min(bytes.len());
                let rest = bytes.get(i + 1..limit).unwrap_or(&[]);
                unit_end = match rest.iter().position(|&c| is_decl_special(c)) {
                    Some(off) => i + 1 + off,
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
    let bang = second.filter(|(lo, hi)| *hi == *lo + 1 && bytes.get(*lo) == Some(&b'!'));
    let (value_end, important, value_last) = match bang {
        Some((lo, _)) if is_important_unit(bytes, last) => (lo, true, third),
        _ => (end, false, last),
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

struct Scanner<'a> {
    src: &'a str,
    bytes: &'a [u8],
    limits: &'a StyleLimits,
    keep_at: &'a mut dyn FnMut(&str, &str) -> bool,
    depth: u16,
    emitted: usize,
    truncated: bool,
}

impl Scanner<'_> {
    /// Scans the rules of a sheet or block and returns the block's closing brace, or `hi`.
    fn scan_list(&mut self, lo: usize, hi: usize, emit: &mut dyn FnMut(FastRule)) -> usize {
        let in_block = self.depth > 0;
        if self.depth >= self.limits.max_nesting_depth {
            return scan_block_has_nested_brace(self.bytes, lo, hi).0;
        }
        self.depth += 1;
        let mut pos = lo;
        while pos < hi && self.emitted < self.limits.max_tokens {
            pos = skip_trivia(self.bytes, pos, hi);
            if pos >= hi || (in_block && self.bytes.get(pos) == Some(&b'}')) {
                self.depth -= 1;
                return pos;
            }
            pos = if self.bytes.get(pos) == Some(&b'@') && starts_ident(self.bytes, pos + 1, hi) {
                self.scan_at_rule(pos, hi, emit)
            } else {
                self.scan_style_rule(pos, hi, emit)
            };
        }
        if self.emitted >= self.limits.max_tokens && pos < hi {
            let rest = skip_trivia(self.bytes, pos, hi);
            let at_close = in_block && self.bytes.get(rest) == Some(&b'}');
            self.truncated |= rest < hi && !at_close;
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
        let (term, kind) = scan_statement(self.bytes, start, hi, self.depth > 1);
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
            self.emitted += 1;
            emit(rule);
        }
        next
    }

    #[inline(never)]
    fn scan_at_rule(&mut self, start: usize, hi: usize, emit: &mut dyn FnMut(FastRule)) -> usize {
        let name_end = scan_ident(self.bytes, start + 1, hi);
        let name = Span::new((start + 1) as u32, name_end as u32);
        let (term, kind) = scan_statement(self.bytes, name_end, hi, self.depth > 1);
        let prelude = trim_span(self.bytes, name_end, term);
        if kind != b'{' {
            self.emitted += 1;
            emit(at_rule(name, prelude, None, Vec::new().into_boxed_slice()));
            return if kind == b';' { term + 1 } else { term };
        }
        let name_str = name.slice(self.src);
        if !(self.keep_at)(name_str, prelude.slice(self.src)) {
            let close = scan_block_has_nested_brace(self.bytes, term + 1, hi).0;
            return (close + 1).min(hi);
        }
        let decl_body = crate::ascii::eq_ci_any(name_str, &DECL_AT);
        let mut nested = Vec::new();
        let close = if decl_body {
            scan_block_has_nested_brace(self.bytes, term + 1, hi).0
        } else {
            self.scan_list(term + 1, hi, &mut |rule| nested.push(rule))
        };
        let next = (close + 1).min(hi);
        let block = Some(Span::new((term + 1) as u32, close as u32));
        self.emitted += 1;
        emit(at_rule(name, prelude, block, nested.into_boxed_slice()));
        next
    }
}

/// Streams top-level rules to `visit`; returns false when truncated at `limits.max_tokens`.
pub fn scan_stylesheet_fast_streaming(
    src: &str,
    limits: &StyleLimits,
    visit: impl FnMut(FastRule),
) -> bool {
    let mut keep_at = |_: &str, _: &str| true;
    scan_stylesheet_fast_streaming_filtered(src, limits, &mut keep_at, visit)
}

/// Streams rules with the at-rule prefilter; returns false when truncated at
/// `limits.max_tokens`.
pub fn scan_stylesheet_fast_streaming_filtered(
    src: &str,
    limits: &StyleLimits,
    keep_at: &mut dyn FnMut(&str, &str) -> bool,
    mut visit: impl FnMut(FastRule),
) -> bool {
    #[rustfmt::skip]
    let mut scanner = Scanner {
        src, bytes: src.as_bytes(), limits, keep_at, depth: 0, emitted: 0, truncated: false,
    };
    scanner.scan_list(0, src.len(), &mut visit);
    !scanner.truncated
}

/// Scans a stylesheet in one pass without tokenizing declaration bodies.
pub fn scan_stylesheet_fast(
    src: &str,
    limits: &StyleLimits,
    keep_at: &mut dyn FnMut(&str, &str) -> bool,
) -> Vec<FastRule> {
    let mut out = Vec::with_capacity((src.len() / 64).min(1024));
    scan_stylesheet_fast_streaming_filtered(src, limits, keep_at, |rule| out.push(rule));
    out
}

/// Returns the preludes of leading @namespace rules before any other rule.
pub fn scan_leading_namespaces(src: &str, limits: &StyleLimits) -> Vec<Span> {
    let bytes = src.as_bytes();
    let hi = src.len();
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < hi && out.len() < limits.max_tokens {
        pos = skip_trivia(bytes, pos, hi);
        if pos >= hi || bytes.get(pos) != Some(&b'@') || !starts_ident(bytes, pos + 1, hi) {
            break;
        }
        let name_end = scan_ident(bytes, pos + 1, hi);
        let name = Span::new((pos + 1) as u32, name_end as u32).slice(src);
        let (term, kind) = scan_statement(bytes, name_end, hi, false);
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

    #[rustfmt::skip]
    fn at(rule: &FastRule) -> (Span, Span, Option<Span>, &[FastRule]) {
        match rule {
            FastRule::At { name, prelude, block, nested } => (*name, *prelude, *block, &nested[..]),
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

    #[test]
    fn swar_stop_bytes_match_the_class_tables() {
        for byte in 0..=255u8 {
            assert_eq!(SPECIAL[byte as usize] != 0, SPECIAL_STOPS.contains(&byte));
            assert_eq!(BALANCED[byte as usize] != 0, BALANCED_STOPS.contains(&byte));
        }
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
}
