// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Media query and @supports condition evaluation with depth bounds.

use std::borrow::Cow;

use crate::dom::{MediaEnv, MediaType};
use crate::limits::StyleLimits;
use crate::properties::{lookup_property, lookup_shorthand};
use crate::selectors::parse_selector_list_strict;
use crate::values::calc::{
    eval_calc, is_math_function, split_number_unit, EvalContext, ResolvedLengthPct,
};

const EPS: f32 = 0.001;

// Remove CSS comments outside strings and unquoted url(), keeping tokens apart.
pub(crate) fn strip_comments(input: &str) -> Cow<'_, str> {
    if !input.contains("/*") {
        return Cow::Borrowed(input);
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let (mut last, mut i) = (0usize, 0usize);
    while i < bytes.len() {
        let Some(next) = skip_trivia(bytes, i) else {
            i += 1;
            continue;
        };
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            out.push_str(input.get(last..i).unwrap_or(""));
            let before = out.as_bytes().last().copied();
            let after = bytes.get(next).copied();
            if before.zip(after).is_some_and(|(a, b)| would_merge(a, b)) {
                out.push(' ');
            }
            last = next;
        }
        i = next;
    }
    if last == 0 {
        return Cow::Borrowed(input);
    }
    out.push_str(input.get(last..).unwrap_or(""));
    Cow::Owned(out)
}

// True when dropping a comment between these bytes would merge two tokens.
fn would_merge(prev: u8, next: u8) -> bool {
    let ident = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'\\') || b >= 0x80;
    if prev == b'\\' {
        return true;
    }
    if ident(prev) {
        return ident(next) || next == b'(';
    }
    if matches!(prev, b'#' | b'@') {
        return ident(next);
    }
    if prev == b'.' {
        return next.is_ascii_digit();
    }
    if matches!(prev, b'+' | b'-') {
        return next.is_ascii_digit() || next == b'.';
    }
    if prev.is_ascii_digit() {
        return matches!(next, b'%' | b'.');
    }
    prev == b'/' && next == b'*'
}

/// Evaluate a comma-separated media query list against the media environment.
pub fn eval_media_query_list<M: MediaEnv>(prelude: &str, media: &M, limits: &StyleLimits) -> bool {
    eval_media_query_list_dyn(prelude, media, limits)
}

fn eval_media_query_list_dyn(prelude: &str, media: &dyn MediaEnv, limits: &StyleLimits) -> bool {
    let prelude = crate::syntax::normalize_value(prelude);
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
    eval_supports(prelude.trim_ascii(), limits, 0) == Some(true)
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

/// Whether `b` ends a keyword; `and(` is a function token, not the keyword.
fn ends_word(b: u8) -> bool {
    !is_ident_byte(b) && b != b'('
}

/// Skip a string, escape, comment or unquoted url() at `i`.
fn skip_trivia(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes.get(i) == Some(&b'(') {
        if let Some(end) = crate::syntax::fast_scan::unquoted_url_end(bytes, i, bytes.len()) {
            return Some(end);
        }
    }
    crate::syntax::fast_scan::skip_opaque(bytes, i, bytes.len())
}

fn find_matching_paren(s: &str, start: usize, max_depth: u16) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth: u16 = 0;
    let mut i = start;
    while i < bytes.len() {
        if let Some(next) = skip_trivia(bytes, i) {
            i = next;
            continue;
        }
        match bytes[i] {
            b'(' => depth = depth.checked_add(1)?,
            b')' => depth = depth.checked_sub(1)?,
            _ => {}
        }
        if depth > max_depth {
            return None;
        }
        if bytes[i] == b')' && depth == 0 {
            return Some(i);
        }
        i += 1;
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
        .is_none_or(|b| ends_word(*b))
        .then_some(rest)
}

fn matches_keyword(s: &str, i: usize, kw: &str) -> bool {
    let Some(head) = s.get(i..i + kw.len()) else {
        return false;
    };
    let before = i == 0 || s.as_bytes().get(i - 1).is_none_or(|b| !is_ident_byte(*b));
    let after = s.as_bytes().get(i + kw.len()).is_none_or(|b| ends_word(*b));
    crate::ascii::eq_ci(head, kw) && before && after
}

pub(crate) fn split_top_level(
    s: &str,
    sep: impl for<'a> Fn(&'a str, usize, char) -> Option<usize>,
) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut depth = 0i32;
    let mut skip_to = 0usize;
    let bytes = s.as_bytes();
    for (i, ch) in s.char_indices() {
        #[cfg(test)]
        crate::test_support::bump_work(1);
        if i < skip_to {
            continue;
        }
        if let Some(next) = skip_trivia(bytes, i) {
            skip_to = next;
            continue;
        }
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth -= 1;
        } else if depth == 0 && i >= start {
            if let Some(len) = sep(s, i, ch) {
                out.push(s.get(start..i).unwrap_or(""));
                start = i.saturating_add(len).min(s.len());
            }
        }
    }
    if out.is_empty() {
        return vec![s];
    }
    out.push(s.get(start..).unwrap_or(""));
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
    let (mut start, mut depth, mut split, mut skip_to) = (0usize, 0i32, false, 0usize);
    let bytes = s.as_bytes();
    for (i, ch) in s.char_indices() {
        #[cfg(test)]
        crate::test_support::bump_work(1);
        if i < skip_to {
            continue;
        }
        if let Some(next) = skip_trivia(bytes, i) {
            skip_to = next;
            continue;
        }
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth -= 1;
        } else if depth == 0 && i >= start {
            if let Some(len) = sep(s, i, ch) {
                split = true;
                if visit(s.get(start..i).unwrap_or("")) {
                    return true;
                }
                start = i.saturating_add(len).min(s.len());
            }
        }
    }
    if !split {
        return false;
    }
    visit(s.get(start..).unwrap_or(""));
    true
}

