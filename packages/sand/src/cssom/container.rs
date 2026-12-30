// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! @container size and style query evaluation with depth bounds.

use std::borrow::Cow;

use crate::conditional::{
    chain_part, cmp_op, combination_parts, feature_bound, flip_op, parse_range_op, parse_ratio,
    range_tokens, split_top_level_keyword, strip_outer_parens, take_word,
};
use crate::limits::StyleLimits;
use crate::syntax::tokenizer::with_tokens;
use crate::syntax::{unescape_css, TokenKind};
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
    And(Box<[ContainerCondition]>),
    Or(Box<[ContainerCondition]>),
    Not(Box<ContainerCondition>),
    SizeFeature {
        axis: &'static str,
        op: &'static str,
        target: f32,
    },
    StyleQuery {
        name: Box<str>,
        value: Option<Box<str>>,
    },
    StateFeature(bool),
    AnchoredFeature(bool),
}

/// A pre-parsed container query prelude.
#[derive(Clone, Debug)]
pub struct CompiledContainerQuery {
    pub name: Option<Box<str>>,
    pub condition: Box<ContainerCondition>,
    /// Enclosing `@container` entry, or `None` at the outermost level.
    pub parent: Option<u32>,
}

/// Smallest container type a query's features need, as capability bits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContainerRequirement(u8);

impl ContainerRequirement {
    pub const STYLE_ONLY: Self = Self(0);
    pub const INLINE_SIZE: Self = Self(1);
    pub const SIZE: Self = Self(3);
    pub const SCROLL_STATE: Self = Self(4);
    pub const ANCHORED: Self = Self(8);

    pub fn bits(self) -> u8 {
        self.0
    }

    pub fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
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
            .fold(ContainerRequirement::STYLE_ONLY, |a, b| a.union(b)),
        ContainerCondition::Not(inner) => condition_requirement(inner),
        ContainerCondition::StyleQuery { .. } => ContainerRequirement::STYLE_ONLY,
        ContainerCondition::StateFeature(_) => ContainerRequirement::SCROLL_STATE,
        ContainerCondition::AnchoredFeature(_) => ContainerRequirement::ANCHORED,
        ContainerCondition::SizeFeature { axis, .. } => match *axis {
            "width" | "inline-size" => ContainerRequirement::INLINE_SIZE,
            _ => ContainerRequirement::SIZE,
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
        ContainerCondition::SizeFeature { .. }
        | ContainerCondition::StateFeature(_)
        | ContainerCondition::AnchoredFeature(_) => false,
    }
}

fn false_condition() -> ContainerCondition {
    ContainerCondition::Or(Vec::new().into_boxed_slice())
}

/// Parse a container query prelude once for repeated evaluation.
pub fn compile_container_query(prelude: &str, limits: &StyleLimits) -> CompiledContainerQuery {
    let prelude = crate::syntax::normalize_value(prelude);
    let trimmed = prelude.trim();
    if trimmed.is_empty() {
        return CompiledContainerQuery {
            name: None,
            condition: Box::new(false_condition()),
            parent: None,
        };
    }
    let (name, condition) = split_name(trimmed);
    let compiled = compile_condition(condition.trim(), limits, 0, ConditionMode::Container)
        .unwrap_or_else(false_condition);
    CompiledContainerQuery {
        name: name.map(|name| Box::<str>::from(name.as_ref())),
        condition: Box::new(compiled),
        parent: None,
    }
}

/// Evaluate a pre-parsed container query against the nearest matching container.
pub fn eval_compiled_container_query<'a>(
    query: &CompiledContainerQuery,
    containers: &[ContainerMetrics],
    lookup: &dyn Fn(&str) -> Option<&'a str>,
) -> bool {
    let name = query.name.as_deref();
    let matched = containers
        .iter()
        .find(|c| name.is_none_or(|n| c.name.as_deref() == Some(n)));
    let Some(container) = matched else {
        return false;
    };
    eval_compiled_condition(&query.condition, container, lookup) == Some(true)
}

/// Evaluate a pre-parsed condition against one already-chosen container.
pub fn eval_compiled_container_condition<'a>(
    query: &CompiledContainerQuery,
    container: &ContainerMetrics,
    lookup: &dyn Fn(&str) -> Option<&'a str>,
) -> bool {
    eval_compiled_condition(&query.condition, container, lookup) == Some(true)
}

