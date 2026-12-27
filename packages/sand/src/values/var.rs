// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! var() substitution with cycle detection and expansion budgets.

use crate::limits::StyleLimits;
use smallvec::SmallVec;

/// Failure modes of var() substitution.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VarError {
    Cycle,
    BudgetExceeded,
    Malformed,
    Missing,
}

fn push_var_open<T>(
    bytes: &[u8],
    open: usize,
    found: &mut SmallVec<[Option<T>; 8]>,
) -> Option<usize> {
    if open < 3 || !is_func_at(bytes, open - 3, b"var(") {
        return None;
    }
    let slot = found.len();
    found.push(None);
    Some(slot)
}

fn close_var_open<'a>(
    input: &'a str,
    close: usize,
    stack: &mut SmallVec<[(usize, Option<usize>); 8]>,
    found: &mut [Option<&'a str>],
) {
    let Some((open, Some(slot))) = stack.pop() else {
        return;
    };
    if let Some(inner) = input.get(open + 1..close) {
        found[slot] = var_name_of(inner);
    }
}

/// Read the custom property name at the start of a var() argument list.
fn var_name_of(inner: &str) -> Option<&str> {
    let bytes = inner.as_bytes();
    let len = bytes.len();
    let mut start = 0;
    while start < len && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    let mut end = start;
    while end < len {
        let b = bytes[end];
        if b.is_ascii_whitespace() || b == b',' {
            break;
        }
        end += 1;
    }
    let name = inner.get(start..end)?;
    validate_name(name).ok()?;
    let tail = bytes.get(end..)?;
    let next = tail.iter().find(|b| !b.is_ascii_whitespace());
    next.is_none_or(|&b| b == b',').then_some(name)
}

/// Collect the custom property names referenced by var() calls, including
/// calls nested inside fallbacks. One linear pass: a paren stack matches each
/// `var(` to its closing `)` instead of rescanning the rest of the input.
pub fn collect_var_references<'a>(input: &'a str, out: &mut Vec<&'a str>) {
    if !contains_var_call(input) {
        return;
    }
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut stack: SmallVec<[(usize, Option<usize>); 8]> = SmallVec::new();
    let mut found: SmallVec<[Option<&'a str>; 8]> = SmallVec::new();
    let mut i = 0;
    while i < len {
        let c = bytes[i];
        if c == b'"' || c == b'\'' {
            i = skip_quoted(bytes, i);
            continue;
        }
        if c == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = skip_comment(bytes, i);
            continue;
        }
        if c == b'(' {
            let slot = if i >= 3 && (bytes[i - 3] | 0x20) == b'v' {
                push_var_open(bytes, i, &mut found)
            } else {
                None
            };
            stack.push((i, slot));
        } else if c == b')' {
            close_var_open(input, i, &mut stack, &mut found);
        }
        i += 1;
    }
    out.extend(found.into_iter().flatten());
}

/// Zero-alloc ASCII byte scan for a `var(` or `env(` call window. Inputs without one
/// pass through unchanged, so the tokenizer and Expander are skipped entirely.
fn contains_var_call(s: &str) -> bool {
    let bytes = s.as_bytes();
    let len = bytes.len();
    if len < 4 {
        return false;
    }
    let mut i = 3;
    while i < len {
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

/// Split the inside of a `var(...)` at its first top-level comma, rejecting
/// unbalanced parentheses so trailing content is never mistaken for a close.
fn split_simple_var(inner: &str) -> Option<(&str, Option<&str>)> {
    let bytes = inner.as_bytes();
    let len = bytes.len();
    let mut depth = 0i32;
    let mut comma = None;
    let mut i = 0;
    while i < len {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            i = skip_quoted(bytes, i);
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = skip_comment(bytes, i);
            continue;
        }
        if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth -= 1;
            if depth < 0 {
                return None;
            }
        } else if b == b',' && depth == 0 && comma.is_none() {
            comma = Some(i);
        }
        i += 1;
    }
    if depth != 0 {
        return None;
    }
    match comma {
        Some(pos) => Some((inner.get(..pos)?, Some(inner.get(pos + 1..)?))),
        None => Some((inner, None)),
    }
}

/// Borrow the value of a lone `var(--name[, fallback])` with no nested call.
/// Returns `None` for anything the full expander must handle.
pub fn try_borrow_simple_var<'a, F>(input: &'a str, lookup: F) -> Option<&'a str>
where
    F: Fn(&str) -> Option<&'a str>,
{
    let trimmed = input.trim_ascii();
    let bytes = trimmed.as_bytes();
    if bytes.len() < 5 || bytes.last() != Some(&b')') {
        return None;
    }
    if !bytes.get(..4)?.eq_ignore_ascii_case(b"var(") {
        return None;
    }
    let inner = trimmed.get(4..trimmed.len() - 1)?;
    let (name, fallback) = split_simple_var(inner)?;
    let name = name.trim_ascii();
    validate_name(name).ok()?;
    if let Some(value) = lookup(name) {
        if contains_var_call(value) {
            return None;
        }
        return Some(value);
    }
    let fallback = fallback?.trim_ascii();
    if contains_var_call(fallback) {
        return None;
    }
    Some(fallback)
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
    let mut produced = 0;
    substitute_vars_with_budget(input, lookup, limits, &mut produced)
}

