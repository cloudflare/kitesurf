// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS rule text parsing, classification and serialization helpers.

use crate::state::with_state;

pub(super) fn normalize_css_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut pending_space = false;
    for ch in input.chars() {
        if let Some(q) = quote {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                if pending_space && !out.is_empty() {
                    out.push(' ');
                }
                pending_space = false;
                quote = Some(ch);
                out.push(ch);
            }
            c if c.is_whitespace() => {
                pending_space = !out.is_empty();
            }
            _ => {
                if pending_space && !out.is_empty() {
                    out.push(' ');
                }
                pending_space = false;
                out.push(ch);
            }
        }
    }
    out.trim().to_owned()
}

pub(crate) fn split_top_level_rules(css: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut start = 0usize;
    for (idx, ch) in css.char_indices() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '{' => depth += 1,
            '}' => {
                if depth > 0 {
                    depth -= 1;
                }
                if depth == 0 {
                    let end = idx + ch.len_utf8();
                    let rule = normalize_css_text(&css[start..end]);
                    if !rule.is_empty() {
                        out.push(rule);
                    }
                    start = end;
                }
            }
            ';' if depth == 0 => {
                let end = idx + ch.len_utf8();
                let rule = normalize_css_text(&css[start..end]);
                if !rule.is_empty() {
                    out.push(rule);
                }
                start = end;
            }
            _ => {}
        }
    }
    if start < css.len() {
        let rest = normalize_css_text(&css[start..]);
        if !rest.is_empty() {
            out.push(rest);
        }
    }
    out
}

pub(super) fn rule_body(text: &str) -> &str {
    let Some(open) = text.find('{') else {
        return "";
    };
    let Some(close) = text.rfind('}') else {
        return "";
    };
    if close <= open {
        return "";
    }
    text[open + 1..close].trim()
}

pub(super) fn rule_prelude(text: &str) -> &str {
    match text.find('{') {
        Some(open) => text[..open].trim(),
        None => text.trim(),
    }
}

pub(crate) fn at_keyword(text: &str) -> Option<String> {
    let trimmed = text.trim_start();
    if !trimmed.starts_with('@') {
        return None;
    }
    let rest = &trimmed[1..];
    let end = rest
        .find(|c: char| c.is_whitespace() || c == '{' || c == ';')
        .unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    Some(rest[..end].to_ascii_lowercase())
}

pub(crate) fn after_at_keyword(text: &str) -> &str {
    let trimmed = text.trim_start();
    if !trimmed.starts_with('@') {
        return "";
    }
    let rest = &trimmed[1..];
    let end = rest
        .find(|c: char| c.is_whitespace() || c == '{' || c == ';')
        .unwrap_or(rest.len());
    rest[end..].trim()
}

pub(super) fn at_rule_prelude(text: &str) -> String {
    let prelude = rule_prelude(text);
    if let Some(rest) = prelude.strip_prefix('@') {
        let end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
        rest[end..].trim().to_owned()
    } else {
        prelude.to_owned()
    }
}

pub(crate) fn parse_css_url(input: &str) -> Option<String> {
    let trimmed = input.trim();
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("url(") {
        return None;
    }
    let close = trimmed.rfind(')')?;
    if close <= 4 {
        return None;
    }
    let inner = trimmed[4..close].trim();
    let inner = inner
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| inner.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(inner);
    Some(inner.to_owned())
}
pub(crate) fn import_url(text: &str) -> Option<String> {
    if at_keyword(text).as_deref() != Some("import") {
        return None;
    }
    let rest = after_at_keyword(text).trim_end_matches(';').trim();
    let raw = if let Some(index) = rest.to_ascii_lowercase().find("url(") {
        parse_css_url(&rest[index..])
    } else {
        rest.split_whitespace()
            .next()
            .map(|token| token.trim_matches('"').trim_matches('\'').to_owned())
    }?;
    (!raw.is_empty()).then_some(raw)
}

pub(crate) fn parse_namespace_rule(text: &str) -> Option<(Option<String>, String)> {
    if at_keyword(text).as_deref() != Some("namespace") {
        return None;
    }
    let rest = after_at_keyword(text).trim_end_matches(';').trim();
    if rest.is_empty() {
        return None;
    }
    if rest.to_ascii_lowercase().starts_with("url(") {
        let url = parse_css_url(rest)?;
        Some((None, url))
    } else {
        let mut parts = rest.splitn(2, char::is_whitespace);
        let prefix = parts.next()?.trim().to_owned();
        let url_part = parts.next().unwrap_or("").trim();
        let url = parse_css_url(url_part)?;
        Some((Some(prefix), url))
    }
}

pub(super) fn container_fields(text: &str) -> (String, String) {
    let prelude = at_rule_prelude(text);
    let prelude = prelude.trim();
    if prelude.starts_with('(') {
        (String::new(), prelude.to_owned())
    } else {
        let mut parts = prelude.splitn(2, char::is_whitespace);
        let name = parts.next().unwrap_or("").trim().to_owned();
        let query = parts.next().unwrap_or("").trim().to_owned();
        (name, query)
    }
}

pub(super) fn keyframes_name(text: &str) -> String {
    let prelude = at_rule_prelude(text);
    let trimmed = prelude.trim();
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| {
            trimmed
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
        })
        .unwrap_or(trimmed);
    unquoted.to_owned()
}

pub(super) fn serialize_keyframes_name(name: &str) -> String {
    let needs_quote = name.is_empty()
        || name.eq_ignore_ascii_case("initial")
        || name.eq_ignore_ascii_case("inherit")
        || name.eq_ignore_ascii_case("unset")
        || name.eq_ignore_ascii_case("revert")
        || name.eq_ignore_ascii_case("revert-layer")
        || name.eq_ignore_ascii_case("none")
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if needs_quote {
        format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        name.to_owned()
    }
}

pub(super) fn classify_rule(text: &str, in_keyframes: bool) -> i32 {
    if let Some(keyword) = at_keyword(text) {
        return match keyword.as_str() {
            "media" => 4,
            "supports" => 12,
            "container" => 28,
            "keyframes" | "-webkit-keyframes" => 7,
            "namespace" => 10,
            "font-face" => 5,
            "counter-style" => 11,
            "font-feature-values" => 14,
            "import" => 3,
            _ => 0,
        };
    }
    if in_keyframes {
        8
    } else if text.contains('{') {
        1
    } else {
        0
    }
}

pub(super) fn proto_name_for_type(rule_type: i32) -> &'static str {
    match rule_type {
        1 => "CSSStyleRule",
        3 => "CSSImportRule",
        4 => "CSSMediaRule",
        5 => "CSSFontFaceRule",
        7 => "CSSKeyframesRule",
        8 => "CSSKeyframeRule",
        10 => "CSSNamespaceRule",
        11 => "CSSCounterStyleRule",
        12 => "CSSSupportsRule",
        14 => "CSSFontFeatureValuesRule",
        28 => "CSSContainerRule",
        _ => "CSSRule",
    }
}

pub(super) fn is_valid_css_rule(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Some(keyword) = at_keyword(trimmed) {
        if keyword.is_empty() {
            return false;
        }
        if trimmed.contains('{') {
            return trimmed.ends_with('}') && rule_prelude(trimmed).len() > 1;
        }
        return trimmed.ends_with(';');
    }
    let Some(open) = trimmed.find('{') else {
        return false;
    };
    if !trimmed.ends_with('}') {
        return false;
    }
    let prelude = trimmed[..open].trim();
    if prelude.is_empty() {
        return false;
    }
    with_state(|s| s.page.doc.try_parse_selector_list(prelude).is_ok())
}
