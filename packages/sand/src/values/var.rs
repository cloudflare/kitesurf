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

/// Collect each var() reference and the variable whose fallback holds it, if any.
/// One linear pass: a paren stack matches each `var(` to its closing `)` instead
/// of rescanning the rest of the input.
pub fn collect_var_references<'a>(input: &'a str, out: &mut Vec<(&'a str, Option<&'a str>)>) {
    if !contains_call(input) {
        return;
    }
    let bytes = input.as_bytes();
    let escaped = crate::cascade::has_either_byte(bytes, b'\\', 0);
    let mut cursor = Cursor::new(bytes, 0);
    let mut stack: InlineVec<(usize, Option<usize>, Option<usize>), 8> = InlineVec::new();
    let mut found: InlineVec<(Option<&'a str>, Option<usize>), 8> = InlineVec::new();
    while let Some((index, c)) = cursor.step() {
        if c == b'(' {
            let guard = stack.last().and_then(|frame| frame.2);
            let is_var = (index >= 3 && is_func_at(bytes, index - 3, b"var("))
                || (escaped
                    && escaped_call_at(bytes, index)
                        .is_some_and(|(kind, _)| matches!(kind, CallKind::Var)));
            let slot = if is_var {
                found.push((None, guard));
                Some(found.len() - 1)
            } else {
                None
            };
            stack.push((index, slot, guard));
        } else if c == b')' {
            if let Some((open, Some(slot), _)) = stack.pop() {
                if let Some(entry) = found.get_mut(slot) {
                    entry.0 = input.get(open + 1..index).and_then(var_name_of);
                }
            }
        } else if c == b',' {
            if let Some(frame) = stack.last_mut() {
                if let Some(slot) = frame.1 {
                    frame.2 = Some(slot);
                }
            }
        }
    }
    for &(name, guard) in found.iter() {
        if let Some(name) = name {
            let guard = guard.and_then(|slot| found.get(slot).and_then(|entry| entry.0));
            out.push((name, guard));
        }
    }
}

/// Zero-alloc ASCII byte scan for a `var(`, `env(` or `attr(` call window. Inputs
/// without one pass through unchanged, so the tokenizer and Expander are skipped.
pub(crate) fn contains_call(s: &str) -> bool {
    // Escaped names need the paren too, so most values stop at this one search.
    if crate::cascade::find_byte(s.as_bytes(), b'(', 0).is_none() {
        return false;
    }
    if scan_call_window(s.as_bytes()) {
        return true;
    }
    crate::cascade::has_either_byte(s.as_bytes(), b'\\', 0)
        && scan_call_window(unescape_css(s).as_bytes())
}

fn scan_call_window(bytes: &[u8]) -> bool {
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
            if i >= 4 && kind == (b't', b't', b'r') && (bytes[i - 4] | 0x20) == b'a' {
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

/// Custom-property and attribute value sources for one substitution pass.
#[derive(Clone, Copy)]
pub struct Sources<'l, 'a> {
    pub custom: &'l dyn Fn(&str) -> Option<&'a str>,
    pub attr: &'l dyn Fn(&str) -> Option<&'a str>,
    pub custom_tainted: &'l dyn Fn(&str) -> bool,
}

/// Sources for inputs that never call attr() or borrow a tainted property.
static NO_ATTR: fn(&str) -> Option<&'static str> = |_| None;
static NO_TAINT: fn(&str) -> bool = |_| false;

/// Substitute every var() call in input using lookup for custom property values.
pub fn substitute_vars<'a, F>(
    input: &str,
    lookup: &F,
    limits: &StyleLimits,
) -> Result<String, VarError>
where
    F: Fn(&str) -> Option<&'a str>,
{
    let sources = Sources {
        custom: lookup,
        attr: &NO_ATTR,
        custom_tainted: &NO_TAINT,
    };
    let (out, _) = substitute_with_limit(input, &sources, limits)?;
    Ok(out)
}

/// Substitute var(), env() and attr() calls under the one-value byte limit.
/// Returns the expanded text and whether any inserted text came from attr().
pub fn substitute_with_limit<'a>(
    input: &str,
    sources: &Sources<'_, 'a>,
    limits: &StyleLimits,
) -> Result<(String, bool), VarError> {
    let mut out = String::new();
    let max = limits.max_var_bytes;
    let limit = OutputLimit::new(input.len(), max);
    let result = expand_into(input, sources, limits, &mut out, &limit)
        .and_then(|(text, tainted)| within(text, input, max).map(|_| tainted));
    result.map(|tainted| (out, tainted))
}

/// Substitute into a reused buffer under the one-value byte limit.
pub fn substitute_into_with_limit<'a, 'o>(
    input: &'o str,
    sources: &Sources<'_, 'a>,
    limits: &StyleLimits,
    out: &'o mut String,
) -> Result<(&'o str, bool), VarError> {
    let limit = OutputLimit::new(input.len(), limits.max_var_bytes);
    expand_into(input, sources, limits, out, &limit)
        .and_then(|(text, tainted)| Ok((within(text, input, limits.max_var_bytes)?, tainted)))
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

    pub(crate) fn push_quoted(&self, out: &mut String, value: &str) -> Result<(), VarError> {
        let start = out.len();
        separate_before(self, out, b'"')?;
        crate::properties::ext::value::serialize_string(value, out);
        if out.len() > self.max_len {
            out.truncate(start);
            return Err(VarError::LimitExceeded);
        }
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
) -> Result<(&'o str, bool), VarError> {
    out.clear();
    if !contains_call(input) {
        limit.push_str(out, input)?;
        return Ok((out.as_str(), false));
    }
    let mut expander = Expander {
        custom: sources.custom,
        attr: sources.attr,
        custom_tainted: sources.custom_tainted,
        limits,
        limit,
        stack: InlineVec::new(),
        cycle_entry: None,
        depth: 0,
        tainted: false,
        tainted_spans: InlineVec::new(),
        local_buffer: 0,
        attr_cache: Vec::new(),
        cycle_serial: 0,
        taint_serial: 0,
    };
    expander.expand(input, out)?;
    if expander.tainted && spans_hit_url(out.as_str(), &expander.tainted_spans, limits) {
        return Err(VarError::Malformed);
    }
    Ok((out.as_str(), expander.tainted))
}

#[derive(Clone, Copy)]
pub(crate) enum CallKind {
    Var,
    Env,
    Attr,
}

pub(crate) fn call_kind_at(bytes: &[u8], open: usize) -> Option<(CallKind, usize)> {
    if open >= 3 && is_func_at(bytes, open - 3, b"var(") {
        Some((CallKind::Var, 3))
    } else if open >= 3 && is_func_at(bytes, open - 3, b"env(") {
        Some((CallKind::Env, 3))
    } else if open >= 4 && is_func_at(bytes, open - 4, b"attr(") {
        Some((CallKind::Attr, 4))
    } else {
        None
    }
}

/// Kind and raw length of an escaped var(), env() or attr() name ending at `open`.
pub(crate) fn escaped_call_at(bytes: &[u8], open: usize) -> Option<(CallKind, usize)> {
    let raw = escaped_name_at(bytes, open)?;
    let kind = match unescape_css(raw).to_ascii_lowercase().as_str() {
        "var" => CallKind::Var,
        "env" => CallKind::Env,
        "attr" => CallKind::Attr,
        _ => return None,
    };
    Some((kind, raw.len()))
}

/// Raw text of the function name ending at `open`, when it is written with escapes.
pub(crate) fn escaped_name_at(bytes: &[u8], open: usize) -> Option<&str> {
    let mut start = open;
    while start > 0 {
        let b = bytes[start - 1];
        let mut at = start - 1;
        let mut hex = 0;
        if b.is_ascii_whitespace() {
            while at > 0 && hex < 6 && bytes[at - 1].is_ascii_hexdigit() {
                at -= 1;
                hex += 1;
            }
        }
        let space = hex > 0 && at > 0 && bytes[at - 1] == b'\\';
        let ident =
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'\\') || b >= 0x80 || space;
        if !ident {
            break;
        }
        start -= 1;
    }
    let prev = bytes.get(start.wrapping_sub(1)).copied().unwrap_or(0);
    let ident = prev.is_ascii_alphanumeric() || matches!(prev, b'-' | b'_') || prev >= 0x80;
    if start == open || ident || escaped_before(bytes, start) {
        return None;
    }
    let raw = std::str::from_utf8(bytes.get(start..open)?).ok()?;
    raw.contains('\\').then_some(raw)
}

fn call_reference(text: &str) -> &str {
    trim_trivia(text)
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
    attr: &'l dyn Fn(&str) -> Option<&'a str>,
    custom_tainted: &'l dyn Fn(&str) -> bool,
    limits: &'l StyleLimits,
    limit: &'l OutputLimit,
    stack: InlineVec<&'s str, 4>,
    cycle_entry: Option<usize>,
    depth: usize,
    /// True when this expansion inserted attr() text or a tainted custom property.
    tainted: bool,
    /// Byte ranges of `out` that hold inserted tainted text.
    tainted_spans: InlineVec<(usize, usize), 4>,
    /// Nonzero while expanding attr() text into a scratch buffer.
    local_buffer: u32,
    /// Finished expansions of attribute text for one value, keyed by attribute name.
    attr_cache: Vec<(&'s str, AttrExpansion)>,
    /// Bumped whenever a cycle is detected, so cycle-dependent results are not cached.
    cycle_serial: u32,
    /// Bumped whenever tainted text is inserted, to tell whether an expansion was tainted.
    taint_serial: u32,
}

enum AttrExpansion {
    Text { text: String, tainted: bool },
    Missing,
}

impl<'l, 'a, 's> Expander<'l, 'a, 's>
where
    'a: 's,
{
    #[inline(always)]
    fn push(&mut self, out: &mut String, s: &str) -> Result<(), VarError> {
        push_separated(self.limit, out, s)
    }

    /// Record tainted text inserted at `start`; URLs are rejected on the final value.
    fn check_taint(&mut self, out: &str, start: usize) {
        self.tainted = true;
        self.taint_serial = self.taint_serial.wrapping_add(1);
        if self.local_buffer == 0 {
            while self
                .tainted_spans
                .last()
                .is_some_and(|&(span_start, _)| span_start >= start)
            {
                self.tainted_spans.pop();
            }
            self.tainted_spans.push((start, out.len()));
        }
    }

    fn rollback(&mut self, out: &mut String, start: usize) {
        out.truncate(start);
        while self
            .tainted_spans
            .last()
            .is_some_and(|&(_, span_end)| span_end > start)
        {
            self.tainted_spans.pop();
        }
    }

    #[inline(never)]
    fn expand(&mut self, src: &'s str, out: &mut String) -> Result<(), VarError> {
        #[cfg(test)]
        crate::test_support::bump_work(1);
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
        let mut escaped = None;
        while let Some((index, c)) = cursor.step() {
            if index >= end {
                break;
            }
            match c {
                b'(' => {
                    let kind = call_kind_at(bytes, index).or_else(|| {
                        let has = *escaped.get_or_insert_with(|| {
                            crate::cascade::has_either_byte(bytes, b'\\', 0)
                        });
                        has.then(|| escaped_call_at(bytes, index)).flatten()
                    });
                    let Some((kind, len)) = kind else {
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
                        CallKind::Attr => {
                            self.resolve_attr(reference, fallback, after, src, out)?
                        }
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
        #[cfg(test)]
        crate::test_support::bump_work(1);
        let bytes = src.as_bytes();
        let mut trimmed = start;
        while bytes.get(trimmed).is_some_and(u8::is_ascii_whitespace) {
            trimmed += 1;
        }
        self.expand_until(src, trimmed, bytes.len(), true, out)
    }

    fn resolve_call<T, F>(&mut self, key: &'s str, expand: F) -> Result<T, VarError>
    where
        F: FnOnce(&mut Self) -> Result<T, VarError>,
    {
        if let Some(position) = self.stack.iter().position(|entry| *entry == key) {
            self.cycle_entry = Some(position);
            self.cycle_serial = self.cycle_serial.wrapping_add(1);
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
        #[cfg(test)]
        crate::test_support::bump_work(1);
        let decoded = unescape_css(name);
        let Some(value) = (self.custom)(&decoded) else {
            return match fallback {
                Some(start) => self.expand_fallback(src, start, out),
                None => Err(VarError::Missing),
            };
        };
        let tainted = (self.custom_tainted)(&decoded);
        if !contains_call(value) {
            let start = out.len();
            self.push(out, value)?;
            if tainted {
                self.check_taint(out.as_str(), start);
            }
            return self.skip_fallback(src, fallback, after);
        }
        let position = self.stack.len();
        self.stack.push(name);
        let start = out.len();
        let expanded = self.expand(value, out);
        self.stack.pop();
        if tainted && expanded.is_ok() {
            self.check_taint(out.as_str(), start);
        }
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

    #[inline(never)]
    fn resolve_attr(
        &mut self,
        reference: &'s str,
        fallback: Option<usize>,
        after: usize,
        src: &'s str,
        out: &mut String,
    ) -> Result<usize, VarError> {
        let reference = call_reference(reference);
        let head = crate::values::attr::parse_head(reference).ok_or(VarError::Malformed)?;
        self.resolve_call(head.name, |this| {
            this.expand_attr(head, fallback, after, src, out)
        })
    }

    /// Resolve one attr() call: the attribute value, or the fallback when it is unusable.
    fn expand_attr(
        &mut self,
        head: crate::values::attr::AttrHead<'s>,
        fallback: Option<usize>,
        after: usize,
        src: &'s str,
        out: &mut String,
    ) -> Result<usize, VarError> {
        let start = out.len();
        let next = self.expand_attr_value(head, fallback, after, src, out)?;
        self.check_taint(out.as_str(), start);
        Ok(next)
    }

    fn expand_attr_value(
        &mut self,
        head: crate::values::attr::AttrHead<'s>,
        fallback: Option<usize>,
        after: usize,
        src: &'s str,
        out: &mut String,
    ) -> Result<usize, VarError> {
        #[cfg(test)]
        crate::test_support::bump_work(1);
        use crate::values::attr::AttrType;
        let Some(raw) = (self.attr)(head.name) else {
            if matches!(head.ty, AttrType::String) && fallback.is_none() {
                self.push(out, "\"\"")?;
                return self.skip_fallback(src, fallback, after);
            }
            return self.attr_fallback(fallback, src, out);
        };
        let nested = !matches!(head.ty, AttrType::String) && contains_call(raw);
        let value = if nested {
            if let Some(pos) = self
                .attr_cache
                .iter()
                .position(|(name, _)| *name == head.name)
            {
                let cached = match &self.attr_cache[pos].1 {
                    AttrExpansion::Missing => None,
                    AttrExpansion::Text { tainted, .. } => Some(*tainted),
                };
                let Some(tainted) = cached else {
                    return self.attr_fallback(fallback, src, out);
                };
                let start = out.len();
                let here = self
                    .limits
                    .reduced_by(u16::try_from(self.depth).unwrap_or(u16::MAX));
                let pushed = {
                    let text = match self.attr_cache.get(pos).map(|(_, entry)| entry) {
                        Some(AttrExpansion::Text { text, .. }) => text.as_str(),
                        _ => "",
                    };
                    crate::values::attr::push_value(&head.ty, text, &here, self.limit, out)?
                };
                if !pushed {
                    self.rollback(out, start);
                    return self.attr_fallback(fallback, src, out);
                }
                if tainted {
                    self.tainted = true;
                }
                return self.skip_fallback(src, fallback, after);
            }
            let mut expanded = String::new();
            self.stack.push(head.name);
            self.local_buffer += 1;
            let cycle_before = self.cycle_serial;
            let taint_before = self.taint_serial;
            let result = self.expand(raw, &mut expanded);
            self.local_buffer -= 1;
            self.stack.pop();
            let cacheable = self.cycle_serial == cycle_before;
            match result {
                Ok(()) => {
                    let tainted = self.taint_serial != taint_before;
                    let start = out.len();
                    let here = self
                        .limits
                        .reduced_by(u16::try_from(self.depth).unwrap_or(u16::MAX));
                    let pushed = crate::values::attr::push_value(
                        &head.ty, &expanded, &here, self.limit, out,
                    )?;
                    if cacheable {
                        self.attr_cache.push((
                            head.name,
                            AttrExpansion::Text {
                                text: expanded,
                                tainted,
                            },
                        ));
                    }
                    if !pushed {
                        self.rollback(out, start);
                        return self.attr_fallback(fallback, src, out);
                    }
                    return self.skip_fallback(src, fallback, after);
                }
                Err(VarError::Missing) => {
                    if cacheable {
                        self.attr_cache.push((head.name, AttrExpansion::Missing));
                    }
                    return self.attr_fallback(fallback, src, out);
                }
                Err(other) => return Err(other),
            }
        } else {
            raw
        };
        let start = out.len();
        let here = self
            .limits
            .reduced_by(u16::try_from(self.depth).unwrap_or(u16::MAX));
        let pushed = crate::values::attr::push_value(&head.ty, value, &here, self.limit, out)?;
        if !pushed {
            self.rollback(out, start);
            return self.attr_fallback(fallback, src, out);
        }
        self.skip_fallback(src, fallback, after)
    }

    fn attr_fallback(
        &mut self,
        fallback: Option<usize>,
        src: &'s str,
        out: &mut String,
    ) -> Result<usize, VarError> {
        match fallback {
            Some(start) => self.expand_fallback(src, start, out),
            None => Err(VarError::Missing),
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
        let (name, indexed) = validate_env_reference(reference)?;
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

#[derive(Clone, Copy, Eq, PartialEq)]
enum UrlFunc {
    Url,
    ImageSet,
    Image,
}

fn url_func_kind(raw: &str) -> Option<UrlFunc> {
    let decoded = unescape_css(raw);
    let name = decoded.as_ref();
    if crate::ascii::eq_ci(name, "url") || crate::ascii::eq_ci(name, "src") {
        return Some(UrlFunc::Url);
    }
    if crate::ascii::eq_ci(name, "image-set") || crate::ascii::eq_ci(name, "-webkit-image-set") {
        return Some(UrlFunc::ImageSet);
    }
    if crate::ascii::eq_ci_any(name, &["image", "cross-fade", "-webkit-cross-fade"]) {
        return Some(UrlFunc::Image);
    }
    None
}

fn resolution_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut j = start;
    if matches!(bytes.get(j), Some(b'+' | b'-')) {
        j += 1;
    }
    let mut digits = 0usize;
    while bytes.get(j).is_some_and(u8::is_ascii_digit) {
        j += 1;
        digits += 1;
    }
    if bytes.get(j) == Some(&b'.') {
        j += 1;
        while bytes.get(j).is_some_and(u8::is_ascii_digit) {
            j += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return None;
    }
    if matches!(bytes.get(j), Some(b'e' | b'E')) {
        let mut k = j + 1;
        if matches!(bytes.get(k), Some(b'+' | b'-')) {
            k += 1;
        }
        let mut exp = 0usize;
        while bytes.get(k).is_some_and(u8::is_ascii_digit) {
            k += 1;
            exp += 1;
        }
        if exp > 0 {
            j = k;
        }
    }
    let unit_start = j;
    while bytes.get(j).is_some_and(u8::is_ascii_alphabetic) {
        j += 1;
    }
    let unit = &bytes[unit_start..j];
    let resolution = unit.eq_ignore_ascii_case(b"x")
        || unit.eq_ignore_ascii_case(b"dpi")
        || unit.eq_ignore_ascii_case(b"dpcm")
        || unit.eq_ignore_ascii_case(b"dppx");
    resolution.then_some(j)
}

fn is_image_set_type(
    frames: &InlineVec<(usize, UrlFunc, usize), 4>,
    depth: usize,
    raw_name: &str,
) -> bool {
    frames.last().is_some_and(|&(_, kind, entry_depth)| {
        kind == UrlFunc::ImageSet && depth == entry_depth + 1
    }) && unescape_css(raw_name).as_ref().eq_ignore_ascii_case("type")
}

/// True when a tainted span overlaps a URL function, URL string, or image-set resolution/type.
fn spans_hit_url(text: &str, spans: &[(usize, usize)], _limits: &StyleLimits) -> bool {
    use crate::syntax::fast_scan::{scan_ident, starts_ident};
    if spans.is_empty() {
        return false;
    }
    let bytes = text.as_bytes();
    let len = bytes.len();
    let overlaps = |start: usize, end: usize| {
        let at = spans.partition_point(|&(_, span_end)| span_end <= start);
        spans
            .get(at)
            .is_some_and(|&(span_start, _)| span_start < end)
    };
    let mut i = 0;
    let mut depth = 0usize;
    let mut frames: InlineVec<(usize, UrlFunc, usize), 4> = InlineVec::new();
    while i < len {
        if bytes[i] == b')' && frames.last().is_some_and(|&(close, _, _)| close == i + 1) {
            frames.pop();
        }
        let byte = bytes[i];
        if byte == b'"' || byte == b'\'' {
            let next = skip_opaque(bytes, i, len).unwrap_or(i + 1).max(i + 1);
            if !frames.is_empty() && overlaps(i, next) {
                return true;
            }
            i = next;
            continue;
        }
        if byte == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = skip_opaque(bytes, i, len).unwrap_or(i + 1).max(i + 1);
            continue;
        }
        let prev = bytes.get(i.wrapping_sub(1)).copied().unwrap_or(0);
        let at_start = i == 0 || (!ident_byte(prev) && prev != b'#' && prev != b'@');
        if at_start && starts_ident(bytes, i, len) {
            let end = scan_ident(bytes, i, len);
            if bytes.get(end) != Some(&b'(') {
                i = end.max(i + 1);
                continue;
            }
            let raw_name = text.get(i..end).unwrap_or("");
            let close = skip_balanced(bytes, end, len, b'(').max(end + 1);
            match url_func_kind(raw_name) {
                Some(UrlFunc::Url) => {
                    if overlaps(i, close) {
                        return true;
                    }
                    i = close;
                    continue;
                }
                Some(kind) => {
                    frames.push((close, kind, depth));
                    i = end;
                    continue;
                }
                None => {
                    let image_set_type = is_image_set_type(&frames, depth, raw_name);
                    if image_set_type && overlaps(i, close) {
                        return true;
                    }
                    if image_set_type {
                        i = close;
                        continue;
                    }
                    i = end.max(i + 1);
                    continue;
                }
            }
        }
        if frames.last().is_some_and(|&(_, kind, entry_depth)| {
            kind == UrlFunc::ImageSet && depth == entry_depth + 1
        }) {
            if let Some(end) = resolution_end(bytes, i) {
                if overlaps(i, end) {
                    return true;
                }
                i = end;
                continue;
            }
        }
        let escaped = if byte == b'\\' {
            skip_opaque(bytes, i, len)
        } else {
            None
        };
        if let Some(next) = escaped {
            i = next.max(i + 1);
            continue;
        }
        match byte {
            b'(' => depth += 1,
            b')' => {
                if depth == 0 {
                    return true;
                }
                depth -= 1;
            }
            _ => {}
        }
        i += 1;
    }
    false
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
    let bytes = name.as_bytes();
    if crate::syntax::fast_scan::is_valid_decl_name(bytes, 0, bytes.len()) {
        Ok(())
    } else {
        Err(VarError::Malformed)
    }
}

/// Validate an env() head: an ident name and zero or more non-negative integers.
pub(crate) fn validate_env_reference(reference: &str) -> Result<(&str, bool), VarError> {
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
    Ok((name, indexed))
}

/// Split a call body at the top-level comma already located by `scan_call`.
fn split_at_comma(inner: &str, comma: Option<usize>) -> Result<(&str, Option<&str>), VarError> {
    let Some(at) = comma else {
        return Ok((call_reference(inner), None));
    };
    let name = inner.get(..at).ok_or(VarError::Malformed)?;
    let fallback = inner.get(at + 1..).ok_or(VarError::Malformed)?;
    Ok((call_reference(name), Some(fallback.trim_ascii())))
}

pub(crate) fn validate_name(name: &str) -> Result<(), VarError> {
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
mod tests;
