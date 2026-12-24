// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Media query and @supports condition evaluation with depth bounds.

use crate::dom::{MediaEnv, MediaType};
use crate::limits::StyleLimits;
use crate::properties::{lookup_property, lookup_shorthand};
use crate::selectors::parse_selector_list;

const EPS: f32 = 0.001;

/// Evaluate a comma-separated media query list against the media environment.
pub fn eval_media_query_list<M: MediaEnv>(prelude: &str, media: &M, limits: &StyleLimits) -> bool {
    let trimmed = prelude.trim();
    if trimmed.is_empty() {
        return true;
    }
    split_top_level(trimmed, |_, _, ch| (ch == ',').then_some(1))
        .into_iter()
        .any(|query| eval_media_query(query.trim(), media, limits))
}

/// Evaluate an @supports condition (declarations, selectors, and/or/not).
pub fn eval_supports_condition(prelude: &str, limits: &StyleLimits) -> bool {
    eval_supports(prelude.trim(), limits, 0)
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

fn strip_outer_parens(s: &str, max_depth: u16) -> Option<&str> {
    if !s.starts_with('(') {
        return None;
    }
    let close = find_matching_paren(s, 0, max_depth)?;
    (close == s.len() - 1).then_some(&s[1..close])
}

fn take_word<'a>(s: &'a str, word: &str) -> Option<&'a str> {
    let head = s.get(..word.len())?;
    if !head.eq_ignore_ascii_case(word) {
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
    head.eq_ignore_ascii_case(kw) && before && after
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

fn eval_combination(s: &str, mut eval: impl FnMut(&str) -> bool) -> Option<bool> {
    let ors = split_top_level(s, |s, i, _| matches_keyword(s, i, "or").then_some(2));
    if ors.len() > 1 {
        return Some(ors.into_iter().any(&mut eval));
    }
    let ands = split_top_level(s, |s, i, _| matches_keyword(s, i, "and").then_some(3));
    if ands.len() > 1 {
        return Some(ands.into_iter().all(&mut eval));
    }
    None
}

fn eval_media_query<M: MediaEnv>(query: &str, media: &M, limits: &StyleLimits) -> bool {
    let mut trimmed = query.trim();
    if trimmed.is_empty() {
        return false;
    }
    let negate = take_word(trimmed, "not").is_some();
    let only = !negate && take_word(trimmed, "only").is_some();
    if negate || only {
        let word = if negate { "not" } else { "only" };
        trimmed = trimmed[word.len()..].trim_start();
    }
    if !trimmed.starts_with('(') {
        return eval_typed_media_query(trimmed, negate, media, limits);
    }
    !only
        && eval_media_condition(trimmed, media, limits, 0).is_some_and(|matched| matched != negate)
}

fn eval_typed_media_query<M: MediaEnv>(
    rest: &str,
    negate: bool,
    media: &M,
    limits: &StyleLimits,
) -> bool {
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let (word, tail) = (&rest[..end], rest[end..].trim());
    let type_ok = match word.to_ascii_lowercase().as_str() {
        "all" => true,
        "screen" => media.media_type() == MediaType::Screen,
        "print" => media.media_type() == MediaType::Print,
        _ => false,
    };
    let result = if let Some(after_and) = take_word(tail, "and") {
        let Some(cond) = eval_media_condition(after_and.trim(), media, limits, 1) else {
            return false;
        };
        type_ok && cond
    } else {
        type_ok && tail.is_empty()
    };
    result != negate
}

fn eval_media_comb<M: MediaEnv>(
    s: &str,
    media: &M,
    limits: &StyleLimits,
    depth: u16,
) -> Option<Option<bool>> {
    let ors = split_top_level(s, |s, i, _| matches_keyword(s, i, "or").then_some(2));
    if ors.len() > 1 {
        let mut any_unknown = false;
        for part in ors {
            match eval_media_condition(part, media, limits, depth + 1) {
                Some(true) => return Some(Some(true)),
                Some(false) => {}
                None => any_unknown = true,
            }
        }
        return Some((!any_unknown).then_some(false));
    }
    let ands = split_top_level(s, |s, i, _| matches_keyword(s, i, "and").then_some(3));
    if ands.len() > 1 {
        let mut any_unknown = false;
        for part in ands {
            match eval_media_condition(part, media, limits, depth + 1) {
                Some(false) => return Some(Some(false)),
                Some(true) => {}
                None => any_unknown = true,
            }
        }
        return Some((!any_unknown).then_some(true));
    }
    None
}

fn eval_media_condition<M: MediaEnv>(
    s: &str,
    media: &M,
    limits: &StyleLimits,
    depth: u16,
) -> Option<bool> {
    let trimmed = s.trim();
    if depth >= limits.max_nesting_depth || trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = take_word(trimmed, "not") {
        return eval_media_condition(rest.trim(), media, limits, depth + 1).map(|v| !v);
    }
    if let Some(combined) = eval_media_comb(trimmed, media, limits, depth) {
        return combined;
    }
    let inner = strip_outer_parens(trimmed, limits.max_nesting_depth)?;
    let inner = inner.trim();
    if inner.starts_with('(') || take_word(inner, "not").is_some() {
        return eval_media_condition(inner, media, limits, depth + 1);
    }
    if let Some(colon) = inner.find(':') {
        let name = inner[..colon].trim().to_ascii_lowercase();
        let value = inner[colon + 1..].trim().to_ascii_lowercase();
        return Some(eval_named_feature(&name, &value, media));
    }
    Some(eval_range_feature(inner, media))
}

fn eval_named_feature<M: MediaEnv>(name: &str, value: &str, media: &M) -> bool {
    match (name, value) {
        ("orientation", "portrait") => media.viewport_height() >= media.viewport_width(),
        ("orientation", "landscape") => media.viewport_width() > media.viewport_height(),
        ("prefers-color-scheme", "dark") => media.prefers_dark_color_scheme(),
        ("prefers-color-scheme", "light") => !media.prefers_dark_color_scheme(),
        ("prefers-reduced-motion", "reduce") => media.prefers_reduced_motion(),
        ("prefers-reduced-motion", "no-preference") => !media.prefers_reduced_motion(),
        ("hover", "hover") | ("pointer", "fine") => true,
        _ => {
            let (base, op) = feature_bound(name);
            compare_feature(base, op, value, media)
        }
    }
}

fn feature_bound(name: &str) -> (&str, &str) {
    if let Some(base) = name.strip_prefix("min-") {
        (base, ">=")
    } else if let Some(base) = name.strip_prefix("max-") {
        (base, "<=")
    } else {
        (name, "=")
    }
}

fn compare_feature<M: MediaEnv>(base: &str, op: &str, raw: &str, media: &M) -> bool {
    let actual = match base {
        "width" => media.viewport_width(),
        "height" => media.viewport_height(),
        "aspect-ratio" if media.viewport_height() == 0.0 => 0.0,
        "aspect-ratio" => media.viewport_width() / media.viewport_height(),
        "resolution" => media.device_pixel_ratio(),
        _ => return false,
    };
    let target = match base {
        "aspect-ratio" => parse_ratio(raw),
        "resolution" => parse_resolution(raw),
        _ => parse_length_px(raw),
    };
    target.is_some_and(|target| compare(actual, op, target))
}

fn split_number_unit(s: &str) -> Option<(f32, &str)> {
    let s = s.trim();
    let end = s
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '+' | '-')))
        .unwrap_or(s.len());
    let num: f32 = s.get(..end)?.parse().ok()?;
    Some((num, s.get(end..)?))
}

