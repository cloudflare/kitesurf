// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! @keyframes and keyframe stop parsing for animation data models.

use crate::limits::StyleLimits;
use crate::syntax::{parse_stylesheet, AtRule, Rule, Stylesheet};

/// One keyframe stop with its normalized offset and declarations.
#[derive(Clone, Debug, PartialEq)]
pub struct KeyframeStop {
    pub offset: f32,
    pub decls: Vec<(String, String)>,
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
            parse_one_keyframes(src, &sheet, at)
        }
        _ => None,
    });
    rules.collect()
}

fn parse_one_keyframes(src: &str, sheet: &Stylesheet, at: &AtRule) -> Option<KeyframesRule> {
    let name = at.prelude_span.slice(src).trim();
    let name = (!name.is_empty()).then_some(name)?;
    let mut stops = Vec::new();
    for rule in &at.nested_rules {
        let Rule::Style(style) = rule else {
            continue;
        };
        let decls = collect_decls(src, sheet, style.decl_start, style.decl_len);
        let offsets = parse_offsets(style.selector_span.slice(src));
        for offset in offsets {
            stops.push(KeyframeStop {
                offset,
                decls: decls.clone(),
            });
        }
    }
    Some(KeyframesRule {
        name: unquote_name(name).to_owned(),
        stops,
    })
}

fn collect_decls(src: &str, sheet: &Stylesheet, start: u32, len: u32) -> Vec<(String, String)> {
    let start = start as usize;
    let end = start.saturating_add(len as usize).min(sheet.decls.len());
    let Some(decls) = sheet.decls.get(start..end) else {
        return Vec::new();
    };
    decls
        .iter()
        .map(|decl| {
            let name = decl.name_span.slice(src).trim().to_owned();
            let value = decl.value_span.slice(src).trim().to_owned();
            (name, value)
        })
        .collect()
}

fn parse_offsets(selector: &str) -> Vec<f32> {
    selector.split(',').filter_map(parse_offset).collect()
}

fn parse_offset(token: &str) -> Option<f32> {
    let trimmed = token.trim();
    let lower = trimmed.to_ascii_lowercase();
    if let Some(offset) = ["from", "to"].iter().position(|key| *key == lower.as_str()) {
        return Some(offset as f32);
    }
    let percent: f32 = trimmed.strip_suffix('%')?.trim().parse().ok()?;
    let clamped = (percent / 100.0).clamp(0.0, 1.0);
    percent.is_finite().then_some(clamped)
}

fn unquote_name(name: &str) -> &str {
    let trimmed = name.trim();
    let unquoted = trimmed.trim_matches(|c| c == '"' || c == '\'');
    if trimmed.len() >= 2 && unquoted.len() + 2 == trimmed.len() {
        unquoted
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_keyframes_with_lists_and_aliases() {
        let limits = StyleLimits::default();
        let src = "@keyframes spin { from { opacity: 0; } 50%, 75% { opacity: 0.5; } \
                   to { opacity: 1 !important; } } @media screen { .x { color: red; } }";
        let rules = parse_keyframes(src, &limits);
        assert_eq!(rules.len(), 1);
        let keyframes = &rules[0];
        assert_eq!(keyframes.name, "spin");
        assert_eq!(keyframes.stops.len(), 4);
        let offsets: Vec<f32> = keyframes.stops.iter().map(|s| s.offset).collect();
        assert_eq!(offsets, vec![0.0, 0.5, 0.75, 1.0]);
        assert_eq!(
            keyframes.stops[0].decls,
            vec![("opacity".to_string(), "0".to_string())]
        );
        assert_eq!(
            keyframes.stops[3].decls,
            vec![("opacity".to_string(), "1".to_string())]
        );
    }
}
