// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Phase 1 CDP dispatch for the Drop-V8 wave-wind engine.
//! Uses only public engine/state/trait APIs and a tiny self-contained JSON codec.

use std::rc::Rc;

use markup5ever::LocalName;
use style::properties::{PropertyDeclarationId, PropertyId};
use wave_dom::{NodeId, Viewport};
use wave_layout::geometry::PhysicalRect;
use wind::value::Value;
use wind::vm::Vm;

use crate::events::TargetKey;
use crate::state::{StateGuard, WaveWindHost};
use crate::traits::{WaveDocument, WaveElement, WaveGeometry, WaveNode, WavePage};

const COMPUTED_STYLE_PROPS: &[&str] = &[
    "display",
    "position",
    "visibility",
    "opacity",
    "color",
    "background-color",
    "background-image",
    "font-size",
    "font-weight",
    "font-style",
    "font-family",
    "line-height",
    "letter-spacing",
    "text-align",
    "text-transform",
    "white-space",
    "width",
    "height",
    "min-width",
    "min-height",
    "max-width",
    "max-height",
    "margin-top",
    "margin-right",
    "margin-bottom",
    "margin-left",
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
    "border-top-width",
    "border-right-width",
    "border-bottom-width",
    "border-left-width",
    "border-top-color",
    "border-right-color",
    "border-bottom-color",
    "border-left-color",
    "overflow-x",
    "overflow-y",
    "z-index",
    "box-sizing",
    "flex-direction",
    "align-items",
    "justify-content",
    "pointer-events",
    "cursor",
    "transform",
    "float",
    "clear",
    "direction",
    "top",
    "right",
    "bottom",
    "left",
];

#[derive(Clone, Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(entries) => entries
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Json::String(value) => Some(value),
            _ => None,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Number(value) if value.is_finite() => Some(*value),
            _ => None,
        }
    }

    fn as_i64(&self) -> Option<i64> {
        self.as_f64().map(|value| value.trunc() as i64)
    }

    fn as_u32(&self) -> Option<u32> {
        let value = self.as_f64()?;
        if (0.0..=f64::from(u32::MAX)).contains(&value) {
            Some(value.trunc() as u32)
        } else {
            None
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(value) => Some(*value),
            _ => None,
        }
    }

    fn to_json_string(&self) -> String {
        match self {
            Json::Null => "null".to_owned(),
            Json::Bool(true) => "true".to_owned(),
            Json::Bool(false) => "false".to_owned(),
            Json::Number(value) => json_number(*value),
            Json::String(value) => json_quote(value),
            Json::Array(items) => {
                let mut out = String::from("[");
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    out.push_str(&item.to_json_string());
                }
                out.push(']');
                out
            }
            Json::Object(entries) => {
                let mut out = String::from("{");
                for (index, (key, value)) in entries.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    out.push_str(&json_quote(key));
                    out.push(':');
                    out.push_str(&value.to_json_string());
                }
                out.push('}');
                out
            }
        }
    }
}

fn json_obj(pairs: Vec<(&str, Json)>) -> Json {
    Json::Object(
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}

fn json_quote(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('"');
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_number(value: f64) -> String {
    if !value.is_finite() {
        return "null".to_owned();
    }
    if value == 0.0 {
        return "0".to_owned();
    }
    if value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_992.0 {
        return format!("{}", value as i64);
    }
    format!("{value}")
}

struct JsonParser<'a> {
    input: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            input,
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\n' | b'\r' | b'\t')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<Json, String> {
        self.skip_ws();
        let Some(byte) = self.peek() else {
            return Err("unexpected end of JSON".to_owned());
        };
        match byte {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(Json::String),
            b't' => {
                self.expect_literal("true")?;
                Ok(Json::Bool(true))
            }
            b'f' => {
                self.expect_literal("false")?;
                Ok(Json::Bool(false))
            }
            b'n' => {
                self.expect_literal("null")?;
                Ok(Json::Null)
            }
            b'-' | b'0'..=b'9' => self.parse_number(),
            other => Err(format!("unexpected byte {} at {}", other as char, self.pos)),
        }
    }

    fn expect_literal(&mut self, literal: &str) -> Result<(), String> {
        if self.input[self.pos..].starts_with(literal) {
            self.pos += literal.len();
            Ok(())
        } else {
            Err(format!("invalid literal at {}", self.pos))
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err(format!("expected string at {}", self.pos));
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            if byte == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if byte == b'\\' {
                self.pos += 1;
                let Some(escaped) = self.peek() else {
                    return Err("unterminated escape".to_owned());
                };
                self.pos += 1;
                match escaped {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000c}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            let has_low = self.pos + 2 <= self.bytes.len()
                                && self.bytes[self.pos] == b'\\'
                                && self.bytes[self.pos + 1] == b'u';
                            if has_low {
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if (0xDC00..=0xDFFF).contains(&low) {
                                    let combined =
                                        0x10000 + (((code - 0xD800) << 10) | (low - 0xDC00));
                                    out.push(char::from_u32(combined).unwrap_or('\u{fffd}'));
                                } else {
                                    out.push('\u{fffd}');
                                }
                            } else {
                                out.push('\u{fffd}');
                            }
                        } else {
                            out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                        }
                    }
                    other => return Err(format!("invalid escape \\{}", other as char)),
                }
                continue;
            }
            if byte < 0x80 {
                out.push(byte as char);
                self.pos += 1;
            } else {
                let Some(ch) = self.input[self.pos..].chars().next() else {
                    return Err("invalid UTF-8".to_owned());
                };
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err("unterminated string".to_owned())
    }

    fn parse_hex4(&mut self) -> Result<u32, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("short unicode escape".to_owned());
        }
        let mut value = 0u32;
        for _ in 0..4 {
            let byte = self.bytes[self.pos];
            let digit = match byte {
                b'0'..=b'9' => u32::from(byte - b'0'),
                b'a'..=b'f' => u32::from(byte - b'a' + 10),
                b'A'..=b'F' => u32::from(byte - b'A' + 10),
                _ => return Err("invalid unicode escape".to_owned()),
            };
            value = (value << 4) | digit;
            self.pos += 1;
        }
        Ok(value)
    }

    fn parse_number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while let Some(byte) = self.peek() {
            if matches!(byte, b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-') {
                self.pos += 1;
            } else {
                break;
            }
        }
        let text = &self.input[start..self.pos];
        let number = text
            .parse::<f64>()
            .map_err(|_| format!("invalid number at {start}"))?;
        Ok(Json::Number(number))
    }

    fn parse_array(&mut self) -> Result<Json, String> {
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Array(items));
                }
                _ => return Err(format!("expected ',' or ']' at {}", self.pos)),
            }
        }
    }

    fn parse_object(&mut self) -> Result<Json, String> {
        self.pos += 1;
        let mut entries = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Object(entries));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(format!("expected ':' at {}", self.pos));
            }
            self.pos += 1;
            let value = self.parse_value()?;
            entries.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Object(entries));
                }
                _ => return Err(format!("expected ',' or '}}' at {}", self.pos)),
            }
        }
    }
}

