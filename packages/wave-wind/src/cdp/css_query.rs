// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS queries, selector matching, style sheet parsing and form state handlers.

use std::rc::Rc;

use markup5ever::LocalName;
use wave_dom::NodeId;
use wave_dom::element::FormControlState;
use wind::value::Value;
use wind::vm::Vm;

use crate::events::TargetKey;
use crate::state::{StateGuard, WaveWindHost, WaveWindState};
use crate::traits::{WaveDocument, WaveElement, WaveNode, WavePage};

use super::dispatch::{opt_bool, opt_str};
use super::dom::local_name_string;
use super::json::{CdpResult, Json, json_obj};

const MAX_ANCESTOR_STYLE_HOPS: usize = 128;
const NO_USER_VALUE: &[&str] = &["hidden", "file", "button", "submit", "reset", "image"];

fn node_id_param(params: &Json, key: &str) -> Option<NodeId> {
    params
        .get(key)
        .and_then(Json::as_u32)
        .and_then(NodeId::from_raw)
}

fn read_stamp_json(before: u64, after: u64, complete: bool) -> Json {
    json_obj(vec![
        ("before", Json::Number(before as f64)),
        ("after", Json::Number(after as f64)),
        ("complete", Json::Bool(complete)),
    ])
}

fn has_attr(page: &WavePage, node: NodeId, name: &str) -> bool {
    page.has_attribute(node, &LocalName::from(name))
}

fn attr_string(page: &WavePage, node: NodeId, name: &str) -> Option<String> {
    page.get_attribute(node, &LocalName::from(name))
        .map(|(_, value)| value.to_owned())
}

// ---------------------------------------------------------------------------
// Ancestor element ids and selector matching
// ---------------------------------------------------------------------------

pub(super) fn cdp_get_ancestor_element_ids(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let state = engine.state.borrow();
    let page = &state.page;
    let mut ids = Vec::new();
    let start = node_id_param(params, "nodeId").filter(|&node| page.doc.links(node).is_some());
    if let Some(mut current) = start {
        collect_ancestor_element_ids(page, &mut current, &mut ids);
    }
    Ok(json_obj(vec![("ancestorIds", Json::Array(ids))]))
}

fn collect_ancestor_element_ids(page: &WavePage, current: &mut NodeId, out: &mut Vec<Json>) {
    for _ in 0..MAX_ANCESTOR_STYLE_HOPS {
        let Some(parent) = page.parent_node(*current) else {
            return;
        };
        let node_type = page.node_type(parent);
        if node_type == 9 {
            return;
        }
        if node_type == 1 {
            out.push(Json::Number(f64::from(parent.raw())));
        }
        *current = parent;
    }
}

pub(super) fn cdp_match_selector_list(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let Some(selector_text) = opt_str(params, "selectorListText") else {
        return Ok(json_obj(vec![("matches", Json::Array(Vec::new()))]));
    };
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let mut matches = Vec::new();
    let node = node_id_param(params, "nodeId").filter(|&node| page.doc.links(node).is_some());
    if let Some(node) = node {
        collect_selector_matches(page, node, selector_text, &mut matches);
    }
    Ok(json_obj(vec![("matches", Json::Array(matches))]))
}

fn collect_selector_matches(
    page: &mut WavePage,
    node: NodeId,
    selector_text: &str,
    out: &mut Vec<Json>,
) {
    for (index, part) in split_top_level(selector_text, b',').into_iter().enumerate() {
        let selector = part.trim();
        if selector.is_empty() {
            continue;
        }
        if page.matches(node, selector).unwrap_or(false) {
            out.push(Json::Number(index as f64));
        }
    }
}

// ---------------------------------------------------------------------------
// Style sheet enumeration
// ---------------------------------------------------------------------------

pub(super) fn cdp_enumerate_style_sheets(
    engine: &mut crate::WaveWindEngine,
    _params: &Json,
) -> CdpResult {
    let mut state = engine.state.borrow_mut();
    let mut sheets = Vec::new();
    push_ua_sheet(&mut sheets);
    push_inline_sheets(&mut state, &mut sheets);
    push_linked_sheets(&mut state, &mut sheets);
    Ok(json_obj(vec![("sheets", Json::Array(sheets))]))
}

fn push_ua_sheet(sheets: &mut Vec<Json>) {
    let text = wave_dom::ua_css::HTML_UA_CSS;
    if text.is_empty() {
        return;
    }
    sheets.push(json_obj(vec![
        ("ownerNodeId", Json::Number(-1.0)),
        ("text", Json::String(text.to_owned())),
        ("isInline", Json::Bool(false)),
        ("origin", Json::String("user-agent".to_owned())),
    ]));
}

fn push_inline_sheets(state: &mut WaveWindState, sheets: &mut Vec<Json>) {
    let root = state.page.document_root();
    let nodes = state.page.get_elements_by_tag_name(root, "style");
    for node in nodes {
        let text = state.page.text_content(node);
        sheets.push(json_obj(vec![
            ("ownerNodeId", Json::Number(f64::from(node.raw()))),
            ("text", Json::String(text)),
            ("isInline", Json::Bool(true)),
        ]));
    }
}

