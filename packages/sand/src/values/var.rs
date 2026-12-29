// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! var() substitution with cycle detection and output limits.

use crate::inline_vec::InlineVec;
use crate::limits::StyleLimits;
use crate::syntax::fast_scan::{
    has_opaque_start, is_valid_decl_name, scan_ident, skip_balanced, skip_opaque, unquoted_url_end,
};
use crate::syntax::unescape_css;

/// Failure modes of var() substitution.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VarError {
    Cycle,
    LimitExceeded,
    Malformed,
    Missing,
}

/// Trim CSS whitespace and comments from both ends of `text`.
pub(crate) fn trim_trivia(text: &str) -> &str {
    let bytes = text.as_bytes();
    if !has_opaque_start(bytes) {
        return text.trim_ascii();
    }
    let (mut start, mut end, mut i) = (None, 0, 0);
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = skip_opaque(bytes, i, bytes.len()).unwrap_or(bytes.len());
            continue;
        }
        let next = if matches!(b, b'"' | b'\'' | b'\\') {
            skip_opaque(bytes, i, bytes.len()).unwrap_or(i + 1)
        } else {
            i + 1
        };
        start.get_or_insert(i);
        i = next;
        end = i;
    }
    match start {
        Some(start) => &text[start..end],
        None => &text[..0],
    }
}

fn skip_trivia_at(bytes: &[u8], mut i: usize) -> usize {
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) == Some(&b'/') && bytes.get(i + 1) == Some(&b'*') {
            i = skip_opaque(bytes, i, bytes.len()).unwrap_or(bytes.len());
            continue;
        }
        return i;
    }
}

/// Read the custom property name at the start of a var() argument list.
fn var_name_of(inner: &str) -> Option<&str> {
    let bytes = inner.as_bytes();
    let start = skip_trivia_at(bytes, 0);
    let end = scan_ident(bytes, start, bytes.len());
    let name = inner.get(start..end)?;
    validate_name(name).ok()?;
    let tail = skip_trivia_at(bytes, end);
    (tail == bytes.len() || bytes[tail] == b',').then_some(name)
}

/// Byte stepper over CSS source that skips strings, comments and escapes.
pub(crate) struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
    url_end: usize,
}
impl<'a> Cursor<'a> {
    pub(crate) fn new(bytes: &'a [u8], pos: usize) -> Self {
        Self {
            bytes,
            pos,
            url_end: 0,
        }
    }
    pub(crate) fn seek(&mut self, pos: usize) {
        self.pos = pos;
    }
    /// Advance to the next significant byte, returning its index and value.
    pub(crate) fn step(&mut self) -> Option<(usize, u8)> {
        #[cfg(test)]
        crate::test_support::bump_work(1);
        let index = self.pos;
        let c = *self.bytes.get(index)?;
        let len = self.bytes.len();
        if c == b'(' {
            if let Some(end) = unquoted_url_end(self.bytes, index, len) {
                self.url_end = end;
            }
        }
        let in_url = index < self.url_end;
        if in_url && c == b'/' && self.bytes.get(index + 1) == Some(&b'*') {
            self.pos = index + 1;
        } else {
            self.pos = skip_opaque(self.bytes, index, len).unwrap_or(index + 1);
        }
        Some((index, c))
    }
}

/// Collect the custom property names referenced by var() calls, including
/// calls nested inside fallbacks. One linear pass: a paren stack matches each
/// `var(` to its closing `)` instead of rescanning the rest of the input.
pub fn collect_var_references<'a>(input: &'a str, out: &mut Vec<&'a str>) {
    if !contains_call(input) {
        return;
    }
    let bytes = input.as_bytes();
    let mut cursor = Cursor::new(bytes, 0);
    let mut stack: InlineVec<(usize, Option<usize>), 8> = InlineVec::new();
    let mut found: InlineVec<Option<&'a str>, 8> = InlineVec::new();
    while let Some((index, c)) = cursor.step() {
        if c == b'(' {
            let slot = if index >= 3 && is_func_at(bytes, index - 3, b"var(") {
                found.push(None);
                Some(found.len() - 1)
            } else {
                None
            };
            stack.push((index, slot));
        } else if c == b')' {
            if let Some((open, Some(slot))) = stack.pop() {
                if let Some(entry) = found.get_mut(slot) {
                    *entry = input.get(open + 1..index).and_then(var_name_of);
                }
            }
        }
    }
    out.extend(found.into_iter().flatten());
}

