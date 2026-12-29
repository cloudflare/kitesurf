// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! attr() parsing, validation and value conversion for CSS Values 5.

use crate::cssom::property_reg::{parse_syntax_text, PropertyRegistry, PropertySyntax};
use crate::inline_vec::InlineVec;
use crate::limits::StyleLimits;
use crate::values::var::{
    call_kind_at, escaped_call_at, is_func_at, push_separated, trim_trivia, validate_env_reference,
    validate_name, CallKind, Cursor, OutputLimit, VarError,
};

#[cfg(test)]
thread_local! {
    /// Bytes stepped by `scan_calls`, to check its cost stays linear.
    static SCAN_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Type argument of one attr() call.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AttrType<'a> {
    /// Omitted or `raw-string`: the value is quoted as a CSS string.
    String,
    /// A unit ident such as `px`; the value must be a number.
    Unit(&'a str),
    /// `type(<syntax>)`, checked by the @property syntax validator.
    Syntax(PropertySyntax),
}

/// Parsed `<attr-name> <attr-type>?` head of an attr() call.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AttrHead<'a> {
    pub name: &'a str,
    pub ty: AttrType<'a>,
}

/// `attr-unit` keywords outside length units, matched ASCII case-insensitively.
const OTHER_UNITS: &[&str] = &[
    "%", "deg", "grad", "rad", "turn", "s", "ms", "hz", "khz", "dpi", "dpcm", "dppx", "x", "fr",
];

/// True for an attr-name ident with no namespace prefix.
fn is_attr_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    let starts_ok = if first == b'-' {
        bytes
            .get(1)
            .is_some_and(|&b| b.is_ascii_alphabetic() || matches!(b, b'-' | b'_') || b >= 0x80)
    } else {
        first.is_ascii_alphabetic() || first == b'_' || first >= 0x80
    };
    starts_ok
        && bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_') || b >= 0x80)
}

/// Strip a case-insensitive `name(` prefix and its closing `)`.
fn strip_ci_paren<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let bytes = text.as_bytes();
    let open = name.len();
    if bytes.len() <= open + 1 || bytes.last() != Some(&b')') {
        return None;
    }
    if bytes.get(open) != Some(&b'(') || !bytes.get(..open)?.eq_ignore_ascii_case(name.as_bytes()) {
        return None;
    }
    text.get(open + 1..bytes.len() - 1).map(trim_trivia)
}

fn parse_type(text: &str) -> Option<AttrType<'_>> {
    if text.is_empty() || text.eq_ignore_ascii_case("raw-string") {
        return Some(AttrType::String);
    }
    if let Some(inner) = strip_ci_paren(text, "type") {
        let syntax = parse_syntax_text(inner)?;
        return (!syntax.has_url()).then_some(AttrType::Syntax(syntax));
    }
    let bytes = text.as_bytes();
    let ident = crate::syntax::fast_scan::starts_ident(bytes, 0, bytes.len())
        && crate::syntax::fast_scan::scan_ident(bytes, 0, bytes.len()) == bytes.len();
    (ident || text == "%").then_some(AttrType::Unit(text))
}

fn known_unit(unit: &str) -> bool {
    crate::values::calc::is_length_unit(unit)
        || OTHER_UNITS
            .iter()
            .any(|known| unit.eq_ignore_ascii_case(known))
}

/// Parse the `<attr-name> <attr-type>?` head; `None` is a grammar error.
pub fn parse_head(reference: &str) -> Option<AttrHead<'_>> {
    let trimmed = trim_trivia(reference);
    let bytes = trimmed.as_bytes();
    let mut end = 0;
    while end < bytes.len() {
        let b = bytes[end];
        if b.is_ascii_whitespace() || (b == b'/' && bytes.get(end + 1) == Some(&b'*')) {
            break;
        }
        end += 1;
    }
    let (name, rest) = trimmed.split_at(end);
    if !is_attr_name(name) {
        return None;
    }
    let ty = parse_type(trim_trivia(rest))?;
    Some(AttrHead { name, ty })
}