fn stylesheet_link_href(page: &WavePage, node: NodeId) -> Option<String> {
    let rel = attr_string(page, node, "rel")?;
    let tokens: Vec<String> = rel
        .split_ascii_whitespace()
        .map(str::to_ascii_lowercase)
        .collect();
    if !tokens.iter().any(|token| token == "stylesheet")
        || tokens.iter().any(|token| token == "alternate")
    {
        return None;
    }
    let href = attr_string(page, node, "href")?;
    (!href.is_empty()).then_some(href)
}

fn push_linked_sheets(state: &mut WaveWindState, sheets: &mut Vec<Json>) {
    let root = state.page.document_root();
    let link_nodes = state.page.get_elements_by_tag_name(root, "link");
    let mut links = Vec::new();
    for node in link_nodes {
        let Some(href) = stylesheet_link_href(&state.page, node) else {
            continue;
        };
        let resolved = state
            .page
            .doc
            .linked_stylesheet_url(node)
            .map(str::to_owned)
            .or_else(|| state.resolve_url(&href).map(|url| url.to_string()));
        if let Some(url) = resolved {
            links.push((node, url));
        }
    }
    for (node, url) in links {
        let fetched = state
            .fetch_resource("GET", &url)
            .filter(|resp| resp.status < 400);
        let (text, cors) = match fetched {
            Some(resp) => (String::from_utf8_lossy(&resp.body).into_owned(), "clean"),
            None => (String::new(), "pending"),
        };
        sheets.push(json_obj(vec![
            ("ownerNodeId", Json::Number(f64::from(node.raw()))),
            ("text", Json::String(text)),
            ("sourceURL", Json::String(url)),
            ("isInline", Json::Bool(false)),
            ("cors", Json::String(cors.to_owned())),
        ]));
    }
}

// ---------------------------------------------------------------------------
// Style sheet parsing
// ---------------------------------------------------------------------------