fn parse_length_px(s: &str) -> Option<f32> {
    let (num, unit) = split_number_unit(s)?;
    let factor = match unit.to_ascii_lowercase().as_str() {
        "px" => 1.0,
        "" if num == 0.0 => 1.0,
        "em" | "rem" => 16.0,
        "cm" => 96.0 / 2.54,
        "mm" => 96.0 / 25.4,
        "in" => 96.0,
        "pt" => 96.0 / 72.0,
        "pc" => 16.0,
        _ => return None,
    };
    Some(num * factor)
}

fn parse_ratio(s: &str) -> Option<f32> {
    let (a, b) = s.split_once('/').unwrap_or((s, "1"));
    let left: f32 = a.trim().parse().ok()?;
    let right: f32 = b.trim().parse().ok()?;
    (right != 0.0).then_some(left / right)
}

fn parse_resolution(s: &str) -> Option<f32> {
    let (num, unit) = split_number_unit(s)?;
    match unit.to_ascii_lowercase().as_str() {
        "dppx" | "x" => Some(num),
        "dpi" => Some(num / 96.0),
        _ => None,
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
    ["width", "height", "aspect-ratio", "resolution"]
        .into_iter()
        .find(|name| token.eq_ignore_ascii_case(name))
}

fn flip_op(op: &str) -> &str {
    match op {
        "<" => ">",
        ">" => "<",
        "<=" => ">=",
        ">=" => "<=",
        other => other,
    }
}

fn range_tokens(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = s.trim();
    while !rest.is_empty() {
        let op_len = match rest.as_bytes().first() {
            Some(b'<') | Some(b'>') if rest.as_bytes().get(1) == Some(&b'=') => Some(2),
            Some(b'<') | Some(b'>') | Some(b'=') => Some(1),
            _ => None,
        };
        if let Some(len) = op_len {
            out.push(&rest[..len]);
            rest = rest[len..].trim_start();
            continue;
        }
        let end = rest
            .find(|c: char| c.is_ascii_whitespace() || matches!(c, '<' | '>' | '='))
            .unwrap_or(rest.len());
        out.push(&rest[..end]);
        rest = rest[end..].trim_start();
    }
    out
}

fn eval_range_feature<M: MediaEnv>(inner: &str, media: &M) -> bool {
    let tokens = range_tokens(inner);
    match tokens.as_slice() {
        [lhs, op, rhs] => {
            if let Some(name) = canonical_feature(lhs) {
                return compare_feature(name, op, rhs, media);
            }
            canonical_feature(rhs)
                .is_some_and(|name| compare_feature(name, flip_op(op), lhs, media))
        }
        [low, op1, name, op2, high] => {
            let Some(name) = canonical_feature(name) else {
                return false;
            };
            compare_feature(name, flip_op(op1), low, media)
                && compare_feature(name, op2, high, media)
        }
        _ => false,
    }
}

fn eval_selector_fn(s: &str, limits: &StyleLimits) -> Option<bool> {
    let prefix = "selector";
    let open = prefix.len();
    let valid =
        s.get(..open)?.eq_ignore_ascii_case(prefix) && s.as_bytes().get(open) == Some(&b'(');
    if !valid {
        return None;
    }
    let close = find_matching_paren(s, open, limits.max_nesting_depth)?;
    (close == s.len() - 1).then(|| parse_selector_list(&s[open + 1..close], limits).is_ok())
}

fn eval_supports(s: &str, limits: &StyleLimits, depth: u16) -> bool {
    if depth >= limits.max_nesting_depth || s.is_empty() {
        return false;
    }
    if let Some(rest) = take_word(s, "not") {
        return !eval_supports(rest.trim(), limits, depth + 1);
    }
    if let Some(result) = eval_selector_fn(s, limits) {
        return result;
    }
    if let Some(result) = eval_combination(s, |part| eval_supports(part.trim(), limits, depth + 1))
    {
        return result;
    }
    let Some(inner) = strip_outer_parens(s, limits.max_nesting_depth) else {
        return false;
    };
    let inner = inner.trim();
    if inner.starts_with('(') || take_word(inner, "not").is_some() {
        return eval_supports(inner, limits, depth + 1);
    }
    if let Some(result) = eval_selector_fn(inner, limits) {
        return result;
    }
    eval_supports_decl(inner)
}

fn eval_supports_decl(inner: &str) -> bool {
    let Some((name, value)) = inner.split_once(':') else {
        return false;
    };
    let (name, value) = (name.trim(), value.trim());
    if name.is_empty() || value.is_empty() {
        return false;
    }
    match name.strip_prefix("--") {
        Some(rest) => !rest.is_empty(),
        None => lookup_property(name).is_some() || lookup_shorthand(name).is_some(),
    }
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
    fn supports_conditions() {
        assert!(sup("(display: grid)"));
        assert!(sup("(margin: 0)"));
        assert!(sup("(--brand: red)"));
        assert!(!sup("(--brand: )"));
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
