// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Media query and @supports condition evaluation with depth bounds.

use std::borrow::Cow;

use crate::dom::{MediaEnv, MediaType};
use crate::limits::StyleLimits;
use crate::properties::{lookup_property, lookup_shorthand};
use crate::selectors::parse_selector_list;
use crate::values::calc::{eval_calc, EvalContext, ResolvedLengthPct};

const EPS: f32 = 0.001;

// Remove CSS comments outside strings, leaving a space between tokens.
fn strip_comments(input: &str) -> Cow<'_, str> {
    if !input.contains("/*") {
        return Cow::Borrowed(input);
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let (mut last, mut i, mut quote) = (0usize, 0usize, 0u8);
    while i < bytes.len() {
        let byte = bytes[i];
        if quote != 0 {
            if byte == b'\\' {
                i = (i + 2).min(bytes.len());
            } else {
                quote = if byte == quote { 0 } else { quote };
                i += 1;
            }
        } else if byte == b'"' || byte == b'\'' {
            quote = byte;
            i += 1;
        } else if byte == b'/' && bytes.get(i + 1) == Some(&b'*') {
            out.push_str(input.get(last..i).unwrap_or(""));
            out.push(' ');
            let base = i + 2;
            let end = bytes
                .get(base..)
                .and_then(|rest| rest.windows(2).position(|pair| pair == b"*/"))
                .map_or(bytes.len(), |pos| base + pos + 2);
            i = end;
            last = i;
        } else {
            i += 1;
        }
    }
    if last == 0 {
        return Cow::Borrowed(input);
    }
    out.push_str(input.get(last..).unwrap_or(""));
    Cow::Owned(out)
}

/// Evaluate a comma-separated media query list against the media environment.
pub fn eval_media_query_list<M: MediaEnv>(prelude: &str, media: &M, limits: &StyleLimits) -> bool {
    eval_media_query_list_dyn(prelude, media, limits)
}

fn eval_media_query_list_dyn(prelude: &str, media: &dyn MediaEnv, limits: &StyleLimits) -> bool {
    let prelude = strip_comments(prelude);
    let trimmed = prelude.trim_ascii();
    if trimmed.is_empty() {
        return true;
    }
    let mut any = false;
    let split = visit_top_level(
        trimmed,
        |_, _, ch| (ch == ',').then_some(1),
        |query| {
            any = eval_media_query(query.trim_ascii(), media, limits);
            any
        },
    );
    if !split {
        return eval_media_query(trimmed, media, limits);
    }
    any
}

/// Evaluate an @supports condition (declarations, selectors, and/or/not).
pub fn eval_supports_condition(prelude: &str, limits: &StyleLimits) -> bool {
    let prelude = strip_comments(prelude);
    eval_supports(prelude.trim_ascii(), limits, 0)
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

fn quote_skip(quote: &mut Option<char>, ch: char) -> bool {
    match *quote {
        Some(q) if q == ch => *quote = None,
        Some(_) => {}
        None if ch == '"' || ch == '\'' => *quote = Some(ch),
        None => return false,
    }
    true
}

fn find_matching_paren(s: &str, start: usize, max_depth: u16) -> Option<usize> {
    let mut depth: u16 = 0;
    let mut quote: Option<char> = None;
    for (offset, ch) in s[start..].char_indices() {
        if quote_skip(&mut quote, ch) {
            continue;
        }
        depth = match ch {
            '(' => depth.checked_add(1)?,
            ')' => depth.checked_sub(1)?,
            _ => depth,
        };
        if depth > max_depth {
            return None;
        }
        if ch == ')' && depth == 0 {
            return Some(start + offset);
        }
    }
    None
}

pub(crate) fn strip_outer_parens(s: &str, max_depth: u16) -> Option<&str> {
    if !s.starts_with('(') {
        return None;
    }
    let close = find_matching_paren(s, 0, max_depth)?;
    (close == s.len() - 1).then_some(&s[1..close])
}

pub(crate) fn take_word<'a>(s: &'a str, word: &str) -> Option<&'a str> {
    let head = s.get(..word.len())?;
    if !crate::ascii::eq_ci(head, word) {
        return None;
    }
    let rest = s.get(word.len()..)?;
    rest.as_bytes()
        .first()
        .is_none_or(|b| !is_ident_byte(*b))
        .then_some(rest)
}

