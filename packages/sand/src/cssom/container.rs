// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! @container size and style query evaluation with depth bounds.

use crate::limits::StyleLimits;
use crate::values::{parse_length_or_pct, EvalContext, ResolvedLengthPct};

/// Resolved metrics for one query container.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContainerMetrics {
    pub name: Option<String>,
    pub width: Option<f32>,
    pub height: Option<f32>,
    pub inline_size: Option<f32>,
    pub block_size: Option<f32>,
}

/// Evaluate a container query prelude against the nearest matching container.
pub fn eval_container_query(
    prelude: &str,
    containers: &[ContainerMetrics],
    style_lookup: &dyn Fn(&str) -> Option<&str>,
    limits: &StyleLimits,
) -> bool {
    let trimmed = prelude.trim();
    if trimmed.is_empty() {
        return false;
    }
    let (name, condition) = split_name(trimmed);
    let mut iter = containers.iter();
    let matched = iter.find(|c| name.is_none_or(|n| c.name.as_deref() == Some(n)));
    let Some(container) = matched else {
        return false;
    };
    let condition = condition.trim();
    condition.is_empty() || eval_condition(condition, container, style_lookup, limits, 0)
}

fn split_name(s: &str) -> (Option<&str>, &str) {
    let pos = s.find(|c: char| c.is_ascii_whitespace() || c == '(');
    let end = pos.unwrap_or(s.len());
    let head = &s[..end];
    let lower = head.to_ascii_lowercase();
    let keyword = ["not", "and", "or", "style"].contains(&lower.as_str());
    if s.starts_with('(') || keyword {
        return (None, s);
    }
    (Some(head), &s[end..])
}

fn eval_condition(
    s: &str,
    container: &ContainerMetrics,
    lookup: &dyn Fn(&str) -> Option<&str>,
    limits: &StyleLimits,
    depth: u16,
) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() || depth >= limits.max_nesting_depth {
        return false;
    }
    let mut check = |p: &&str| eval_condition(p, container, lookup, limits, depth + 1);
    let ors = split_keyword(trimmed, "or");
    if ors.len() > 1 {
        return ors.iter().any(&mut check);
    }
    let ands = split_keyword(trimmed, "and");
    if ands.len() > 1 {
        return ands.iter().all(&mut check);
    }
    if let Some(rest) = strip_not(trimmed) {
        return !eval_condition(rest, container, lookup, limits, depth + 1);
    }
    eval_leaf(trimmed, container, lookup, limits, depth).unwrap_or(false)
}

fn eval_leaf(
    s: &str,
    container: &ContainerMetrics,
    lookup: &dyn Fn(&str) -> Option<&str>,
    limits: &StyleLimits,
    depth: u16,
) -> Option<bool> {
    let inner = strip_outer_parens(s);
    let style = style_args(s).or_else(|| inner.and_then(|text| style_args(text.trim())));
    if let Some(args) = style {
        return Some(match args.split_once(':') {
            Some((name, expected)) => lookup(name.trim())
                .is_some_and(|actual| actual.trim().eq_ignore_ascii_case(expected.trim())),
            None => lookup(args.trim()).is_some(),
        });
    }
    let inner = inner?.trim();
    let grouped = inner.starts_with('(')
        || strip_not(inner).is_some()
        || split_keyword(inner, "and").len() > 1
        || split_keyword(inner, "or").len() > 1;
    if grouped {
        return Some(eval_condition(inner, container, lookup, limits, depth + 1));
    }
    Some(eval_size_feature(inner, container, limits))
}

fn strip_outer_parens(s: &str) -> Option<&str> {
    let inner = s.strip_prefix('(')?;
    let mut depth = 1i32;
    for (i, ch) in inner.char_indices() {
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth -= 1;
            if depth == 0 {
                return (i + 1 == inner.len()).then_some(&inner[..i]);
            }
        }
    }
    None
}

fn strip_not(s: &str) -> Option<&str> {
    let head = s.get(..3)?;
    let rest = s.get(3..)?;
    let boundary = rest.as_bytes().first().is_none_or(|b| !is_ident_byte(*b));
    (head.eq_ignore_ascii_case("not") && boundary).then_some(rest.trim_start())
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

fn split_keyword<'a>(s: &'a str, kw: &str) -> Vec<&'a str> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut depth = 0i32;
    for (i, b) in bytes.iter().enumerate() {
        if *b == b'(' {
            depth += 1;
        } else if *b == b')' {
            depth -= 1;
        }
        let end = i + kw.len();
        let hit = depth == 0 && s.get(i..end).is_some_and(|h| h.eq_ignore_ascii_case(kw));
        let left = i == 0 || !is_ident_byte(bytes[i - 1]);
        let right = bytes.get(end).is_none_or(|b| !is_ident_byte(*b));
        if hit && left && right {
            out.push(&s[start..i]);
            start = end;
        }
    }
    out.push(&s[start..]);
    out
}