/// Split a condition at one level into its `or` or `and` chain parts.
/// `None` is no join, `Some(None)` mixes `and` with `or`, and the bool is `or`.
pub(crate) fn combination_parts(s: &str) -> Option<Option<(Vec<&str>, bool)>> {
    let ors = split_top_level_keyword(s, "or");
    let ands = split_top_level_keyword(s, "and");
    match (ors.len() > 1, ands.len() > 1) {
        (true, true) => Some(None),
        (true, false) => Some(Some((ors, true))),
        (false, true) => Some(Some((ands, false))),
        (false, false) => None,
    }
}

/// One operand of an and/or chain: non-empty and not a bare `not` condition.
pub(crate) fn chain_part(s: &str) -> Option<&str> {
    let trimmed = s.trim_ascii();
    let bare_not = take_word(trimmed, "not").is_some();
    (!trimmed.is_empty() && !bare_not).then_some(trimmed)
}

fn eval_combination(s: &str, eval: &mut dyn FnMut(&str) -> Option<bool>) -> Option<Option<bool>> {
    let Some((parts, any)) = combination_parts(s)? else {
        return Some(None);
    };
    Some(fold_parts(parts, eval, any))
}

/// Fold an `or` (`any`) or `and` chain; an invalid part invalidates the chain.
fn fold_parts(
    parts: Vec<&str>,
    eval: &mut dyn FnMut(&str) -> Option<bool>,
    any: bool,
) -> Option<bool> {
    let mut result = !any;
    for part in parts {
        let value = eval(chain_part(part)?)?;
        result = if any {
            result || value
        } else {
            result && value
        };
    }
    Some(result)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MediaCond {
    True,
    False,
    Unknown,
    Invalid,
}

impl MediaCond {
    fn from_bool(value: bool) -> Self {
        if value {
            Self::True
        } else {
            Self::False
        }
    }

    fn not(self) -> Self {
        match self {
            Self::True => Self::False,
            Self::False => Self::True,
            other => other,
        }
    }

    fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::Invalid, _) | (_, Self::Invalid) => Self::Invalid,
            (Self::False, _) | (_, Self::False) => Self::False,
            (Self::True, other) => other,
            (other, Self::True) => other,
            _ => Self::Unknown,
        }
    }

    fn or(self, other: Self) -> Self {
        match (self, other) {
            (Self::Invalid, _) | (_, Self::Invalid) => Self::Invalid,
            (Self::True, _) | (_, Self::True) => Self::True,
            (Self::False, other) => other,
            (other, Self::False) => other,
            _ => Self::Unknown,
        }
    }

    fn is_true(self) -> bool {
        self == Self::True
    }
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
    let head = trimmed.trim_start_matches(|c: char| !c.is_ascii() || is_ident_byte(c as u8));
    if !head.starts_with('(') {
        return eval_typed_media_query(trimmed, negate, media, limits);
    }
    if only {
        return false;
    }
    let value = eval_media_condition(trimmed, media, limits, 0, true);
    (if negate { value.not() } else { value }).is_true()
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
    if !is_media_type_ident(word) {
        return false;
    }
    let type_ok = crate::ascii::eq_ci(word, "all")
        || (crate::ascii::eq_ci(word, "screen") && media.media_type() == MediaType::Screen)
        || (crate::ascii::eq_ci(word, "print") && media.media_type() == MediaType::Print);
    let result = if tail.is_empty() {
        MediaCond::from_bool(type_ok)
    } else {
        let Some(after_and) = take_word(tail, "and") else {
            return false;
        };
        let cond = eval_media_condition(after_and.trim_ascii(), media, limits, 1, false);
        if cond == MediaCond::Invalid {
            return false;
        }
        MediaCond::from_bool(type_ok).and(cond)
    };
    (if negate { result.not() } else { result }).is_true()
}

/// True for a media type keyword: one identifier with no escapes.
fn is_media_type_ident(word: &str) -> bool {
    let bytes = word.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    let start_ok = match first {
        b'-' => bytes
            .get(1)
            .is_some_and(|b| is_ident_byte(*b) || *b >= 0x80),
        _ => first.is_ascii_alphabetic() || first == b'_' || first >= 0x80,
    };
    start_ok && bytes.iter().all(|b| is_ident_byte(*b) || *b >= 0x80)
}