/// Zero-alloc ASCII byte scan for a `var(` or `env(` call window. Inputs
/// without one pass through unchanged, so the tokenizer and Expander are skipped.
fn contains_call(s: &str) -> bool {
    let bytes = s.as_bytes();
    let len = bytes.len();
    if len < 4 {
        return false;
    }
    let mut i = 3;
    while i < len {
        #[cfg(test)]
        crate::test_support::bump_work(1);
        if bytes[i] == b'(' {
            let kind = (
                bytes[i - 3] | 0x20,
                bytes[i - 2] | 0x20,
                bytes[i - 1] | 0x20,
            );
            if matches!(kind, (b'v', b'a', b'r') | (b'e', b'n', b'v')) {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Borrow the value of a lone `var(--name[, fallback])` with no nested call.
/// Returns `None` for anything the full expander must handle.
pub fn try_borrow_simple_var<'a, F>(input: &'a str, lookup: F) -> Option<&'a str>
where
    F: Fn(&str) -> Option<&'a str>,
{
    let trimmed = input.trim_ascii();
    let bytes = trimmed.as_bytes();
    if bytes.len() < 5 || !bytes.get(..4)?.eq_ignore_ascii_case(b"var(") {
        return None;
    }
    let (close, comma) = scan_call(bytes, 4)?;
    if close + 1 != bytes.len() {
        return None;
    }
    let inner = trimmed.get(4..close)?;
    let (name, fallback) = split_at_comma(inner, comma.map(|at| at - 4)).ok()?;
    validate_name(name).ok()?;
    let value = match lookup(&unescape_css(name)) {
        Some(value) => value,
        None => fallback?,
    };
    (!contains_call(value)).then_some(value)
}

/// Custom-property value sources for one substitution pass.
#[derive(Clone, Copy)]
pub struct Sources<'l, 'a> {
    pub custom: &'l dyn Fn(&str) -> Option<&'a str>,
}

/// Substitute every var() call in input using lookup for custom property values.
pub fn substitute_vars<'a, F>(
    input: &str,
    lookup: &F,
    limits: &StyleLimits,
) -> Result<String, VarError>
where
    F: Fn(&str) -> Option<&'a str>,
{
    let sources = Sources { custom: lookup };
    substitute_with_limit(input, &sources, limits)
}

/// Substitute var() and env() calls under the one-value byte limit.
pub fn substitute_with_limit<'a>(
    input: &str,
    sources: &Sources<'_, 'a>,
    limits: &StyleLimits,
) -> Result<String, VarError> {
    let mut out = String::new();
    let max = limits.max_var_bytes;
    let limit = OutputLimit::new(input.len(), max);
    let text = expand_into(input, sources, limits, &mut out, &limit)?;
    within(text, input, max)?;
    Ok(out)
}

/// Substitute into a reused buffer under the one-value byte limit.
pub fn substitute_into_with_limit<'a, 'o>(
    input: &'o str,
    sources: &Sources<'_, 'a>,
    limits: &StyleLimits,
    out: &'o mut String,
) -> Result<&'o str, VarError> {
    let limit = OutputLimit::new(input.len(), limits.max_var_bytes);
    expand_into(input, sources, limits, out, &limit)
        .and_then(|text| within(text, input, limits.max_var_bytes))
}

/// The limit bounds one expanded value: only inserted text counts, since the
/// source already bounds what the author wrote out.
fn within<'o>(text: &'o str, input: &str, max: usize) -> Result<&'o str, VarError> {
    if text.len() > max.saturating_add(input.len()) {
        return Err(VarError::LimitExceeded);
    }
    Ok(text)
}

/// Byte limit for one expanded value, checked as output is appended.
pub(crate) struct OutputLimit {
    max_len: usize,
}

impl OutputLimit {
    pub(crate) fn new(input_len: usize, max_var_bytes: usize) -> Self {
        Self {
            max_len: input_len.saturating_add(max_var_bytes),
        }
    }

    #[inline(always)]
    pub(crate) fn push_str(&self, out: &mut String, s: &str) -> Result<(), VarError> {
        if out.len().saturating_add(s.len()) > self.max_len {
            return Err(VarError::LimitExceeded);
        }
        out.push_str(s);
        Ok(())
    }
}

fn ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'\\') || b >= 0x80
}

/// True when two adjoining token bytes would merge without a separator.
fn would_merge(prev: u8, next: u8) -> bool {
    if prev == b'\\' {
        return true;
    }
    if ident_byte(prev) && (ident_byte(next) || next == b'(') {
        return true;
    }
    if matches!(prev, b'#' | b'@') && ident_byte(next) {
        return true;
    }
    if prev == b'.' && next.is_ascii_digit() {
        return true;
    }
    if matches!(prev, b'+' | b'-') && (next.is_ascii_digit() || next == b'.') {
        return true;
    }
    if prev.is_ascii_digit() && matches!(next, b'%' | b'.') {
        return true;
    }
    prev == b'/' && next == b'*'
}

/// Insert an empty comment when the next byte would merge with the last one.
pub(crate) fn separate_before(
    limit: &OutputLimit,
    out: &mut String,
    next: u8,
) -> Result<(), VarError> {
    let Some(&prev) = out.as_bytes().last() else {
        return Ok(());
    };
    if would_merge(prev, next) {
        limit.push_str(out, "/**/")?;
    }
    Ok(())
}

/// Append text, separating it from the previous token when they would merge.
pub(crate) fn push_separated(
    limit: &OutputLimit,
    out: &mut String,
    s: &str,
) -> Result<(), VarError> {
    if let Some(&next) = s.as_bytes().first() {
        separate_before(limit, out, next)?;
    }
    limit.push_str(out, s)
}

/// Substitute calls into a buffer under the output limit.
fn expand_into<'a, 'c, 'o>(
    input: &'o str,
    sources: &Sources<'c, 'a>,
    limits: &StyleLimits,
    out: &'o mut String,
    limit: &OutputLimit,
) -> Result<&'o str, VarError> {
    out.clear();
    if !contains_call(input) {
        limit.push_str(out, input)?;
        return Ok(out.as_str());
    }
    let mut expander = Expander {
        custom: sources.custom,
        limits,
        limit,
        stack: InlineVec::new(),
        cycle_entry: None,
        depth: 0,
    };
    expander.expand(input, out)?;
    Ok(out.as_str())
}