fn style_args(s: &str) -> Option<&str> {
    let open = s.find('(')?;
    let head = s.get(..open)?;
    let inner = s.strip_suffix(')')?.get(open + 1..)?;
    head.eq_ignore_ascii_case("style").then_some(inner)
}

fn eval_size_feature(inner: &str, container: &ContainerMetrics, limits: &StyleLimits) -> bool {
    if let Some((name, value)) = inner.split_once(':') {
        let lower = name.trim().to_ascii_lowercase();
        let value = value.trim();
        let (base, op) = if let Some(base) = lower.strip_prefix("min-") {
            (base, ">=")
        } else if let Some(base) = lower.strip_prefix("max-") {
            (base, "<=")
        } else {
            (lower.as_str(), "=")
        };
        return eval_compare(base, op, value, container, limits);
    }
    match range_tokens(inner).as_slice() {
        [a, op, b] => {
            if eval_compare(a, op, b, container, limits) {
                true
            } else {
                eval_compare(b, flip_op(op), a, container, limits)
            }
        }
        _ => false,
    }
}

fn eval_compare(
    name: &str,
    op: &str,
    value: &str,
    container: &ContainerMetrics,
    limits: &StyleLimits,
) -> bool {
    let actual = match name.to_ascii_lowercase().as_str() {
        "width" => container.width,
        "height" => container.height,
        "inline-size" => container.inline_size.or(container.width),
        "block-size" => container.block_size.or(container.height),
        _ => None,
    };
    let ctx = EvalContext::default();
    let parsed = parse_length_or_pct(value.trim(), &ctx, limits);
    let target = match parsed {
        Some(ResolvedLengthPct::Px(px)) => Some(px),
        Some(ResolvedLengthPct::Calc { px, pct: 0.0 }) => Some(px),
        _ => None,
    };
    match (actual, target, op) {
        (Some(a), Some(t), "=") => (a - t).abs() < 0.001,
        (Some(a), Some(t), ">=") => a >= t,
        (Some(a), Some(t), "<=") => a <= t,
        (Some(a), Some(t), ">") => a > t,
        (Some(a), Some(t), "<") => a < t,
        _ => false,
    }
}

fn flip_op(op: &str) -> &str {
    let flipped = [("<", ">"), (">", "<"), ("<=", ">="), (">=", "<=")];
    flipped
        .iter()
        .find(|(key, _)| *key == op)
        .map_or(op, |(_, value)| *value)
}

fn range_tokens(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = s.trim();
    while !rest.is_empty() {
        let bytes = rest.as_bytes();
        let len = match bytes.first().copied() {
            Some(b'<' | b'>') if bytes.get(1) == Some(&b'=') => 2,
            Some(b'<' | b'>' | b'=') => 1,
            _ => rest
                .find(|c: char| c.is_ascii_whitespace() || matches!(c, '<' | '>' | '='))
                .unwrap_or(rest.len()),
        };
        out.push(&rest[..len]);
        rest = rest[len..].trim_start();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme_lookup(name: &str) -> Option<&str> {
        if name == "--theme" {
            Some("dark")
        } else {
            None
        }
    }

    #[test]
    fn evaluates_size_style_and_named_queries() {
        let limits = StyleLimits::default();
        let containers = [ContainerMetrics {
            name: Some("main".into()),
            width: Some(800.0),
            height: Some(600.0),
            inline_size: None,
            block_size: None,
        }];
        fn none(_: &str) -> Option<&str> {
            None
        }
        let eval = |prelude, list: &[ContainerMetrics], lookup: &dyn Fn(&str) -> Option<&str>| {
            eval_container_query(prelude, list, lookup, &limits)
        };
        assert!(eval("(min-width: 400px)", &containers, &none));
        assert!(!eval("(max-width: 300px)", &containers, &none));
        assert!(eval("main (width >= 400px)", &containers, &none));
        assert!(!eval("side (min-width: 1px)", &containers, &none));
        assert!(eval(
            "(height > 500px) and (width < 1000px)",
            &containers,
            &none
        ));
        assert!(!eval(
            "(width < 100px) or (height < 100px)",
            &containers,
            &none
        ));
        assert!(eval("style(--theme: dark)", &containers, &theme_lookup));
        assert!(!eval("style(--theme: light)", &containers, &theme_lookup));
        assert!(!eval("(min-width: 1px)", &[], &theme_lookup));
    }
}