pub(super) fn cdp_parse_style_sheet(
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

fn split_top_level(text: &str, delimiter: u8) -> Vec<&str> {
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

// ---------------------------------------------------------------------------
// Not-rendered nodes
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum RenderStatus {
    Rendered,
    DisplayNone,
    Invisible,
}

pub(super) fn cdp_not_rendered_node_ids(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let include_stamp = opt_bool(params, "includeReadStamp").unwrap_or(false);
    let mut state = engine.state.borrow_mut();
    let before = state.page.dom_ops;
    let (display_none, invisible) = collect_not_rendered(&mut state.page);
    let after = state.page.dom_ops;
    let mut fields = vec![
        ("displayNone", Json::Array(display_none)),
        ("invisible", Json::Array(invisible)),
    ];
    if include_stamp {
        fields.push(("readStamp", read_stamp_json(before, after, true)));
    }
    Ok(json_obj(fields))
}

fn collect_not_rendered(page: &mut WavePage) -> (Vec<Json>, Vec<Json>) {
    page.doc.resolve_styles();
    let mut display_none = Vec::new();
    let mut invisible = Vec::new();
    let mut stack = vec![page.document_root()];
    while let Some(node) = stack.pop() {
        if page.doc.links(node).is_none() {
            continue;
        }
        if page.node_type(node) == 1 {
            let status = page
                .doc
                .with_computed_style(node, render_status_for_style)
                .unwrap_or(RenderStatus::Rendered);
            match status {
                RenderStatus::DisplayNone => {
                    display_none.push(Json::Number(f64::from(node.raw())));
                    continue;
                }
                RenderStatus::Invisible => {
                    invisible.push(Json::Number(f64::from(node.raw())));
                }
                RenderStatus::Rendered => {}
            }
        }
        push_visibility_children(page, node, &mut stack);
    }
    (display_none, invisible)
}

fn push_visibility_children(page: &WavePage, node: NodeId, stack: &mut Vec<NodeId>) {
    if let Some(shadow) = page.doc.attached_shadow_root_id(node) {
        stack.push(shadow);
    }
    for child in page.child_nodes(node).into_iter().rev() {
        stack.push(child);
    }
}

fn render_status_for_style(cv: &style::properties::ComputedValues) -> RenderStatus {
    use style::properties::generated::longhands::visibility::computed_value::T as StyloVisibility;
    use style::values::specified::box_::{DisplayInside, DisplayOutside};
    let display = *cv.get_box().get_display();
    if display.outside() == DisplayOutside::None && display.inside() == DisplayInside::None {
        return RenderStatus::DisplayNone;
    }
    if cv.get_inherited_box().visibility != StyloVisibility::Visible {
        return RenderStatus::Invisible;
    }
    RenderStatus::Rendered
}

// ---------------------------------------------------------------------------
// Form state snapshot
// ---------------------------------------------------------------------------

struct FormStateJson {
    values: Vec<Json>,
    checked: Vec<Json>,
    selected: Vec<Json>,
}

fn bool_pair(raw: u32, value: bool) -> Json {
    Json::Array(vec![Json::Number(f64::from(raw)), Json::Bool(value)])
}

pub(super) fn cdp_form_state_snapshot(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let include_stamp = opt_bool(params, "includeReadStamp").unwrap_or(false);
    let mut state = engine.state.borrow_mut();
    let before = state.page.dom_ops;
    let snapshot = collect_form_state(&mut state.page);
    let after = state.page.dom_ops;
    let mut fields = vec![
        ("values", Json::Array(snapshot.values)),
        ("checked", Json::Array(snapshot.checked)),
        ("selected", Json::Array(snapshot.selected)),
    ];
    if include_stamp {
        fields.push(("readStamp", read_stamp_json(before, after, true)));
    }
    Ok(json_obj(fields))
}

fn collect_form_state(page: &mut WavePage) -> FormStateJson {
    let mut out = FormStateJson {
        values: Vec::new(),
        checked: Vec::new(),
        selected: Vec::new(),
    };
    let root = page.document_root();
    let controls = page
        .query_selector_all(root, "input,textarea,select")
        .unwrap_or_default();
    for node in controls {
        collect_one_control(page, node, &mut out);
    }
    out
}

fn collect_one_control(page: &mut WavePage, node: NodeId, out: &mut FormStateJson) {
    let tag = local_name_string(page, node).to_ascii_lowercase();
    if tag == "input" {
        let input_type = input_type_of(page, node);
        if input_type == "checkbox" || input_type == "radio" {
            out.checked
                .push(bool_pair(node.raw(), page.input_checked(node)));
            return;
        }
    }
    if tag == "select" {
        collect_select_options_state(page, node, out);
    }
    let value = element_value(page, node);
    out.values.push(Json::Array(vec![
        Json::Number(f64::from(node.raw())),
        Json::String(value),
    ]));
}

fn collect_select_options_state(page: &WavePage, select: NodeId, out: &mut FormStateJson) {
    let options = page.get_elements_by_tag_name(select, "option");
    let multiple = has_attr(page, select, "multiple");
    let selected_index = if multiple {
        -1
    } else {
        select_current_index(page, select, &options)
    };
    for (index, option) in options.iter().enumerate() {
        let selected = if multiple {
            has_attr(page, *option, "selected")
        } else {
            index as i32 == selected_index
        };
        out.selected.push(bool_pair(option.raw(), selected));
    }
}

// ---------------------------------------------------------------------------
// setControlValueAsUser
// ---------------------------------------------------------------------------

struct ControlReply {
    changed: bool,
    value: String,
    error: Option<&'static str>,
}

fn control_reply_json(changed: bool, value: Option<String>, error: Option<&str>) -> Json {
    let mut fields = vec![("changed", Json::Bool(changed))];
    if let Some(value) = value {
        fields.push(("value", Json::String(value)));
    }
    if let Some(error) = error {
        fields.push(("error", Json::String(error.to_owned())));
    }
    json_obj(fields)
}

pub(super) fn cdp_set_control_value_as_user(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let Some(node) = node_id_param(params, "nodeId") else {
        return Ok(control_reply_json(false, None, Some("bad nodeId")));
    };
    let null_value = Json::Null;
    let value = params.get("value").unwrap_or(&null_value);
    let reply = {
        let mut state = engine.state.borrow_mut();
        let page = &mut state.page;
        if page.doc.links(node).is_none() {
            return Ok(control_reply_json(false, None, Some("no such node")));
        }
        apply_control_value_as_user(page, node, value)
    };
    if reply.changed && reply.error.is_none() {
        dispatch_user_control_events(engine, node);
    }
    Ok(control_reply_json(
        reply.changed,
        Some(reply.value),
        reply.error,
    ))
}

fn apply_control_value_as_user(page: &mut WavePage, node: NodeId, value: &Json) -> ControlReply {
    let tag = local_name_string(page, node).to_ascii_lowercase();
    let input_type = if tag == "input" {
        input_type_of(page, node)
    } else {
        String::new()
    };
    let toggle = tag == "input" && (input_type == "checkbox" || input_type == "radio");
    let entry = tag == "textarea"
        || (tag == "input" && !toggle && !NO_USER_VALUE.contains(&input_type.as_str()));
    if tag != "select" && !toggle && !entry {
        return control_error(page, node, "not a form control a user can set");
    }
    if is_disabled_in_form_context(page, node) {
        return control_error(page, node, "control is disabled");
    }
    if entry && has_attr(page, node, "readonly") {
        return control_error(page, node, "control is read-only");
    }
    if tag == "select" {
        return apply_select_value(page, node, value);
    }
    if toggle {
        return apply_toggle_value(page, node, &input_type, value);
    }
    apply_entry_value(page, node, &input_type, value)
}

fn control_error(page: &WavePage, node: NodeId, message: &'static str) -> ControlReply {
    ControlReply {
        changed: false,
        value: element_value(page, node),
        error: Some(message),
    }
}

fn apply_toggle_value(
    page: &mut WavePage,
    node: NodeId,
    input_type: &str,
    value: &Json,
) -> ControlReply {
    let current = page.input_checked(node);
    let want = if input_type == "checkbox" {
        matches!(value, Json::Bool(true))
    } else {
        page.input_value(node) == js_string_value(value)
    };
    if current == want {
        return ControlReply {
            changed: false,
            value: element_value(page, node),
            error: None,
        };
    }
    page.set_input_checked(node, want);
    if want && input_type == "radio" {
        uncheck_other_radios(page, node);
    }
    page.doc.refresh_form_validity();
    ControlReply {
        changed: true,
        value: element_value(page, node),
        error: None,
    }
}

fn apply_entry_value(
    page: &mut WavePage,
    node: NodeId,
    input_type: &str,
    value: &Json,
) -> ControlReply {
    let want = js_string_or_empty(value);
    let current = element_value(page, node);
    if current == want {
        return ControlReply {
            changed: false,
            value: current,
            error: None,
        };
    }
    if input_type == "range" {
        let number = sanitize_range_value(page, node, &want);
        page.doc.set_range_input_value(node, number);
    } else {
        page.set_input_value(node, &want);
    }
    page.doc.refresh_form_validity();
    ControlReply {
        changed: true,
        value: element_value(page, node),
        error: None,
    }
}

fn apply_select_value(page: &mut WavePage, node: NodeId, value: &Json) -> ControlReply {
    let options = page.get_elements_by_tag_name(node, "option");
    let multiple = has_attr(page, node, "multiple");
    let wanted = select_wanted_values(value, multiple);
    let offered: Vec<String> = {
        let page_ref: &WavePage = page;
        options
            .iter()
            .filter(|&&option| option_enabled(page_ref, option))
            .map(|&option| option_value(page_ref, option))
            .collect()
    };
    if !wanted.iter().all(|want| offered.contains(want)) {
        return ControlReply {
            changed: false,
            value: element_value(page, node),
            error: Some("no such option"),
        };
    }
    if multiple && matches!(value, Json::Array(_)) {
        return apply_select_multiple(page, node, &options, &wanted);
    }
    apply_select_single(page, node, &options, multiple, &wanted[0])
}

fn select_wanted_values(value: &Json, multiple: bool) -> Vec<String> {
    if multiple && let Json::Array(items) = value {
        return items.iter().map(js_string_value).collect();
    }
    vec![js_string_or_empty(value)]
}

fn apply_select_multiple(
    page: &mut WavePage,
    node: NodeId,
    options: &[NodeId],
    wanted: &[String],
) -> ControlReply {
    let mut changed = false;
    for &option in options {
        let current_value = option_value(page, option);
        let want = wanted.contains(&current_value);
        if has_attr(page, option, "selected") != want {
            set_selected_attr(page, option, want);
            changed = true;
        }
    }
    if changed {
        let selected_index = options
            .iter()
            .position(|&option| has_attr(page, option, "selected"));
        let label = selected_index
            .map(|index| page.text_content(options[index]))
            .unwrap_or_default();
        update_select_state(page, node, selected_index, label);
        page.doc.refresh_form_validity();
    }
    ControlReply {
        changed,
        value: element_value(page, node),
        error: None,
    }
}

fn apply_select_single(
    page: &mut WavePage,
    node: NodeId,
    options: &[NodeId],
    multiple: bool,
    target: &str,
) -> ControlReply {
    let mut target_index: i32 = -1;
    for (index, &option) in options.iter().enumerate() {
        if option_enabled(page, option) && option_value(page, option) == target {
            target_index = index as i32;
            break;
        }
    }
    if multiple {
        return apply_select_scalar_multiple(page, node, options, target_index);
    }
    let current = select_current_index(page, node, options);
    if current == target_index {
        return ControlReply {
            changed: false,
            value: element_value(page, node),
            error: None,
        };
    }
    for (index, &option) in options.iter().enumerate() {
        set_selected_attr(page, option, index as i32 == target_index);
    }
    let selected_index = (target_index >= 0).then_some(target_index as usize);
    let label = selected_index
        .map(|index| page.text_content(options[index]))
        .unwrap_or_default();
    update_select_state(page, node, selected_index, label);
    page.doc.refresh_form_validity();
    ControlReply {
        changed: true,
        value: element_value(page, node),
        error: None,
    }
}

fn apply_select_scalar_multiple(
    page: &mut WavePage,
    node: NodeId,
    options: &[NodeId],
    target_index: i32,
) -> ControlReply {
    let mut changed = false;
    for (index, &option) in options.iter().enumerate() {
        let want = index as i32 == target_index;
        if has_attr(page, option, "selected") != want {
            set_selected_attr(page, option, want);
            changed = true;
        }
    }
    if changed {
        let selected_index = (target_index >= 0).then_some(target_index as usize);
        let label = selected_index
            .map(|index| page.text_content(options[index]))
            .unwrap_or_default();
        update_select_state(page, node, selected_index, label);
        page.doc.refresh_form_validity();
    }
    ControlReply {
        changed,
        value: element_value(page, node),
        error: None,
    }
}

fn update_select_state(
    page: &mut WavePage,
    select: NodeId,
    selected_index: Option<usize>,
    label: String,
) {
    let updated = match page.doc.form_control_state_mut(select) {
        Some(FormControlState::Select {
            selected_index: slot,
            label: live_label,
        }) => {
            *slot = selected_index;
            *live_label = label.clone();
            true
        }
        _ => false,
    };
    if !updated {
        page.doc.set_select_label(select, Some(&label));
    }
}

fn set_selected_attr(page: &mut WavePage, option: NodeId, selected: bool) {
    let local = LocalName::from("selected");
    if selected {
        page.set_attribute(option, local, "");
    } else {
        page.remove_attribute(option, &local);
    }
}

fn option_enabled(page: &WavePage, option: NodeId) -> bool {
    if has_attr(page, option, "disabled") {
        return false;
    }
    let mut current = page.parent_node(option);
    while let Some(parent) = current {
        let name = local_name_string(page, parent).to_ascii_lowercase();
        if name == "select" {
            return true;
        }
        if name == "optgroup" && has_attr(page, parent, "disabled") {
            return false;
        }
        current = page.parent_node(parent);
    }
    true
}

fn option_value(page: &WavePage, option: NodeId) -> String {
    match page.get_attribute(option, &LocalName::from("value")) {
        Some((_, value)) => value.to_owned(),
        None => page.text_content(option),
    }
}

fn select_current_index(page: &WavePage, select: NodeId, options: &[NodeId]) -> i32 {
    for (index, &option) in options.iter().enumerate() {
        if has_attr(page, option, "selected") {
            return index as i32;
        }
    }
    let state_index = match page.doc.form_control_state(select) {
        Some(FormControlState::Select { selected_index, .. }) => *selected_index,
        _ => None,
    };
    if let Some(index) = state_index
        && index < options.len()
    {
        return index as i32;
    }
    if !has_attr(page, select, "multiple") && !options.is_empty() {
        0
    } else {
        -1
    }
}

fn sanitize_range_value(page: &WavePage, node: NodeId, raw: &str) -> f64 {
    let number = |attr: &str, fallback: f64| {
        attr_string(page, node, attr)
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|n| n.is_finite())
            .unwrap_or(fallback)
    };
    let min = number("min", 0.0);
    let max = number("max", 100.0).max(min);
    let mut value = raw
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
        .unwrap_or((min + max) / 2.0)
        .clamp(min, max);
    let step_any =
        attr_string(page, node, "step").is_some_and(|s| s.trim().eq_ignore_ascii_case("any"));
    if !step_any {
        let step = number("step", 1.0);
        let step = if step > 0.0 { step } else { 1.0 };
        value = (min + ((value - min) / step).round() * step).clamp(min, max);
    }
    value
}

fn input_type_of(page: &WavePage, node: NodeId) -> String {
    let raw = attr_string(page, node, "type").unwrap_or_default();
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        "text".to_owned()
    } else {
        trimmed
    }
}