fn matches_keyword(s: &str, i: usize, kw: &str) -> bool {
    let Some(head) = s.get(i..i + kw.len()) else {
        return false;
    };
    let before = i == 0 || s.as_bytes().get(i - 1).is_none_or(|b| !is_ident_byte(*b));
    let after = s
        .as_bytes()
        .get(i + kw.len())
        .is_none_or(|b| !is_ident_byte(*b));
    crate::ascii::eq_ci(head, kw) && before && after
}

fn split_top_level(
    s: &str,
    sep: impl for<'a> Fn(&'a str, usize, char) -> Option<usize>,
) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut depth = 0i32;
    for (i, ch) in s.char_indices() {
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth -= 1;
        } else if depth == 0 {
            if let Some(len) = sep(s, i, ch) {
                out.push(&s[start..i]);
                start = i + len;
            }
        }
    }
    if out.is_empty() {
        return vec![s];
    }
    out.push(&s[start..]);
    out
}

// Split at every top-level occurrence of a keyword, case-insensitively.
pub(crate) fn split_top_level_keyword<'a>(s: &'a str, kw: &str) -> Vec<&'a str> {
    split_top_level(s, |s, i, _| matches_keyword(s, i, kw).then_some(kw.len()))
}

// Visit top-level parts split at `sep`, stopping when `visit` returns true.
// Returns true when at least one separator was found; allocates nothing.
fn visit_top_level(
    s: &str,
    sep: impl for<'a> Fn(&'a str, usize, char) -> Option<usize>,
    mut visit: impl FnMut(&str) -> bool,
) -> bool {
    let (mut start, mut depth, mut split) = (0usize, 0i32, false);
    for (i, ch) in s.char_indices() {
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth -= 1;
        } else if depth == 0 {
            if let Some(len) = sep(s, i, ch) {
                split = true;
                if visit(&s[start..i]) {
                    return true;
                }
                start = i + len;
            }
        }
    }
    if !split {
        return false;
    }
    visit(&s[start..]);
    true
}

fn eval_combination(s: &str, eval: &mut dyn FnMut(&str) -> bool) -> Option<bool> {
    let ors = split_top_level(s, |s, i, _| matches_keyword(s, i, "or").then_some(2));
    if ors.len() > 1 {
        return Some(ors.into_iter().any(eval));
    }
    let ands = split_top_level(s, |s, i, _| matches_keyword(s, i, "and").then_some(3));
    (ands.len() > 1).then(|| ands.into_iter().all(eval))
}

fn eval_media_query(query: &str, media: &dyn MediaEnv, limits: &StyleLimits) -> bool {
    let mut trimmed = query.trim_ascii();
    if trimmed.is_empty() {
        return false;
    }
    let negate = take_word(trimmed, "not").is_some();
    let only = !negate && take_word(trimmed, "only").is_some();
    if negate || only {
        let word = if negate { "not" } else { "only" };
        trimmed = trimmed[word.len()..].trim_ascii_start();
    }
    if !trimmed.starts_with('(') {
        return eval_typed_media_query(trimmed, negate, media, limits);
    }
    !only
        && eval_media_condition(trimmed, media, limits, 0).is_some_and(|matched| matched != negate)
}

#[inline(never)]
fn eval_typed_media_query(
    rest: &str,
    negate: bool,
    media: &dyn MediaEnv,
    limits: &StyleLimits,
) -> bool {
    let end = rest
        .find(|ch: char| ch.is_ascii_whitespace())
        .unwrap_or(rest.len());
    let (word, tail) = (&rest[..end], rest[end..].trim_ascii());
    let type_ok = if crate::ascii::eq_ci(word, "all") {
        true
    } else if crate::ascii::eq_ci(word, "screen") {
        media.media_type() == MediaType::Screen
    } else if crate::ascii::eq_ci(word, "print") {
        media.media_type() == MediaType::Print
    } else {
        false
    };
    let result = if let Some(after_and) = take_word(tail, "and") {
        let Some(cond) = eval_media_condition(after_and.trim_ascii(), media, limits, 1) else {
            return false;
        };
        type_ok && cond
    } else {
        type_ok && tail.is_empty()
    };
    result != negate
}

