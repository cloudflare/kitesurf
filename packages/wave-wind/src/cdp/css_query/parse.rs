// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS style sheet tokenization, parsing and selector specificity.

use super::super::dispatch::opt_str;
use super::super::json::{CdpResult, Json, json_obj};

pub(crate) fn cdp_parse_style_sheet(
    _engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let text = opt_str(params, "text").unwrap_or("");
    let rules = parse_stylesheet_rules(text);
    let sheet = json_obj(vec![("rules", Json::Array(rules))]);
    Ok(json_obj(vec![("sheet", sheet)]))
}

enum PreludeEnd {
    Block(usize),
    Statement(usize),
    Eof,
}

fn parse_stylesheet_rules(text: &str) -> Vec<Json> {
    let bytes = text.as_bytes();
    let line_starts = compute_line_starts(text);
    let mut rules = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        skip_ws_and_comments(text, &mut i);
        if i >= bytes.len() {
            break;
        }
        let start = i;
        match scan_prelude_end(text, start) {
            PreludeEnd::Eof => break,
            PreludeEnd::Statement(end) => i = end + 1,
            PreludeEnd::Block(open) => {
                let close = find_block_end(text, open).unwrap_or(bytes.len());
                let next = if close < bytes.len() {
                    close + 1
                } else {
                    bytes.len()
                };
                let prelude = strip_css_comments(&text[start..open]);
                let prelude = prelude.trim();
                if !prelude.is_empty() && !prelude.starts_with('@') {
                    let (line, column) = line_col_at(text, &line_starts, start);
                    let body = &text[open + 1..close];
                    rules.push(build_rule_json(prelude, body, line, column));
                }
                i = next;
            }
        }
    }
    rules
}

fn build_rule_json(prelude: &str, body: &str, line: u32, column: u32) -> Json {
    let selectors = split_top_level(prelude, b',');
    let specificities = selectors
        .iter()
        .map(|selector| Json::Number(f64::from(selector_specificity(selector))))
        .collect();
    let declarations = parse_declarations(body);
    json_obj(vec![
        ("selector_text", Json::String(prelude.to_owned())),
        ("selector_specificities", Json::Array(specificities)),
        ("declarations", Json::Array(declarations)),
        ("source_line", Json::Number(f64::from(line))),
        ("source_column", Json::Number(f64::from(column))),
    ])
}

fn skip_ws_and_comments(text: &str, pos: &mut usize) {
    let bytes = text.as_bytes();
    loop {
        while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
            *pos += 1;
        }
        if *pos + 1 < bytes.len() && bytes[*pos] == b'/' && bytes[*pos + 1] == b'*' {
            let rest = &text[*pos + 2..];
            let Some(end) = rest.find("*/") else {
                *pos = bytes.len();
                return;
            };
            *pos += 2 + end + 2;
            continue;
        }
        return;
    }
}

fn scan_prelude_end(text: &str, start: usize) -> PreludeEnd {
    let bytes = text.as_bytes();
    let mut i = start;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut depth: i32 = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if let Some(active) = quote {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == active {
                quote = None;
            }
            i += 1;
            continue;
        }
        if byte == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            let rest = &text[i + 2..];
            let Some(end) = rest.find("*/") else {
                return PreludeEnd::Eof;
            };
            i += 2 + end + 2;
            continue;
        }
        match byte {
            b'"' | b'\'' => quote = Some(byte),
            b'\\' => i += 1,
            b'(' | b'[' => depth += 1,
            b')' | b']' => {
                if depth > 0 {
                    depth -= 1;
                }
            }
            b'{' if depth == 0 => return PreludeEnd::Block(i),
            b';' | b'}' if depth == 0 => return PreludeEnd::Statement(i),
            _ => {}
        }
        i += 1;
    }
    PreludeEnd::Eof
}