#[inline(never)]
fn eval_media_comb(
    s: &str,
    media: &dyn MediaEnv,
    limits: &StyleLimits,
    depth: u16,
    allow_or: bool,
) -> Option<MediaCond> {
    let ors = split_top_level_keyword(s, "or");
    let ands = split_top_level_keyword(s, "and");
    let (parts, any) = match (ors.len() > 1, ands.len() > 1) {
        (true, _) if !allow_or => return Some(MediaCond::Invalid),
        (true, true) => return Some(MediaCond::Invalid),
        (true, false) => (ors, true),
        (false, true) => (ands, false),
        (false, false) => return None,
    };
    let here = limits.reduced_by(depth);
    let mut result = MediaCond::from_bool(!any);
    for part in parts {
        let trimmed = part.trim_ascii();
        let parens = strip_outer_parens(trimmed, here.max_nesting_depth).is_some()
            || is_general_enclosed_fn(trimmed, here.max_nesting_depth);
        if !parens {
            return Some(MediaCond::Invalid);
        }
        let value = eval_media_condition(trimmed, media, limits, depth + 1, true);
        if value == MediaCond::Invalid {
            return Some(MediaCond::Invalid);
        }
        result = if any {
            result.or(value)
        } else {
            result.and(value)
        };
    }
    Some(result)
}

fn eval_media_condition(
    s: &str,
    media: &dyn MediaEnv,
    limits: &StyleLimits,
    depth: u16,
    allow_or: bool,
) -> MediaCond {
    let trimmed = s.trim_ascii();
    if depth >= limits.max_nesting_depth || trimmed.is_empty() {
        return MediaCond::Invalid;
    }
    let here = limits.reduced_by(depth);
    if let Some(rest) = take_word(trimmed, "not") {
        let rest = rest.trim_ascii();
        let single = strip_outer_parens(rest, here.max_nesting_depth).is_some()
            || is_general_enclosed_fn(rest, here.max_nesting_depth);
        if !single {
            return MediaCond::Invalid;
        }
        return eval_media_condition(rest, media, limits, depth + 1, true).not();
    }
    if let Some(combined) = eval_media_comb(trimmed, media, limits, depth, allow_or) {
        return combined;
    }
    if is_general_enclosed_fn(trimmed, here.max_nesting_depth) {
        return MediaCond::Unknown;
    }
    let Some(inner) = strip_outer_parens(trimmed, here.max_nesting_depth) else {
        return MediaCond::Invalid;
    };
    let inner = inner.trim_ascii();
    if inner.starts_with('(')
        || take_word(inner, "not").is_some()
        || combination_parts(inner).is_some()
    {
        return eval_media_condition(inner, media, limits, depth + 1, true);
    }
    if let Some(colon) = inner.find(':') {
        let name = inner[..colon].trim_ascii();
        let value = inner[colon + 1..].trim_ascii();
        return eval_named_feature(name, value, media, &here)
            .map_or(MediaCond::Unknown, MediaCond::from_bool);
    }
    eval_range_feature(inner, media, &here).map_or(MediaCond::Unknown, MediaCond::from_bool)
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
    Color,
    Number,
    /// Accepted keywords with whether each matches, and the boolean form.
    Fixed(&'static [(&'static str, bool)], bool),
}

const MEDIA_FEATURES: &[(&str, MediaFeatureKind)] = &[
    ("orientation", MediaFeatureKind::Orientation),
    ("prefers-color-scheme", MediaFeatureKind::ColorScheme),
    ("prefers-reduced-motion", MediaFeatureKind::ReducedMotion),
    ("hover", MediaFeatureKind::Hover),
    ("pointer", MediaFeatureKind::Pointer),
    ("width", MediaFeatureKind::Length),
    ("height", MediaFeatureKind::Length),
    ("device-width", MediaFeatureKind::Length),
    ("device-height", MediaFeatureKind::Length),
    ("aspect-ratio", MediaFeatureKind::AspectRatio),
    ("device-aspect-ratio", MediaFeatureKind::AspectRatio),
    ("resolution", MediaFeatureKind::Resolution),
    ("color", MediaFeatureKind::Color),
    ("monochrome", MediaFeatureKind::Color),
    ("color-index", MediaFeatureKind::Color),
    ("grid", MediaFeatureKind::Number),
    ("-webkit-transform-3d", MediaFeatureKind::Number),
    ("-webkit-device-pixel-ratio", MediaFeatureKind::Number),
    (
        "update",
        MediaFeatureKind::Fixed(&[("none", false), ("slow", false), ("fast", true)], true),
    ),
    (
        "overflow-block",
        MediaFeatureKind::Fixed(&[("none", false), ("scroll", true), ("paged", false)], true),
    ),
    (
        "overflow-inline",
        MediaFeatureKind::Fixed(&[("none", false), ("scroll", true)], true),
    ),
    (
        "color-gamut",
        MediaFeatureKind::Fixed(&[("srgb", true), ("p3", false), ("rec2020", false)], true),
    ),
    (
        "dynamic-range",
        MediaFeatureKind::Fixed(&[("standard", true), ("high", false)], true),
    ),
    (
        "prefers-contrast",
        MediaFeatureKind::Fixed(
            &[
                ("no-preference", true),
                ("more", false),
                ("less", false),
                ("custom", false),
            ],
            false,
        ),
    ),
    (
        "prefers-reduced-transparency",
        MediaFeatureKind::Fixed(&[("no-preference", true), ("reduce", false)], false),
    ),
    (
        "forced-colors",
        MediaFeatureKind::Fixed(&[("none", true), ("active", false)], false),
    ),
    (
        "display-mode",
        MediaFeatureKind::Fixed(
            &[
                ("browser", true),
                ("fullscreen", false),
                ("standalone", false),
                ("minimal-ui", false),
                ("window-controls-overlay", false),
                ("tabbed", false),
                ("picture-in-picture", false),
                ("unframed", false),
            ],
            true,
        ),
    ),
    (
        "scripting",
        MediaFeatureKind::Fixed(
            &[("enabled", true), ("none", false), ("initial-only", false)],
            true,
        ),
    ),
    (
        "scan",
        MediaFeatureKind::Fixed(&[("progressive", false), ("interlace", false)], false),
    ),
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
        MediaFeatureKind::Length
            | MediaFeatureKind::AspectRatio
            | MediaFeatureKind::Resolution
            | MediaFeatureKind::Color
    )
}