#[inline(never)]
fn eval_media_comb(
    s: &str,
    media: &dyn MediaEnv,
    limits: &StyleLimits,
    depth: u16,
) -> Option<Option<bool>> {
    for (kw, len, decisive) in [("or", 2, true), ("and", 3, false)] {
        let (mut unknown, mut decided) = (false, false);
        let split = visit_top_level(
            s,
            |s, i, _| matches_keyword(s, i, kw).then_some(len),
            |part| {
                let verdict = eval_media_condition(part, media, limits, depth + 1);
                unknown |= verdict.is_none();
                decided |= verdict == Some(decisive);
                decided
            },
        );
        if !split {
            continue;
        }
        return Some(if decided {
            Some(decisive)
        } else {
            (!unknown).then_some(!decisive)
        });
    }
    None
}

fn eval_media_condition(
    s: &str,
    media: &dyn MediaEnv,
    limits: &StyleLimits,
    depth: u16,
) -> Option<bool> {
    let trimmed = s.trim_ascii();
    if depth >= limits.max_nesting_depth || trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = take_word(trimmed, "not") {
        return eval_media_condition(rest.trim_ascii(), media, limits, depth + 1).map(|v| !v);
    }
    if let Some(combined) = eval_media_comb(trimmed, media, limits, depth) {
        return combined;
    }
    let inner = strip_outer_parens(trimmed, limits.max_nesting_depth)?;
    let inner = inner.trim_ascii();
    if inner.starts_with('(') || take_word(inner, "not").is_some() {
        return eval_media_condition(inner, media, limits, depth + 1);
    }
    if let Some(colon) = inner.find(':') {
        let name = inner[..colon].trim_ascii();
        let value = inner[colon + 1..].trim_ascii();
        return eval_named_feature(name, value, media, limits);
    }
    eval_range_feature(inner, media, limits)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MediaFeatureKind {
    Orientation,
    ColorScheme,
    ReducedMotion,
    Hover,
    Pointer,
    Length,
    AspectRatio,
    Resolution,
}

const MEDIA_FEATURES: &[(&str, MediaFeatureKind)] = &[
    ("orientation", MediaFeatureKind::Orientation),
    ("prefers-color-scheme", MediaFeatureKind::ColorScheme),
    ("prefers-reduced-motion", MediaFeatureKind::ReducedMotion),
    ("hover", MediaFeatureKind::Hover),
    ("pointer", MediaFeatureKind::Pointer),
    ("width", MediaFeatureKind::Length),
    ("height", MediaFeatureKind::Length),
    ("aspect-ratio", MediaFeatureKind::AspectRatio),
    ("resolution", MediaFeatureKind::Resolution),
];

fn feature_entry(token: &str) -> Option<(&'static str, MediaFeatureKind)> {
    MEDIA_FEATURES
        .iter()
        .find(|(known, _)| crate::ascii::eq_ci(token, known))
        .map(|(known, kind)| (*known, *kind))
}

fn is_comparable(kind: MediaFeatureKind) -> bool {
    matches!(
        kind,
        MediaFeatureKind::Length | MediaFeatureKind::AspectRatio | MediaFeatureKind::Resolution
    )
}

// Canonical name, kind and comparison operator for a media feature name.
fn resolve_feature(name: &str) -> Option<(&'static str, MediaFeatureKind, &'static str)> {
    let any = crate::values::calc::strip_prefix_ci(name, "any-");
    let (candidate, op) = match any {
        Some(base) => (base, "="),
        None => feature_bound(name),
    };
    let (known, kind) = feature_entry(candidate)?;
    if any.is_some() && !matches!(kind, MediaFeatureKind::Hover | MediaFeatureKind::Pointer) {
        return None;
    }
    if op != "=" && !is_comparable(kind) {
        return None;
    }
    Some((known, kind, op))
}

#[inline(never)]
fn eval_named_feature(
    name: &str,
    value: &str,
    media: &dyn MediaEnv,
    limits: &StyleLimits,
) -> Option<bool> {
    let (known, kind, op) = resolve_feature(name)?;
    match kind {
        MediaFeatureKind::Orientation => {
            let landscape = media.viewport_width() > media.viewport_height();
            enum_value(value, "landscape", "portrait", landscape)
        }
        MediaFeatureKind::ColorScheme => {
            enum_value(value, "dark", "light", media.prefers_dark_color_scheme())
        }
        MediaFeatureKind::ReducedMotion => enum_value(
            value,
            "reduce",
            "no-preference",
            media.prefers_reduced_motion(),
        ),
        MediaFeatureKind::Hover | MediaFeatureKind::Pointer => interaction_matches(kind, value),
        _ => compare_feature(known, op, value, media, limits),
    }
}

// Match an enum-valued feature: `yes` yields `flag`, `no` its negation.
fn enum_value(value: &str, yes: &str, no: &str, flag: bool) -> Option<bool> {
    if crate::ascii::eq_ci(value, yes) {
        return Some(flag);
    }
    if crate::ascii::eq_ci(value, no) {
        return Some(!flag);
    }
    None
}

fn interaction_matches(kind: MediaFeatureKind, value: &str) -> Option<bool> {
    let hover = kind == MediaFeatureKind::Hover;
    let expected = if hover { "hover" } else { "fine" };
    let valid = crate::ascii::eq_ci_any(value, &["none", expected])
        || (!hover && crate::ascii::eq_ci(value, "coarse"));
    valid.then(|| crate::ascii::eq_ci(value, expected))
}

// Normalize pointer/hover and their any-* variants to the base feature name.
fn interaction_base(name: &str) -> Option<&str> {
    let base = crate::values::calc::strip_prefix_ci(name, "any-").unwrap_or(name);
    let (_, kind) = feature_entry(base)?;
    matches!(kind, MediaFeatureKind::Hover | MediaFeatureKind::Pointer).then_some(base)
}

fn feature_bound(name: &str) -> (&str, &'static str) {
    if let Some(base) = crate::values::calc::strip_prefix_ci(name, "min-") {
        (base, ">=")
    } else if let Some(base) = crate::values::calc::strip_prefix_ci(name, "max-") {
        (base, "<=")
    } else {
        (name, "=")
    }
}

#[inline(never)]
fn feature_actual(base: &str, media: &dyn MediaEnv) -> Option<f32> {
    match canonical_feature(base)? {
        "width" => Some(media.viewport_width()),
        "height" => Some(media.viewport_height()),
        "aspect-ratio" => {
            let height = media.viewport_height();
            if height == 0.0 {
                Some(0.0)
            } else {
                Some(media.viewport_width() / height)
            }
        }
        "resolution" => Some(media.device_pixel_ratio()),
        _ => None,
    }
}

#[inline(never)]
fn compare_feature(
    base: &str,
    op: &str,
    raw: &str,
    media: &dyn MediaEnv,
    limits: &StyleLimits,
) -> Option<bool> {
    let actual = feature_actual(base, media)?;
    let target = match canonical_feature(base)? {
        "aspect-ratio" => parse_ratio(raw)?,
        "resolution" => parse_resolution(raw)?,
        _ => parse_length_px(raw, media, limits)?,
    };
    Some(compare(actual, op, target))
}

fn split_number_unit(s: &str) -> Option<(f32, &str)> {
    let s = s.trim_ascii();
    let end = s
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '+' | '-')))
        .unwrap_or(s.len());
    let num: f32 = s.get(..end)?.parse().ok()?;
    Some((num, s.get(end..)?))
}

