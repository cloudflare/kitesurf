// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Zero-AST preparser for deferred function bodies.

use memchr::{memchr, memchr2};
use smallvec::SmallVec;

use super::ast::Range;
use super::lexer::{
    Kw, Punct, TokenKind, find_block_comment_end, swar_prescan_skip, swar_string_stop_len,
};
use super::pattern::{BoundName, FormalParams};
use super::skip_scan::is_immediately_invoked;
use super::{FuncContext, PError, PResult, Parser};
use crate::atom::{Atom, AtomTable};
use crate::error::Span;

pub(super) const MIN_PREPARSE_SOURCE: usize = 98_304;
pub(super) const MIN_PREPARSE_INDIRECT_EVAL_SOURCE: usize = 8_192;
const LARGE_PREPARSE_MIN_BYTES: u32 = 64;

#[inline]
pub(crate) fn effective_min_bytes(min: u32, source_len: usize, in_indirect_eval: bool) -> u32 {
    let min_source = if in_indirect_eval {
        MIN_PREPARSE_INDIRECT_EVAL_SOURCE
    } else {
        MIN_PREPARSE_SOURCE
    };
    if min <= 1 {
        min
    } else if source_len < min_source {
        0
    } else {
        min.min(LARGE_PREPARSE_MIN_BYTES)
    }
}

#[inline]
pub(crate) fn rules_min_bytes(rules: &super::EvalRules, source_len: usize) -> u32 {
    if rules.decode_surrogates {
        0
    } else {
        effective_min_bytes(rules.preparse_min_bytes, source_len, rules.in_indirect_eval)
    }
}

/// Preserves `policy.min_bytes` for nested deferred entries instead of clamping to 64 bytes,
/// so small helpers inside large deferred wrappers do not allocate `LazyCompilerSnapshot`s.
#[inline]
pub(crate) fn entry_min_bytes(
    rules: &super::EvalRules,
    source_len: usize,
    nested_only: bool,
) -> u32 {
    if !nested_only {
        return rules_min_bytes(rules, source_len);
    }
    if rules.decode_surrogates || rules.preparse_min_bytes == 0 {
        0
    } else if rules.preparse_min_bytes == 1 {
        1
    } else if source_len < MIN_PREPARSE_SOURCE {
        0
    } else {
        rules.preparse_min_bytes
    }
}

/// Parses a deferred function slice while allowing zero-AST preparsing only for nested
/// child functions (`lazy_depth > 2`), so the deferred root body itself always builds AST.
pub(crate) fn parse_lazy_entry_rules(
    source: &str,
    atoms: &mut AtomTable,
    strict: bool,
    rules: super::EvalRules,
) -> Result<super::ast::Program, crate::error::JsError> {
    super::parse_script_inner(source, atoms, strict, rules, true).map_err(PError::into_inner)
}