#[derive(Clone, Copy)]
enum CallKind {
    Var,
    Env,
}

fn call_kind_at(bytes: &[u8], open: usize) -> Option<(CallKind, usize)> {
    if open >= 3 && is_func_at(bytes, open - 3, b"var(") {
        Some((CallKind::Var, 3))
    } else if open >= 3 && is_func_at(bytes, open - 3, b"env(") {
        Some((CallKind::Env, 3))
    } else {
        None
    }
}

fn call_reference(text: &str) -> &str {
    trim_trivia(unwrap_name(trim_trivia(text)))
}

fn skip_to_close(src: &str, start: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    let hi = bytes.len();
    let mut i = start;
    while i < hi {
        #[cfg(test)]
        crate::test_support::bump_work(1);
        match bytes[i] {
            b'(' => i = skip_balanced(bytes, i, hi, b'('),
            b')' => return Some(i + 1),
            _ => i = skip_opaque(bytes, i, hi).unwrap_or(i + 1),
        }
    }
    None
}

struct Expander<'l, 'a, 's> {
    custom: &'l dyn Fn(&str) -> Option<&'a str>,
    limits: &'l StyleLimits,
    limit: &'l OutputLimit,
    stack: InlineVec<&'s str, 4>,
    cycle_entry: Option<usize>,
    depth: usize,
}

impl<'l, 'a, 's> Expander<'l, 'a, 's>
where
    'a: 's,
{
    #[inline(always)]
    fn push(&mut self, out: &mut String, s: &str) -> Result<(), VarError> {
        push_separated(self.limit, out, s)
    }

    fn rollback(&mut self, out: &mut String, start: usize) {
        out.truncate(start);
    }

    #[inline(never)]
    fn expand(&mut self, src: &'s str, out: &mut String) -> Result<(), VarError> {
        self.expand_until(src, 0, src.len(), false, out).map(|_| ())
    }

    fn expand_until(
        &mut self,
        src: &'s str,
        start: usize,
        end: usize,
        stop_at_paren: bool,
        out: &mut String,
    ) -> Result<usize, VarError> {
        let bytes = src.as_bytes();
        let end = end.min(bytes.len());
        let mut cursor = Cursor::new(bytes, start);
        let mut chunk = start;
        let mut depth = 0usize;
        while let Some((index, c)) = cursor.step() {
            if index >= end {
                break;
            }
            match c {
                b'(' => {
                    let Some((kind, len)) = call_kind_at(bytes, index) else {
                        depth += 1;
                        continue;
                    };
                    let call_start = index - len;
                    let prefix = src.get(chunk..call_start).ok_or(VarError::Malformed)?;
                    self.push(out, prefix)?;
                    let body = index + 1;
                    let (close, comma) = scan_body(bytes, body, true).ok_or(VarError::Malformed)?;
                    let (reference, fallback, after) = if close == usize::MAX {
                        let at = comma.ok_or(VarError::Malformed)?;
                        let reference = src.get(body..at).ok_or(VarError::Malformed)?;
                        (reference, Some(at + 1), 0)
                    } else {
                        let reference = src.get(body..close).ok_or(VarError::Malformed)?;
                        (reference, None, close + 1)
                    };
                    let next = match kind {
                        CallKind::Var => self.resolve_var(reference, fallback, after, src, out)?,
                        CallKind::Env => self.resolve_env(reference, fallback, after, src, out)?,
                    };
                    cursor.seek(next);
                    chunk = next;
                }
                b')' => {
                    if depth > 0 {
                        depth -= 1;
                    } else if stop_at_paren {
                        let tail = src.get(chunk..index).ok_or(VarError::Malformed)?;
                        self.push(out, tail.trim_ascii_end())?;
                        return Ok(index + 1);
                    }
                }
                _ => {}
            }
        }
        if stop_at_paren {
            return Err(VarError::Malformed);
        }
        let tail = src.get(chunk..end).ok_or(VarError::Malformed)?;
        self.push(out, tail)?;
        Ok(end)
    }

    fn skip_fallback(
        &self,
        src: &'s str,
        fallback: Option<usize>,
        after: usize,
    ) -> Result<usize, VarError> {
        match fallback {
            Some(start) => skip_to_close(src, start).ok_or(VarError::Malformed),
            None => Ok(after),
        }
    }

    fn expand_fallback(
        &mut self,
        src: &'s str,
        start: usize,
        out: &mut String,
    ) -> Result<usize, VarError> {
        let bytes = src.as_bytes();
        let mut trimmed = start;
        while bytes.get(trimmed).is_some_and(u8::is_ascii_whitespace) {
            trimmed += 1;
        }
        if bytes.get(trimmed) == Some(&b'{') {
            let next = skip_to_close(src, start).ok_or(VarError::Malformed)?;
            let raw = src.get(start..next - 1).ok_or(VarError::Malformed)?;
            let fallback = unwrap_braces(raw.trim_ascii());
            let offset = fallback.as_ptr() as usize - src.as_ptr() as usize;
            self.expand_until(src, offset, offset + fallback.len(), false, out)?;
            return Ok(next);
        }
        self.expand_until(src, trimmed, bytes.len(), true, out)
    }

    fn resolve_call<T, F>(&mut self, key: &'s str, expand: F) -> Result<T, VarError>
    where
        F: FnOnce(&mut Self) -> Result<T, VarError>,
    {
        if let Some(position) = self.stack.iter().position(|entry| *entry == key) {
            self.cycle_entry = Some(position);
            return Err(VarError::Cycle);
        }
        if self.depth >= usize::from(self.limits.max_var_depth) {
            return Err(VarError::LimitExceeded);
        }
        self.depth += 1;
        let result = expand(self);
        self.depth -= 1;
        result
    }

    #[inline(never)]
    fn resolve_var(
        &mut self,
        reference: &'s str,
        fallback: Option<usize>,
        after: usize,
        src: &'s str,
        out: &mut String,
    ) -> Result<usize, VarError> {
        let name = call_reference(reference);
        validate_name(name)?;
        self.resolve_call(name, |this| {
            this.expand_reference(name, fallback, after, src, out)
        })
    }

    fn expand_reference(
        &mut self,
        name: &'s str,
        fallback: Option<usize>,
        after: usize,
        src: &'s str,
        out: &mut String,
    ) -> Result<usize, VarError> {
        let decoded = unescape_css(name);
        let Some(value) = (self.custom)(&decoded) else {
            return match fallback {
                Some(start) => self.expand_fallback(src, start, out),
                None => Err(VarError::Missing),
            };
        };
        if !contains_call(value) {
            self.push(out, value)?;
            return self.skip_fallback(src, fallback, after);
        }
        let position = self.stack.len();
        self.stack.push(name);
        let start = out.len();
        let expanded = self.expand(value, out);
        self.stack.pop();
        match expanded {
            Ok(()) => self.skip_fallback(src, fallback, after),
            Err(VarError::Cycle) => {
                let allowed = self.cycle_entry.is_some_and(|entry| position <= entry);
                match fallback {
                    Some(text) if allowed => {
                        self.cycle_entry = None;
                        self.rollback(out, start);
                        self.expand_fallback(src, text, out)
                    }
                    _ => Err(VarError::Cycle),
                }
            }
            Err(VarError::Missing) => match fallback {
                Some(text) => {
                    self.rollback(out, start);
                    self.expand_fallback(src, text, out)
                }
                None => Err(VarError::Missing),
            },
            Err(other) => Err(other),
        }
    }

    #[cold]
    #[inline(never)]
    fn resolve_env(
        &mut self,
        reference: &'s str,
        fallback: Option<usize>,
        after: usize,
        src: &'s str,
        out: &mut String,
    ) -> Result<usize, VarError> {
        let reference = call_reference(reference);
        let mut words = reference.split_ascii_whitespace();
        let name = words.next().unwrap_or_default();
        validate_env_name(name)?;
        let mut indexed = false;
        for index in words {
            if !index.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(VarError::Malformed);
            }
            indexed = true;
        }
        if self.depth >= usize::from(self.limits.max_var_depth) {
            return Err(VarError::LimitExceeded);
        }
        self.depth += 1;
        // No supported variable has dimensions, so an indexed name is always unknown.
        let known = if indexed { None } else { env_value(name) };
        let result = match known {
            Some(value) => self
                .push(out, value)
                .and_then(|()| self.skip_fallback(src, fallback, after)),
            None => match fallback {
                Some(start) => self.expand_fallback(src, start, out),
                None => Err(VarError::Missing),
            },
        };
        self.depth -= 1;
        result
    }
}