fn parse_length_px(s: &str, media: &dyn MediaEnv, limits: &StyleLimits) -> Option<f32> {
    let ctx = EvalContext {
        viewport_width: media.viewport_width(),
        viewport_height: media.viewport_height(),
        ..EvalContext::default()
    };
    match eval_calc(s, &ctx, limits)? {
        ResolvedLengthPct::Px(px) => Some(px),
        _ => None,
    }
}

fn parse_ratio(s: &str) -> Option<f32> {
    let (a, b) = s.split_once('/').unwrap_or((s, "1"));
    let left: f32 = a.trim_ascii().parse().ok()?;
    let right: f32 = b.trim_ascii().parse().ok()?;
    (right != 0.0).then_some(left / right)
}

fn parse_resolution(s: &str) -> Option<f32> {
    let (num, unit) = split_number_unit(s)?;
    if crate::ascii::eq_ci(unit, "dppx") || crate::ascii::eq_ci(unit, "x") {
        Some(num)
    } else if crate::ascii::eq_ci(unit, "dpi") {
        Some(num / 96.0)
    } else {
        None
    }
}

fn compare(actual: f32, op: &str, target: f32) -> bool {
    match op {
        "=" => (actual - target).abs() < EPS,
        ">=" => actual >= target,
        "<=" => actual <= target,
        ">" => actual > target,
        "<" => actual < target,
        _ => false,
    }
}

