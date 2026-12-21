// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Legacy vendor pseudo-element compat rewrites applied before Stylo parses CSS.

const THUMB_PSEUDOS: [&str; 2] = ["::-webkit-slider-thumb", "::-moz-range-thumb"];

/// Returns `None` when the sheet needs no rewrite, otherwise the original CSS with
/// synthesized `accent-color` rules appended.
pub fn rewrite_legacy_widget_pseudo_rules(css: &str) -> Option<String> {
    if !THUMB_PSEUDOS.iter().any(|pseudo| css.contains(pseudo)) {
        return None;
    }
    let mut extra = String::new();
    let bytes = css.as_bytes();
    let mut seg_start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                let selector = css[seg_start..i].trim();
                if selector.starts_with('@') {
                    seg_start = i + 1;
                    i += 1;
                    continue;
                }
                let body_start = i + 1;
                let Some(rel_end) = css[body_start..].find('}') else {
                    break;
                };
                let body = &css[body_start..body_start + rel_end];
                process_rule(selector, body, &mut extra);
                i = body_start + rel_end + 1;
                seg_start = i;
            }
            b'}' => {
                seg_start = i + 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    if extra.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(css.len() + extra.len());
    out.push_str(css);
    out.push_str(&extra);
    Some(out)
}

fn process_rule(selector_list: &str, body: &str, extra: &mut String) {
    let mut stripped: Vec<String> = Vec::new();
    for sel in selector_list.split(',') {
        let sel = sel.trim();
        for pseudo in THUMB_PSEUDOS {
            if let Some(pos) = sel.find(pseudo) {
                let mut s = String::with_capacity(sel.len());
                s.push_str(&sel[..pos]);
                s.push_str(&sel[pos + pseudo.len()..]);
                let s = s.trim();
                if !s.is_empty() {
                    stripped.push(s.to_string());
                }
                break;
            }
        }
    }
    if stripped.is_empty() {
        return;
    }
    let Some(color) = extract_background_color(body) else {
        return;
    };
    extra.push('\n');
    extra.push_str(&stripped.join(", "));
    extra.push_str(" { accent-color: ");
    extra.push_str(color);
    extra.push_str("; }");
}

/// Pull a usable color out of a thumb rule body.
fn extract_background_color(body: &str) -> Option<&str> {
    let mut shorthand: Option<&str> = None;
    for decl in body.split(';') {
        let Some((prop, value)) = decl.split_once(':') else {
            continue;
        };
        let prop = prop.trim();
        let value = value.trim().trim_end_matches("!important").trim();
        if value.is_empty() {
            continue;
        }
        if prop.eq_ignore_ascii_case("background-color") {
            return Some(value);
        }
        if prop.eq_ignore_ascii_case("background")
            && !value.contains("url(")
            && !value.contains("gradient")
            && !value.contains(' ')
        {
            shorthand = Some(value);
        }
    }
    shorthand
}