/// Substitute every var() call, charging expansion against a shared budget.
pub fn substitute_vars_with_budget<'a, F>(
    input: &str,
    lookup: &F,
    limits: &StyleLimits,
    produced: &mut usize,
) -> Result<String, VarError>
where
    F: Fn(&str) -> Option<&'a str>,
{
    let mut out = String::new();
    substitute_vars_into_with_budget(input, lookup, limits, &mut out, produced)?;
    Ok(out)
}

/// Substitute var() calls into a reused buffer and borrow the result from it.
pub fn substitute_vars_into<'a, 'o, F>(
    input: &'o str,
    lookup: &F,
    limits: &StyleLimits,
    out: &'o mut String,
) -> Result<&'o str, VarError>
where
    F: Fn(&str) -> Option<&'a str>,
{
    let mut produced = 0;
    substitute_vars_into_with_budget(input, lookup, limits, out, &mut produced)
}

/// Substitute every var() call with an explicit expansion budget limit.
pub fn substitute_vars_with_limit<'a, F>(
    input: &str,
    lookup: &F,
    limits: &StyleLimits,
    max_produced: usize,
    produced: &mut usize,
) -> Result<String, VarError>
where
    F: Fn(&str) -> Option<&'a str>,
{
    let mut out = String::new();
    substitute_vars_into_with_limit(input, lookup, limits, &mut out, max_produced, produced)?;
    Ok(out)
}

/// Substitute var() calls into a buffer, charging a shared expansion budget.
pub fn substitute_vars_into_with_budget<'a, 'o, F>(
    input: &'o str,
    lookup: &F,
    limits: &StyleLimits,
    out: &'o mut String,
    produced: &mut usize,
) -> Result<&'o str, VarError>
where
    F: Fn(&str) -> Option<&'a str>,
{
    substitute_vars_into_with_limit(input, lookup, limits, out, limits.max_var_tokens, produced)
}

/// Substitute var() calls into a buffer with an explicit expansion budget limit.
pub fn substitute_vars_into_with_limit<'a, 'o, F>(
    input: &'o str,
    lookup: &F,
    limits: &StyleLimits,
    out: &'o mut String,
    max_produced: usize,
    produced: &mut usize,
) -> Result<&'o str, VarError>
where
    F: Fn(&str) -> Option<&'a str>,
{
    out.clear();
    if !contains_var_call(input) {
        out.push_str(input);
        return Ok(out.as_str());
    }
    let mut expander = Expander {
        lookup,
        limits,
        max_produced,
        stack: SmallVec::new(),
        cycle_entry: None,
        depth: 0,
        produced: *produced,
    };
    let result = expander.expand(input, out, false);
    *produced = expander.produced;
    result?;
    Ok(out.as_str())
}

/// Bytes the expand() scan must inspect: quotes, comment openers, var/env
/// leading letters and every non-ASCII byte.
const VAR_STOP_BYTE: [bool; 256] = {
    let mut t = [false; 256];
    t[b'"' as usize] = true;
    t[b'\'' as usize] = true;
    t[b'/' as usize] = true;
    t[b'v' as usize] = true;
    t[b'V' as usize] = true;
    t[b'e' as usize] = true;
    t[b'E' as usize] = true;
    let mut i = 0x80;
    while i < 256 {
        t[i] = true;
        i += 1;
    }
    t
};

struct Expander<'l, 'a, 's> {
    lookup: &'l dyn Fn(&str) -> Option<&'a str>,
    limits: &'l StyleLimits,
    max_produced: usize,
    stack: SmallVec<[&'s str; 4]>,
    cycle_entry: Option<usize>,
    depth: usize,
    produced: usize,
}