/// Evaluate a container query prelude against the nearest matching container.
pub fn eval_container_query<'a>(
    prelude: &str,
    containers: &[ContainerMetrics],
    style_lookup: &dyn Fn(&str) -> Option<&'a str>,
    limits: &StyleLimits,
) -> bool {
    let query = compile_container_query(prelude, limits);
    eval_compiled_container_query(&query, containers, style_lookup)
}

type ConditionJoinFn = fn(Box<[ContainerCondition]>) -> ContainerCondition;

#[derive(Clone, Copy, Eq, PartialEq)]
enum ConditionMode {
    Container,
    Style,
}

/// `None` when any part is unknown: Chrome then selects no container at all.
fn compile_condition(
    s: &str,
    limits: &StyleLimits,
    depth: u16,
    mode: ConditionMode,
) -> Option<ContainerCondition> {
    let trimmed = s.trim();
    if trimmed.is_empty() || depth >= limits.max_nesting_depth {
        return None;
    }
    if let Some(combined) = combination_parts(trimmed) {
        let (parts, any) = combined?;
        let join: ConditionJoinFn = if any {
            ContainerCondition::Or
        } else {
            ContainerCondition::And
        };
        return compile_join(parts, limits, depth, join, mode);
    }
    if let Some(rest) = take_word(trimmed, "not").map(str::trim_start) {
        let inner = compile_condition(rest, limits, depth + 1, mode)?;
        return Some(ContainerCondition::Not(Box::new(inner)));
    }
    let here = limits.reduced_by(depth);
    let inner = strip_outer_parens(trimmed, here.max_nesting_depth);
    if mode == ConditionMode::Style {
        let feature = inner.map(str::trim).unwrap_or(trimmed);
        if feature.starts_with("--") {
            return compile_style_feature(feature);
        }
        if is_grouped_condition(feature) {
            return compile_condition(feature, limits, depth + 1, mode);
        }
        return None;
    }
    let style = style_args(trimmed, here.max_nesting_depth)
        .or_else(|| inner.and_then(|text| style_args(text.trim(), here.max_nesting_depth)));
    if let Some(args) = style {
        return compile_condition(args, limits, depth + 1, ConditionMode::Style);
    }
    let state = scroll_state_args(trimmed, here.max_nesting_depth)
        .or_else(|| inner.and_then(|text| scroll_state_args(text.trim(), here.max_nesting_depth)));
    if let Some(args) = state {
        return compile_state_feature(args);
    }
    let anchored = anchored_args(trimmed, here.max_nesting_depth)
        .or_else(|| inner.and_then(|text| anchored_args(text.trim(), here.max_nesting_depth)));
    if let Some(args) = anchored {
        return compile_anchored_feature(args);
    }
    let inner = inner?.trim();
    if is_grouped_condition(inner) {
        return compile_condition(inner, limits, depth + 1, mode);
    }
    compile_size_feature(inner, &here)
}

#[inline(never)]
fn compile_join(
    parts: Vec<&str>,
    limits: &StyleLimits,
    depth: u16,
    join: fn(Box<[ContainerCondition]>) -> ContainerCondition,
    mode: ConditionMode,
) -> Option<ContainerCondition> {
    #[cfg(test)]
    crate::test_support::bump_work(parts.len());
    let compiled = parts
        .iter()
        .map(|part| {
            chain_part(part).and_then(|part| compile_condition(part, limits, depth + 1, mode))
        })
        .collect::<Vec<_>>();
    let items = compiled
        .into_iter()
        .collect::<Option<Vec<_>>>()?
        .into_boxed_slice();
    Some(join(items))
}

#[inline(never)]
fn compile_style_feature(args: &str) -> Option<ContainerCondition> {
    // Chrome queries custom properties only; any other feature is unknown.
    if !args.trim_start().starts_with("--") {
        return None;
    }
    let (name, value) = match args.split_once(':') {
        Some((name, expected)) => (
            Box::<str>::from(unescape_css(name.trim())),
            Some(Box::<str>::from(expected.trim())),
        ),
        None => (Box::<str>::from(unescape_css(args.trim())), None),
    };
    Some(ContainerCondition::StyleQuery { name, value })
}