pub(crate) enum PreparseOutcome {
    Skipped {
        had_use_strict: bool,
        body_span: Span,
    },
    Fallback,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Lhs {
    Ident,
    Eval,
    Arguments,
    Member,
    Destruct,
    DefaultTarget,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum PpUnary {
    Bail,
    Unary,
    Ident,
    Eval,
    Arguments,
    Member,
    Destruct,
    DefaultTarget,
    Other,
}

impl PpUnary {
    #[inline(always)]
    fn from_lhs(lhs: Lhs) -> Self {
        match lhs {
            Lhs::Ident => Self::Ident,
            Lhs::Eval => Self::Eval,
            Lhs::Arguments => Self::Arguments,
            Lhs::Member => Self::Member,
            Lhs::Destruct => Self::Destruct,
            Lhs::DefaultTarget => Self::DefaultTarget,
            Lhs::Other => Self::Other,
        }
    }

    #[inline(always)]
    fn into_lhs(self) -> Option<(Lhs, bool)> {
        match self {
            Self::Bail => None,
            Self::Unary => Some((Lhs::Other, true)),
            Self::Ident => Some((Lhs::Ident, false)),
            Self::Eval => Some((Lhs::Eval, false)),
            Self::Arguments => Some((Lhs::Arguments, false)),
            Self::Member => Some((Lhs::Member, false)),
            Self::Destruct => Some((Lhs::Destruct, false)),
            Self::DefaultTarget => Some((Lhs::DefaultTarget, false)),
            Self::Other => Some((Lhs::Other, false)),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum PpArrow {
    NotArrow,
    Bail,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BindMode {
    Var,
    Let,
    Const,
    Param,
}

struct PpState {
    vars: SmallVec<[Atom; 16]>,
    labels: SmallVec<[(Atom, bool); 4]>,
    error: Option<PError>,
}

impl PpState {
    #[cold]
    #[inline(never)]
    fn fail_none(&mut self, err: PError) -> Option<Lhs> {
        self.error = Some(err);
        None
    }

    #[cold]
    #[inline(never)]
    fn fail_false(&mut self, err: PError) -> bool {
        self.error = Some(err);
        false
    }

    #[cold]
    #[inline(never)]
    fn fail_arrow(&mut self, err: PError) -> PpArrow {
        self.error = Some(err);
        PpArrow::Bail
    }
}

struct FnSave {
    strict: bool,
    ctx: FuncContext,
    allow_in: bool,
    mentions_arguments: bool,
    mentions_new_target: bool,
    has_var: bool,
}

macro_rules! pp {
    ($e:expr) => {
        if !$e? {
            return Ok(false);
        }
    };
}

mod class;
mod expr;
mod function;
mod stmt;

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
enum PrevPunct {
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
fn preceded_by_webpack_prop_colon(source: &str, start: u32) -> bool {
    let bytes = source.as_bytes();
    let i = skip_trivia_back(bytes, start as usize);
    if i == 0 || bytes[i - 1] != b':' {
        return false;
    }
    is_webpack_prop_before_colon(bytes, i - 1)
}

fn prev_punct_before_fn(source: &str, start: u32) -> PrevPunct {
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

fn prescan_should_preparse(source: &str, open_brace: usize, min: usize, can_be_iife: bool) -> bool {
    let bytes = source.as_bytes();
    if bytes.get(open_brace) != Some(&b'{') {
        return false;
    }
    let limit = if can_be_iife {
        bytes.len()
    } else {
        bytes.len().min(open_brace.saturating_add(min))
    };
    let (mut pos, mut depth, mut tpl_mask, mut in_tpl) = (open_brace + 1, 1u32, 0u64, false);
    while pos < limit {
        if in_tpl {
            let Some(next) = prescan_template(bytes, pos, &mut depth, &mut tpl_mask, &mut in_tpl)
            else {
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
                if depth <= 64 {
                    tpl_mask &= !(1u64 << (depth - 1));
                }
                pos += 1;
            }
            b'}' => {
                depth -= 1;
                pos += 1;
                if depth == 0 {
                    return pos - open_brace >= min
                        && !(can_be_iife && is_immediately_invoked(source, pos));
                }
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
            b'/' => pos = skip_slash_bytes(bytes, open_brace, pos),
            _ => pos += 1,
        }
    }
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
fn valid_escapes(bytes: &[u8], strict: bool) -> bool {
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
fn ident_is_arrow(bytes: &[u8], mut pos: usize) -> Option<bool> {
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
fn ident_followed_by_colon(bytes: &[u8], mut pos: usize) -> Option<bool> {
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

/// Checks if `(` at `open` closes right before `=>` without an intervening line terminator.
fn paren_is_arrow(bytes: &[u8], open: usize) -> Option<bool> {
    let (mut pos, mut depth, mut has_expr) = (open, 0u32, false);
    while let Some(&b) = bytes.get(pos) {
        match b {
            b'(' => {
                if depth > 0 && !has_expr {
                    return Some(false);
                }
                depth += 1;
                pos += 1;
            }
            b')' => {
                depth = depth.saturating_sub(1);
                pos += 1;
                if depth == 0 {
                    return arrow_after_close_paren(bytes, pos);
                }
            }
            b'"' | b'\'' => pos = skip_string_bytes(bytes, pos),
            b'.' if !has_expr => {
                if bytes.get(pos + 1) == Some(&b'.') && bytes.get(pos + 2) == Some(&b'.') {
                    pos += 3;
                } else if bytes.get(pos + 1).is_some_and(u8::is_ascii_digit) {
                    pos += 1;
                } else {
                    return Some(false);
                }
            }
            b'=' => {
                if !has_expr && matches!(bytes.get(pos + 1), Some(b'=' | b'>')) {
                    return Some(false);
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
                return Some(false);
            }
            b'`' => {
                if !has_expr {
                    return Some(false);
                }
                pos = skip_template_bytes(bytes, pos)?;
            }
            b'/' => {
                if !has_expr && !matches!(bytes.get(pos + 1), Some(b'/' | b'*')) {
                    return Some(false);
                }
                pos = skip_slash_bytes(bytes, open, pos);
            }
            _ => pos += 1,
        }
    }
    Some(false)
}

#[inline]
fn is_assignable_lhs(lhs: Lhs, strict: bool) -> bool {
    matches!(lhs, Lhs::Ident | Lhs::Member)
        || (!strict && matches!(lhs, Lhs::Eval | Lhs::Arguments))
}

#[inline]
fn is_destruct_elem(lhs: Lhs, strict: bool) -> bool {
    is_assignable_lhs(lhs, strict) || matches!(lhs, Lhs::Destruct | Lhs::DefaultTarget)
}

#[inline]
fn is_binary_op(kind: TokenKind, allow_in: bool) -> bool {
    match kind {
        TokenKind::Punct(
            Punct::QuestionQuestion
            | Punct::OrOr
            | Punct::AndAnd
            | Punct::BitOr
            | Punct::BitXor
            | Punct::BitAnd
            | Punct::EqEq
            | Punct::Neq
            | Punct::EqEqEq
            | Punct::NeqEq
            | Punct::Lt
            | Punct::Le
            | Punct::Gt
            | Punct::Ge
            | Punct::Shl
            | Punct::Shr
            | Punct::Ushr
            | Punct::Plus
            | Punct::Minus
            | Punct::Star
            | Punct::Slash
            | Punct::Percent
            | Punct::StarStar,
        ) => true,
        TokenKind::Keyword(Kw::Instanceof) => true,
        TokenKind::Keyword(Kw::In) => allow_in,
        _ => false,
    }
}

fn check_lex(
    atoms: &crate::atom::AtomTable,
    lex: &[BoundName],
    vars: &[Atom],
    extra: &[BoundName],
) -> PResult<()> {
    for (i, &(atom, span)) in lex.iter().enumerate() {
        if lex[..i].iter().any(|&(o, _)| o == atom)
            || extra.iter().any(|&(o, _)| o == atom)
            || vars.contains(&atom)
        {
            return Err(super::messages::redeclared(atoms, atom, span));
        }
    }
    Ok(())
}

impl Parser<'_> {
    /// Attempts zero-AST preparsing of a function body, falling back to full parsing when needed.
    pub(crate) fn parse_or_preparse_body(
        &mut self,
        start: u32,
        is_async: bool,
        is_generator: bool,
        params: &FormalParams,
        name: Option<(Atom, Span)>,
        can_be_iife: bool,
    ) -> PResult<(Range, bool, Span, bool, bool)> {
        let min = self.preparse_min_bytes;
        let rem = self
            .source
            .len()
            .saturating_sub(self.cur.span.start as usize);
        if min == 0
            || (self.preparse_nested_only && self.lazy_depth <= 2)
            || self.decode_surrogates
            || is_async
            || is_generator
            || rem < min as usize
            || !self.at_punct(Punct::LBrace)
            || self.has_dynamic
            || self.has_with
            || self.has_direct_eval
            || self.has_private
        {
            let (body, strict, span) = self.parse_function_body_block()?;
            return Ok((body, strict, span, false, false));
        }
        if let Some((had_use_strict, body_span, skip_refs)) =
            self.try_preparse_body(start, min, params, name, can_be_iife)?
        {
            return Ok((Range::EMPTY, had_use_strict, body_span, true, skip_refs));
        }
        let (body, strict, span) = self.parse_function_body_block()?;
        Ok((body, strict, span, false, false))
    }

    #[inline(never)]
    fn try_preparse_body(
        &mut self,
        start: u32,
        min: u32,
        params: &FormalParams,
        name: Option<(Atom, Span)>,
        can_be_iife: bool,
    ) -> PResult<Option<(bool, Span, bool)>> {
        let prev = prev_punct_before_fn(self.source, start);
        if prev == PrevPunct::Immediate
            || (min > 1 && prev == PrevPunct::NumericColon)
            || !prescan_should_preparse(
                self.source,
                self.cur.span.start as usize,
                min as usize,
                can_be_iife && prev != PrevPunct::ColonOrComma,
            )
        {
            return Ok(None);
        }
        let cp = self.checkpoint();
        let skip_refs = !self.is_module
            && !self.in_direct_eval
            && !self.ctx.in_arrow
            && !self.ctx.allow_super
            && !(can_be_iife && name.is_some())
            && self.lazy_depth == 2
            && self.var_scopes.depth() == 2;
        let saved_lazy_depth = self.lazy_depth;
        if skip_refs {
            self.lazy_depth = 0;
        }
        let outcome = self.preparse_function_body(params, name, can_be_iife);
        self.lazy_depth = saved_lazy_depth;
        match outcome? {
            PreparseOutcome::Skipped {
                had_use_strict,
                body_span,
            } if body_span.end - body_span.start >= min
                && !is_immediately_invoked(self.source, body_span.end as usize)
                && !self.has_dynamic
                && !self.has_with
                && !self.has_direct_eval
                && !self.has_private =>
            {
                Ok(Some((had_use_strict, body_span, skip_refs)))
            }
            _ => {
                self.restore_checkpoint(cp);
                Ok(None)
            }
        }
    }

    pub(crate) fn preparse_function_body(
        &mut self,
        params: &FormalParams,
        _name: Option<(Atom, Span)>,
        _is_arrow: bool,
    ) -> PResult<PreparseOutcome> {
        if !self.at_punct(Punct::LBrace) {
            return Ok(PreparseOutcome::Fallback);
        }
        let open = self.bump()?;
        self.var_scopes.push();
        let mut pp = PpState {
            vars: SmallVec::new(),
            labels: SmallVec::new(),
            error: None,
        };
        let Some(had_use_strict) = self.pp_body_stmts(&mut pp, &params.names)? else {
            if let Some(err) = pp.error {
                return Err(err);
            }
            return Ok(PreparseOutcome::Fallback);
        };
        let close = self.expect_punct(Punct::RBrace)?;
        Ok(PreparseOutcome::Skipped {
            had_use_strict,
            body_span: Span::new(open.start, close.end),
        })
    }
}

#[cfg(test)]
#[path = "preparse_tests.rs"]
mod tests;