fn parse_json(input: &str) -> Result<Json, String> {
    let mut parser = JsonParser::new(input);
    let value = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(format!("trailing characters at {}", parser.pos));
    }
    Ok(value)
}

struct CdpError {
    code: i32,
    message: String,
}

impl CdpError {
    fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

type CdpResult = Result<Json, CdpError>;

fn ok_response(result: Json) -> String {
    json_obj(vec![("result", result)]).to_json_string()
}

fn error_response(code: i32, message: &str) -> String {
    json_obj(vec![(
        "error",
        json_obj(vec![
            ("code", Json::Number(f64::from(code))),
            ("message", Json::String(message.to_owned())),
        ]),
    )])
    .to_json_string()
}

/// Dispatches one CDP method call and returns a JSON envelope (`result` or `error`).
pub fn dispatch_cdp(engine: &mut crate::WaveWindEngine, method: &str, params_json: &str) -> String {
    let trimmed = params_json.trim();
    let params = if trimmed.is_empty() {
        Json::Object(Vec::new())
    } else {
        match parse_json(trimmed) {
            Ok(value) => value,
            Err(err) => return error_response(-32700, &format!("Parse error: {err}")),
        }
    };
    if !matches!(&params, Json::Object(_)) {
        return error_response(-32602, "Invalid params: expected object");
    }
    let result = match method {
        "Runtime.evaluate" => cdp_runtime_evaluate(engine, &params),
        "Page.setDocumentContent" => cdp_page_set_document_content(engine, &params),
        "Page.getFrameTree" => cdp_page_get_frame_tree(engine),
        "Emulation.setDeviceMetricsOverride" => {
            cdp_emulation_set_device_metrics_override(engine, &params)
        }
        "DOM.getDocument" => cdp_dom_get_document(engine, &params),
        "DOM.querySelector" => cdp_dom_query_selector(engine, &params),
        "DOM.querySelectorAll" => cdp_dom_query_selector_all(engine, &params),
        "DOM.getOuterHTML" => cdp_dom_get_outer_html(engine, &params),
        "DOM.getAttributes" => cdp_dom_get_attributes(engine, &params),
        "DOM.setAttributeValue" => cdp_dom_set_attribute_value(engine, &params),
        "DOM.removeAttribute" => cdp_dom_remove_attribute(engine, &params),
        "DOM.removeNode" => cdp_dom_remove_node(engine, &params),
        "DOM.getBoxModel" => cdp_dom_get_box_model(engine, &params),
        "CSS.getComputedStyleForNode" => cdp_css_get_computed_style_for_node(engine, &params),
        "Input.dispatchMouseEvent" => cdp_input_dispatch_mouse_event(engine, &params),
        "Input.dispatchKeyEvent" => cdp_input_dispatch_key_event(engine, &params),
        _ => return error_response(-32601, &format!("Method not found: {method}")),
    };
    match result {
        Ok(value) => ok_response(value),
        Err(err) => error_response(err.code, &err.message),
    }
}

fn require_str<'a>(params: &'a Json, key: &str) -> Result<&'a str, CdpError> {
    params
        .get(key)
        .and_then(Json::as_str)
        .ok_or_else(|| CdpError::new(-32602, format!("Missing or invalid parameter: {key}")))
}

fn opt_str<'a>(params: &'a Json, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Json::as_str)
}

fn opt_f64(params: &Json, key: &str) -> Option<f64> {
    params.get(key).and_then(Json::as_f64)
}

fn opt_i64(params: &Json, key: &str) -> Option<i64> {
    params.get(key).and_then(Json::as_i64)
}

fn opt_bool(params: &Json, key: &str) -> Option<bool> {
    params.get(key).and_then(Json::as_bool)
}

fn raw_node_id_param(params: &Json) -> Option<u32> {
    params
        .get("nodeId")
        .and_then(Json::as_u32)
        .or_else(|| params.get("backendNodeId").and_then(Json::as_u32))
}

fn require_node(page: &WavePage, params: &Json) -> Result<NodeId, CdpError> {
    let raw = raw_node_id_param(params)
        .ok_or_else(|| CdpError::new(-32602, "Missing or invalid parameter: nodeId"))?;
    let node = NodeId::from_raw(raw).ok_or_else(|| CdpError::new(-32000, "Invalid nodeId"))?;
    if page.doc.links(node).is_none() {
        return Err(CdpError::new(-32000, "No node with given id found"));
    }
    Ok(node)
}

fn optional_scope_node(page: &WavePage, params: &Json) -> Result<NodeId, CdpError> {
    match raw_node_id_param(params) {
        Some(raw) if raw != 0 => {
            let node =
                NodeId::from_raw(raw).ok_or_else(|| CdpError::new(-32000, "Invalid nodeId"))?;
            if page.doc.links(node).is_none() {
                return Err(CdpError::new(-32000, "No node with given id found"));
            }
            Ok(node)
        }
        _ => Ok(page.document_root()),
    }
}

fn local_name_string(page: &WavePage, node: NodeId) -> String {
    match page.local_name(node) {
        Some(name) => {
            let text: &str = name.as_ref();
            text.to_owned()
        }
        None => String::new(),
    }
}

fn node_attributes_json(page: &WavePage, node: NodeId) -> Json {
    let mut attrs = Vec::new();
    for name in page.attribute_names(node) {
        let value = page
            .get_attribute(node, &LocalName::from(name.as_str()))
            .map(|(_, value)| value.to_owned())
            .unwrap_or_default();
        attrs.push(Json::String(name));
        attrs.push(Json::String(value));
    }
    Json::Array(attrs)
}