fn canonical_feature(token: &str) -> Option<&'static str> {
    let (known, kind) = feature_entry(token)?;
    is_comparable(kind).then_some(known)
}

pub(crate) fn flip_op(op: &str) -> &str {
    match op {
        "<" => ">",
        ">" => "<",
        "<=" => ">=",
        ">=" => "<=",
        other => other,
    }
}

#[inline(never)]
pub(crate) fn range_tokens(s: &str) -> Vec<&str> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let (mut start, mut i, mut depth) = (0usize, 0usize, 0i32);
    while i < bytes.len() {
        let byte = bytes[i];
        if byte == b'(' {
            depth += 1;
        } else if byte == b')' {
            depth -= 1;
        } else if depth == 0 && matches!(byte, b'<' | b'>' | b'=') {
            let part = s.get(start..i).unwrap_or("").trim_ascii();
            if !part.is_empty() {
                out.push(part);
            }
            let op_start = i;
            i += 1;
            if matches!(byte, b'<' | b'>') && bytes.get(i) == Some(&b'=') {
                i += 1;
            }
            out.push(s.get(op_start..i).unwrap_or(""));
            start = i;
            continue;
        }
        i += 1;
    }
    let tail = s.get(start..).unwrap_or("").trim_ascii();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

pub(crate) fn parse_range_op(op: &str) -> Option<&'static str> {
    ["=", ">=", "<=", ">", "<"]
        .into_iter()
        .find(|known| *known == op)
}

#[inline(never)]
fn eval_range_feature(inner: &str, media: &dyn MediaEnv, limits: &StyleLimits) -> Option<bool> {
    let tokens = range_tokens(inner);
    match tokens.as_slice() {
        [name] => {
            if interaction_base(name).is_some() {
                Some(true)
            } else {
                let base = canonical_feature(name)?;
                Some(feature_actual(base, media)? > 0.0)
            }
        }
        [lhs, op, rhs] => {
            let op = parse_range_op(op)?;
            if let Some(name) = canonical_feature(lhs) {
                return compare_feature(name, op, rhs, media, limits);
            }
            let name = canonical_feature(rhs)?;
            compare_feature(name, flip_op(op), lhs, media, limits)
        }
        [low, op1, name, op2, high] => {
            let name = canonical_feature(name)?;
            let (op1, op2) = (parse_range_op(op1)?, parse_range_op(op2)?);
            let first = compare_feature(name, flip_op(op1), low, media, limits);
            let second = compare_feature(name, op2, high, media, limits);
            match (first, second) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            }
        }
        _ => None,
    }
}

#[inline(never)]
fn eval_selector_fn(s: &str, limits: &StyleLimits) -> Option<bool> {
    let prefix = "selector";
    let open = prefix.len();
    let valid =
        crate::ascii::eq_ci(s.get(..open)?, prefix) && s.as_bytes().get(open) == Some(&b'(');
    if !valid {
        return None;
    }
    let close = find_matching_paren(s, open, limits.max_nesting_depth)?;
    (close == s.len() - 1).then(|| parse_selector_list(&s[open + 1..close], limits).is_ok())
}

fn has_top_level_colon(s: &str) -> bool {
    let (mut depth, mut quote) = (0i32, None);
    for ch in s.chars() {
        if quote_skip(&mut quote, ch) {
            continue;
        }
        match ch {
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            ':' if depth == 0 => return true,
            _ => {}
        }
    }
    false
}

#[inline(never)]
fn eval_supports_comb(s: &str, limits: &StyleLimits, depth: u16) -> Option<bool> {
    eval_combination(s, &mut |part| {
        eval_supports(part.trim_ascii(), limits, depth + 1)
    })
}

#[inline(never)]
fn eval_supports(s: &str, limits: &StyleLimits, depth: u16) -> bool {
    let (mut s, mut depth) = (s, depth);
    loop {
        if depth >= limits.max_nesting_depth || s.is_empty() {
            return false;
        }
        if let Some(rest) = take_word(s, "not") {
            return !eval_supports(rest.trim_ascii(), limits, depth + 1);
        }
        if let Some(result) = eval_selector_fn(s, limits) {
            return result;
        }
        if let Some(result) = eval_supports_comb(s, limits, depth) {
            return result;
        }
        let Some(inner) = strip_outer_parens(s, limits.max_nesting_depth) else {
            return false;
        };
        let inner = inner.trim_ascii();
        if inner.starts_with('(') || take_word(inner, "not").is_some() {
            s = inner;
            depth += 1;
            continue;
        }
        if let Some(result) = eval_selector_fn(inner, limits) {
            return result;
        }
        if !has_top_level_colon(inner) {
            if let Some(result) = eval_supports_comb(inner, limits, depth) {
                return result;
            }
        }
        return eval_supports_decl(inner, limits);
    }
}

