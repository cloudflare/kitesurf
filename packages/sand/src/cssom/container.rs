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

/// Pre-parsed condition tree for a container query prelude.
#[derive(Clone, Debug)]
pub enum ContainerCondition {
    And(Vec<ContainerCondition>),
    Or(Vec<ContainerCondition>),
    Not(Box<ContainerCondition>),
    SizeFeature {
        axis: &'static str,
        op: &'static str,
        target: f32,
    },
    StyleQuery {
        name: String,
        value: Option<String>,
    },
}

/// A pre-parsed container query prelude.
#[derive(Clone, Debug)]
pub struct CompiledContainerQuery {
    pub name: Option<String>,
    pub condition: ContainerCondition,
}

/// Smallest container type a query's size features need.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ContainerRequirement {
    StyleOnly,
    InlineSize,
    Size,
}

impl CompiledContainerQuery {
    pub fn has_style_queries(&self) -> bool {
        condition_has_style(&self.condition)
    }

    /// Container type needed by this query; style queries need no size type.
    pub fn type_requirement(&self) -> ContainerRequirement {
        condition_requirement(&self.condition)
    }
}

fn condition_requirement(condition: &ContainerCondition) -> ContainerRequirement {
    match condition {
        ContainerCondition::And(items) | ContainerCondition::Or(items) => items
            .iter()
            .map(condition_requirement)
            .max()
            .unwrap_or(ContainerRequirement::StyleOnly),
        ContainerCondition::Not(inner) => condition_requirement(inner),
        ContainerCondition::StyleQuery { .. } => ContainerRequirement::StyleOnly,
        ContainerCondition::SizeFeature { axis, .. } => match *axis {
            "width" | "inline-size" => ContainerRequirement::InlineSize,
            _ => ContainerRequirement::Size,
        },
    }
}

fn condition_has_style(condition: &ContainerCondition) -> bool {
    match condition {
        ContainerCondition::And(items) | ContainerCondition::Or(items) => {
            items.iter().any(condition_has_style)
        }
        ContainerCondition::Not(inner) => condition_has_style(inner),
        ContainerCondition::StyleQuery { .. } => true,
        ContainerCondition::SizeFeature { .. } => false,
    }
}

fn true_condition() -> ContainerCondition {
    ContainerCondition::And(Vec::new())
}

fn false_condition() -> ContainerCondition {
    ContainerCondition::Or(Vec::new())
}

/// Parse a container query prelude once for repeated evaluation.
pub fn compile_container_query(prelude: &str, limits: &StyleLimits) -> CompiledContainerQuery {
    let trimmed = prelude.trim();
    if trimmed.is_empty() {
        return CompiledContainerQuery {
            name: None,
            condition: false_condition(),
        };
    }
    let (name, condition) = split_name(trimmed);
    let condition = condition.trim();
    let compiled = if condition.is_empty() {
        true_condition()
    } else {
        compile_condition(condition, limits, 0)
    };
    CompiledContainerQuery {
        name: name.map(str::to_string),
        condition: compiled,
    }
}

/// Evaluate a pre-parsed container query against the nearest matching container.
pub fn eval_compiled_container_query<'a>(
    query: &CompiledContainerQuery,
    containers: &[ContainerMetrics],
    lookup: &dyn Fn(&str) -> Option<&'a str>,
    _limits: &StyleLimits,
) -> bool {
    let name = query.name.as_deref();
    let matched = containers
        .iter()
        .find(|c| name.is_none_or(|n| c.name.as_deref() == Some(n)));
    let Some(container) = matched else {
        return false;
    };
    eval_compiled_condition(&query.condition, container, lookup)
}

/// Evaluate a pre-parsed condition against one already-chosen container.
pub fn eval_compiled_container_condition<'a>(
    query: &CompiledContainerQuery,
    container: &ContainerMetrics,
    lookup: &dyn Fn(&str) -> Option<&'a str>,
) -> bool {
    eval_compiled_condition(&query.condition, container, lookup)
}

/// Evaluate a container query prelude against the nearest matching container.
pub fn eval_container_query<'a>(
    prelude: &str,
    containers: &[ContainerMetrics],
    style_lookup: &dyn Fn(&str) -> Option<&'a str>,
    limits: &StyleLimits,
) -> bool {
    let query = compile_container_query(prelude, limits);
    eval_compiled_container_query(&query, containers, style_lookup, limits)
}

fn compile_condition(s: &str, limits: &StyleLimits, depth: u16) -> ContainerCondition {
    let trimmed = s.trim();
    if trimmed.is_empty() || depth >= limits.max_nesting_depth {
        return false_condition();
    }
    let ors = split_keyword(trimmed, "or");
    if ors.len() > 1 {
        let items = ors
            .iter()
            .map(|part| compile_condition(part, limits, depth + 1))
            .collect();
        return ContainerCondition::Or(items);
    }
    let ands = split_keyword(trimmed, "and");
    if ands.len() > 1 {
        let items = ands
            .iter()
            .map(|part| compile_condition(part, limits, depth + 1))
            .collect();
        return ContainerCondition::And(items);
    }
    if let Some(rest) = strip_not(trimmed) {
        let inner = compile_condition(rest, limits, depth + 1);
        return ContainerCondition::Not(Box::new(inner));
    }
    let inner = strip_outer_parens(trimmed);
    let style = style_args(trimmed).or_else(|| inner.and_then(|text| style_args(text.trim())));
    if let Some(args) = style {
        let (name, value) = match args.split_once(':') {
            Some((name, expected)) => (name.trim().to_string(), Some(expected.trim().to_string())),
            None => (args.trim().to_string(), None),
        };
        return ContainerCondition::StyleQuery { name, value };
    }
    let Some(inner) = inner else {
        return false_condition();
    };
    let inner = inner.trim();
    let grouped = inner.starts_with('(')
        || strip_not(inner).is_some()
        || split_keyword(inner, "and").len() > 1
        || split_keyword(inner, "or").len() > 1;
    if grouped {
        return compile_condition(inner, limits, depth + 1);
    }
    compile_size_feature(inner, limits)
}