fn serialize_node(page: &WavePage, node: NodeId, depth: i64, document_url: Option<&str>) -> Json {
    let node_type = page.node_type(node);
    let children = page.child_nodes(node);
    let raw = f64::from(node.raw());
    let mut fields = vec![
        ("nodeId", Json::Number(raw)),
        ("backendNodeId", Json::Number(raw)),
        ("nodeType", Json::Number(f64::from(node_type))),
    ];
    let (node_name, local_name, node_value) = match node_type {
        1 => {
            let local = local_name_string(page, node);
            let is_html = page.namespace(node).is_some_and(|ns| ns.is_html());
            let node_name = if is_html {
                local.to_ascii_uppercase()
            } else {
                local.clone()
            };
            let local_name = if is_html {
                local.to_ascii_lowercase()
            } else {
                local
            };
            (node_name, local_name, String::new())
        }
        3 => ("#text".to_owned(), String::new(), page.text_content(node)),
        7 => (
            "#processing-instruction".to_owned(),
            String::new(),
            page.text_content(node),
        ),
        8 => (
            "#comment".to_owned(),
            String::new(),
            page.text_content(node),
        ),
        9 => ("#document".to_owned(), String::new(), String::new()),
        10 => ("html".to_owned(), String::new(), String::new()),
        11 => (
            "#document-fragment".to_owned(),
            String::new(),
            String::new(),
        ),
        _ => ("#unknown".to_owned(), String::new(), String::new()),
    };
    fields.push(("nodeName", Json::String(node_name)));
    fields.push(("localName", Json::String(local_name)));
    fields.push(("nodeValue", Json::String(node_value)));
    if let Some(url) = document_url
        && node_type == 9
    {
        fields.push(("documentURL", Json::String(url.to_owned())));
    }
    if node_type == 1 {
        fields.push(("attributes", node_attributes_json(page, node)));
    }
    fields.push(("childNodeCount", Json::Number(children.len() as f64)));
    if depth != 0 && !children.is_empty() {
        let child_depth = if depth < 0 { -1 } else { depth - 1 };
        let child_json = children
            .into_iter()
            .map(|child| serialize_node(page, child, child_depth, None))
            .collect();
        fields.push(("children", Json::Array(child_json)));
    }
    json_obj(fields)
}

fn cdp_runtime_evaluate(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let expression = require_str(params, "expression")?;
    let _return_by_value = opt_bool(params, "returnByValue").unwrap_or(false);
    let template = concat!(
        "(function(){var __ks_v;try{__ks_v=(0,eval)(__KS_EXPR__);}",
        "catch(__ks_e){return JSON.stringify({__ks_error:String((__ks_e&&__ks_e.stack)||__ks_e)});}",
        "var __ks_t=typeof __ks_v;",
        "if(__ks_t===\"undefined\")return JSON.stringify({t:\"undefined\"});",
        "if(__ks_v===null)return JSON.stringify({t:\"object\",j:\"null\",subtype:\"null\"});",
        "if(__ks_t===\"number\"){",
        "if(__ks_v!==__ks_v)return JSON.stringify({t:\"number\",s:\"NaN\"});",
        "if(__ks_v===Infinity)return JSON.stringify({t:\"number\",s:\"Infinity\"});",
        "if(__ks_v===-Infinity)return JSON.stringify({t:\"number\",s:\"-Infinity\"});",
        "}",
        "try{var __ks_j=JSON.stringify(__ks_v);",
        "if(__ks_j!==undefined)return JSON.stringify({t:__ks_t,j:__ks_j});",
        "}catch(__ks_e2){}",
        "return JSON.stringify({t:__ks_t,s:String(__ks_v)});})()"
    );
    let script = template.replace("__KS_EXPR__", &json_quote(expression));
    match engine.eval_js(&script) {
        Err(err) => Ok(json_obj(vec![(
            "exceptionDetails",
            json_obj(vec![("text", Json::String(err))]),
        )])),
        Ok(out) => {
            let envelope = match parse_json(&out) {
                Ok(value) => value,
                Err(_) => {
                    return Ok(json_obj(vec![(
                        "exceptionDetails",
                        json_obj(vec![(
                            "text",
                            Json::String(format!("Invalid evaluation result: {out}")),
                        )]),
                    )]));
                }
            };
            if let Some(err) = envelope.get("__ks_error").and_then(Json::as_str) {
                let exception = json_obj(vec![
                    ("type", Json::String("object".to_owned())),
                    ("subtype", Json::String("error".to_owned())),
                    ("description", Json::String(err.to_owned())),
                ]);
                return Ok(json_obj(vec![(
                    "exceptionDetails",
                    json_obj(vec![
                        ("text", Json::String(err.to_owned())),
                        ("exception", exception),
                    ]),
                )]));
            }
            let value_type = envelope
                .get("t")
                .and_then(Json::as_str)
                .unwrap_or("undefined");
            let remote = build_remote_object(&envelope, value_type);
            Ok(json_obj(vec![("result", remote)]))
        }
    }
}

fn build_remote_object(envelope: &Json, value_type: &str) -> Json {
    if value_type == "undefined" {
        return json_obj(vec![("type", Json::String("undefined".to_owned()))]);
    }
    if envelope.get("subtype").and_then(Json::as_str) == Some("null") {
        return json_obj(vec![
            ("type", Json::String("object".to_owned())),
            ("subtype", Json::String("null".to_owned())),
            ("value", Json::Null),
        ]);
    }
    if let Some(json_text) = envelope.get("j").and_then(Json::as_str) {
        let parsed = parse_json(json_text).unwrap_or_else(|_| Json::String(json_text.to_owned()));
        let mut fields = vec![("type", Json::String(value_type.to_owned()))];
        if value_type == "object" && matches!(&parsed, Json::Null) {
            fields.push(("subtype", Json::String("null".to_owned())));
        }
        fields.push(("value", parsed));
        return json_obj(fields);
    }
    if let Some(text) = envelope.get("s").and_then(Json::as_str) {
        if value_type == "number" {
            return json_obj(vec![
                ("type", Json::String("number".to_owned())),
                ("unserializableValue", Json::String(text.to_owned())),
                ("description", Json::String(text.to_owned())),
            ]);
        }
        if value_type == "function" || value_type == "object" {
            return json_obj(vec![
                ("type", Json::String(value_type.to_owned())),
                ("description", Json::String(text.to_owned())),
            ]);
        }
        return json_obj(vec![
            ("type", Json::String(value_type.to_owned())),
            ("value", Json::String(text.to_owned())),
        ]);
    }
    json_obj(vec![("type", Json::String(value_type.to_owned()))])
}