fn element_value(page: &WavePage, node: NodeId) -> String {
    let tag = local_name_string(page, node).to_ascii_lowercase();
    match tag.as_str() {
        "input" => input_element_value(page, node),
        "textarea" => textarea_element_value(page, node),
        "select" => select_element_value(page, node),
        _ => String::new(),
    }
}

fn input_element_value(page: &WavePage, node: NodeId) -> String {
    if input_type_of(page, node) == "range"
        && let Some(FormControlState::Range { value, .. }) = page.doc.form_control_state(node)
    {
        return number_to_string(*value);
    }
    page.input_value(node)
}

fn textarea_element_value(page: &WavePage, node: NodeId) -> String {
    match page.doc.form_control_state(node) {
        Some(FormControlState::TextArea {
            value,
            value_dirty: true,
            ..
        }) => value.clone(),
        _ => page.text_content(node),
    }
}

fn select_element_value(page: &WavePage, node: NodeId) -> String {
    let options = page.get_elements_by_tag_name(node, "option");
    if has_attr(page, node, "multiple") {
        return options
            .iter()
            .find(|&&option| has_attr(page, option, "selected"))
            .map(|&option| option_value(page, option))
            .unwrap_or_default();
    }
    let index = select_current_index(page, node, &options);
    if index < 0 {
        return String::new();
    }
    options
        .get(index as usize)
        .map(|&option| option_value(page, option))
        .unwrap_or_default()
}