#[inline(never)]
fn eval_supports_decl(inner: &str, limits: &StyleLimits) -> bool {
    let Some((name, value)) = inner.split_once(':') else {
        return false;
    };
    let (name, value) = (name.trim_ascii(), value.trim_ascii());
    if name.is_empty() || value.is_empty() {
        return false;
    }
    let Some(value) = crate::syntax::parser::strip_important_value(value, limits) else {
        return false;
    };
    if name.starts_with("--") {
        return name.len() > 2;
    }
    if let Some(id) = lookup_property(name) {
        return crate::cascade::apply::longhand_accepts(id, value, limits);
    }
    if let Some(shorthand) = lookup_shorthand(name) {
        if crate::cascade::rule_index::contains_substitution(value) {
            return true;
        }
        let Some(decls) = crate::properties::expand_shorthand(shorthand, value, limits) else {
            return false;
        };
        return decls.iter().all(|decl| {
            crate::cascade::apply::longhand_accepts(decl.property, &decl.value, limits)
        });
    }
    is_uncomputed_supported_property(name)
}

// Properties Stylo supports that Sand accepts in @supports but does not compute.
const UNCOMPUTED_SUPPORTED_PROPERTIES: [&str; 22] = [
    "-webkit-mask",
    "-webkit-mask-clip",
    "-webkit-mask-composite",
    "-webkit-mask-image",
    "-webkit-mask-mode",
    "-webkit-mask-origin",
    "-webkit-mask-position",
    "-webkit-mask-position-x",
    "-webkit-mask-position-y",
    "-webkit-mask-repeat",
    "-webkit-mask-size",
    "mask",
    "mask-clip",
    "mask-composite",
    "mask-image",
    "mask-mode",
    "mask-origin",
    "mask-position",
    "mask-position-x",
    "mask-position-y",
    "mask-repeat",
    "mask-size",
];

