// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! @keyframes and keyframe stop parsing for animation data models.

use std::sync::Arc;

use crate::computed::shapes::{split_tokens, Sep};
use crate::limits::StyleLimits;
use crate::properties::ext::syntax::declaration_value;
use crate::syntax::{parse_stylesheet, unescape_css, AtRule, Rule, Stylesheet};

/// One keyframe stop with its normalized offset and declarations.
#[derive(Clone, Debug, PartialEq)]
pub struct KeyframeStop {
    pub offset: f32,
    pub decls: Arc<[(String, String)]>,
}

/// Parsed @keyframes rule.
#[derive(Clone, Debug, PartialEq)]
pub struct KeyframesRule {
    pub name: String,
    pub stops: Vec<KeyframeStop>,
}

/// Parse all @keyframes rules from a stylesheet source.
pub fn parse_keyframes(src: &str, limits: &StyleLimits) -> Vec<KeyframesRule> {
    let sheet = parse_stylesheet(src, limits);
    let rules = sheet.rules.iter().filter_map(|rule| match rule {
        Rule::At(at) if at.name_span.slice(src).eq_ignore_ascii_case("@keyframes") => {
            parse_one_keyframes(src, &sheet, at, limits)
        }
        _ => None,
    });
    rules.collect()
}

fn parse_one_keyframes(
    src: &str,
    sheet: &Stylesheet,
    at: &AtRule,
    limits: &StyleLimits,
) -> Option<KeyframesRule> {
    let name = at.prelude_span.slice(src).trim();
    let name = (!name.is_empty()).then_some(name)?;
    let mut stops = Vec::new();
    for rule in &at.nested_rules {
        let Rule::Style(style) = rule else {
            continue;
        };
        let decls = collect_decls(src, sheet, style.decl_start, style.decl_len, limits);
        let offsets = parse_offsets(style.selector_span.slice(src), limits);
        for offset in offsets {
            stops.push(KeyframeStop {
                offset,
                decls: Arc::clone(&decls),
            });
        }
    }
    Some(KeyframesRule {
        name: unescape_css(unquote_name(name)).into_owned(),
        stops,
    })
}

fn collect_decls(
    src: &str,
    sheet: &Stylesheet,
    start: u32,
    len: u32,
    limits: &StyleLimits,
) -> Arc<[(String, String)]> {
    let start = start as usize;
    let end = start.saturating_add(len as usize).min(sheet.decls.len());
    let raw = sheet.decls.get(start..end).unwrap_or(&[]);
    let decls: Vec<(String, String)> = raw
        .iter()
        .filter_map(|decl| {
            let name = decl.name_span.slice(src).trim().to_owned();
            let value = declaration_value(decl.value_span.slice(src).trim(), limits)?;
            Some((name, value.into_owned()))
        })
        .collect();
    Arc::from(decls)
}

fn parse_offsets(selector: &str, limits: &StyleLimits) -> Vec<f32> {
    let cleaned = crate::conditional::strip_comments(selector);
    let Some(parts) = split_tokens(&cleaned, Sep::Comma, limits, false) else {
        return Vec::new();
    };
    parts
        .iter()
        .map(|token| parse_offset(token))
        .collect::<Option<Vec<f32>>>()
        .unwrap_or_default()
}

fn parse_offset(token: &str) -> Option<f32> {
    let trimmed = token.trim();
    let lower = trimmed.to_ascii_lowercase();
    if let Some(offset) = ["from", "to"].iter().position(|key| *key == lower.as_str()) {
        return Some(offset as f32);
    }
    let number = trimmed.strip_suffix('%')?;
    if number.bytes().any(|b| b.is_ascii_whitespace()) {
        return None;
    }
    let percent: f32 = number.parse().ok()?;
    (percent.is_finite() && (0.0..=100.0).contains(&percent)).then_some(percent / 100.0)
}

fn unquote_name(name: &str) -> &str {
    let trimmed = name.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0] == bytes[bytes.len() - 1] && matches!(bytes[0], b'"' | b'\'') {
        trimmed.get(1..bytes.len() - 1).unwrap_or(trimmed)
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests;