fn find_block_end(text: &str, open: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = open + 1;
    let mut depth = 1usize;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    while i < bytes.len() {
        let byte = bytes[i];
        if let Some(active) = quote {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == active {
                quote = None;
            }
            i += 1;
            continue;
        }
        if byte == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            let rest = &text[i + 2..];
            let end = rest.find("*/")?;
            i += 2 + end + 2;
            continue;
        }
        match byte {
            b'"' | b'\'' => quote = Some(byte),
            b'\\' => i += 1,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn compute_line_starts(text: &str) -> Vec<usize> {
    let bytes = text.as_bytes();
    let mut starts = vec![0usize];
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' => {
                if bytes.get(i + 1) == Some(&b'\n') {
                    i += 2;
                } else {
                    i += 1;
                }
                starts.push(i);
            }
            b'\n' | 0x0c => {
                i += 1;
                starts.push(i);
            }
            _ => i += 1,
        }
    }
    starts
}

fn line_col_at(text: &str, line_starts: &[usize], offset: usize) -> (u32, u32) {
    let line = line_starts
        .partition_point(|&start| start <= offset)
        .saturating_sub(1);
    let line_start = line_starts.get(line).copied().unwrap_or(0);
    let column = text
        .get(line_start..offset)
        .map(|slice| slice.encode_utf16().count())
        .unwrap_or(0) as u32
        + 1;
    (line as u32, column)
}