#[inline(never)]
fn is_uncomputed_supported_property(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    UNCOMPUTED_SUPPORTED_PROPERTIES
        .binary_search(&lower.as_str())
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::DefaultMediaEnv;

    fn mq(query: &str) -> bool {
        let media = DefaultMediaEnv {
            width: 800.0,
            height: 600.0,
            dpr: 2.0,
            media_type: MediaType::Screen,
            dark: true,
            reduced_motion: true,
        };
        eval_media_query_list(query, &media, &StyleLimits::default())
    }

    fn sup(cond: &str) -> bool {
        eval_supports_condition(cond, &StyleLimits::default())
    }

    #[test]
    fn media_queries_basic() {
        assert!(mq(""));
        assert!(mq("   "));
        assert!(mq("screen"));
        assert!(!mq("print"));
        assert!(mq("print, screen"));
        assert!(mq("only screen and (min-width: 600px)"));
        assert!(mq("not print"));
        assert!(!mq("tv"));
        assert!(mq("screen and (min-width: 600px) and (max-width: 1000px)"));
        assert!(mq("(min-width: 50em) and (max-height: 40rem)"));
        assert!(mq("(width < 400px) or (width > 700px)"));
        assert!(!mq("not (width > 700px)"));
    }

    #[test]
    fn media_queries_features_and_ranges() {
        assert!(mq("(width >= 800px)"));
        assert!(mq("(400px <= width <= 1000px)"));
        assert!(!mq("(width > 1000px)"));
        assert!(mq("(orientation: landscape)"));
        assert!(!mq("(orientation: portrait)"));
        assert!(mq("(prefers-color-scheme: dark)"));
        assert!(!mq("(prefers-color-scheme: light)"));
        assert!(mq("(prefers-reduced-motion: reduce)"));
        assert!(!mq("(prefers-reduced-motion: no-preference)"));
        assert!(mq("(min-resolution: 192dpi)"));
        assert!(mq("(aspect-ratio: 4/3)"));
        assert!(mq("(hover: hover) and (pointer: fine)"));
        assert!(mq("(min-width: 8in) and (max-width: 100000mm)"));
        assert!(mq("(max-width: calc(1120px - 1px))"));
        assert!(mq("(min-width: max(700px, 10px))"));
        assert!(mq("(width >= clamp(700px, 50vw, 900px))"));
        assert!(!mq("(max-width: calc(800px - 1px))"));
        assert!(!mq("(min-width: calc(800px + 1px))"));
        assert!(!mq("(min-width: 10%)"));
        assert!(!mq("(max-width: calc(10% + 1px))"));
        assert!(mq("(any-pointer: fine)") && mq("(any-hover: hover)"));
        assert!(mq("(pointer)") && mq("(hover)"));
        assert!(mq("(any-pointer)") && mq("(any-hover)"));
        assert!(!mq("(pointer: coarse)") && !mq("(any-pointer: coarse)"));
        assert!(!mq("(hover: none)") && !mq("(any-hover: none)"));
        assert!(mq(
            "(min-width: 600pt) and (min-width: 50pc) and (min-width: 21cm)"
        ));
        assert!(!mq("(unknown-feature: 1px)"));
    }

    #[test]
    fn media_adversarial_depth() {
        let limits = StyleLimits {
            max_nesting_depth: 8,
            ..StyleLimits::default()
        };
        let media = DefaultMediaEnv::default();
        let deep = format!("{}width: 800px{}", "(".repeat(64), ")".repeat(64));
        assert!(!eval_media_query_list(&deep, &media, &limits));
        let nested = format!("{}width: 1px{}", "not (".repeat(64), ")".repeat(64));
        assert!(!eval_media_query_list(&nested, &media, &limits));
    }

    #[test]
    fn media_unknown_comments_and_ratio_ranges() {
        assert!(!mq("not (foo: bar)"));
        assert!(!mq("not (color)"));
        assert!(!mq("(foo: bar)"));
        assert!(mq("(foo: bar) or (width >= 800px)"));
        assert!(!mq("(foo: bar) and (width >= 800px)"));
        assert!(!mq("(aspect-ratio >= 2 / 1)"));
        assert!(mq("not (aspect-ratio >= 2 / 1)"));
        assert!(mq("/*c*/ screen"));
        assert!(!mq("/*c*/ print"));
        assert!(mq("screen /*c*/ and (min-width: 100px)"));
        assert!(mq("(aspect-ratio >= 1 / 9)"));
        assert!(mq("(aspect-ratio >= 4 / 3)"));
    }

    #[test]
    fn supports_nested_conditions_and_comments() {
        assert!(sup("(selector(div) and (display: grid))"));
        assert!(sup("selector(div) and (display: grid)"));
        assert!(sup("/*c*/ (display: grid)"));
        assert!(!sup("(selector(div) and (unknown-prop: x))"));
        assert!(!sup("/*c*/ (unknown-prop: x)"));
    }

    #[test]
    fn supports_conditions() {
        assert!(sup("(display: grid)"));
        assert!(sup("(display: inline-block !important)"));
        assert!(sup("(display: inline-block ! /*x*/ important)"));
        assert!(!sup("(display: inline-block !important !important)"));
        assert!(!sup("(!important)"));
        assert!(!sup("(display: !important)"));
        assert!(sup("(margin: 0)"));
        assert!(sup("(--brand: red)"));
        assert!(!sup("(--brand: )"));
        assert!(sup("((-webkit-mask-image:none) or (mask-image:none))"));
        assert!(sup("(mask: none)") && sup("(-webkit-mask: none)"));
        assert!(!sup("(mask-unknown: none)"));
        assert!(!sup("(unknown-prop: 1px)"));
        assert!(sup("not (unknown-prop: 1px)"));
        assert!(sup("(display: grid) and (color: red)"));
        assert!(!sup("(display: grid) and (unknown-prop: x)"));
        assert!(sup("(unknown-prop: x) or (display: grid)"));
        assert!(sup("selector(h2 > p)"));
        assert!(sup("(selector(h2 > p))"));
        assert!(!sup("selector(h2 >)"));
        assert!(!sup(""));
    }

    #[test]
    fn supports_adversarial_depth() {
        let limits = StyleLimits {
            max_nesting_depth: 8,
            ..StyleLimits::default()
        };
        let deep = format!("{}(display: grid){}", "(".repeat(64), ")".repeat(64));
        assert!(!eval_supports_condition(&deep, &limits));
    }
}