impl<'l, 'a, 's> Expander<'l, 'a, 's>
where
    'a: 's,
{
    #[inline(always)]
    fn push_str(&mut self, out: &mut String, s: &str, budgeted: bool) -> Result<(), VarError> {
        if budgeted {
            let next = self.produced.saturating_add(s.len());
            if next > self.max_produced {
                return Err(Self::budget_exceeded());
            }
            self.produced = next;
        }
        out.push_str(s);
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn budget_exceeded() -> VarError {
        VarError::BudgetExceeded
    }

    #[inline(never)]
    fn expand(&mut self, input: &'s str, out: &mut String, budgeted: bool) -> Result<(), VarError> {
        let bytes = input.as_bytes();
        let len = bytes.len();
        let mut i = 0;
        let mut chunk = 0;
        while i < len {
            while i < len && !VAR_STOP_BYTE[bytes[i] as usize] {
                i += 1;
            }
            if i >= len {
                break;
            }
            let c = bytes[i];
            if c == b'"' || c == b'\'' {
                i = skip_quoted(bytes, i);
                continue;
            }
            if c == b'/' {
                if bytes.get(i + 1) == Some(&b'*') {
                    i = skip_comment(bytes, i);
                } else {
                    i += 1;
                }
                continue;
            }
            if c >= 0x80 {
                i += match c {
                    0xc0..=0xdf => 2,
                    0xe0..=0xef => 3,
                    0xf0.. => 4,
                    _ => 1,
                };
                continue;
            }
            let is_env = c == b'e' || c == b'E';
            let name = if is_env { b"env(" } else { b"var(" };
            if !is_func_at(bytes, i, name) {
                i += 1;
                continue;
            }
            let prefix = input.get(chunk..i).ok_or(VarError::Malformed)?;
            self.push_str(out, prefix, budgeted)?;
            let (close, comma) = scan_call(bytes, i + 4).ok_or(VarError::Malformed)?;
            let inner = input.get(i + 4..close).ok_or(VarError::Malformed)?;
            let comma = comma.map(|at| at - (i + 4));
            if is_env {
                self.resolve_env(inner, comma, out)?;
            } else {
                self.resolve_var(inner, comma, out)?;
            }
            i = close + 1;
            chunk = i;
        }
        let tail = input.get(chunk..).ok_or(VarError::Malformed)?;
        self.push_str(out, tail, budgeted)
    }

    #[inline(never)]
    fn resolve_var(
        &mut self,
        inner: &'s str,
        comma: Option<usize>,
        out: &mut String,
    ) -> Result<(), VarError> {
        let (name, fallback) = split_at_comma(inner, comma)?;
        validate_name(name)?;
        if let Some(position) = self.stack.iter().position(|entry| *entry == name) {
            self.cycle_entry = Some(position);
            return Err(VarError::Cycle);
        }
        if self.depth >= usize::from(self.limits.max_var_depth) {
            return Err(VarError::BudgetExceeded);
        }
        self.produced = self.produced.saturating_add(1);
        if self.produced > self.max_produced {
            return Err(VarError::BudgetExceeded);
        }
        self.depth += 1;
        let result = self.expand_reference(name, fallback, out);
        self.depth -= 1;
        result
    }

    fn expand_reference(
        &mut self,
        name: &'s str,
        fallback: Option<&'s str>,
        out: &mut String,
    ) -> Result<(), VarError> {
        let Some(value) = (self.lookup)(name) else {
            return match fallback {
                Some(text) => self.expand(text, out, true),
                None => Err(VarError::Missing),
            };
        };
        if !contains_var_call(value) {
            return self.push_str(out, value, true);
        }
        let position = self.stack.len();
        self.stack.push(name);
        let start = out.len();
        let expanded = self.expand(value, out, true);
        self.stack.pop();
        match expanded {
            Err(VarError::Cycle) => {
                let allowed = self.cycle_entry.is_some_and(|entry| position <= entry);
                match fallback {
                    Some(text) if allowed => {
                        self.cycle_entry = None;
                        out.truncate(start);
                        self.expand(text, out, true)
                    }
                    _ => Err(VarError::Cycle),
                }
            }
            Err(VarError::Missing) => match fallback {
                Some(text) => {
                    out.truncate(start);
                    self.expand(text, out, true)
                }
                None => Err(VarError::Missing),
            },
            other => other,
        }
    }

    #[cold]
    #[inline(never)]
    fn resolve_env(
        &mut self,
        inner: &'s str,
        comma: Option<usize>,
        out: &mut String,
    ) -> Result<(), VarError> {
        let (name, fallback) = split_at_comma(inner, comma)?;
        validate_env_name(name)?;
        let next = self.produced.saturating_add(1);
        if self.depth >= usize::from(self.limits.max_var_depth) || next > self.max_produced {
            return Err(VarError::BudgetExceeded);
        }
        self.produced = next;
        self.depth += 1;
        let result = match env_value(name) {
            Some(value) => self.push_str(out, value, true),
            None => match fallback {
                Some(text) => self.expand(text, out, true),
                None => Err(VarError::Missing),
            },
        };
        self.depth -= 1;
        result
    }
}

#[rustfmt::skip]
fn is_func_at(bytes: &[u8], i: usize, name: &[u8]) -> bool {
    let prev = bytes.get(i.wrapping_sub(1)).copied().unwrap_or(0);
    let ident = prev.is_ascii_alphanumeric() || matches!(prev, b'-' | b'_') || prev >= 0x80;
    !ident && bytes.get(i..i + 4).is_some_and(|s| s.eq_ignore_ascii_case(name))
}

#[rustfmt::skip]
fn env_value(name: &str) -> Option<&'static str> {
    const NAMES: [&str; 4] = [
        "safe-area-inset-top", "safe-area-inset-right",
        "safe-area-inset-bottom", "safe-area-inset-left",
    ];
    NAMES.iter().any(|n| name.eq_ignore_ascii_case(n)).then_some("0px")
}