#[inline(never)]
fn is_grouped_condition(inner: &str) -> bool {
    if inner.starts_with('(') || take_word(inner, "not").is_some() {
        return true;
    }
    ["and", "or"]
        .iter()
        .any(|keyword| split_top_level_keyword(inner, keyword).len() > 1)
}

fn eval_compiled_condition<'a>(
    condition: &ContainerCondition,
    container: &ContainerMetrics,
    lookup: &dyn Fn(&str) -> Option<&'a str>,
) -> Option<bool> {
    match condition {
        ContainerCondition::And(items) | ContainerCondition::Or(items) => {
            let any = matches!(condition, ContainerCondition::Or(_));
            let mut result = Some(!any);
            for item in items {
                result = combine(
                    result,
                    eval_compiled_condition(item, container, lookup),
                    any,
                );
            }
            result
        }
        ContainerCondition::Not(inner) => {
            eval_compiled_condition(inner, container, lookup).map(|value| !value)
        }
        ContainerCondition::SizeFeature { axis, op, target } => {
            axis_actual(container, axis).map(|actual| cmp_op(actual, op, *target))
        }
        ContainerCondition::StateFeature(matched)
        | ContainerCondition::AnchoredFeature(matched) => Some(*matched),
        ContainerCondition::StyleQuery { name, value } => Some(match value {
            Some(expected) => {
                if crate::cascade::rule_index::contains_substitution(expected) {
                    let query_lookup = |lookup_name: &str| lookup(lookup_name.trim());
                    let Ok(substituted) = crate::values::var::substitute_vars(
                        expected,
                        &query_lookup,
                        &StyleLimits::default(),
                    ) else {
                        return Some(false);
                    };
                    lookup(name).is_some_and(|actual| style_values_equal(actual, &substituted))
                } else {
                    lookup(name).is_some_and(|actual| style_values_equal(actual, expected))
                }
            }
            None => lookup(name).is_some(),
        }),
    }
}

fn css_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0c)
}

fn trim_css_space(text: &str) -> &str {
    let bytes = text.as_bytes();
    let mut start = 0usize;
    let mut end = bytes.len();
    while start < end && css_space(bytes[start]) {
        start += 1;
    }
    while end > start && css_space(bytes[end - 1]) {
        end -= 1;
    }
    text.get(start..end).unwrap_or("")
}

/// Compare style query values case-sensitively, folding CSS whitespace runs.
fn style_values_equal(actual: &str, expected: &str) -> bool {
    let actual = trim_css_space(actual).as_bytes();
    let expected = trim_css_space(expected).as_bytes();
    let (mut i, mut j) = (0usize, 0usize);
    while i < actual.len() && j < expected.len() {
        if css_space(actual[i]) || css_space(expected[j]) {
            if !(css_space(actual[i]) && css_space(expected[j])) {
                return false;
            }
            while i < actual.len() && css_space(actual[i]) {
                i += 1;
            }
            while j < expected.len() && css_space(expected[j]) {
                j += 1;
            }
            continue;
        }
        if actual[i] != expected[j] {
            return false;
        }
        i += 1;
        j += 1;
    }
    i == actual.len() && j == expected.len()
}

// Kleene and/or: an unknown combines with a deciding value, else stays unknown.
fn combine(a: Option<bool>, b: Option<bool>, any: bool) -> Option<bool> {
    match (a, b, any) {
        (Some(true), _, true) | (_, Some(true), true) => Some(true),
        (Some(false), _, false) | (_, Some(false), false) => Some(false),
        (Some(x), Some(y), _) => Some(if any { x || y } else { x && y }),
        _ => None,
    }
}

fn axis_actual(container: &ContainerMetrics, axis: &str) -> Option<f32> {
    let width = container.width.or(container.inline_size);
    let height = container.height.or(container.block_size);
    match axis {
        "width" => width,
        "height" => height,
        "inline-size" => container.inline_size.or(container.width),
        "block-size" => container.block_size.or(container.height),
        "aspect-ratio" => {
            let height = height?;
            Some(if height == 0.0 { 0.0 } else { width? / height })
        }
        "orientation" => Some(if width? > height? { 1.0 } else { 0.0 }),
        _ => None,
    }
}