/// Visit every valid attr() head; false when any var(), env() or attr() call is malformed.
fn scan_calls(text: &str, visit: &mut dyn FnMut(&AttrHead<'_>)) -> bool {
    if !crate::values::var::contains_call(text) {
        return true;
    }
    let bytes = text.as_bytes();
    let escaped = crate::cascade::has_either_byte(bytes, b'\\', 0);
    let mut cursor = Cursor::new(bytes, 0);
    // One entry per open paren: the attr() head slot it belongs to, if any.
    let mut stack: InlineVec<(usize, Option<usize>), 8> = InlineVec::new();
    // Head ranges in opening order: body start, close index, first comma, kind.
    let mut heads: InlineVec<(usize, usize, Option<usize>, CallKind), 4> = InlineVec::new();
    while let Some((index, c)) = cursor.step() {
        #[cfg(test)]
        SCAN_STEPS.with(|steps| steps.set(steps.get() + 1));
        if c == b'(' {
            let kind = call_kind_at(bytes, index).or_else(|| {
                if escaped {
                    escaped_call_at(bytes, index)
                } else {
                    None
                }
            });
            let slot = if let Some((kind, _)) = kind {
                heads.push((index + 1, usize::MAX, None, kind));
                Some(heads.len() - 1)
            } else {
                None
            };
            stack.push((index, slot));
        } else if c == b')' {
            let Some((_, Some(slot))) = stack.pop() else {
                continue;
            };
            if let Some(head) = heads.get_mut(slot) {
                head.1 = index;
            }
        } else if c == b',' {
            let Some(&(_, Some(slot))) = stack.last() else {
                continue;
            };
            // Only the first top-level comma ends the head.
            if let Some(head) = heads.get_mut(slot) {
                head.2.get_or_insert(index);
            }
        }
    }
    // An unclosed call stops the scan, so calls opened after it are not visited.
    let mut cut = heads.len();
    for &(_, slot) in stack.iter() {
        if let Some(slot) = slot {
            cut = cut.min(slot);
        }
    }
    let mut valid = stack.iter().all(|&(_, slot)| slot.is_none());
    for &(start, end, comma, kind) in heads.iter().take(cut) {
        #[cfg(test)]
        crate::test_support::bump_work(1);
        let Some(head) = text.get(start..comma.unwrap_or(end)) else {
            return false;
        };
        let ok = match kind {
            CallKind::Attr => match parse_head(head) {
                Some(parsed) => {
                    visit(&parsed);
                    true
                }
                None => false,
            },
            CallKind::Var => validate_name(trim_trivia(head)).is_ok(),
            CallKind::Env => validate_env_reference(trim_trivia(head)).is_ok(),
        };
        valid &= ok;
    }
    valid
}

/// True when every var(), env() and attr() call in `text` has a valid grammar.
pub fn validate_calls(text: &str) -> bool {
    has_only_plain_calls(text.as_bytes()) || scan_calls(text, &mut |_| {})
}

/// Accepts balanced text whose only calls are var() with a plain name, which most values are.
/// False means unknown: strings, comments, escapes, env() and attr() need the full scan.
fn has_only_plain_calls(bytes: &[u8]) -> bool {
    let Some(mut at) = crate::cascade::find_byte(bytes, b'(', 0) else {
        return true;
    };
    if crate::cascade::find_byte(bytes.get(..at).unwrap_or(&[]), b'\\', 0).is_some() {
        return false;
    }
    let mut depth = 0usize;
    while let Some(&byte) = bytes.get(at) {
        at += 1;
        match byte {
            b'(' => {
                depth += 1;
                match call_kind_at(bytes, at - 1) {
                    Some((CallKind::Var, _)) => {
                        let Some(end) = plain_name_end(bytes, at) else {
                            return false;
                        };
                        at = end;
                    }
                    Some(_) => return false,
                    None => {}
                }
            }
            b')' if depth == 0 => return false,
            b')' => depth -= 1,
            b'"' | b'\'' | b'\\' => return false,
            b'/' if bytes.get(at) == Some(&b'*') || bytes.get(at - 2) == Some(&b'*') => {
                return false
            }
            _ => {}
        }
    }
    depth == 0
}

/// The end of a `--name` at `start` that a comma or the closing paren follows directly.
fn plain_name_end(bytes: &[u8], start: usize) -> Option<usize> {
    let name = bytes.get(start..)?.strip_prefix(b"--")?;
    let len = name
        .iter()
        .take_while(|&&b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        .count();
    let closes = matches!(name.get(len), Some(b')' | b','));
    (len > 0 && closes).then_some(start + 2 + len)
}

/// Append the attribute names, as written, that attr() calls in `text` read. Leaves `out` sorted
/// and without duplicates, so that no attribute value is read twice.
pub fn collect_names(text: &str, out: &mut Vec<String>) {
    append_names(text, out);
    out.sort_unstable();
    out.dedup();
}

/// Append every attribute name in `text`, without deduplicating against `out`.
pub(crate) fn append_names(text: &str, out: &mut Vec<String>) {
    scan_calls(text, &mut |head| out.push(head.name.to_owned()));
}

/// Zero-alloc scan for an `attr(` call window, jumping between `(` bytes.
pub fn contains_call(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut from = 0;
    let mut escaped = None;
    while let Some(open) = crate::cascade::find_byte(bytes, b'(', from) {
        if open >= 4 && is_func_at(bytes, open - 4, b"attr(") {
            return true;
        }
        if *escaped.get_or_insert_with(|| crate::cascade::has_either_byte(bytes, b'\\', 0))
            && escaped_call_at(bytes, open).is_some_and(|(kind, _)| matches!(kind, CallKind::Attr))
        {
            return true;
        }
        from = open + 1;
    }
    false
}

/// Write the attribute value as `ty` into `out`; `false` when it cannot be used.
pub(crate) fn push_value(
    ty: &AttrType<'_>,
    value: &str,
    limits: &StyleLimits,
    limit: &OutputLimit,
    out: &mut String,
) -> Result<bool, VarError> {
    #[cfg(test)]
    crate::test_support::bump_work(1);
    match ty {
        AttrType::String => {
            limit.push_quoted(out, value)?;
            Ok(true)
        }
        AttrType::Unit(unit) => {
            if !known_unit(unit) {
                return Ok(false);
            }
            let number = value.trim_ascii();
            if crate::values::calc::parse_css_number(number).is_none() {
                return Ok(false);
            }
            push_separated(limit, out, number)?;
            limit.push_str(out, unit)?;
            Ok(true)
        }
        AttrType::Syntax(syntax) => {
            let trimmed = value.trim_ascii();
            let Some(closed) = crate::properties::ext::syntax::declaration_value(trimmed, limits)
            else {
                return Ok(false);
            };
            if !PropertyRegistry::validate_value(syntax, closed.as_ref(), limits) {
                return Ok(false);
            }
            push_separated(limit, out, closed.as_ref())?;
            Ok(true)
        }
    }
}

#[cfg(test)]
mod tests;