// Canonical name, kind and comparison operator for a media feature name.
fn resolve_feature(name: &str) -> Option<(&'static str, MediaFeatureKind, &'static str)> {
    if let Some(rest) = crate::values::calc::strip_prefix_ci(name, "-webkit-") {
        let (base, op) = feature_bound(rest);
        if crate::ascii::eq_ci(base, "device-pixel-ratio") {
            return Some(("-webkit-device-pixel-ratio", MediaFeatureKind::Number, op));
        }
    }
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
        MediaFeatureKind::Fixed(values, _) => values
            .iter()
            .find(|(keyword, _)| crate::ascii::eq_ci(value, keyword))
            .map(|(_, matches)| *matches),
        _ => compare_feature(known, op, value, media, limits),
    }
}

// Boolean form of a media feature: its name alone in parentheses.
fn boolean_feature(name: &str, media: &dyn MediaEnv) -> Option<bool> {
    let (known, kind, op) = resolve_feature(name)?;
    if op != "=" {
        return None;
    }
    match kind {
        MediaFeatureKind::Orientation | MediaFeatureKind::ColorScheme => Some(true),
        MediaFeatureKind::ReducedMotion => Some(media.prefers_reduced_motion()),
        MediaFeatureKind::Fixed(_, boolean) => Some(boolean),
        _ => Some(feature_actual(known, media)? > 0.0),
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

pub(crate) fn feature_bound(name: &str) -> (&str, &'static str) {
    if let Some(base) = crate::values::calc::strip_prefix_ci(name, "min-") {
        (base, ">=")
    } else if let Some(base) = crate::values::calc::strip_prefix_ci(name, "max-") {
        (base, "<=")
    } else {
        (name, "=")
    }
}

#[inline(never)]
fn feature_actual(known: &str, media: &dyn MediaEnv) -> Option<f32> {
    match known {
        "width" | "device-width" => Some(media.viewport_width()),
        "height" | "device-height" => Some(media.viewport_height()),
        "aspect-ratio" | "device-aspect-ratio" => {
            let height = media.viewport_height();
            if height == 0.0 {
                Some(0.0)
            } else {
                Some(media.viewport_width() / height)
            }
        }
        "resolution" | "-webkit-device-pixel-ratio" => Some(media.device_pixel_ratio()),
        "color" => Some(f32::from(media.color_bits())),
        // No target is monochrome, uses a color table or has a grid.
        "monochrome" | "color-index" | "grid" => Some(0.0),
        "-webkit-transform-3d" => Some(1.0),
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
    let (known, _) = feature_entry(base)?;
    let actual = feature_actual(known, media)?;
    let target = match known {
        "aspect-ratio" | "device-aspect-ratio" => parse_ratio(raw)?,
        "resolution" => parse_resolution(raw, limits)?,
        "grid" => match crate::ascii::parse_css_f32(raw) {
            Some(number) if number == 0.0 || number == 1.0 => number,
            _ => return None,
        },
        "color"
        | "monochrome"
        | "color-index"
        | "-webkit-transform-3d"
        | "-webkit-device-pixel-ratio" => crate::ascii::parse_css_f32(raw)?,
        _ => parse_length_px(raw, media, limits)?,
    };
    Some(cmp_op(actual, op, target))
}

fn parse_length_px(s: &str, media: &dyn MediaEnv, limits: &StyleLimits) -> Option<f32> {
    let (width, height) = (media.viewport_width(), media.viewport_height());
    let ctx = EvalContext {
        viewport_width: width,
        viewport_height: height,
        container_width: width,
        container_height: height,
        ..EvalContext::default()
    };
    match eval_calc(s, &ctx, limits)? {
        ResolvedLengthPct::Px(px) => Some(px),
        _ => None,
    }
}

pub(crate) fn parse_ratio(s: &str) -> Option<f32> {
    let (a, b) = s.split_once('/').unwrap_or((s, "1"));
    let left = crate::ascii::parse_css_f32(a.trim_ascii())?;
    let right = crate::ascii::parse_css_f32(b.trim_ascii())?;
    let valid = left.is_finite() && right.is_finite() && left >= 0.0 && right > 0.0;
    valid.then_some(left / right)
}

fn resolution_unit_factor(unit: &str) -> Option<f64> {
    if crate::ascii::eq_ci(unit, "dppx") || crate::ascii::eq_ci(unit, "x") {
        Some(1.0)
    } else if crate::ascii::eq_ci(unit, "dpi") {
        Some(1.0 / 96.0)
    } else if crate::ascii::eq_ci(unit, "dpcm") {
        Some(2.54 / 96.0)
    } else {
        None
    }
}

/// Rewrite resolution dimensions inside a math expression as pixel numbers.
fn fold_resolution_units(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + 8);
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if !(b.is_ascii_digit() || (b == b'.' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)))
        {
            let ch = s.get(i..)?.chars().next()?;
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let start = i;
        while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
            i += 1;
        }
        if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
            let mut j = i + 1;
            if j < bytes.len() && matches!(bytes[j], b'+' | b'-') {
                j += 1;
            }
            if j < bytes.len() && bytes[j].is_ascii_digit() {
                i = j + 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
        }
        let num_end = i;
        let unit_start = i;
        while i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_'))
        {
            i += 1;
        }
        let unit = s.get(unit_start..i)?;
        let Some(factor) = resolution_unit_factor(unit) else {
            out.push_str(s.get(start..i)?);
            continue;
        };
        let num: f64 = s.get(start..num_end)?.parse().ok()?;
        let px = num * factor;
        out.push_str(&format!("{px:e}"));
        out.push_str("px");
    }
    Some(out)
}