fn cdp_page_set_document_content(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let html = require_str(params, "html")?;
    let url = engine.state.borrow().url.to_string();
    let _metrics = engine.load_page(&url, html, &[], true, true);
    Ok(json_obj(Vec::new()))
}

fn cdp_page_get_frame_tree(engine: &crate::WaveWindEngine) -> CdpResult {
    let url = engine.state.borrow().url.to_string();
    let frame = json_obj(vec![
        ("id", Json::String("main".to_owned())),
        ("url", Json::String(url)),
        ("mimeType", Json::String("text/html".to_owned())),
    ]);
    Ok(json_obj(vec![(
        "frameTree",
        json_obj(vec![("frame", frame)]),
    )]))
}

fn cdp_emulation_set_device_metrics_override(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let width = opt_f64(params, "width")
        .ok_or_else(|| CdpError::new(-32602, "Missing or invalid parameter: width"))?;
    let height = opt_f64(params, "height")
        .ok_or_else(|| CdpError::new(-32602, "Missing or invalid parameter: height"))?;
    let scale = opt_f64(params, "deviceScaleFactor");
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let current = page.doc.viewport();
    page.doc.set_viewport(Viewport {
        width: width.max(0.0) as f32,
        height: height.max(0.0) as f32,
        hidpi_scale: scale
            .map(|value| value.max(0.0) as f32)
            .unwrap_or(current.hidpi_scale),
    });
    page.layout_dirty = true;
    Ok(json_obj(Vec::new()))
}

fn cdp_dom_get_document(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let depth = opt_i64(params, "depth").unwrap_or(1);
    let state = engine.state.borrow();
    let root = state.page.document_root();
    let url = state.url.to_string();
    let node = serialize_node(&state.page, root, depth, Some(&url));
    Ok(json_obj(vec![("root", node)]))
}

fn cdp_dom_query_selector(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let selector = require_str(params, "selector")?;
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let scope = optional_scope_node(page, params)?;
    let found = page
        .query_selector(scope, selector)
        .map_err(|err| CdpError::new(-32000, err))?;
    let node_id = found.map(|node| node.raw()).unwrap_or(0);
    Ok(json_obj(vec![("nodeId", Json::Number(f64::from(node_id)))]))
}

fn cdp_dom_query_selector_all(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let selector = require_str(params, "selector")?;
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let scope = optional_scope_node(page, params)?;
    let nodes = page
        .query_selector_all(scope, selector)
        .map_err(|err| CdpError::new(-32000, err))?;
    let ids = nodes
        .into_iter()
        .map(|node| Json::Number(f64::from(node.raw())))
        .collect();
    Ok(json_obj(vec![("nodeIds", Json::Array(ids))]))
}

fn cdp_dom_get_outer_html(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let state = engine.state.borrow();
    let page = &state.page;
    let node = require_node(page, params)?;
    let html = page.outer_html(node);
    Ok(json_obj(vec![("outerHTML", Json::String(html))]))
}

fn cdp_dom_get_attributes(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let state = engine.state.borrow();
    let page = &state.page;
    let node = require_node(page, params)?;
    Ok(json_obj(vec![(
        "attributes",
        node_attributes_json(page, node),
    )]))
}

fn cdp_dom_set_attribute_value(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let name = require_str(params, "name")?;
    let value = opt_str(params, "value").unwrap_or("");
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let node = require_node(page, params)?;
    if page.local_name(node).is_none() {
        return Err(CdpError::new(-32000, "Node is not an Element"));
    }
    if !page.set_attribute(node, LocalName::from(name), value) {
        return Err(CdpError::new(-32000, "Failed to set attribute"));
    }
    Ok(json_obj(Vec::new()))
}

fn cdp_dom_remove_attribute(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let name = require_str(params, "name")?;
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let node = require_node(page, params)?;
    if page.local_name(node).is_none() {
        return Err(CdpError::new(-32000, "Node is not an Element"));
    }
    let _ = page.remove_attribute(node, &LocalName::from(name));
    Ok(json_obj(Vec::new()))
}

fn cdp_dom_remove_node(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let node = require_node(page, params)?;
    if node == page.document_root() {
        return Err(CdpError::new(-32000, "Cannot remove document node"));
    }
    if let Some(parent) = page.parent_node(node) {
        let _ = page.remove_child(parent, node);
    }
    Ok(json_obj(Vec::new()))
}

fn rect_quad(rect: PhysicalRect) -> Json {
    let x = f64::from(rect.x);
    let y = f64::from(rect.y);
    let width = f64::from(rect.width);
    let height = f64::from(rect.height);
    Json::Array(vec![
        Json::Number(x),
        Json::Number(y),
        Json::Number(x + width),
        Json::Number(y),
        Json::Number(x + width),
        Json::Number(y + height),
        Json::Number(x),
        Json::Number(y + height),
    ])
}

fn cdp_dom_get_box_model(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let node = require_node(page, params)?;
    let rect = page.bounding_client_rect(node);
    let quad = rect_quad(rect);
    let model = json_obj(vec![
        ("content", quad.clone()),
        ("padding", quad.clone()),
        ("border", quad.clone()),
        ("margin", quad),
        ("width", Json::Number(f64::from(rect.width))),
        ("height", Json::Number(f64::from(rect.height))),
    ]);
    Ok(json_obj(vec![("model", model)]))
}

fn computed_value_for_cv(cv: &style::properties::ComputedValues, prop: &str) -> String {
    let Ok(id) = PropertyId::parse_enabled_for_all_content(prop) else {
        return String::new();
    };
    match id.longhand_id() {
        Some(longhand) => cv.computed_value_to_string(PropertyDeclarationId::Longhand(longhand)),
        None => match &id {
            PropertyId::Custom(name) => {
                cv.computed_value_to_string(PropertyDeclarationId::Custom(name))
            }
            _ => String::new(),
        },
    }
}