fn split_name(s: &str) -> (Option<Cow<'_, str>>, &str) {
    let found = with_tokens(s, &StyleLimits::default(), |tokens| {
        let first = tokens
            .iter()
            .find(|token| token.kind != TokenKind::Whitespace)?;
        if first.kind != TokenKind::Ident {
            return None;
        }
        let raw = first.span.slice(s);
        let end = (first.span.end as usize).min(s.len());
        Some((unescape_css(raw), end))
    });
    let Some((name, end)) = found else {
        return (None, s);
    };
    let keyword = ["not", "and", "or", "style", "none"]
        .iter()
        .any(|word| crate::ascii::eq_ci(&name, word));
    if keyword {
        return (None, s);
    }
    (Some(name), s.get(end..).unwrap_or(""))
}

fn style_args(s: &str, max_depth: u16) -> Option<&str> {
    function_args(s, "style", max_depth)
}

fn scroll_state_args(s: &str, max_depth: u16) -> Option<&str> {
    function_args(s, "scroll-state", max_depth)
}

fn anchored_args(s: &str, max_depth: u16) -> Option<&str> {
    function_args(s, "anchored", max_depth)
}

fn function_args<'a>(s: &'a str, name: &str, max_depth: u16) -> Option<&'a str> {
    let (head, rest) = s.split_at_checked(name.len())?;
    if !crate::ascii::eq_ci(head, name) {
        return None;
    }
    strip_outer_parens(rest, max_depth)
}

#[inline(never)]
fn compile_state_feature(args: &str) -> Option<ContainerCondition> {
    let (name, value) = match args.split_once(':') {
        Some((name, value)) => (name.trim(), Some(value.trim())),
        None => (args.trim(), None),
    };
    let values = state_feature_values(name)?;
    let matched = match value {
        Some(value) if values.iter().any(|item| crate::ascii::eq_ci(item, value)) => {
            crate::ascii::eq_ci(value, "none")
        }
        Some(_) => return None,
        None => false,
    };
    Some(ContainerCondition::StateFeature(matched))
}

#[inline(never)]
fn compile_anchored_feature(args: &str) -> Option<ContainerCondition> {
    let (name, value) = args.split_once(':')?;
    if !crate::ascii::eq_ci(name.trim(), "fallback") {
        return None;
    }
    let value = value.trim();
    const FALLBACKS: &[&str] = &["none", "flip-block", "flip-inline", "flip-start"];
    if !FALLBACKS
        .iter()
        .any(|item| crate::ascii::eq_ci(item, value))
    {
        return None;
    }
    Some(ContainerCondition::AnchoredFeature(crate::ascii::eq_ci(
        value, "none",
    )))
}

fn state_feature_values(name: &str) -> Option<&'static [&'static str]> {
    const SIDES: &[&str] = &[
        "none",
        "top",
        "right",
        "bottom",
        "left",
        "block-start",
        "inline-start",
        "block-end",
        "inline-end",
    ];
    const AXES: &[&str] = &[
        "none",
        "top",
        "right",
        "bottom",
        "left",
        "block-start",
        "inline-start",
        "block-end",
        "inline-end",
        "x",
        "y",
        "block",
        "inline",
    ];
    if crate::ascii::eq_ci(name, "stuck") {
        return Some(SIDES);
    }
    if crate::ascii::eq_ci(name, "snapped") {
        return Some(&["none", "x", "y", "block", "inline"]);
    }
    if crate::ascii::eq_ci(name, "scrollable") || crate::ascii::eq_ci(name, "scrolled") {
        return Some(AXES);
    }
    None
}

#[inline(never)]
fn compile_size_feature(inner: &str, limits: &StyleLimits) -> Option<ContainerCondition> {
    if let Some((name, value)) = inner.split_once(':') {
        let (base, op) = feature_bound(name.trim());
        return compile_compare(base, op, value.trim(), limits);
    }
    let tokens = range_tokens(inner);
    match tokens.as_slice() {
        [name] => bare_feature(name),
        [a, op, b] => {
            let op = parse_range_op(op)?;
            if axis_name(a).is_some() {
                compile_compare(a, op, b, limits)
            } else if axis_name(b).is_some() {
                compile_compare(b, flip_op(op), a, limits)
            } else {
                None
            }
        }
        [low, op1, name, op2, high] => {
            let (op1, op2) = (parse_range_op(op1)?, parse_range_op(op2)?);
            let ascending = matches!(op1, "<" | "<=") && matches!(op2, "<" | "<=");
            let descending = matches!(op1, ">" | ">=") && matches!(op2, ">" | ">=");
            if !ascending && !descending {
                return None;
            }
            let low = compile_compare(name, flip_op(op1), low, limits)?;
            let high = compile_compare(name, op2, high, limits)?;
            Some(ContainerCondition::And(Box::new([low, high])))
        }
        _ => None,
    }
}