pub(crate) fn is_func_at(bytes: &[u8], i: usize, name: &[u8]) -> bool {
    let prev = bytes.get(i.wrapping_sub(1)).copied().unwrap_or(0);
    let ident = prev.is_ascii_alphanumeric() || matches!(prev, b'-' | b'_') || prev >= 0x80;
    if ident || escaped_before(bytes, i) {
        return false;
    }
    bytes
        .get(i..i + name.len())
        .is_some_and(|s| s.eq_ignore_ascii_case(name))
}

fn escaped_before(bytes: &[u8], i: usize) -> bool {
    let mut back = 0;
    let mut k = i.saturating_sub(1);
    while k > 0 && bytes[k - 1] == b'\\' {
        back += 1;
        k -= 1;
    }
    back % 2 == 1
}

fn env_value(name: &str) -> Option<&'static str> {
    const NAMES: [&str; 4] = [
        "safe-area-inset-top",
        "safe-area-inset-right",
        "safe-area-inset-bottom",
        "safe-area-inset-left",
    ];
    NAMES
        .iter()
        .any(|n| name.eq_ignore_ascii_case(n))
        .then_some("0px")
}

fn validate_env_name(name: &str) -> Result<(), VarError> {
    let bad = name.is_empty()
        || name
            .bytes()
            .any(|b| !b.is_ascii_alphanumeric() && b != b'-' && b != b'_');
    if bad {
        Err(VarError::Malformed)
    } else {
        Ok(())
    }
}

/// Split a call body at the top-level comma already located by `scan_call`.
fn split_at_comma(inner: &str, comma: Option<usize>) -> Result<(&str, Option<&str>), VarError> {
    let Some(at) = comma else {
        return Ok((call_reference(inner), None));
    };
    let name = inner.get(..at).ok_or(VarError::Malformed)?;
    let fallback = inner.get(at + 1..).ok_or(VarError::Malformed)?;
    Ok((
        call_reference(name),
        Some(unwrap_braces(fallback.trim_ascii())),
    ))
}

/// A `{}`-wrapped name is rare; a bare `--` name skips the unwrap entirely.
#[inline]
fn unwrap_name(name: &str) -> &str {
    if name.starts_with("--") {
        return name;
    }
    unwrap_braced_name(name)
}