fn cdp_css_get_computed_style_for_node(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let node = require_node(page, params)?;
    page.doc.resolve_styles();
    let entries = page
        .doc
        .with_computed_style(node, |cv| {
            COMPUTED_STYLE_PROPS
                .iter()
                .filter_map(|&prop| {
                    let value = computed_value_for_cv(cv, prop);
                    if value.is_empty() {
                        None
                    } else {
                        Some(json_obj(vec![
                            ("name", Json::String(prop.to_owned())),
                            ("value", Json::String(value)),
                        ]))
                    }
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Ok(json_obj(vec![("computedStyle", Json::Array(entries))]))
}

fn js_bool(value: bool) -> Value {
    if value { Value::TRUE } else { Value::FALSE }
}

fn set_event_prop(vm: &mut Vm, host: &mut WaveWindHost, obj: Value, name: &str, value: Value) {
    let atom = vm.intern(name);
    let _ = wind::vm::set_property(vm, host, obj, atom, value, false);
}

fn set_event_num(vm: &mut Vm, host: &mut WaveWindHost, obj: Value, name: &str, value: f64) {
    set_event_prop(vm, host, obj, name, Value::from_number(value));
}

fn set_event_int(vm: &mut Vm, host: &mut WaveWindHost, obj: Value, name: &str, value: i32) {
    set_event_prop(vm, host, obj, name, Value::from_i32(value));
}

fn set_event_bool(vm: &mut Vm, host: &mut WaveWindHost, obj: Value, name: &str, value: bool) {
    set_event_prop(vm, host, obj, name, js_bool(value));
}

fn set_event_str(vm: &mut Vm, host: &mut WaveWindHost, obj: Value, name: &str, value: &str) {
    let value = crate::strings::intern_js_str(vm, value);
    set_event_prop(vm, host, obj, name, value);
}

fn dispatch_simple_event(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    event_type: &str,
    bubbles: bool,
    cancelable: bool,
) -> bool {
    let target_val = crate::state::with_state_mut(|state| state.wrap_node(vm, target));
    let event =
        crate::web_apis::create_event_obj(vm, host, "Event", event_type, bubbles, cancelable);
    crate::dom_bindings::dispatch_event_on(vm, host, TargetKey::Node(target), target_val, event)
        .unwrap_or(true)
}

fn hit_test_node(page: &mut WavePage, x: f64, y: f64) -> NodeId {
    if let Some(mut node) = page.element_from_point(x as f32, y as f32) {
        loop {
            if page.node_type(node) == 1 {
                return node;
            }
            match page.parent_node(node) {
                Some(parent) => node = parent,
                None => break,
            }
        }
    }
    page.body_element()
        .or_else(|| page.document_element())
        .unwrap_or_else(|| page.document_root())
}

fn is_focusable(page: &WavePage, node: NodeId) -> bool {
    let tag = local_name_string(page, node);
    if matches!(
        tag.as_str(),
        "input" | "textarea" | "select" | "button" | "a" | "summary" | "iframe"
    ) {
        return true;
    }
    if page.has_attribute(node, &LocalName::from("tabindex")) {
        return true;
    }
    if let Some((_, value)) = page.get_attribute(node, &LocalName::from("contenteditable")) {
        return !value.eq_ignore_ascii_case("false");
    }
    false
}

fn is_editable(page: &WavePage, node: NodeId) -> bool {
    let tag = local_name_string(page, node);
    if matches!(tag.as_str(), "input" | "textarea") {
        return true;
    }
    if let Some((_, value)) = page.get_attribute(node, &LocalName::from("contenteditable")) {
        return !value.eq_ignore_ascii_case("false");
    }
    false
}

fn dispatch_mouse_event_on(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    event_type: &str,
    x: f64,
    y: f64,
    offset_x: f64,
    offset_y: f64,
    button: i32,
    buttons: i32,
    click_count: i32,
    modifiers: i32,
) -> bool {
    let target_val = crate::state::with_state_mut(|state| state.wrap_node(vm, target));
    let event = crate::web_apis::create_event_obj(vm, host, "MouseEvent", event_type, true, true);
    set_event_num(vm, host, event, "clientX", x);
    set_event_num(vm, host, event, "clientY", y);
    set_event_num(vm, host, event, "pageX", x);
    set_event_num(vm, host, event, "pageY", y);
    set_event_num(vm, host, event, "screenX", x);
    set_event_num(vm, host, event, "screenY", y);
    set_event_num(vm, host, event, "offsetX", offset_x);
    set_event_num(vm, host, event, "offsetY", offset_y);
    set_event_num(vm, host, event, "x", x);
    set_event_num(vm, host, event, "y", y);
    set_event_int(vm, host, event, "button", button);
    set_event_int(vm, host, event, "buttons", buttons);
    set_event_int(vm, host, event, "detail", click_count);
    set_event_bool(vm, host, event, "ctrlKey", modifiers & 2 != 0);
    set_event_bool(vm, host, event, "shiftKey", modifiers & 8 != 0);
    set_event_bool(vm, host, event, "altKey", modifiers & 1 != 0);
    set_event_bool(vm, host, event, "metaKey", modifiers & 4 != 0);
    crate::dom_bindings::dispatch_event_on(vm, host, TargetKey::Node(target), target_val, event)
        .unwrap_or(true)
}

fn dispatch_keyboard_event_on(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    event_type: &str,
    key: &str,
    code: &str,
    text: Option<&str>,
    key_code: i32,
    char_code: i32,
    modifiers: i32,
) -> bool {
    let target_val = crate::state::with_state_mut(|state| state.wrap_node(vm, target));
    let event =
        crate::web_apis::create_event_obj(vm, host, "KeyboardEvent", event_type, true, true);
    set_event_str(vm, host, event, "key", key);
    set_event_str(vm, host, event, "code", code);
    set_event_int(vm, host, event, "keyCode", key_code);
    set_event_int(vm, host, event, "which", key_code);
    set_event_int(vm, host, event, "charCode", char_code);
    if let Some(text) = text {
        set_event_str(vm, host, event, "text", text);
    }
    set_event_bool(vm, host, event, "ctrlKey", modifiers & 2 != 0);
    set_event_bool(vm, host, event, "shiftKey", modifiers & 8 != 0);
    set_event_bool(vm, host, event, "altKey", modifiers & 1 != 0);
    set_event_bool(vm, host, event, "metaKey", modifiers & 4 != 0);
    crate::dom_bindings::dispatch_event_on(vm, host, TargetKey::Node(target), target_val, event)
        .unwrap_or(true)
}

fn insert_text_at_target(vm: &mut Vm, host: &mut WaveWindHost, target: NodeId, text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    let changed = {
        let mut state = host.state.borrow_mut();
        let page = &mut state.page;
        if !is_editable(page, target) {
            false
        } else {
            let tag = local_name_string(page, target);
            if tag == "input" || tag == "textarea" {
                let current = page.input_value(target);
                page.set_input_value(target, &format!("{current}{text}"));
            } else {
                let current = page.text_content(target);
                page.set_text_content(target, &format!("{current}{text}"));
            }
            true
        }
    };
    if changed {
        let target_val = crate::state::with_state_mut(|state| state.wrap_node(vm, target));
        let event = crate::web_apis::create_event_obj(vm, host, "InputEvent", "input", true, false);
        set_event_str(vm, host, event, "data", text);
        set_event_str(vm, host, event, "inputType", "insertText");
        let _ = crate::dom_bindings::dispatch_event_on(
            vm,
            host,
            TargetKey::Node(target),
            target_val,
            event,
        );
    }
    changed
}

fn delete_last_char_at_target(vm: &mut Vm, host: &mut WaveWindHost, target: NodeId) -> bool {
    let changed = {
        let mut state = host.state.borrow_mut();
        let page = &mut state.page;
        if !is_editable(page, target) {
            false
        } else {
            let tag = local_name_string(page, target);
            let current = if tag == "input" || tag == "textarea" {
                page.input_value(target)
            } else {
                page.text_content(target)
            };
            let mut chars: Vec<char> = current.chars().collect();
            if chars.pop().is_some() {
                let next: String = chars.into_iter().collect();
                if tag == "input" || tag == "textarea" {
                    page.set_input_value(target, &next);
                } else {
                    page.set_text_content(target, &next);
                }
                true
            } else {
                false
            }
        }
    };
    if changed {
        let target_val = crate::state::with_state_mut(|state| state.wrap_node(vm, target));
        let event = crate::web_apis::create_event_obj(vm, host, "InputEvent", "input", true, false);
        set_event_str(vm, host, event, "data", "");
        set_event_str(vm, host, event, "inputType", "deleteContentBackward");
        let _ = crate::dom_bindings::dispatch_event_on(
            vm,
            host,
            TargetKey::Node(target),
            target_val,
            event,
        );
    }
    changed
}

fn activate_click_default(vm: &mut Vm, host: &mut WaveWindHost, target: NodeId) -> bool {
    let (is_checkbox, is_radio, was_checked) = {
        let state = host.state.borrow();
        let page = &state.page;
        let tag = local_name_string(page, target);
        let input_type = if tag == "input" {
            page.get_attribute(target, &LocalName::from("type"))
                .map(|(_, value)| value.trim().to_ascii_lowercase())
                .unwrap_or_else(|| "text".to_owned())
        } else {
            String::new()
        };
        let is_checkbox = input_type == "checkbox";
        let is_radio = input_type == "radio";
        let was_checked = if is_checkbox || is_radio {
            page.input_checked(target)
        } else {
            false
        };
        (is_checkbox, is_radio, was_checked)
    };
    if !is_checkbox && !is_radio {
        return false;
    }
    {
        let mut state = host.state.borrow_mut();
        let page = &mut state.page;
        if is_checkbox {
            page.set_input_checked(target, !was_checked);
        } else {
            page.set_input_checked(target, true);
            let name = page
                .get_attribute(target, &LocalName::from("name"))
                .map(|(_, value)| value.to_owned());
            if let Some(name) = name
                && !name.is_empty()
            {
                let root = page.get_root_node(target);
                let inputs = page.get_elements_by_tag_name(root, "input");
                for other in inputs {
                    if other == target {
                        continue;
                    }
                    let other_name = page
                        .get_attribute(other, &LocalName::from("name"))
                        .map(|(_, value)| value.to_owned());
                    let other_type = page
                        .get_attribute(other, &LocalName::from("type"))
                        .map(|(_, value)| value.to_owned());
                    if other_name.as_deref() == Some(name.as_str())
                        && other_type.is_some_and(|value| value.eq_ignore_ascii_case("radio"))
                        && page.input_checked(other)
                    {
                        page.set_input_checked(other, false);
                    }
                }
            }
        }
    }
    let _ = dispatch_simple_event(vm, host, target, "input", true, false);
    let _ = dispatch_simple_event(vm, host, target, "change", true, false);
    true
}

fn mouse_button_index(button: &str) -> i32 {
    match button {
        "left" => 0,
        "middle" => 1,
        "right" => 2,
        "back" => 3,
        "forward" => 4,
        "none" | "" => 0,
        other => other.parse::<i32>().unwrap_or(0),
    }
}

fn cdp_input_dispatch_mouse_event(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let event_type = require_str(params, "type")?;
    let x = opt_f64(params, "x")
        .ok_or_else(|| CdpError::new(-32602, "Missing or invalid parameter: x"))?;
    let y = opt_f64(params, "y")
        .ok_or_else(|| CdpError::new(-32602, "Missing or invalid parameter: y"))?;
    let button = mouse_button_index(opt_str(params, "button").unwrap_or("left"));
    let click_count = opt_i64(params, "clickCount").unwrap_or(1) as i32;
    let modifiers = opt_i64(params, "modifiers").unwrap_or(0) as i32;
    let buttons = opt_i64(params, "buttons")
        .map(|value| value as i32)
        .unwrap_or_else(|| {
            if event_type == "mousePressed" {
                match button {
                    0 => 1,
                    1 => 4,
                    2 => 2,
                    other => 1i32 << other.clamp(0, 30),
                }
            } else {
                0
            }
        });
    let (target, offset_x, offset_y, focus_changed) = {
        let mut state = engine.state.borrow_mut();
        let page = &mut state.page;
        let target = hit_test_node(page, x, y);
        let rect = page.bounding_client_rect(target);
        let offset_x = x - f64::from(rect.x);
        let offset_y = y - f64::from(rect.y);
        let focus_changed = if event_type == "mousePressed" && is_focusable(page, target) {
            page.doc.get_focussed_node_id() != Some(target) && page.doc.set_focus_to(target)
        } else {
            false
        };
        (target, offset_x, offset_y, focus_changed)
    };
    let mut host = WaveWindHost::new(Rc::clone(&engine.state));
    let _guard = StateGuard::enter(&engine.state);
    if focus_changed {
        let _ = dispatch_simple_event(
            &mut engine.realm.vm,
            &mut host,
            target,
            "focus",
            false,
            false,
        );
        let _ = dispatch_simple_event(
            &mut engine.realm.vm,
            &mut host,
            target,
            "focusin",
            true,
            false,
        );
    }
    let vm = &mut engine.realm.vm;
    match event_type {
        "mousePressed" => {
            let _ = dispatch_mouse_event_on(
                &mut *vm,
                &mut host,
                target,
                "mousedown",
                x,
                y,
                offset_x,
                offset_y,
                button,
                buttons,
                click_count,
                modifiers,
            );
        }
        "mouseReleased" => {
            let _ = dispatch_mouse_event_on(
                &mut *vm,
                &mut host,
                target,
                "mouseup",
                x,
                y,
                offset_x,
                offset_y,
                button,
                buttons,
                click_count,
                modifiers,
            );
            if button == 0 {
                let not_canceled = dispatch_mouse_event_on(
                    &mut *vm,
                    &mut host,
                    target,
                    "click",
                    x,
                    y,
                    offset_x,
                    offset_y,
                    button,
                    0,
                    click_count,
                    modifiers,
                );
                if not_canceled {
                    let _ = activate_click_default(&mut *vm, &mut host, target);
                }
            }
        }
        "mouseMoved" => {
            let _ = dispatch_mouse_event_on(
                &mut *vm,
                &mut host,
                target,
                "mousemove",
                x,
                y,
                offset_x,
                offset_y,
                button,
                buttons,
                click_count,
                modifiers,
            );
        }
        other => {
            return Err(CdpError::new(
                -32602,
                format!("Unsupported mouse event type: {other}"),
            ));
        }
    }
    let _ = crate::web_apis::drain_timers_and_microtasks(vm, &mut host, 256, false, 0.0);
    Ok(json_obj(Vec::new()))
}

fn cdp_input_dispatch_key_event(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let event_type = require_str(params, "type")?;
    let key = opt_str(params, "key").unwrap_or("");
    let code = opt_str(params, "code").unwrap_or("");
    let text = opt_str(params, "text")
        .or_else(|| opt_str(params, "unmodifiedText"))
        .unwrap_or("");
    let modifiers = opt_i64(params, "modifiers").unwrap_or(0) as i32;
    let key_code = opt_i64(params, "windowsVirtualKeyCode")
        .or_else(|| opt_i64(params, "nativeVirtualKeyCode"))
        .map(|value| value as i32)
        .unwrap_or_else(|| key.chars().next().map(|ch| ch as i32).unwrap_or(0));
    let char_code = if text.is_empty() {
        0
    } else {
        text.chars().next().map(|ch| ch as i32).unwrap_or(0)
    };
    let target = {
        let mut state = engine.state.borrow_mut();
        let page = &mut state.page;
        page.active_element()
            .or_else(|| page.body_element())
            .or_else(|| page.document_element())
            .unwrap_or_else(|| page.document_root())
    };
    let mut host = WaveWindHost::new(Rc::clone(&engine.state));
    let _guard = StateGuard::enter(&engine.state);
    let vm = &mut engine.realm.vm;
    match event_type {
        "keyDown" | "rawKeyDown" => {
            let not_canceled = dispatch_keyboard_event_on(
                &mut *vm,
                &mut host,
                target,
                "keydown",
                key,
                code,
                Some(text),
                key_code,
                0,
                modifiers,
            );
            if not_canceled {
                if !text.is_empty() {
                    let press_ok = dispatch_keyboard_event_on(
                        &mut *vm,
                        &mut host,
                        target,
                        "keypress",
                        key,
                        code,
                        Some(text),
                        key_code,
                        char_code,
                        modifiers,
                    );
                    if press_ok {
                        let _ = insert_text_at_target(&mut *vm, &mut host, target, text);
                    }
                } else if key == "Backspace" {
                    let _ = delete_last_char_at_target(&mut *vm, &mut host, target);
                }
            }
        }
        "char" => {
            let effective_text = if text.is_empty() { key } else { text };
            let press_ok = dispatch_keyboard_event_on(
                &mut *vm,
                &mut host,
                target,
                "keypress",
                key,
                code,
                Some(effective_text),
                key_code,
                char_code,
                modifiers,
            );
            if press_ok && !effective_text.is_empty() {
                let _ = insert_text_at_target(&mut *vm, &mut host, target, effective_text);
            }
        }
        "keyUp" => {
            let _ = dispatch_keyboard_event_on(
                &mut *vm, &mut host, target, "keyup", key, code, None, key_code, 0, modifiers,
            );
        }
        other => {
            return Err(CdpError::new(
                -32602,
                format!("Unsupported key event type: {other}"),
            ));
        }
    }
    let _ = crate::web_apis::drain_timers_and_microtasks(vm, &mut host, 256, false, 0.0);
    Ok(json_obj(Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WaveWindEngine;

    fn call(engine: &mut WaveWindEngine, method: &str, params: &str) -> Json {
        let response = dispatch_cdp(engine, method, params);
        parse_json(&response).expect("valid response JSON")
    }

    fn result_of(response: &Json) -> &Json {
        response.get("result").expect("result envelope")
    }

    fn find_node<'a>(node: &'a Json, predicate: &impl Fn(&Json) -> bool) -> Option<&'a Json> {
        if predicate(node) {
            return Some(node);
        }
        if let Some(Json::Array(children)) = node.get("children") {
            for child in children {
                if let Some(found) = find_node(child, predicate) {
                    return Some(found);
                }
            }
        }
        None
    }

    fn node_str<'a>(node: &'a Json, key: &str) -> &'a str {
        node.get(key).and_then(Json::as_str).unwrap_or("")
    }

    fn node_num(node: &Json, key: &str) -> f64 {
        node.get(key).and_then(Json::as_f64).unwrap_or(f64::NAN)
    }

    #[test]
    fn json_parser_and_serializer_roundtrip() {
        let value = parse_json(r#"{"a":1,"b":"x\n","c":[true,null,2.5],"d":{"e":-3}}"#)
            .expect("parse object");
        assert_eq!(value.get("a").and_then(Json::as_f64), Some(1.0));
        assert_eq!(value.get("b").and_then(Json::as_str), Some("x\n"));
        match value.get("c") {
            Some(Json::Array(items)) => {
                assert_eq!(items.len(), 3);
                assert_eq!(items[0], Json::Bool(true));
                assert_eq!(items[1], Json::Null);
                assert_eq!(items[2], Json::Number(2.5));
            }
            other => panic!("unexpected c value: {other:?}"),
        }
        assert_eq!(
            value
                .get("d")
                .and_then(|item| item.get("e"))
                .and_then(Json::as_f64),
            Some(-3.0)
        );
        let escaped = json_quote("a\"b\\c\n");
        assert_eq!(
            parse_json(&escaped).expect("parse escaped string"),
            Json::String("a\"b\\c\n".to_owned())
        );
        assert!(parse_json("{bad").is_err());
        assert!(parse_json("").is_err());
    }

    #[test]
    fn runtime_evaluate_reports_typed_values_and_exceptions() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let response = call(
            &mut engine,
            "Runtime.evaluate",
            r#"{"expression":"1 + 2","returnByValue":true}"#,
        );
        let remote = result_of(&response).get("result").expect("remote object");
        assert_eq!(node_str(remote, "type"), "number");
        assert_eq!(remote.get("value").and_then(Json::as_f64), Some(3.0));

        let response = call(
            &mut engine,
            "Runtime.evaluate",
            r#"{"expression":"'a' + 'b'","returnByValue":true}"#,
        );
        let remote = result_of(&response).get("result").expect("remote object");
        assert_eq!(node_str(remote, "type"), "string");
        assert_eq!(node_str(remote, "value"), "ab");

        let response = call(
            &mut engine,
            "Runtime.evaluate",
            r#"{"expression":"({x: 7, y: [1, 2]})","returnByValue":true}"#,
        );
        let remote = result_of(&response).get("result").expect("remote object");
        assert_eq!(node_str(remote, "type"), "object");
        assert_eq!(
            remote
                .get("value")
                .and_then(|value| value.get("x"))
                .and_then(Json::as_f64),
            Some(7.0)
        );

        let response = call(
            &mut engine,
            "Runtime.evaluate",
            r#"{"expression":"throw new Error('boom')"}"#,
        );
        let text = result_of(&response)
            .get("exceptionDetails")
            .and_then(|details| details.get("text"))
            .and_then(Json::as_str)
            .unwrap_or("");
        assert!(text.contains("boom"), "exception text: {text}");
    }

    #[test]
    fn dom_get_document_query_and_outer_html() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let html = "<!doctype html><html><head><title>t</title></head><body><div id=\"app\" class=\"box\"><p id=\"p\">hello</p></div></body></html>";
        let params = json_obj(vec![("html", Json::String(html.to_owned()))]).to_json_string();
        let response = call(&mut engine, "Page.setDocumentContent", &params);
        assert!(response.get("error").is_none(), "setDocumentContent failed");

        let response = call(
            &mut engine,
            "DOM.getDocument",
            r#"{"depth":-1,"pierce":false}"#,
        );
        let root = result_of(&response).get("root").expect("root node");
        assert_eq!(node_num(root, "nodeType"), 9.0);
        assert_eq!(node_str(root, "nodeName"), "#document");
        let div = find_node(root, &|node| node_str(node, "localName") == "div").expect("div node");
        assert_eq!(node_str(div, "nodeName"), "DIV");
        let attrs = match div.get("attributes") {
            Some(Json::Array(items)) => items
                .iter()
                .filter_map(Json::as_str)
                .collect::<Vec<_>>()
                .join(","),
            _ => String::new(),
        };
        assert!(attrs.contains("id,app"), "attrs: {attrs}");
        assert!(attrs.contains("class,box"), "attrs: {attrs}");

        let root_id = node_num(root, "nodeId");
        let query_params = json_obj(vec![
            ("nodeId", Json::Number(root_id)),
            ("selector", Json::String("#p".to_owned())),
        ])
        .to_json_string();
        let response = call(&mut engine, "DOM.querySelector", &query_params);
        let p_id = result_of(&response)
            .get("nodeId")
            .and_then(Json::as_f64)
            .expect("querySelector nodeId");
        assert!(p_id > 0.0);

        let outer_params = json_obj(vec![("nodeId", Json::Number(p_id))]).to_json_string();
        let response = call(&mut engine, "DOM.getOuterHTML", &outer_params);
        let outer = result_of(&response)
            .get("outerHTML")
            .and_then(Json::as_str)
            .unwrap_or("");
        assert!(outer.contains("<p"), "outerHTML: {outer}");
        assert!(outer.contains("hello"), "outerHTML: {outer}");

        let all_params = json_obj(vec![
            ("nodeId", Json::Number(root_id)),
            ("selector", Json::String("div, p".to_owned())),
        ])
        .to_json_string();
        let response = call(&mut engine, "DOM.querySelectorAll", &all_params);
        let count = match result_of(&response).get("nodeIds") {
            Some(Json::Array(items)) => items.len(),
            _ => 0,
        };
        assert!(count >= 2, "querySelectorAll count: {count}");
    }

    #[test]
    fn emulation_set_device_metrics_updates_viewport() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let response = call(
            &mut engine,
            "Emulation.setDeviceMetricsOverride",
            r#"{"width":1024,"height":768,"deviceScaleFactor":1,"mobile":false}"#,
        );
        assert!(response.get("error").is_none());
        let (width, height) = {
            let state = engine.state.borrow();
            let viewport = state.page.doc.viewport();
            (viewport.width, viewport.height)
        };
        assert_eq!(width, 1024.0);
        assert_eq!(height, 768.0);
        let response = call(
            &mut engine,
            "Runtime.evaluate",
            r#"{"expression":"window.innerWidth + 'x' + window.innerHeight","returnByValue":true}"#,
        );
        let remote = result_of(&response).get("result").expect("remote object");
        assert_eq!(node_str(remote, "value"), "1024x768");
    }
}