fn axis_name(name: &str) -> Option<&'static str> {
    [
        "width",
        "height",
        "inline-size",
        "block-size",
        "aspect-ratio",
        "orientation",
    ]
    .into_iter()
    .find(|axis| name.eq_ignore_ascii_case(axis))
}

fn bare_feature(name: &str) -> Option<ContainerCondition> {
    let axis = axis_name(name)?;
    let op = if axis == "orientation" { ">=" } else { "!=" };
    Some(ContainerCondition::SizeFeature {
        axis,
        op,
        target: 0.0,
    })
}

#[inline(never)]
fn compile_compare(
    name: &str,
    op: &'static str,
    value: &str,
    limits: &StyleLimits,
) -> Option<ContainerCondition> {
    let axis = axis_name(name)?;
    let value = value.trim();
    let target = match axis {
        "orientation" if op == "=" && crate::ascii::eq_ci(value, "landscape") => Some(1.0),
        "orientation" if op == "=" && crate::ascii::eq_ci(value, "portrait") => Some(0.0),
        "orientation" => None,
        "aspect-ratio" => parse_ratio(value),
        _ => {
            let ctx = EvalContext::default();
            match parse_length_or_pct(value, &ctx, limits) {
                Some(ResolvedLengthPct::Px(px)) => Some(px),
                Some(ResolvedLengthPct::Calc { px, pct: 0.0 }) => Some(px),
                _ => None,
            }
        }
    };
    let target = target?;
    Some(ContainerCondition::SizeFeature { axis, op, target })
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
        assert!(eval(
            "style(not (--theme: light))",
            &containers,
            &theme_lookup
        ));
        assert!(!eval(
            "style(not (--theme: dark))",
            &containers,
            &theme_lookup
        ));
        assert!(eval("style((--theme: dark))", &containers, &theme_lookup));
        assert!(!eval(
            "style((--theme: dark) and (--theme: light))",
            &containers,
            &theme_lookup
        ));
        assert!(eval(
            "style((--theme: dark) and (--theme: dark))",
            &containers,
            &theme_lookup
        ));
        assert!(eval(
            "style((--theme: light) or (--theme: dark))",
            &containers,
            &theme_lookup
        ));
        let lookup = |name: &str| match name {
            "--a" => Some("1"),
            "--b" => Some("2"),
            "--m" => Some("Dark"),
            "--sp" => Some("a  b"),
            "--q" => Some("var(--m)"),
            _ => None,
        };
        assert!(eval("style((--a: 1) and (--b: 2))", &containers, &lookup));
        assert!(eval("style((--a: 9) or (--b: 2))", &containers, &lookup));
        assert!(!eval("style(--m: dark)", &containers, &lookup));
        assert!(eval("style(--m: Dark)", &containers, &lookup));
        assert!(eval("style(--sp: a b)", &containers, &lookup));
        assert!(!eval("style(--sp: ab)", &containers, &lookup));
        assert!(eval("style(--m: var(--q))", &containers, &lookup));
        assert!(!eval("style(--m: var(--missing))", &containers, &lookup));
        assert!(!eval("(min-width: 1px)", &[], &theme_lookup));
        assert!(eval("(width)", &containers, &none));
        assert!(eval("((width))", &containers, &none));
        assert!(!eval("(not (width))", &containers, &none));
        assert!(eval("(aspect-ratio > 0)", &containers, &none));
        assert!(!eval("(aspect-ratio > 2)", &containers, &none));
        assert!(eval("(orientation: landscape)", &containers, &none));
        assert!(eval("(height) and (inline-size)", &containers, &none));
        assert!(!eval("scroll-state(stuck: top)", &containers, &none));
        assert!(eval("not scroll-state(stuck: top)", &containers, &none));
        assert!(eval("scroll-state(stuck: none)", &containers, &none));
        assert!(eval("scroll-state(snapped: none)", &containers, &none));
        assert!(eval("scroll-state(scrollable: none)", &containers, &none));
        assert!(eval("(scroll-state(stuck: none))", &containers, &none));
        assert!(!eval("scroll-state(stuck)", &containers, &none));
        assert!(!eval("scroll-state(stuck: bogus)", &containers, &none));
        assert!(!eval("not scroll-state(stuck: bogus)", &containers, &none));
        assert!(eval("anchored(fallback: none)", &containers, &none));
        assert!(!eval("anchored(fallback: flip-block)", &containers, &none));
        assert!(!eval("anchored(fallback: flip-inline)", &containers, &none));
        assert!(eval(
            "not anchored(fallback: flip-block)",
            &containers,
            &none
        ));
        assert!(!eval("anchored(fallback: bogus)", &containers, &none));
        assert!(!eval("not anchored(fallback: bogus)", &containers, &none));
        assert!(!eval("anchored()", &containers, &none));
        assert_eq!(
            compile_container_query("anchored(fallback: flip-block)", &limits)
                .type_requirement()
                .bits(),
            8
        );
        assert_eq!(
            compile_container_query(
                "(min-width: 1px) and anchored(fallback: flip-block)",
                &limits
            )
            .type_requirement()
            .bits(),
            9
        );
        assert!(!eval(
            "not scroll-state(overflowing: top)",
            &containers,
            &none
        ));
        assert_eq!(
            compile_container_query("(min-width: 1px) and scroll-state(stuck: top)", &limits)
                .type_requirement()
                .bits(),
            5
        );
        assert_eq!(
            compile_container_query("(height > 1px) and scroll-state(stuck: top)", &limits)
                .type_requirement()
                .bits(),
            7
        );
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
            let via_ast = eval_compiled_container_query(&compiled, &containers, &lookup);
            assert_eq!(direct, via_ast, "prelude: {prelude}");
        }
        assert!(!compile_container_query("(min-width: 1px)", &limits).has_style_queries());
        assert!(compile_container_query("style(--x: 1)", &limits).has_style_queries());
    }

    #[test]
    fn container_condition_depth_reduces_calc_limits() {
        let limits = StyleLimits {
            max_nesting_depth: 8,
            ..StyleLimits::default()
        };
        let containers = [ContainerMetrics {
            width: Some(800.0),
            height: Some(600.0),
            ..Default::default()
        }];
        fn none(_: &str) -> Option<&'static str> {
            None
        }
        let eval = |prelude: &str, limits: &StyleLimits| {
            eval_container_query(prelude, &containers, &none, limits)
        };
        let leaf = "(width > calc(calc(1px)))";
        assert!(eval(leaf, &limits));
        let wrap = |leaf: &str| format!("{}{leaf}{}", "(".repeat(6), ")".repeat(6));
        let deep = wrap(leaf);
        assert!(!eval(&deep, &limits));
        assert!(eval(&wrap("(width > 1px)"), &limits));
        let ordinary = "(width > calc(100px + 1px)) and ((height > 100px) or (width < 100px))";
        assert!(eval(ordinary, &StyleLimits::default()));
        let compiled = compile_container_query(ordinary, &StyleLimits::default());
        assert!(eval_compiled_container_query(&compiled, &containers, &none));
    }

    #[test]
    fn deep_container_conditions_evaluate_after_compile_bounds_depth() {
        let limits = StyleLimits::default();
        let containers = [ContainerMetrics {
            width: Some(500.0),
            ..Default::default()
        }];
        fn none(_: &str) -> Option<&'static str> {
            None
        }
        let prelude = format!("{}(100px < width)", "not ".repeat(255));
        let compiled = compile_container_query(&prelude, &limits);
        assert!(!eval_compiled_container_query(
            &compiled,
            &containers,
            &none
        ));
        let raised = StyleLimits {
            max_nesting_depth: 512,
            ..StyleLimits::default()
        };
        let prelude = format!("{}(width > 100px)", "not ".repeat(258));
        let compiled = compile_container_query(&prelude, &raised);
        assert!(eval_compiled_container_query(&compiled, &containers, &none));
    }

    #[test]
    fn container_three_part_ranges_need_one_direction() {
        let limits = StyleLimits::default();
        let containers = [ContainerMetrics {
            width: Some(800.0),
            ..Default::default()
        }];
        fn none(_: &str) -> Option<&'static str> {
            None
        }
        let eval = |prelude| eval_container_query(prelude, &containers, &none, &limits);
        assert!(eval("(400px <= width <= 1000px)"));
        assert!(!eval("(400px < width > 100px)"));
        assert!(!eval("(1000px <= width <= 400px)"));
    }

    #[test]
    fn container_unknown_features_and_axes_stay_unknown_under_not() {
        let limits = StyleLimits::default();
        let inline_only = [ContainerMetrics {
            width: Some(800.0),
            inline_size: Some(800.0),
            ..Default::default()
        }];
        fn none(_: &str) -> Option<&'static str> {
            None
        }
        let eval = |prelude| eval_container_query(prelude, &inline_only, &none, &limits);
        assert!(!eval("not (unknown-feature: 1px)"));
        assert!(!eval("not (height > 100px)"));
        assert!(eval("not (min-width: 900px)"));
        assert!(eval("(inline-size)"));
        assert!(!eval("(height)"));
        assert!(!eval("(aspect-ratio > 0)"));
        assert!(!eval("(orientation)"));
    }

    #[test]
    fn container_rejects_mixed_joins_and_bare_not_operands() {
        let limits = StyleLimits::default();
        let containers = [ContainerMetrics {
            width: Some(800.0),
            height: Some(600.0),
            ..Default::default()
        }];
        fn none(_: &str) -> Option<&'static str> {
            None
        }
        let eval = |prelude| eval_container_query(prelude, &containers, &none, &limits);
        assert!(!eval(
            "(min-width: 1px) and (height > 1px) or (width > 1px)"
        ));
        assert!(!eval("(width > 1px) and not (height > 1px)"));
        assert!(eval("(min-width: 1px) and (height > 1px)"));
    }

    #[test]
    fn container_prelude_ignores_comments() {
        let limits = StyleLimits::default();
        let containers = [ContainerMetrics {
            width: Some(800.0),
            ..Default::default()
        }];
        fn none(_: &str) -> Option<&'static str> {
            None
        }
        assert!(eval_container_query(
            "/*c*/ (min-width: 400px)",
            &containers,
            &none,
            &limits
        ));
        assert!(!eval_container_query(
            "/*c*/ (max-width: 300px)",
            &containers,
            &none,
            &limits
        ));
        let set = |name: &str| (name == "--c").then_some("1");
        for (prelude, expected) in [
            ("((\\77 idth))", true),
            ("(style(--c) and (width > 1px))", true),
            ("(style(--c) and (width < 1px))", false),
            ("style(color: red)", false),
            ("not style(color: red)", false),
            ("not (style(color: red))", false),
            ("not style(--d)", true),
            ("(width > 1px) and(width > 1px)", false),
        ] {
            let got = eval_container_query(prelude, &containers, &set, &limits);
            assert_eq!(got, expected, "{prelude}");
        }
    }

    #[test]
    fn invalid_container_conditions_are_false() {
        let limits = StyleLimits::default();
        let containers = [ContainerMetrics {
            name: Some("box".into()),
            width: Some(800.0),
            ..Default::default()
        }];
        fn none(_: &str) -> Option<&'static str> {
            None
        }
        assert!(!eval_container_query(
            "not invalid",
            &containers,
            &none,
            &limits
        ));
        assert!(!eval_container_query("box", &containers, &none, &limits));
        // One unknown part makes the query match nothing, whatever it is joined with.
        for part in [
            "(foo)",
            "foo(1)",
            "style(color: red)",
            "(min-width: zz)",
            "(not (foo))",
        ] {
            let query = format!("(min-width: 1px) or {part}");
            assert!(
                !eval_container_query(&query, &containers, &none, &limits),
                "{query}"
            );
        }
        let unset = "style(--a) or (min-width: 1px)";
        assert!(eval_container_query(unset, &containers, &none, &limits));
        assert!(eval_container_query(
            "not (min-width: 900px)",
            &containers,
            &none,
            &limits
        ));
    }
}