/// Unwrap a `{}` block standing in for a name; only reached without the prefix.
#[cold]
#[inline(never)]
fn unwrap_braced_name(name: &str) -> &str {
    unwrap_braces(name)
}

/// CSS Values 5: an argument written as one `{}` block stands for the block's contents.
fn unwrap_braces(text: &str) -> &str {
    let Some(body) = text.strip_prefix('{').and_then(|t| t.strip_suffix('}')) else {
        return text;
    };
    let mut cursor = Cursor::new(body.as_bytes(), 0);
    let mut depth = 0i32;
    while let Some((_, c)) = cursor.step() {
        if c == b'{' {
            depth += 1;
        } else if c == b'}' {
            depth -= 1;
            if depth < 0 {
                return text;
            }
        }
    }
    if depth != 0 {
        return text;
    }
    body.trim_ascii()
}

fn validate_name(name: &str) -> Result<(), VarError> {
    let valid = name.len() > 2
        && name.starts_with("--")
        && is_valid_decl_name(name.as_bytes(), 0, name.len());
    if valid {
        Ok(())
    } else {
        Err(VarError::Malformed)
    }
}

/// Scan a call body for its closing `)`; `first_comma` stops at the first
/// top-level comma and returns `(usize::MAX, Some(comma))`.
fn scan_body(bytes: &[u8], start: usize, first_comma: bool) -> Option<(usize, Option<usize>)> {
    let hi = bytes.len();
    let mut i = start;
    let mut comma = None;
    while i < hi {
        match bytes[i] {
            b'(' => i = skip_balanced(bytes, i, hi, b'('),
            b')' => return Some((i, comma)),
            b',' if comma.is_none() => {
                comma = Some(i);
                if first_comma {
                    return Some((usize::MAX, comma));
                }
                i += 1;
            }
            _ => i = skip_opaque(bytes, i, hi).unwrap_or(i + 1),
        }
    }
    None
}