fn number_to_string(value: f64) -> String {
    if !value.is_finite() {
        return String::new();
    }
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

fn js_string_value(value: &Json) -> String {
    match value {
        Json::Null => "null".to_owned(),
        Json::Bool(true) => "true".to_owned(),
        Json::Bool(false) => "false".to_owned(),
        Json::Number(number) => js_number_string(*number),
        Json::String(text) => text.clone(),
        Json::Array(items) => items
            .iter()
            .map(|item| match item {
                Json::Null => String::new(),
                other => js_string_value(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Json::Object(_) => "[object Object]".to_owned(),
    }
}

fn js_string_or_empty(value: &Json) -> String {
    if matches!(value, Json::Null) {
        String::new()
    } else {
        js_string_value(value)
    }
}

fn js_number_string(number: f64) -> String {
    if !number.is_finite() {
        return "null".to_owned();
    }
    if number == 0.0 {
        return "0".to_owned();
    }
    if number.fract() == 0.0 && number.abs() < 1e15 {
        format!("{}", number as i64)
    } else {
        format!("{number}")
    }
}

fn is_disabled_in_form_context(page: &WavePage, node: NodeId) -> bool {
    if has_attr(page, node, "disabled") {
        return true;
    }
    let mut current = page.parent_node(node);
    while let Some(parent) = current {
        let name = local_name_string(page, parent).to_ascii_lowercase();
        if name == "fieldset" && has_attr(page, parent, "disabled") {
            let exempt =
                first_legend_child(page, parent).is_some_and(|legend| page.contains(legend, node));
            if !exempt {
                return true;
            }
        }
        current = page.parent_node(parent);
    }
    false
}

fn first_legend_child(page: &WavePage, fieldset: NodeId) -> Option<NodeId> {
    page.element_children(fieldset)
        .into_iter()
        .find(|&child| local_name_string(page, child).eq_ignore_ascii_case("legend"))
}

fn uncheck_other_radios(page: &mut WavePage, node: NodeId) {
    let Some(name) = attr_string(page, node, "name") else {
        return;
    };
    if name.is_empty() {
        return;
    }
    let root = page.get_root_node(node);
    let candidates = page.get_elements_by_tag_name(root, "input");
    for candidate in candidates {
        if candidate == node || input_type_of(page, candidate) != "radio" {
            continue;
        }
        if attr_string(page, candidate, "name").as_deref() != Some(name.as_str()) {
            continue;
        }
        if page.input_checked(candidate) {
            page.set_input_checked(candidate, false);
        }
    }
}

fn mark_event_composed(vm: &mut Vm, host: &mut WaveWindHost, event: Value) {
    let atom = vm.intern("composed");
    let _ = wind::vm::set_property(vm, host, event, atom, Value::TRUE, false);
}

fn dispatch_user_control_events(engine: &mut crate::WaveWindEngine, node: NodeId) {
    let mut host = WaveWindHost::new(Rc::clone(&engine.state));
    let _guard = StateGuard::enter(&engine.state);
    let vm = &mut engine.realm.vm;
    super::input::ensure_inline_handlers_for_event(vm, &mut host, node, "input");
    let target_val = host.state.borrow_mut().wrap_node(vm, node);
    let input_event =
        crate::web_apis::create_event_obj(vm, &mut host, "InputEvent", "input", true, false);
    mark_event_composed(vm, &mut host, input_event);
    let _ = crate::dom_bindings::dispatch_event_on(
        vm,
        &mut host,
        TargetKey::Node(node),
        target_val,
        input_event,
    );
    super::input::ensure_inline_handlers_for_event(vm, &mut host, node, "change");
    let target_val = host.state.borrow_mut().wrap_node(vm, node);
    let change_event =
        crate::web_apis::create_event_obj(vm, &mut host, "Event", "change", true, false);
    let _ = crate::dom_bindings::dispatch_event_on(
        vm,
        &mut host,
        TargetKey::Node(node),
        target_val,
        change_event,
    );
}

#[cfg(test)]
mod tests {
    use super::super::dispatch_cdp;
    use super::super::json::{Json, json_obj, parse_json};
    use crate::WaveWindEngine;

    fn call(engine: &mut WaveWindEngine, method: &str, params: &str) -> Json {
        let response = dispatch_cdp(engine, method, params);
        parse_json(&response).expect("valid response JSON")
    }

    fn result_of(response: &Json) -> &Json {
        response.get("result").expect("result envelope")
    }

    fn setup(html: &str) -> WaveWindEngine {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let params = json_obj(vec![("html", Json::String(html.to_owned()))]).to_json_string();
        let response = call(&mut engine, "Page.setDocumentContent", &params);
        assert!(response.get("error").is_none(), "setDocumentContent failed");
        engine
    }

    fn query_node(engine: &mut WaveWindEngine, selector: &str) -> u32 {
        let response = call(engine, "DOM.getDocument", r#"{"depth":-1,"pierce":false}"#);
        let root_id = result_of(&response)
            .get("root")
            .and_then(|root| root.get("nodeId"))
            .and_then(Json::as_u32)
            .expect("root nodeId");
        let params = json_obj(vec![
            ("nodeId", Json::Number(f64::from(root_id))),
            ("selector", Json::String(selector.to_owned())),
        ])
        .to_json_string();
        let response = call(engine, "DOM.querySelector", &params);
        result_of(&response)
            .get("nodeId")
            .and_then(Json::as_u32)
            .expect("query nodeId")
    }

    fn numbers(value: &Json) -> Vec<f64> {
        match value {
            Json::Array(items) => items.iter().filter_map(Json::as_f64).collect(),
            _ => Vec::new(),
        }
    }

    #[test]
    fn ancestor_and_child_node_list_handlers() {
        let mut engine = setup(
            "<!doctype html><html><body><div id=\"app\"><p id=\"p\">hi</p></div></body></html>",
        );
        let p = query_node(&mut engine, "#p");
        let params = json_obj(vec![(
            "nodeIds",
            Json::Array(vec![Json::Number(f64::from(p))]),
        )])
        .to_json_string();
        let response = call(&mut engine, "__ks.nodeAncestors", &params);
        let ancestors = result_of(&response)
            .get("ancestorIds")
            .expect("ancestorIds");
        let ids = numbers(ancestors);
        assert_eq!(ids.len(), 4, "ancestors: {ids:?}");

        let lists = json_obj(vec![
            ("nodeIds", Json::Array(vec![Json::Number(ids[0])])),
            ("depth", Json::Number(1.0)),
            ("pierce", Json::Bool(false)),
        ])
        .to_json_string();
        let response = call(&mut engine, "__ks.childNodeLists", &lists);
        let list = result_of(&response)
            .get("lists")
            .and_then(|lists| match lists {
                Json::Array(items) => items.first(),
                _ => None,
            })
            .expect("first child list");
        assert_eq!(list.get("parentId").and_then(Json::as_f64), Some(ids[0]));
        match list.get("nodes") {
            Some(Json::Array(nodes)) => assert!(!nodes.is_empty()),
            other => panic!("missing nodes: {other:?}"),
        }
    }

    #[test]
    fn ancestor_element_ids_and_selector_list_matching() {
        let mut engine = setup(
            "<!doctype html><html><body><div id=\"app\"><p class=\"x\" id=\"p\">hi</p></div></body></html>",
        );
        let p = query_node(&mut engine, "#p");
        let params = json_obj(vec![("nodeId", Json::Number(f64::from(p)))]).to_json_string();
        let response = call(&mut engine, "__ks.getAncestorElementIds", &params);
        let ids = numbers(
            result_of(&response)
                .get("ancestorIds")
                .expect("ancestorIds"),
        );
        assert_eq!(ids.len(), 3, "element ancestors: {ids:?}");

        let match_params = json_obj(vec![
            ("nodeId", Json::Number(f64::from(p))),
            (
                "selectorListText",
                Json::String("#p, .x, .missing, p.x".to_owned()),
            ),
        ])
        .to_json_string();
        let response = call(&mut engine, "__ks.matchSelectorList", &match_params);
        let matches = numbers(result_of(&response).get("matches").expect("matches"));
        assert_eq!(matches, vec![0.0, 1.0, 3.0]);
    }

    #[test]
    fn style_sheet_enumeration_and_parsing() {
        let mut engine = setup(
            "<!doctype html><html><head><style>#app, p.x { color: red !important; margin: 0; }</style></head><body><div id=\"app\"><p class=\"x\">hi</p></div></body></html>",
        );
        let response = call(&mut engine, "__ks.enumerateStyleSheets", "{}");
        let sheets = match result_of(&response).get("sheets") {
            Some(Json::Array(items)) => items.clone(),
            other => panic!("missing sheets: {other:?}"),
        };
        let inline = sheets
            .iter()
            .find(|sheet| sheet.get("isInline").and_then(Json::as_bool) == Some(true))
            .expect("inline sheet");
        assert!(
            inline
                .get("text")
                .and_then(Json::as_str)
                .unwrap_or("")
                .contains("color: red")
        );

        let parse_params = json_obj(vec![(
            "text",
            Json::String(
                "/* c */ #app, p.x { color: red !important; margin: 0; }\n@media screen { p { color: blue; } }"
                    .to_owned(),
            ),
        )])
        .to_json_string();
        let response = call(&mut engine, "__ks.parseStyleSheet", &parse_params);
        let rules = result_of(&response)
            .get("sheet")
            .and_then(|sheet| sheet.get("rules"))
            .and_then(|rules| match rules {
                Json::Array(items) => Some(items.clone()),
                _ => None,
            })
            .expect("rules");
        assert_eq!(rules.len(), 1, "top-level style rules only");
        let rule = &rules[0];
        assert_eq!(
            rule.get("selector_text").and_then(Json::as_str),
            Some("#app, p.x")
        );
        assert_eq!(rule.get("source_line").and_then(Json::as_f64), Some(0.0));
        assert_eq!(rule.get("source_column").and_then(Json::as_f64), Some(9.0));
        let declarations = match rule.get("declarations") {
            Some(Json::Array(items)) => items.clone(),
            other => panic!("missing declarations: {other:?}"),
        };
        assert_eq!(declarations.len(), 2);
        assert_eq!(
            declarations[0].get("important").and_then(Json::as_bool),
            Some(true)
        );
        let specificities = numbers(rule.get("selector_specificities").expect("specificities"));
        assert_eq!(specificities.len(), 2);
        assert!(specificities[0] > specificities[1]);
    }

    #[test]
    fn not_rendered_and_form_state_handlers() {
        let mut engine = setup(
            "<!doctype html><html><head><style>.gone { display: none } .ghost { visibility: hidden }</style></head><body><div id=\"gone\" class=\"gone\">x</div><div id=\"ghost\" class=\"ghost\">y</div><input id=\"name\" value=\"start\"><input id=\"agree\" type=\"checkbox\" checked><select id=\"sel\"><option value=\"a\">A</option><option value=\"b\" selected>B</option></select><textarea id=\"notes\">n</textarea></body></html>",
        );
        let gone = query_node(&mut engine, "#gone");
        let ghost = query_node(&mut engine, "#ghost");
        let response = call(
            &mut engine,
            "__ks.notRenderedNodeIds",
            r#"{"includeReadStamp":true}"#,
        );
        let display_none = numbers(
            result_of(&response)
                .get("displayNone")
                .expect("displayNone"),
        );
        let invisible = numbers(result_of(&response).get("invisible").expect("invisible"));
        assert!(display_none.contains(&f64::from(gone)));
        assert!(invisible.contains(&f64::from(ghost)));
        assert!(result_of(&response).get("readStamp").is_some());

        let response = call(
            &mut engine,
            "__ks.formStateSnapshot",
            r#"{"includeReadStamp":true}"#,
        );
        let values = result_of(&response)
            .get("values")
            .and_then(|values| match values {
                Json::Array(items) => Some(items.clone()),
                _ => None,
            })
            .expect("values");
        assert_eq!(values.len(), 3, "name, select and textarea");
        let checked = result_of(&response)
            .get("checked")
            .and_then(|checked| match checked {
                Json::Array(items) => Some(items.clone()),
                _ => None,
            })
            .expect("checked");
        assert_eq!(checked.len(), 1);
        match &checked[0] {
            Json::Array(pair) => {
                assert_eq!(pair.get(1).and_then(Json::as_bool), Some(true));
            }
            other => panic!("bad checked pair: {other:?}"),
        }
    }

    #[test]
    fn set_control_value_as_user_updates_and_dispatches_events() {
        let mut engine = setup(
            "<!doctype html><html><body><input id=\"name\" value=\"before\"><input id=\"agree\" type=\"checkbox\"><select id=\"sel\"><option value=\"a\">A</option><option value=\"b\">B</option><option value=\"c\" disabled>C</option></select><script>window.events = []; for (const id of ['name','sel']) { const el = document.getElementById(id); el.addEventListener('input', () => events.push(id + ':input')); el.addEventListener('change', () => events.push(id + ':change')); }</script></body></html>",
        );
        let name = query_node(&mut engine, "#name");
        let params = json_obj(vec![
            ("nodeId", Json::Number(f64::from(name))),
            ("value", Json::String("after".to_owned())),
        ])
        .to_json_string();
        let response = call(&mut engine, "__ks.setControlValueAsUser", &params);
        assert_eq!(
            result_of(&response).get("changed").and_then(Json::as_bool),
            Some(true)
        );
        assert_eq!(
            result_of(&response).get("value").and_then(Json::as_str),
            Some("after")
        );
        let events = engine.eval_js("window.events.join(',')").expect("events");
        assert_eq!(events, "name:input,name:change");

        let agree = query_node(&mut engine, "#agree");
        let params = json_obj(vec![
            ("nodeId", Json::Number(f64::from(agree))),
            ("value", Json::Bool(true)),
        ])
        .to_json_string();
        let response = call(&mut engine, "__ks.setControlValueAsUser", &params);
        assert_eq!(
            result_of(&response).get("changed").and_then(Json::as_bool),
            Some(true)
        );
        let checked = engine
            .eval_js("document.getElementById('agree').checked")
            .expect("checked");
        assert_eq!(checked, "true");

        let sel = query_node(&mut engine, "#sel");
        let params = json_obj(vec![
            ("nodeId", Json::Number(f64::from(sel))),
            ("value", Json::String("b".to_owned())),
        ])
        .to_json_string();
        let response = call(&mut engine, "__ks.setControlValueAsUser", &params);
        assert_eq!(
            result_of(&response).get("value").and_then(Json::as_str),
            Some("b")
        );
        let params = json_obj(vec![
            ("nodeId", Json::Number(f64::from(sel))),
            ("value", Json::String("c".to_owned())),
        ])
        .to_json_string();
        let response = call(&mut engine, "__ks.setControlValueAsUser", &params);
        assert_eq!(
            result_of(&response).get("error").and_then(Json::as_str),
            Some("no such option")
        );
    }
}
