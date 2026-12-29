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
            keyframes.stops[0].decls.as_ref(),
            [("opacity".to_string(), "0".to_string())].as_slice()
        );
        assert_eq!(
            keyframes.stops[3].decls.as_ref(),
            [("opacity".to_string(), "1".to_string())].as_slice()
        );
    }

    #[test]
    fn keeps_many_repeated_keyframe_offsets_and_shares_decls() {
        let limits = StyleLimits::default();
        let count = 4096 + 128;
        let offsets = vec!["0%"; count].join(", ");
        let src = format!("@keyframes dup {{ {offsets} {{ opacity: 0; }} }}");
        let rules = parse_keyframes(&src, &limits);
        assert_eq!(rules.len(), 1);
        let stops = &rules[0].stops;
        assert_eq!(stops.len(), count);
        assert!(stops.iter().all(|stop| stop.offset == 0.0));
        let decls = &stops[0].decls;
        assert!(stops.iter().all(|stop| Arc::ptr_eq(decls, &stop.decls)));
        assert_eq!(
            decls.as_ref(),
            [("opacity".to_string(), "0".to_string())].as_slice()
        );
    }

    #[test]
    fn keyframe_unquote_preserves_escaped_trailing_quote() {
        let limits = StyleLimits::default();
        let rules = parse_keyframes(
            "@keyframes \"\\\"foo\\\"\" { from { opacity: 0; } }",
            &limits,
        );
        assert_eq!(rules[0].name, "\"foo\"");
        let quoted = parse_keyframes("@keyframes \"Arial\" { from { opacity: 0; } }", &limits);
        assert_eq!(quoted[0].name, "Arial");
    }

    #[test]
    fn keyframe_name_is_decoded_and_values_are_stored_closed() {
        let limits = StyleLimits::default();
        let rules = parse_keyframes("@keyframes \"a\\\"b\" { from { opacity: 0; } }", &limits);
        assert_eq!(rules[0].name, "a\"b");
        let closed = parse_keyframes("@keyframes k { from { opacity: \"a; } }", &limits);
        assert_eq!(closed[0].stops[0].decls[0].1, "\"a; } }\"");
        let invalid = parse_keyframes("@keyframes k { from { opacity: calc(1 } }", &limits);
        assert!(invalid[0].stops[0].decls.is_empty());
        let valid = parse_keyframes("@keyframes k { from { opacity: calc(1); } }", &limits);
        assert_eq!(valid[0].stops[0].decls[0].1, "calc(1)");
    }

    #[test]
    fn keyframe_offsets_skip_comment_commas() {
        let limits = StyleLimits::default();
        let rules = parse_keyframes("@keyframes k { 50% /* , */, 75% { opacity: 0; } }", &limits);
        let offsets: Vec<f32> = rules[0].stops.iter().map(|s| s.offset).collect();
        assert_eq!(offsets, vec![0.5, 0.75]);
        let bad = parse_keyframes(
            "@keyframes k { 50% /* , */, bogus { opacity: 0; } }",
            &limits,
        );
        assert!(bad[0].stops.is_empty());
    }

    #[test]
    fn keyframes_reject_out_of_range_spaced_pct_and_invalid_lists() {
        let limits = StyleLimits::default();
        let bad = parse_keyframes(
            "@keyframes k { -10% { opacity: 0; } 150% { opacity: 1; } 50 % { opacity: 0.5; } \
             from, bogus { opacity: 0; } 50% { opacity: 0.25; } }",
            &limits,
        );
        assert_eq!(bad[0].stops.len(), 1);
        assert_eq!(bad[0].stops[0].offset, 0.5);
        assert_eq!(bad[0].stops[0].decls[0].1, "0.25");
    }
}