#[rustfmt::skip]
fn validate_env_name(name: &str) -> Result<(), VarError> {
    let bad = name.is_empty() || name.bytes().any(|b| !b.is_ascii_alphanumeric() && b != b'-' && b != b'_');
    if bad { Err(VarError::Malformed) } else { Ok(()) }
}

/// Split a call body at the top-level comma already located by `scan_call`.
fn split_at_comma(inner: &str, comma: Option<usize>) -> Result<(&str, Option<&str>), VarError> {
    let Some(at) = comma else {
        return Ok((inner.trim_ascii(), None));
    };
    let name = inner.get(..at).ok_or(VarError::Malformed)?.trim_ascii();
    let fallback = inner.get(at + 1..).ok_or(VarError::Malformed)?.trim_ascii();
    Ok((name, Some(fallback)))
}

fn validate_name(name: &str) -> Result<(), VarError> {
    let rest = name.strip_prefix("--").ok_or(VarError::Malformed)?;
    let bad = rest.is_empty()
        || rest
            .bytes()
            .any(|b| b.is_ascii_whitespace() || matches!(b, b'(' | b')' | b',' | b'"' | b'\''));
    if bad {
        return Err(VarError::Malformed);
    }
    Ok(())
}

/// Find the `)` closing the call opened at `start`, and the first top-level
/// comma inside it, in one pass over the body.
fn scan_call(bytes: &[u8], start: usize) -> Option<(usize, Option<usize>)> {
    let len = bytes.len();
    let mut depth = 1u32;
    let mut comma = None;
    let mut i = start;
    while i < len {
        let c = bytes[i];
        if c == b'"' || c == b'\'' {
            i = skip_quoted(bytes, i);
            continue;
        }
        if c == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = skip_comment(bytes, i);
            continue;
        }
        if c == b'(' {
            depth += 1;
        } else if c == b')' {
            depth -= 1;
            if depth == 0 {
                return Some((i, comma));
            }
        } else if c == b',' && depth == 1 && comma.is_none() {
            comma = Some(i);
        }
        i += 1;
    }
    None
}

fn skip_quoted(bytes: &[u8], start: usize) -> usize {
    let Some(&quote) = bytes.get(start) else {
        return bytes.len();
    };
    let len = bytes.len();
    let mut i = start + 1;
    while i < len {
        let c = bytes[i];
        if c == b'\\' {
            i += 2;
            continue;
        }
        if c == quote {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn skip_comment(bytes: &[u8], start: usize) -> usize {
    let len = bytes.len();
    let mut i = start + 2;
    while i < len {
        let c = bytes[i];
        if c == b'*' && bytes.get(i + 1) == Some(&b'/') {
            return i + 2;
        }
        i += 1;
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustc_hash::FxHashMap;

    fn lookup_of(pairs: &[(&'static str, &'static str)]) -> FxHashMap<&'static str, &'static str> {
        pairs.iter().copied().collect()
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
            max_var_tokens: 64,
            ..StyleLimits::default()
        };
        let bomb = substitute_vars("var(--a9)", &laughs_lookup, &small);
        assert_eq!(bomb, Err(VarError::BudgetExceeded));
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
        assert_eq!(deep, Err(VarError::BudgetExceeded));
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
        let limits = StyleLimits::default();
        let mut buf = String::new();
        assert_eq!(
            substitute_vars_into("var(--a) solid var(--c)", &lookup, &limits, &mut buf),
            Ok("12px solid red")
        );
        assert_eq!(
            substitute_vars_into("1px", &lookup, &limits, &mut buf),
            Ok("1px")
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
        let small = StyleLimits {
            max_var_tokens: 3,
            ..StyleLimits::default()
        };
        assert_eq!(
            substitute_vars("env(safe-area-inset-top)", &lookup, &small),
            Err(VarError::BudgetExceeded)
        );
        let shallow = StyleLimits {
            max_var_depth: 1,
            ..StyleLimits::default()
        };
        assert_eq!(
            substitute_vars("env(a, env(b, 1px))", &lookup, &shallow),
            Err(VarError::BudgetExceeded)
        );
    }
}