pub(crate) fn scan_call(bytes: &[u8], start: usize) -> Option<(usize, Option<usize>)> {
    scan_body(bytes, start, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustc_hash::FxHashMap;

    fn lookup_of(pairs: &[(&'static str, &'static str)]) -> FxHashMap<&'static str, &'static str> {
        pairs.iter().copied().collect()
    }

    #[test]
    fn var_name_keeps_the_space_that_ends_a_hex_escape() {
        assert_eq!(var_name_of("--a\\2e b, x"), Some("--a\\2e b"));
        assert_eq!(var_name_of("--a b"), None);
    }

    #[test]
    fn substitutes_and_uses_fallbacks() {
        let map = lookup_of(&[("--x", "10px"), ("--color", "red")]);
        let lookup = |name: &str| map.get(name).copied();
        let limits = StyleLimits::default();
        let out = substitute_vars("var(--x) solid var(--color)", &lookup, &limits);
        assert_eq!(out, Ok("10px solid red".to_owned()));
        let fb = substitute_vars("var(--missing, 2px)", &lookup, &limits);
        assert_eq!(fb, Ok("2px".to_owned()));
        let nested = substitute_vars("var(--missing, var(--x))", &lookup, &limits);
        assert_eq!(nested, Ok("10px".to_owned()));
        let empty = substitute_vars("var(--missing)", &lookup, &limits);
        assert_eq!(empty, Err(VarError::Missing));
        let quoted = substitute_vars("\"var(--x)\"", &lookup, &limits);
        assert_eq!(quoted, Ok("\"var(--x)\"".to_owned()));
    }

    #[test]
    fn detects_cycles_and_bounds_expansion() {
        let map = lookup_of(&[
            ("--a", "var(--b)"),
            ("--b", "var(--a)"),
            ("--s", "var(--s)"),
        ]);
        let lookup = |name: &str| map.get(name).copied();
        let limits = StyleLimits::default();
        assert_eq!(
            substitute_vars("var(--a)", &lookup, &limits),
            Err(VarError::Cycle)
        );
        assert_eq!(
            substitute_vars("var(--s)", &lookup, &limits),
            Err(VarError::Cycle)
        );
        let mut laughs: FxHashMap<String, String> = FxHashMap::default();
        laughs.insert("--a0".to_owned(), "x".to_owned());
        for level in 1..10 {
            let prev = format!("var(--a{})", level - 1);
            laughs.insert(format!("--a{level}"), format!("{prev} {prev}"));
        }
        let laughs_lookup = |name: &str| laughs.get(name).map(String::as_str);
        let small = StyleLimits {
            max_var_bytes: 64,
            ..StyleLimits::default()
        };
        let bomb = substitute_vars("var(--a9)", &laughs_lookup, &small);
        assert_eq!(bomb, Err(VarError::LimitExceeded));
    }

    #[test]
    fn cyclic_custom_property_uses_outer_fallback() {
        let map = lookup_of(&[("--c", "var(--c, blue)")]);
        let lookup = |name: &str| map.get(name).copied();
        let limits = StyleLimits::default();
        assert_eq!(lookup("--c"), Some("var(--c, blue)"));
        assert_eq!(
            substitute_vars("var(--c, red)", &lookup, &limits).ok(),
            Some("red".to_owned())
        );
        assert_eq!(substitute_vars("var(--c)", &lookup, &limits).ok(), None);
    }

    #[test]
    fn enforces_depth_and_name_syntax() {
        let map = lookup_of(&[("--a", "var(--b)"), ("--b", "var(--c)"), ("--c", "1px")]);
        let lookup = |name: &str| map.get(name).copied();
        let limits = StyleLimits {
            max_var_depth: 2,
            ..StyleLimits::default()
        };
        let deep = substitute_vars("var(--a)", &lookup, &limits);
        assert_eq!(deep, Err(VarError::LimitExceeded));
        let bad = substitute_vars("var(nope)", &lookup, &StyleLimits::default());
        assert_eq!(bad, Err(VarError::Malformed));
    }

    #[test]
    fn borrows_simple_var_without_allocation() {
        let expected: &'static str = "10px";
        let map = lookup_of(&[
            ("--x", expected),
            ("--nested", "var(--x)"),
            ("--env", "env(safe-area-inset-top)"),
        ]);
        let lookup = |name: &str| map.get(name).copied();
        let borrowed = try_borrow_simple_var("var(--x)", lookup);
        assert!(borrowed.is_some_and(|value| std::ptr::eq(value, expected)));
        assert_eq!(try_borrow_simple_var("  VAR( --x ) ", lookup), Some("10px"));
        assert_eq!(try_borrow_simple_var("var(--missing)", lookup), None);
        assert_eq!(try_borrow_simple_var("var(--x, red)", lookup), Some("10px"));
        assert_eq!(
            try_borrow_simple_var("var(--missing, 2px)", lookup),
            Some("2px")
        );
        assert_eq!(
            try_borrow_simple_var("var(--missing, rgb(1 2 3))", lookup),
            Some("rgb(1 2 3)")
        );
        assert_eq!(
            try_borrow_simple_var("var(--missing, var(--x))", lookup),
            None
        );
        assert_eq!(
            try_borrow_simple_var("var(--missing, env(a))", lookup),
            None
        );
        assert_eq!(try_borrow_simple_var("var(--nested)", lookup), None);
        assert_eq!(try_borrow_simple_var("var(--env)", lookup), None);
        assert_eq!(try_borrow_simple_var("var()", lookup), None);
        assert_eq!(try_borrow_simple_var("var(--)", lookup), None);
        assert_eq!(try_borrow_simple_var("var(-- x)", lookup), None);
        assert_eq!(try_borrow_simple_var("var(--x) solid", lookup), None);
        assert_eq!(try_borrow_simple_var("1px", lookup), None);
    }

    #[test]
    fn collects_deeply_nested_references_linearly() {
        let mut text = String::from("var(--a0");
        for level in 1..200 {
            text.push_str(&format!(", var(--a{level}"));
        }
        text.push_str(&")".repeat(200));
        let mut refs = Vec::new();
        collect_var_references(&text, &mut refs);
        let expected: Vec<String> = (0..200).map(|n| format!("--a{n}")).collect();
        assert_eq!(
            refs,
            expected.iter().map(String::as_str).collect::<Vec<_>>()
        );
        refs.clear();
        collect_var_references("var(--bad", &mut refs);
        assert!(refs.is_empty());
        collect_var_references("var(--a, var(--b)", &mut refs);
        assert_eq!(refs, vec!["--b"]);
    }

    #[test]
    fn substitutes_into_reused_buffer() {
        let map = lookup_of(&[("--a", "var(--b)"), ("--b", "12px"), ("--c", "red")]);
        let lookup = |name: &str| map.get(name).copied();
        let sources = Sources { custom: &lookup };
        let limits = StyleLimits::default();
        let mut buf = String::new();
        assert_eq!(
            substitute_into_with_limit("var(--a) solid var(--c)", &sources, &limits, &mut buf),
            Ok("12px solid red")
        );
        assert_eq!(
            substitute_into_with_limit("1px", &sources, &limits, &mut buf),
            Ok("1px")
        );
    }

    #[test]
    fn unwraps_braced_var_names() {
        let map = lookup_of(&[("--x", "10px")]);
        let lookup = |name: &str| map.get(name).copied();
        let limits = StyleLimits::default();
        let cases = [
            ("var({--x})", Ok("10px")),
            ("var({--x}, 10px)", Ok("10px")),
            ("var({--missing}, 10px)", Ok("10px")),
            ("var({--x} y)", Err(VarError::Malformed)),
            ("var({})", Err(VarError::Malformed)),
            ("var({--x --y})", Err(VarError::Malformed)),
        ];
        for (input, expected) in cases {
            assert_eq!(
                substitute_vars(input, &lookup, &limits),
                expected.map(str::to_owned),
                "{input}"
            );
        }
        assert_eq!(
            try_borrow_simple_var("var({--x}, 10px)", lookup),
            Some("10px")
        );
        assert_eq!(try_borrow_simple_var("var({--x})", lookup), Some("10px"));
    }

    #[test]
    fn borrows_simple_var_edge_syntax() {
        let map = lookup_of(&[("--x", "10px"), ("--nested", "var(--x)")]);
        let lookup = |name: &str| map.get(name).copied();
        assert_eq!(try_borrow_simple_var("var(--x))", lookup), None);
        assert_eq!(try_borrow_simple_var("var(--x, a(b)", lookup), None);
        assert_eq!(try_borrow_simple_var("var(--x) solid", lookup), None);
        assert_eq!(try_borrow_simple_var("var(--x", lookup), None);
        assert_eq!(try_borrow_simple_var("var( --x )", lookup), Some("10px"));
        assert_eq!(try_borrow_simple_var("var(/*c*/--x)", lookup), Some("10px"));
        assert_eq!(
            try_borrow_simple_var("var(--x /*c*/)", lookup),
            Some("10px")
        );
        assert_eq!(try_borrow_simple_var("var(--missing, )", lookup), Some(""));
        assert_eq!(
            try_borrow_simple_var("var(--missing, a, b)", lookup),
            Some("a, b")
        );
        assert_eq!(
            try_borrow_simple_var("var(--missing, \"a)\")", lookup),
            Some("\"a)\"")
        );
        assert_eq!(
            try_borrow_simple_var("var(--missing, \"a,b\")", lookup),
            Some("\"a,b\"")
        );
        assert_eq!(
            try_borrow_simple_var("var(--missing, \"a\\\")\")", lookup),
            Some("\"a\\\")\"")
        );
        assert_eq!(
            try_borrow_simple_var("var(--missing, a /* var(--x) */)", lookup),
            None
        );
        assert_eq!(
            try_borrow_simple_var("var(--missing, var(--nested))", lookup),
            None
        );
        assert_eq!(
            try_borrow_simple_var("var(--nested, var(--x))", lookup),
            None
        );
    }

    #[test]
    fn collect_var_references_skips_env_and_quoted_calls() {
        let mut refs = Vec::new();
        collect_var_references("env(--x)", &mut refs);
        assert!(refs.is_empty());
        collect_var_references("var(--a, \"var(--b)\")", &mut refs);
        assert_eq!(refs, vec!["--a"]);
    }

    #[test]
    fn leaves_prefixed_and_malformed_calls_literal_or_invalid() {
        let map = lookup_of(&[("--x", "10px")]);
        let lookup = |name: &str| map.get(name).copied();
        let limits = StyleLimits::default();
        assert_eq!(
            substitute_vars("xvar(--x)", &lookup, &limits),
            Ok("xvar(--x)".to_owned())
        );
        assert_eq!(
            substitute_vars("évar(--x)", &lookup, &limits),
            Ok("évar(--x)".to_owned())
        );
        assert_eq!(
            substitute_vars("var(/*c*/--x)", &lookup, &limits),
            Ok("10px".to_owned())
        );
        assert_eq!(
            substitute_vars("var(--x /*c*/)", &lookup, &limits),
            Ok("10px".to_owned())
        );
        assert_eq!(
            substitute_vars("env(,,)", &lookup, &limits),
            Err(VarError::Malformed)
        );
        assert_eq!(
            substitute_vars("env(a b)", &lookup, &limits),
            Err(VarError::Malformed)
        );
        assert_eq!(
            substitute_vars("var(--missing, )", &lookup, &limits),
            Ok(String::new())
        );
    }

    #[test]
    fn inner_cycle_fallback_stays_a_cycle() {
        let map = lookup_of(&[("--a", "var(--b)"), ("--b", "var(--a, blue)")]);
        let lookup = |name: &str| map.get(name).copied();
        let limits = StyleLimits::default();
        assert_eq!(
            substitute_vars("var(--a)", &lookup, &limits),
            Err(VarError::Cycle)
        );
        assert_eq!(
            substitute_vars("var(--a, red)", &lookup, &limits),
            Ok("red".to_owned())
        );
    }

    #[test]
    fn missing_reference_errors_and_outer_fallback_applies() {
        let map = lookup_of(&[("--a", "var(--missing)"), ("--ok", "red")]);
        let lookup = |name: &str| map.get(name).copied();
        let limits = StyleLimits::default();
        assert_eq!(
            substitute_vars("var(--a, 2px)", &lookup, &limits),
            Ok("2px".to_owned())
        );
        assert_eq!(
            substitute_vars("var(--a)", &lookup, &limits),
            Err(VarError::Missing)
        );
        assert_eq!(
            substitute_vars("var(--ok)", &lookup, &limits),
            Ok("red".to_owned())
        );
        assert_eq!(
            substitute_vars("env(unknown-env)", &lookup, &limits),
            Err(VarError::Missing)
        );
    }

    #[test]
    fn braced_fallbacks_and_env_indices() {
        // WPT css-values/tree-counting and css-env/indexed-env, css-variables fallback cases.
        let lookup = |_: &str| None;
        let limits = StyleLimits::default();
        let run = |input: &str| substitute_vars(input, &lookup, &limits);
        for (input, expected) in [
            ("var(--missing, { rgb(1, 2, 3) })", "rgb(1, 2, 3)"),
            ("var(--missing, {Arial, sans-serif} )", "Arial, sans-serif"),
            ("env(missing-name, {rgb(1, 2, 3)})", "rgb(1, 2, 3)"),
            ("var(--missing, {a} {b})", "{a} {b}"),
            ("env(safe-area-inset-top 0, 50px)", "50px"),
            ("env(unknown 0 1, 50px)", "50px"),
            ("env(safe-area-inset-top, 50px)", "0px"),
        ] {
            assert_eq!(run(input), Ok(expected.to_owned()), "{input}");
        }
        assert_eq!(run("env(a -1, 50px)"), Err(VarError::Malformed));
        assert_eq!(run("env(a 0.5, 50px)"), Err(VarError::Malformed));
    }

    #[test]
    fn substitutes_env_with_fallback() {
        let map = lookup_of(&[("--x", "10px")]);
        let lookup = |name: &str| map.get(name).copied();
        let limits = StyleLimits::default();
        let out = substitute_vars(
            "env(safe-area-inset-top) env(safe-area-inset-left)",
            &lookup,
            &limits,
        );
        assert_eq!(out, Ok("0px 0px".to_owned()));
        let fb = substitute_vars("env(unknown-env, var(--x))", &lookup, &limits);
        assert_eq!(fb, Ok("10px".to_owned()));
        let missing = substitute_vars("env(unknown-env)", &lookup, &limits);
        assert_eq!(missing, Err(VarError::Missing));
        let shallow = StyleLimits {
            max_var_depth: 1,
            ..StyleLimits::default()
        };
        assert_eq!(
            substitute_vars("env(a, env(b, 1px))", &lookup, &shallow),
            Err(VarError::LimitExceeded)
        );
    }

    #[test]
    fn substitution_separates_adjacent_tokens() {
        let map = lookup_of(&[("--v", "v"), ("--b", "10px"), ("--two", "2px")]);
        let lookup = |name: &str| map.get(name).copied();
        let limits = StyleLimits::default();
        for (input, expected) in [
            ("var(--v)ar(--b)", "v/**/ar(--b)"),
            ("var(--v)var(--b)", "v/**/10px"),
            ("var(--v) px", "v px"),
            ("calc(var(--two)*2)", "calc(2px*2)"),
            ("var(--missing, var(--v))", "v"),
        ] {
            let got = substitute_vars(input, &lookup, &limits);
            assert_eq!(got, Ok(expected.to_owned()), "{input}");
        }
        let stored = "v/**/ar(--b)";
        let replay = |name: &str| (name == "--a").then_some(stored);
        assert_eq!(
            substitute_vars("var(--a)", &replay, &limits),
            Ok(stored.to_owned())
        );
    }

    #[test]
    fn long_legal_value_fits_output_limit() {
        let mut values: FxHashMap<String, String> = FxHashMap::default();
        values.insert("--a".to_owned(), "x".repeat(60));
        values.insert("--big".to_owned(), "x".repeat(1000));
        let lookup = |name: &str| values.get(name).map(String::as_str);
        let limits = StyleLimits {
            max_var_bytes: 64,
            ..StyleLimits::default()
        };
        assert_eq!(
            substitute_vars("var(--a)", &lookup, &limits),
            Ok("x".repeat(60))
        );
        assert_eq!(
            substitute_vars("var(--big)", &lookup, &limits),
            Err(VarError::LimitExceeded)
        );
    }

    #[test]
    fn large_expanded_values_are_kept() {
        let big = "x".repeat(1024 * 1024 + 8);
        let lookup = |name: &str| (name == "--big").then_some(big.as_str());
        let got = substitute_vars("var(--big)", &lookup, &StyleLimits::default());
        assert_eq!(got, Ok(big));
    }

    #[test]
    fn braced_fallback_and_escaped_paren_stay_balanced() {
        let lookup = |_: &str| -> Option<&'static str> { None };
        let limits = StyleLimits::default();
        let expand = |input: &str| substitute_vars(input, &lookup, &limits);
        assert_eq!(
            expand(r#"var(--m, { "{" } x { "}" })"#).as_deref(),
            Ok(r#"{ "{" } x { "}" }"#)
        );
        assert_eq!(expand("var(--m, { { a })").as_deref(), Ok("{ { a }"));
        assert_eq!(expand(r"var(--m, a\) b)").as_deref(), Ok(r"a\) b"));
    }

    #[test]
    fn nested_fallbacks_stay_within_output_limit() {
        let limits = StyleLimits::default();
        let lookup = |_: &str| None;
        let src = Sources { custom: &lookup };
        let mut input = format!("\"{}\"", "a".repeat(600_000));
        for level in (1..=7).rev() {
            input = format!("var(--m{level}, {input})");
        }
        let got = substitute_with_limit(&input, &src, &limits);
        assert!(got.is_ok(), "nested fallback failed: {got:?}");
    }

    #[test]
    fn handles_url_comments_escapes_and_bad_names() {
        let map = lookup_of(&[("--bg", "red"), ("--x", "bar")]);
        let lookup = |name: &str| map.get(name).copied();
        let limits = StyleLimits::default();
        assert_eq!(
            substitute_vars("url(https://a.com/*b.png), var(--bg)", &lookup, &limits),
            Ok("url(https://a.com/*b.png), red".to_owned())
        );
        assert_eq!(
            substitute_vars("foo\\\" var(--x)", &lookup, &limits),
            Ok("foo\\\" bar".to_owned())
        );
        assert_eq!(
            substitute_vars("a\\:var(--x)", &lookup, &limits),
            Ok("a\\:var(--x)".to_owned())
        );
        assert_eq!(
            substitute_vars("var(/*c*/ --x)", &lookup, &limits),
            Ok("bar".to_owned())
        );
        assert_eq!(
            substitute_vars("var(--x/*c*/, red)", &lookup, &limits),
            Ok("bar".to_owned())
        );
        assert_eq!(
            substitute_vars("var(--a:b, red)", &lookup, &limits),
            Err(VarError::Malformed)
        );
        let mut refs = Vec::new();
        collect_var_references("var(/*c*/ --x)", &mut refs);
        assert_eq!(refs, vec!["--x"]);
    }
}