pub(crate) fn parse_resolution(s: &str, limits: &StyleLimits) -> Option<f32> {
    let trimmed = s.trim_ascii();
    if is_math_function(trimmed) {
        let folded = fold_resolution_units(trimmed)?;
        let ctx = EvalContext::default();
        let ResolvedLengthPct::Px(px) = eval_calc(&folded, &ctx, limits)? else {
            return None;
        };
        if px.is_nan() || px < 0.0 {
            return Some(0.0);
        }
        return Some(px);
    }
    let (num, unit) = split_number_unit(trimmed)?;
    let factor = resolution_unit_factor(unit)?;
    if !num.is_finite() || num < 0.0 {
        return None;
    }
    Some((num * factor) as f32)
}

/// Shared numeric comparison used by media features and container size queries.
pub(crate) fn cmp_op(actual: f32, op: &str, target: f32) -> bool {
    match op {
        "=" => (actual - target).abs() < EPS,
        ">=" => actual >= target,
        "<=" => actual <= target,
        ">" => actual > target,
        "<" => actual < target,
        "!=" => actual != target,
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
                boolean_feature(name, media)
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
            let ascending = matches!(op1, "<" | "<=") && matches!(op2, "<" | "<=");
            let descending = matches!(op1, ">" | ">=") && matches!(op2, ">" | ">=");
            if !ascending && !descending {
                return None;
            }
            let first = compare_feature(name, flip_op(op1), low, media, limits)?;
            let second = compare_feature(name, op2, high, media, limits)?;
            Some(first && second)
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
    (close == s.len() - 1).then(|| parse_selector_list_strict(&s[open + 1..close], limits).is_ok())
}

#[inline(never)]
fn eval_font_fn(s: &str, limits: &StyleLimits) -> Option<bool> {
    let open = s.find('(')?;
    let head = s.get(..open)?;
    let close = find_matching_paren(s, open, limits.max_nesting_depth)?;
    if close != s.len() - 1 {
        return None;
    }
    let arg = s.get(open + 1..close)?.trim_ascii();
    let names: &[&str] = if crate::ascii::eq_ci(head, "font-tech") {
        &[
            "color-CBDT",
            "color-COLRv0",
            "color-COLRv1",
            "color-SVG",
            "color-sbix",
            "features-aat",
            "features-graphite",
            "features-opentype",
            "incremental",
            "palettes",
            "variations",
        ]
    } else if crate::ascii::eq_ci(head, "font-format") {
        &[
            "collection",
            "embedded-opentype",
            "opentype",
            "svg",
            "truetype",
            "woff",
            "woff2",
        ]
    } else {
        return None;
    };
    Some(crate::ascii::eq_ci_any(arg, names))
}

fn has_top_level_colon(s: &str) -> bool {
    let bytes = s.as_bytes();
    let (mut depth, mut i) = (0i32, 0usize);
    while i < bytes.len() {
        if let Some(next) = skip_trivia(bytes, i) {
            i = next;
            continue;
        }
        match bytes[i] {
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            b':' if depth == 0 => return true,
            _ => {}
        }
        i += 1;
    }
    false
}

#[inline(never)]
fn eval_supports_comb(s: &str, limits: &StyleLimits, depth: u16) -> Option<Option<bool>> {
    eval_combination(s, &mut |part| {
        eval_supports(part.trim_ascii(), limits, depth + 1)
    })
}

#[inline(never)]
fn eval_supports(s: &str, limits: &StyleLimits, depth: u16) -> Option<bool> {
    let (mut s, mut depth) = (s, depth);
    loop {
        if depth >= limits.max_nesting_depth || s.is_empty() {
            return None;
        }
        let here = limits.reduced_by(depth);
        if let Some(rest) = take_word(s, "not") {
            return eval_supports(rest.trim_ascii(), limits, depth + 1).map(|value| !value);
        }
        if let Some(result) = eval_selector_fn(s, &here) {
            return Some(result);
        }
        if let Some(result) = eval_font_fn(s, &here) {
            return Some(result);
        }
        if let Some(result) = eval_supports_comb(s, limits, depth) {
            return result;
        }
        if is_general_enclosed_fn(s, here.max_nesting_depth) {
            return Some(false);
        }
        let inner = strip_outer_parens(s, here.max_nesting_depth)?.trim_ascii();
        if inner.starts_with('(') || take_word(inner, "not").is_some() {
            s = inner;
            depth += 1;
            continue;
        }
        if let Some(result) = eval_selector_fn(inner, &here) {
            return Some(result);
        }
        if let Some(result) = eval_font_fn(inner, &here) {
            return Some(result);
        }
        if !has_top_level_colon(inner) {
            if let Some(result) = eval_supports_comb(inner, limits, depth) {
                return result;
            }
        }
        return Some(eval_supports_decl(inner, &here));
    }
}

/// True when `s` is one function token, a well-formed `<general-enclosed>`.
fn is_general_enclosed_fn(s: &str, max_depth: u16) -> bool {
    let Some(open) = s.find('(') else {
        return false;
    };
    let head = &s[..open];
    let ident = !head.is_empty() && head.bytes().all(|b| is_ident_byte(b) || b >= 0x80);
    ident && find_matching_paren(s, open, max_depth).is_some_and(|close| close == s.len() - 1)
}

#[inline(never)]
fn eval_supports_decl(inner: &str, limits: &StyleLimits) -> bool {
    let Some((name, value)) = inner.split_once(':') else {
        return false;
    };
    let (name, value) = (name.trim_ascii(), value.trim_ascii());
    if name.starts_with("--") {
        let valid = name.len() > 2
            && crate::syntax::fast_scan::is_valid_decl_name(name.as_bytes(), 0, name.len());
        let value_ok = value.is_empty()
            || (crate::syntax::parser::strip_important_value(value, limits).is_some()
                && crate::values::attr::validate_calls(value));
        return valid && value_ok;
    }
    if name.is_empty() || value.is_empty() {
        return false;
    }
    let Some(value) = crate::syntax::parser::strip_important_value(value, limits) else {
        return false;
    };
    if value.is_empty() {
        return false;
    }
    if crate::cascade::rule_index::contains_substitution(value)
        && !crate::values::attr::validate_calls(value)
    {
        return false;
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
    if let Some(id) = lookup_property(name) {
        let alias = crate::cascade::apply::parse::alias_kind(name);
        return crate::cascade::apply::longhand_accepts_alias(alias, id, value, limits);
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
    fn fixed_and_legacy_media_features() {
        let limits = crate::limits::StyleLimits::default();
        let media = crate::dom::DefaultMediaEnv {
            width: 800.0,
            height: 600.0,
            dpr: 2.0,
            ..Default::default()
        };
        let eval = |query: &str| eval_media_query_list(query, &media, &limits);
        assert!(eval("(-webkit-min-device-pixel-ratio: 2)"));
        assert!(eval("(min-device-width: 100px)"));
        assert!(eval("(device-aspect-ratio: 4/3)"));
        assert!(eval("(update: fast)"));
        assert!(eval("(color-gamut: srgb)"));
        assert!(eval("(scripting: enabled)"));
        assert!(!eval("(update: bogus)"));
        assert!(!eval("(prefers-contrast)"));
    }

    #[test]
    fn boolean_and_general_enclosed_media_conditions() {
        let limits = crate::limits::StyleLimits::default();
        let media = crate::dom::DefaultMediaEnv::default();
        let eval = |query: &str| eval_media_query_list(query, &media, &limits);
        assert!(eval("(orientation)"));
        assert!(eval("(prefers-color-scheme)"));
        assert!(!eval("(prefers-reduced-motion)"));
        assert!(eval("(foo(1) or (min-width: 1px))"));
    }

    #[test]
    fn supports_custom_property_with_only_important() {
        let limits = crate::limits::StyleLimits::default();
        assert!(eval_supports_condition("(--x: !important)", &limits));
        assert!(!eval_supports_condition("(color: !important)", &limits));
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
        assert!(mq("(color)"));
        assert!(mq("(min-color: 8)"));
        assert!(!mq("(color: 0)"));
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
    fn resolution_exponents_and_math_match_chrome() {
        let limits = StyleLimits::default();
        let media = DefaultMediaEnv {
            width: 800.0,
            height: 600.0,
            dpr: 2.0,
            ..Default::default()
        };
        let eval = |query: &str| eval_media_query_list(query, &media, &limits);
        assert!(eval("(max-resolution: 1e2dppx)"));
        assert!(eval("(min-resolution: 1e-2dppx)"));
        assert!(eval("(max-resolution: calc(200dppx / 2))"));
        assert!(eval("(min-resolution: calc(1dppx + 1dpi))"));
        assert!(eval("(min-resolution: min(1dppx, 2dppx))"));
        assert!(eval("(min-resolution: max(1dppx, 2dppx))"));
        assert!(eval("(min-resolution: clamp(1dppx, 2dppx, 3dppx))"));
        assert!(eval("(max-resolution: 200dpi)"));
        assert!(eval("(min-resolution: calc(2.54dpcm))"));
        assert!(eval("(min-resolution: 1X)"));
        assert!(eval("(min-resolution: 0dppx)"));
        assert!(eval("(min-resolution: calc(-1dppx))"));
        assert!(!eval("(max-resolution: calc(-1dppx))"));
        assert!(!eval("(max-resolution: calc(1dppx + 1))"));
        assert!(!eval("(min-resolution: calc(1dppx * 1dppx))"));
        assert!(!eval("(min-resolution: -1dppx)"));
        let cases = [
            ("1e2dppx", 100.0),
            ("1e2dpi", 100.0 / 96.0),
            ("calc(200dppx / 2)", 100.0),
            ("min(1dppx, 2dppx)", 1.0),
            ("clamp(1dppx, 2dppx, 3dppx)", 2.0),
            ("calc(-1dppx)", 0.0),
        ];
        for (value, expected) in cases {
            let got = parse_resolution(value, &limits).unwrap();
            assert!((got - expected as f32).abs() < 1e-4, "{value}: {got}");
        }
        assert_eq!(parse_resolution("calc(1dppx + 1)", &limits), None);
        assert_eq!(parse_resolution("calc(1dppx * 1dppx)", &limits), None);
        assert_eq!(parse_resolution("-1dppx", &limits), None);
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
        assert!(mq("not print and foo(1)"));
        assert!(mq("not print and (width > = 1px)"));
        assert!(!mq("not all and foo(1)"));
        assert!(mq("(foo) or (min-width: 1px)"));
        assert!(!mq("not print and bogus"));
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
        assert!(!sup("(display: grid) and(display: grid)"));
        assert!(!sup("not(display: nope)"));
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
        assert!(sup("(--brand: )"));
        assert!(sup("((-webkit-mask-image:none) or (mask-image:none))"));
        assert!(sup("(mask: none)") && sup("(-webkit-mask: none)"));
        assert!(sup("(-webkit-transform: rotate(1deg))"));
        assert!(!sup("(-webkit-transform: bogus)"));
        assert!(sup("(-webkit-transition: all 1s)"));
        assert!(sup("(-webkit-border-radius: 1px)"));
        assert!(sup("(-webkit-flex: 1)"));
        assert!(sup("(-webkit-background-clip: text)"));
        assert!(!sup("(-webkit-background-clip: border-area)"));
        assert!(sup("(-webkit-writing-mode: vertical-rl)"));
        assert!(!sup("(-webkit-writing-mode: lr)"));
        assert!(sup("(-webkit-perspective: 100)"));
        assert!(sup("(-webkit-box-decoration-break: clone)"));
        assert!(sup("(-webkit-line-break: strict)"));
        assert!(sup("(-webkit-text-combine: none)"));
        assert!(sup("(-webkit-text-orientation: sideways)"));
        assert!(sup("(-webkit-mask-composite: source-in)"));
        assert!(!sup("(-webkit-mask-composite: add)"));
        assert!(!sup("(mask-composite: source-in)"));
        assert!(sup("(mask-composite: add)"));
        assert!(!sup("(-webkit-ruby-position: over)"));
        assert!(!sup("(mask-unknown: none)"));
        assert!(!sup("(unknown-prop: 1px)"));
        assert!(sup("not (unknown-prop: 1px)"));
        assert!(sup("(display: grid) and (color: red)"));
        assert!(!sup("(display: grid) and (unknown-prop: x)"));
        assert!(sup("(unknown-prop: x) or (display: grid)"));
        assert!(sup("font-tech(color-COLRv1)"));
        assert!(!sup("font-tech(unknown)"));
        assert!(sup("font-format(woff2)") && sup("font-format(woff)"));
        assert!(sup("font-format(opentype)") && sup("font-format(truetype)"));
        assert!(!sup("font-format(unknown)"));
        assert!(sup("selector(h2 > p)"));
        assert!(sup("(selector(h2 > p))"));
        assert!(!sup("selector(h2 >)"));
        assert!(sup("selector(:is(.a))"));
        assert!(!sup("selector(:is(:foo))"));
        assert!(!sup("selector(:is(:foo, .a))"));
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

    #[test]
    fn supports_condition_depth_reduces_value_limits() {
        let limits = StyleLimits {
            max_nesting_depth: 8,
            ..StyleLimits::default()
        };
        let leaf = "(width: calc(calc(1px)))";
        let top = format!("(display: block) and {leaf}");
        assert!(eval_supports_condition(&top, &limits));
        let wrap = |leaf: &str| format!("{}{leaf}{}", "(".repeat(6), ")".repeat(6));
        let deep = wrap(leaf);
        assert!(!eval_supports_condition(&deep, &limits));
        assert!(eval_supports_condition(&wrap("(width: 1px)"), &limits));
        let ordinary =
            "(selector(:is(.a, .b)) and ((width: calc(1px + 1px)) and (display: block)))";
        assert!(eval_supports_condition(ordinary, &StyleLimits::default()));
    }

    #[test]
    fn media_condition_depth_reduces_calc_limits() {
        let limits = StyleLimits {
            max_nesting_depth: 8,
            ..StyleLimits::default()
        };
        let media = DefaultMediaEnv {
            width: 800.0,
            height: 600.0,
            dpr: 2.0,
            media_type: MediaType::Screen,
            dark: true,
            reduced_motion: true,
        };
        let leaf = "(width > calc(calc(1px)))";
        assert!(eval_media_query_list(leaf, &media, &limits));
        let wrap = |leaf: &str| format!("{}{leaf}{}", "(".repeat(6), ")".repeat(6));
        let deep = wrap(leaf);
        assert!(!eval_media_query_list(&deep, &media, &limits));
        assert!(eval_media_query_list(
            &wrap("(width > 1px)"),
            &media,
            &limits
        ));
        let ordinary = "(width > calc(100px + 1px)) and ((height > 100px) or (width < 100px))";
        assert!(eval_media_query_list(
            ordinary,
            &media,
            &StyleLimits::default()
        ));
    }
    #[test]
    fn split_top_level_handles_overlapping_separators() {
        let parts = split_top_level("a::b", |s, i, _| {
            s.get(i..i + 2).filter(|&w| w == "::").map(|_| 2)
        });
        let triple = split_top_level("a:::b", |s, i, _| {
            s.get(i..i + 2).filter(|&w| w == "::").map(|_| 2)
        });
        let comma = split_top_level("a,b", |s, i, _| {
            s.get(i..i + 1).filter(|&w| w == ",").map(|_| 1)
        });
        assert_eq!(parts, vec!["a", "b"]);
        assert_eq!(triple, vec!["a", ":b"]);
        assert_eq!(comma, vec!["a", "b"]);
    }

    #[test]
    fn supports_rejects_malformed_substitution_calls() {
        let refused = [
            "var()",
            "var(a)",
            "var(--)",
            "var(--a b)",
            "env()",
            "env(1)",
            "env(a b)",
            "attr()",
            "attr(1)",
            "attr(a b c)",
            "attr(,)",
            "attr(a|b)",
        ];
        for bad in refused {
            assert!(!sup(&format!("(width: {bad})")), "{bad}");
        }
        let accepted = [
            "var(--a)",
            "var(--a,)",
            "var(--a, )",
            "var(--a, x y)",
            "env(a)",
            "env(a, 1px)",
            "env(a 1)",
            "env(viewport-segment-width 0 0)",
            "env(a 1, 2px)",
            "attr(a)",
            "attr(a, )",
            "attr(a foo)",
            "attr(a type(<length>))",
        ];
        for good in accepted {
            assert!(sup(&format!("(width: {good})")), "{good}");
        }
    }

    #[test]
    fn supports_not_chain_reduces_color_and_paren_depth() {
        let limits = StyleLimits {
            max_nesting_depth: 8,
            ..StyleLimits::default()
        };
        let color = format!(
            "{}blue{}",
            "color-mix(in srgb,red,".repeat(6),
            ")".repeat(6)
        );
        let cond = format!("{}(color:{color})", "not ".repeat(6));
        assert!(!eval_supports_condition(&cond, &limits));
    }

    #[test]
    fn invalid_supports_and_media_negations_stay_false() {
        assert!(!sup(r#"(unknown-prop: "a) or (display: block) or (x: ")"#));
        assert!(!sup("not foo"));
        assert!(!sup("not"));
        assert!(!mq("not"));
        assert!(!mq("not all extra"));
        assert!(!mq("not 123"));
        assert!(sup("not (unknown-prop: 1px)"));
        assert!(sup("not unknown-fn(1)"));
        assert!(mq("not speech"));
    }

    #[test]
    fn rejects_mixed_and_or_bad_ranges_and_short_circuit_garbage() {
        assert!(!sup("(display: block) and (color: red) or (display: flex)"));
        assert!(!sup("(display: block) and not (color: red)"));
        assert!(!mq("screen and (min-width: 1px) or (max-width: 10000px)"));
        assert!(!mq("not ((min-width: 99999px) and bogus)"));
        assert!(mq("foo(1) or (color)"));
        assert!(!mq("foo(1) and (color)"));
        assert!(mq("not (monochrome)"));
        assert!(!mq("(monochrome)"));
        assert!(mq("(color-index: 0)"));
        assert!(!mq("(400px < width > 100px)"));
        assert!(!mq("not (9999px < width < bogus)"));
        assert!(mq("(400px <= width <= 1000px)"));
    }

    #[test]
    fn supports_url_comment_custom_prop_and_ratio_inf() {
        assert!(sup("(background-image: url(https://a.com/*b.png))"));
        assert!(sup("selector(a:/*c*/hover)"));
        assert!(sup("(--x: )"));
        assert!(!sup("(--a b: 1)"));
        assert!(!mq("(aspect-ratio < inf)"));
    }
}