fn strip_css_comments(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    while i < bytes.len() {
        let byte = bytes[i];
        if let Some(active) = quote {
            let Some(ch) = text[i..].chars().next() else {
                break;
            };
            out.push(ch);
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == active {
                quote = None;
            }
            i += ch.len_utf8();
            continue;
        }
        if byte == b'"' || byte == b'\'' {
            quote = Some(byte);
            out.push(byte as char);
            i += 1;
            continue;
        }
        if byte == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            let rest = &text[i + 2..];
            let Some(end) = rest.find("*/") else {
                break;
            };
            i += 2 + end + 2;
            continue;
        }
        let Some(ch) = text[i..].chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub(super) fn split_top_level(text: &str, delimiter: u8) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut depth: i32 = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if let Some(active) = quote {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == active {
                quote = None;
            }
            i += 1;
            continue;
        }
        match byte {
            b'"' | b'\'' => quote = Some(byte),
            b'\\' => i += 1,
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                if depth > 0 {
                    depth -= 1;
                }
            }
            _ if byte == delimiter && depth == 0 => {
                out.push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out.push(&text[start..]);
    out
}

fn parse_declarations(body: &str) -> Vec<Json> {
    let cleaned = strip_css_comments(body);
    let mut declarations = Vec::new();
    for part in split_top_level(&cleaned, b';') {
        if let Some(declaration) = parse_declaration(part) {
            declarations.push(declaration);
        }
    }
    declarations
}

fn parse_declaration(part: &str) -> Option<Json> {
    let trimmed = part.trim();
    if trimmed.is_empty() {
        return None;
    }
    let colon = find_top_level_colon(trimmed)?;
    let name = trimmed[..colon].trim().to_ascii_lowercase();
    let raw_value = trimmed[colon + 1..].trim();
    if name.is_empty() || raw_value.is_empty() {
        return None;
    }
    let (value, important) = split_important_value(raw_value);
    if value.is_empty() {
        return None;
    }
    let mut fields = vec![("name", Json::String(name)), ("value", Json::String(value))];
    if important {
        fields.push(("important", Json::Bool(true)));
    }
    Some(json_obj(fields))
}

fn find_top_level_colon(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut depth: i32 = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if let Some(active) = quote {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == active {
                quote = None;
            }
            i += 1;
            continue;
        }
        match byte {
            b'"' | b'\'' => quote = Some(byte),
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                if depth > 0 {
                    depth -= 1;
                }
            }
            b':' if depth == 0 => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

fn split_important_value(raw: &str) -> (String, bool) {
    let trimmed = raw.trim();
    if let Some(bang) = trimmed.rfind('!') {
        let after = trimmed[bang + 1..].trim();
        if after.eq_ignore_ascii_case("important") {
            let value = trimmed[..bang].trim_end();
            if !value.is_empty() {
                return (value.to_owned(), true);
            }
        }
    }
    (trimmed.to_owned(), false)
}

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Specificity {
    a: u32,
    b: u32,
    c: u32,
}

impl Specificity {
    fn packed(self) -> u32 {
        let a = self.a.min(1023);
        let b = self.b.min(1023);
        let c = self.c.min(1023);
        (a << 20) | (b << 10) | c
    }

    fn merge(&mut self, other: Self) {
        self.a = self.a.saturating_add(other.a);
        self.b = self.b.saturating_add(other.b);
        self.c = self.c.saturating_add(other.c);
    }
}

fn selector_specificity(selector: &str) -> u32 {
    compute_specificity(selector, 0).packed()
}

fn compute_specificity(text: &str, depth: u32) -> Specificity {
    if depth > 8 {
        return Specificity::default();
    }
    let bytes = text.as_bytes();
    let mut spec = Specificity::default();
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        match byte {
            b' ' | b'\t' | b'\n' | b'\r' | 0x0c | b'>' | b'+' | b'~' | b',' | b'*' => i += 1,
            b'"' | b'\'' => i = skip_string(bytes, i),
            b'#' => {
                spec.a += 1;
                i = skip_ident(bytes, i + 1);
            }
            b'.' => {
                spec.b += 1;
                i = skip_ident(bytes, i + 1);
            }
            b'[' => {
                spec.b += 1;
                i = skip_attribute(bytes, i + 1);
            }
            b':' => i = parse_pseudo(text, bytes, i, &mut spec, depth),
            _ => i = parse_type_selector(bytes, i, &mut spec),
        }
    }
    spec
}

fn parse_pseudo(
    text: &str,
    bytes: &[u8],
    start: usize,
    spec: &mut Specificity,
    depth: u32,
) -> usize {
    let mut i = start + 1;
    let double = i < bytes.len() && bytes[i] == b':';
    if double {
        i += 1;
    }
    let name_start = i;
    i = skip_ident(bytes, i);
    let name = text.get(name_start..i).unwrap_or("").to_ascii_lowercase();
    let has_parens = i < bytes.len() && bytes[i] == b'(';
    let legacy_element = matches!(
        name.as_str(),
        "before" | "after" | "first-line" | "first-letter"
    );
    if double || legacy_element {
        spec.c += 1;
        return if has_parens { skip_parens(bytes, i) } else { i };
    }
    if name == "where" {
        return if has_parens { skip_parens(bytes, i) } else { i };
    }
    if !has_parens {
        spec.b += 1;
        return i;
    }
    let end = skip_parens(bytes, i);
    let inner_start = i + 1;
    let inner_end = if end > inner_start && bytes.get(end - 1) == Some(&b')') {
        end - 1
    } else {
        end
    };
    if matches!(name.as_str(), "is" | "not" | "has" | "matches" | "any") {
        let args = text.get(inner_start..inner_end).unwrap_or("");
        spec.merge(max_list_specificity(args, depth + 1));
    } else {
        spec.b += 1;
    }
    end
}

fn max_list_specificity(args: &str, depth: u32) -> Specificity {
    let mut best = Specificity::default();
    for part in split_top_level(args, b',') {
        let candidate = compute_specificity(part.trim(), depth);
        if candidate > best {
            best = candidate;
        }
    }
    best
}

fn parse_type_selector(bytes: &[u8], start: usize, spec: &mut Specificity) -> usize {
    if bytes[start] == b'|' {
        let after = skip_ident(bytes, start + 1);
        if bytes.get(after) == Some(&b'*') {
            return after + 1;
        }
        spec.c += 1;
        return after;
    }
    let end = skip_ident(bytes, start);
    if end == start {
        return start + 1;
    }
    if bytes.get(end) == Some(&b'|') {
        let after = skip_ident(bytes, end + 1);
        if bytes.get(after) == Some(&b'*') {
            return after + 1;
        }
        spec.c += 1;
        return after;
    }
    spec.c += 1;
    end
}

fn skip_string(bytes: &[u8], start: usize) -> usize {
    let quote = bytes[start];
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn skip_ident(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte == b'\\' {
            i += 2;
            continue;
        }
        if byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' || byte >= 0x80 {
            i += 1;
            continue;
        }
        break;
    }
    i.min(bytes.len())
}

fn skip_attribute(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = skip_string(bytes, i),
            b'\\' => i += 2,
            b']' => return i + 1,
            _ => i += 1,
        }
    }
    bytes.len()
}

fn skip_parens(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    let mut depth = 1usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = skip_string(bytes, i),
            b'\\' => i += 2,
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    bytes.len()
}