fn eval_compiled_condition<'a>(
    condition: &ContainerCondition,
    container: &ContainerMetrics,
    lookup: &dyn Fn(&str) -> Option<&'a str>,
) -> bool {
    match condition {
        ContainerCondition::And(items) => items
            .iter()
            .all(|item| eval_compiled_condition(item, container, lookup)),
        ContainerCondition::Or(items) => items
            .iter()
            .any(|item| eval_compiled_condition(item, container, lookup)),
        ContainerCondition::Not(inner) => !eval_compiled_condition(inner, container, lookup),
        ContainerCondition::SizeFeature { axis, op, target } => {
            let actual = match *axis {
                "width" => container.width,
                "height" => container.height,
                "inline-size" => container.inline_size.or(container.width),
                "block-size" => container.block_size.or(container.height),
                _ => None,
            };
            match (actual, *op) {
                (Some(a), "=") => (a - *target).abs() < 0.001,
                (Some(a), ">=") => a >= *target,
                (Some(a), "<=") => a <= *target,
                (Some(a), ">") => a > *target,
                (Some(a), "<") => a < *target,
                _ => false,
            }
        }
        ContainerCondition::StyleQuery { name, value } => match value {
            Some(expected) => {
                lookup(name).is_some_and(|actual| actual.trim().eq_ignore_ascii_case(expected))
            }
            None => lookup(name).is_some(),
        },
    }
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

fn compile_size_feature(inner: &str, limits: &StyleLimits) -> ContainerCondition {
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
        return compile_compare(base, op, value, limits);
    }
    let tokens = range_tokens(inner);
    let [a, op, b] = tokens.as_slice() else {
        return false_condition();
    };
    let Some(op) = static_op(op) else {
        return false_condition();
    };
    ContainerCondition::Or(vec![
        compile_compare(a, op, b, limits),
        compile_compare(b, flip_op(op), a, limits),
    ])
}

fn compile_compare(
    name: &str,
    op: &'static str,
    value: &str,
    limits: &StyleLimits,
) -> ContainerCondition {
    let axis = match name.to_ascii_lowercase().as_str() {
        "width" => "width",
        "height" => "height",
        "inline-size" => "inline-size",
        "block-size" => "block-size",
        _ => return false_condition(),
    };
    let ctx = EvalContext::default();
    let target = match parse_length_or_pct(value.trim(), &ctx, limits) {
        Some(ResolvedLengthPct::Px(px)) => Some(px),
        Some(ResolvedLengthPct::Calc { px, pct: 0.0 }) => Some(px),
        _ => None,
    };
    let Some(target) = target else {
        return false_condition();
    };
    ContainerCondition::SizeFeature { axis, op, target }
}

fn static_op(op: &str) -> Option<&'static str> {
    ["=", ">=", "<=", ">", "<"]
        .into_iter()
        .find(|known| *known == op)
}

fn flip_op(op: &'static str) -> &'static str {
    match op {
        "<" => ">",
        ">" => "<",
        "<=" => ">=",
        ">=" => "<=",
        _ => op,
    }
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

    fn theme_lookup(name: &str) -> Option<&'static str> {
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
        fn none(_: &str) -> Option<&'static str> {
            None
        }
        let eval =
            |prelude, list: &[ContainerMetrics], lookup: &dyn Fn(&str) -> Option<&'static str>| {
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

    #[test]
    fn compiled_query_matches_string_eval() {
        let limits = StyleLimits::default();
        let containers = [ContainerMetrics {
            name: Some("main".into()),
            width: Some(800.0),
            height: Some(600.0),
            ..Default::default()
        }];
        fn lookup(name: &str) -> Option<&'static str> {
            (name == "--x").then_some("1")
        }
        for prelude in [
            "(min-width: 600px)",
            "(400px < width < 900px)",
            "main (min-width: 400px)",
            "side (min-width: 1px)",
            "(height > 500px) and (width < 1000px)",
            "(width < 100px) or (height < 100px)",
            "not (width < 100px)",
            "style(--x: 1)",
            "style(--x: 2)",
            "",
        ] {
            let direct = eval_container_query(prelude, &containers, &lookup, &limits);
            let compiled = compile_container_query(prelude, &limits);
            let via_ast = eval_compiled_container_query(&compiled, &containers, &lookup, &limits);
            assert_eq!(direct, via_ast, "prelude: {prelude}");
        }
        assert!(!compile_container_query("(min-width: 1px)", &limits).has_style_queries());
        assert!(compile_container_query("style(--x: 1)", &limits).has_style_queries());
    }
}
