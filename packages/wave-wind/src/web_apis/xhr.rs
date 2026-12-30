// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `XMLHttpRequest` implementation and prototype installer.

use encoding_rs::{Encoding, UTF_8};
use wind::error::JsError;
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, define_own_property, is_callable};

use crate::state::{
    FetchResponse, PendingXhr, install_accessor, install_ctor, install_data, install_method,
    make_js_array, make_proto, with_state, with_state_mut,
};
use crate::strings::intern_js_str;

use super::helpers::{
    arg, arg_string, bool_val, define_hidden, define_hidden_str, define_prop, define_str_prop,
    get_hidden, get_hidden_string, get_prop_bool, get_prop_named, global_value,
    illegal_constructor, json_parse, new_object_with_proto, proto_of_global, registry_get,
    registry_set, set_hidden, set_prop_named, str_value, this_obj, to_bool, value_to_number,
    value_to_string,
};
use super::event_init::create_event_obj;
use super::event_dispatch::{dispatch_object_event, target_key_for_value};
use super::timers::timer_schedule;
use super::dom_exception::throw_dom_exception;
use super::encoding::make_uint8_array;
use super::headers::{
    bytes_to_uint8_array, get_hidden_string_array, js_array_to_bytes, set_hidden_string_array,
};
use super::fetch::{body_value_parts, set_header_if_missing, status_text_for};
use super::blob::{blob_url_lookup, new_blob_object};

// XMLHttpRequest

pub(super) fn xhr_dispatch(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    event_type: &str,
) {
    let event = create_event_obj(vm, host, "Event", event_type, false, false);
    let _ = dispatch_object_event(vm, host, obj, event);
}

const XHR_EVENT_HANDLERS: &[(&str, &str)] = &[
    ("onreadystatechange", "readystatechange"),
    ("onload", "load"),
    ("onerror", "error"),
    ("onloadend", "loadend"),
    ("onprogress", "progress"),
    ("onabort", "abort"),
    ("ontimeout", "timeout"),
    ("onloadstart", "loadstart"),
];

fn xhr_handler_hidden_key(event_name: &str) -> String {
    format!("__ks_evh_{event_name}")
}

fn xhr_handler_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let Some(&(_, event_name)) = XHR_EVENT_HANDLERS.get(magic as usize) else {
        return Ok(Value::NULL);
    };
    let key = xhr_handler_hidden_key(event_name);
    let value = get_hidden(vm, host, obj, &key)?;
    if value.is_null() || value.is_undefined() {
        Ok(Value::NULL)
    } else {
        Ok(value)
    }
}

fn xhr_handler_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let Some(&(_, event_name)) = XHR_EVENT_HANDLERS.get(magic as usize) else {
        return Ok(Value::UNDEFINED);
    };
    let hidden_key = xhr_handler_hidden_key(event_name);
    let old = get_hidden(vm, host, obj, &hidden_key)?;
    let key = target_key_for_value(vm, this);
    if let Some(key) = key
        && !old.is_nullish()
    {
        let atom = vm.intern(event_name);
        with_state_mut(|s| {
            s.events.remove_listener(key, atom, old, false);
        });
    }
    let value = arg(args, 0);
    let handler = if is_callable(vm, value) {
        value
    } else {
        Value::NULL
    };
    define_hidden(vm, host, obj, &hidden_key, handler);
    if let Some(key) = key
        && !handler.is_null()
    {
        let atom = vm.intern(event_name);
        with_state_mut(|s| {
            s.events
                .add_listener(key, atom, event_name, handler, false, false, false);
        });
    }
    Ok(Value::UNDEFINED)
}

fn install_xhr_handler_accessor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proto: ObjectId,
    index: usize,
) {
    let Some(&(name, _)) = XHR_EVENT_HANDLERS.get(index) else {
        return;
    };
    let atom = vm.intern(name);
    let get = vm.register_magic_native(atom, xhr_handler_get, index as u16);
    let set = vm.register_magic_native(atom, xhr_handler_set, index as u16);
    let key = intern_js_str(vm, name);
    let desc = PropDesc {
        value: None,
        writable: None,
        get: Some(get),
        set: Some(set),
        enumerable: Some(true),
        configurable: Some(true),
    };
    let _ = define_own_property(vm, host, Value::from_object(proto), key, &desc);
}

/// One async XHR response delivered by `__ks.deliverXhr`.
pub(crate) struct XhrReply<'a> {
    pub ok: bool,
    pub status: u16,
    pub status_text: &'a str,
    pub headers: &'a [(String, String)],
    pub body: &'a [u8],
    pub url: &'a str,
}

const XML_PARSERERROR_NS: &str = "http://www.mozilla.org/newlayout/xml/parsererror.xml";

fn xhr_ready_state(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value) -> i32 {
    get_prop_named(vm, host, this, "readyState")
        .ok()
        .and_then(|value| value.as_i32())
        .unwrap_or(0)
}

fn xhr_bump_generation(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<i32, JsError> {
    let next = get_hidden(vm, host, obj, "__ks_generation")
        .ok()
        .and_then(|value| value.as_i32())
        .unwrap_or(0)
        .wrapping_add(1);
    set_hidden(vm, host, obj, "__ks_generation", Value::from_i32(next))?;
    Ok(next)
}

fn xhr_send_still_current(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    generation: i32,
) -> bool {
    let current = get_hidden(vm, host, obj, "__ks_generation")
        .ok()
        .and_then(|value| value.as_i32())
        .unwrap_or(0);
    if current != generation {
        return false;
    }
    let sent = get_hidden(vm, host, obj, "__ks_sent")
        .map(|value| to_bool(vm, value))
        .unwrap_or(false);
    let aborted = get_hidden(vm, host, obj, "__ks_aborted")
        .map(|value| to_bool(vm, value))
        .unwrap_or(false);
    sent && !aborted
}

fn xhr_with_credentials_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let value = get_hidden(vm, host, obj, "__ks_with_credentials")?;
    Ok(if to_bool(vm, value) {
        Value::TRUE
    } else {
        Value::FALSE
    })
}

fn xhr_with_credentials_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ready = xhr_ready_state(vm, host, this);
    let sent = get_hidden(vm, host, obj, "__ks_sent")
        .map(|value| to_bool(vm, value))
        .unwrap_or(false);
    if (ready != 0 && ready != 1) || sent {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "Invalid state",
        ));
    }
    let flag = if to_bool(vm, arg(args, 0)) {
        Value::TRUE
    } else {
        Value::FALSE
    };
    set_hidden(vm, host, obj, "__ks_with_credentials", flag)?;
    Ok(Value::UNDEFINED)
}

fn xhr_response_type(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId) -> String {
    get_hidden_string(vm, host, obj, "__ks_response_type")
        .ok()
        .flatten()
        .unwrap_or_default()
}

fn xhr_mime_essence(content_type: &str) -> String {
    content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

fn is_xml_mime(essence: &str) -> bool {
    matches!(essence, "text/xml" | "application/xml") || essence.ends_with("+xml")
}

fn is_http_ws(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | ' ')
}

fn is_http_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            '!' | '#'
                | '$'
                | '%'
                | '&'
                | '\''
                | '*'
                | '+'
                | '-'
                | '.'
                | '^'
                | '_'
                | '`'
                | '|'
                | '~'
        )
}

fn is_http_quoted_string_char(c: char) -> bool {
    c == '\t' || (('\u{20}'..='\u{7e}').contains(&c)) || (('\u{80}'..='\u{ff}').contains(&c))
}

pub(super) struct ParsedMime {
    essence: String,
    parameters: Vec<(String, String)>,
}

fn read_quoted_mime_param(value: &[char], position: &mut usize) -> String {
    let mut quoted = String::new();
    while *position < value.len() {
        let ch = value[*position];
        if ch == '"' {
            *position += 1;
            break;
        }
        if ch == '\\' {
            *position += 1;
            if *position >= value.len() {
                quoted.push('\\');
                break;
            }
        }
        quoted.push(value[*position]);
        *position += 1;
    }
    while *position < value.len() && value[*position] != ';' {
        *position += 1;
    }
    quoted
}

pub(super) fn parse_mime_type(input: &str) -> Option<ParsedMime> {
    let chars: Vec<char> = input.chars().collect();
    let mut start = 0;
    let mut end = chars.len();
    while start < end && is_http_ws(chars[start]) {
        start += 1;
    }
    while end > start && is_http_ws(chars[end - 1]) {
        end -= 1;
    }
    let value = &chars[start..end];
    let slash = value.iter().position(|&c| c == '/')?;
    if slash == 0 || !value[..slash].iter().all(|&c| is_http_token_char(c)) {
        return None;
    }
    let mime_type: String = value[..slash].iter().collect();
    let mut position = slash + 1;
    let semicolon = value[position..]
        .iter()
        .position(|&c| c == ';')
        .map_or(value.len(), |i| position + i);
    let mut subtype_end = semicolon;
    while subtype_end > position && is_http_ws(value[subtype_end - 1]) {
        subtype_end -= 1;
    }
    if subtype_end == position
        || !value[position..subtype_end]
            .iter()
            .all(|&c| is_http_token_char(c))
    {
        return None;
    }
    let subtype: String = value[position..subtype_end].iter().collect();
    let mut parameters: Vec<(String, String)> = Vec::new();
    position = semicolon;
    while position < value.len() {
        position += 1;
        while position < value.len() && is_http_ws(value[position]) {
            position += 1;
        }
        let name_start = position;
        while position < value.len() && value[position] != ';' && value[position] != '=' {
            position += 1;
        }
        let name: String = value[name_start..position]
            .iter()
            .collect::<String>()
            .to_ascii_lowercase();
        if position < value.len() && value[position] == ';' {
            continue;
        }
        position += 1;
        if position >= value.len() {
            break;
        }
        let parameter_value;
        if value[position] == '"' {
            position += 1;
            parameter_value = read_quoted_mime_param(value, &mut position);
        } else {
            let value_start = position;
            while position < value.len() && value[position] != ';' {
                position += 1;
            }
            let mut value_end = position;
            while value_end > value_start && is_http_ws(value[value_end - 1]) {
                value_end -= 1;
            }
            parameter_value = value[value_start..value_end].iter().collect::<String>();
            if parameter_value.is_empty() {
                continue;
            }
        }
        if !name.is_empty()
            && name.chars().all(is_http_token_char)
            && parameter_value.chars().all(is_http_quoted_string_char)
            && !parameters.iter().any(|(existing, _)| existing == &name)
        {
            parameters.push((name, parameter_value));
        }
    }
    Some(ParsedMime {
        essence: format!(
            "{}/{}",
            mime_type.to_ascii_lowercase(),
            subtype.to_ascii_lowercase()
        ),
        parameters,
    })
}

fn serialize_parameter_value(value: &str) -> String {
    if !value.is_empty() && value.chars().all(is_http_token_char) {
        return value.to_owned();
    }
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

pub(super) fn serialize_mime_type(parsed: &ParsedMime) -> String {
    let mut out = parsed.essence.clone();
    for (name, value) in &parsed.parameters {
        out.push(';');
        out.push_str(name);
        out.push('=');
        out.push_str(&serialize_parameter_value(value));
    }
    out
}

fn mime_charset(parsed: &ParsedMime) -> Option<String> {
    parsed
        .parameters
        .iter()
        .find(|(name, _)| name == "charset")
        .map(|(_, value)| value.clone())
}

fn resolve_response_mime(
    override_set: bool,
    override_mime: &str,
    header_type: &str,
) -> (String, Option<String>) {
    let parsed_header = parse_mime_type(header_type);
    let header_charset = parsed_header.as_ref().and_then(mime_charset);
    if !override_set {
        let essence = match parsed_header {
            Some(parsed) => serialize_mime_type(&parsed),
            None => "text/xml".to_owned(),
        };
        return (essence, header_charset);
    }
    match parse_mime_type(override_mime) {
        Some(parsed) => {
            let charset = mime_charset(&parsed).or(header_charset);
            (serialize_mime_type(&parsed), charset)
        }
        None => ("application/octet-stream".to_owned(), header_charset),
    }
}

fn ascii_prefix(bytes: &[u8]) -> String {
    bytes
        .iter()
        .take(1024)
        .map(|&b| if b < 0x80 { b as char } else { ' ' })
        .collect()
}

fn sniff_xml_encoding(bytes: &[u8]) -> Option<String> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Some("utf-8".to_owned());
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return Some("utf-16le".to_owned());
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return Some("utf-16be".to_owned());
    }
    let head = ascii_prefix(bytes);
    let lower = head.to_ascii_lowercase();
    let pos = lower.find("encoding")?;
    let rest = head[pos + "encoding".len()..].trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    let quote = rest.chars().next()?;
    if !matches!(quote, '"' | '\'') {
        return None;
    }
    let end = rest[1..].find(quote)?;
    Some(rest[1..1 + end].to_ascii_lowercase())
}

fn sniff_html_encoding(bytes: &[u8]) -> Option<String> {
    let head = ascii_prefix(bytes);
    let lower = head.to_ascii_lowercase();
    let pos = lower.find("charset")?;
    let rest = head[pos + "charset".len()..].trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    let rest = rest.trim_start_matches(['"', '\'']);
    let end = rest
        .find(|c: char| matches!(c, '"' | '\'' | '>' | ';') || c.is_whitespace())
        .unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    Some(rest[..end].to_ascii_lowercase())
}

fn decode_text(bytes: &[u8], label: Option<&str>) -> String {
    let encoding = label
        .and_then(|label| Encoding::for_label(label.trim().as_bytes()))
        .unwrap_or(UTF_8);
    let (text, _, _) = encoding.decode(bytes);
    text.into_owned()
}

fn decode_document_text(bytes: &[u8], charset: Option<&str>, is_html: bool) -> String {
    let label = charset.map(str::to_owned).or_else(|| {
        if is_html {
            sniff_html_encoding(bytes)
        } else {
            sniff_xml_encoding(bytes)
        }
    });
    decode_text(bytes, label.as_deref())
}

fn reset_xml_cache(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId) {
    let _ = set_hidden(vm, host, obj, "__ks_xml_ready", Value::FALSE);
    let _ = set_hidden(vm, host, obj, "__ks_xml_doc", Value::NULL);
}

fn parse_response_document(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    text: &str,
    mime: &str,
) -> Result<Value, JsError> {
    let ctor = global_value(vm, "DOMParser");
    if !ctor.is_object() {
        return Ok(Value::NULL);
    }
    let parser = vm.construct_value_with_target(host, ctor, &[], ctor)?;
    let parse_fn = get_prop_named(vm, host, parser, "parseFromString")?;
    let text_val = str_value(vm, text);
    let mime_val = str_value(vm, mime);
    let doc = vm.call_value(parse_fn, parser, &[text_val, mime_val], host)?;
    let root = get_prop_named(vm, host, doc, "rootElement")?;
    if root.is_object() {
        let local = get_prop_named(vm, host, root, "localName")?;
        let ns = get_prop_named(vm, host, root, "namespaceURI")?;
        let local_text = value_to_string(vm, host, local).unwrap_or_default();
        let ns_text = value_to_string(vm, host, ns).unwrap_or_default();
        if local_text == "parsererror" && ns_text == XML_PARSERERROR_NS {
            return Ok(Value::NULL);
        }
    }
    Ok(doc)
}

fn xhr_compute_response_xml(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Value, JsError> {
    let ready = get_hidden(vm, host, obj, "__ks_xml_ready")?;
    if to_bool(vm, ready) {
        return get_hidden(vm, host, obj, "__ks_xml_doc");
    }
    let response_type = xhr_response_type(vm, host, obj);
    let ready_state = xhr_ready_state(vm, host, Value::from_object(obj));
    if ready_state != 4 {
        return Ok(Value::NULL);
    }
    let content_type = get_hidden_string(vm, host, obj, "__ks_content_type")?.unwrap_or_default();
    let essence = xhr_mime_essence(&content_type);
    let is_html = essence == "text/html";
    let allowed = if response_type == "document" {
        is_html || is_xml_mime(&essence)
    } else {
        is_xml_mime(&essence)
    };
    let doc = if !allowed {
        Value::NULL
    } else {
        let body = get_hidden(vm, host, obj, "__ks_body_bytes")?;
        let bytes = js_array_to_bytes(vm, host, body)?;
        let charset = get_hidden_string(vm, host, obj, "__ks_charset")?;
        let text = decode_document_text(&bytes, charset.as_deref(), is_html);
        let mime = if is_html {
            "text/html"
        } else {
            "application/xml"
        };
        parse_response_document(vm, host, &text, mime).unwrap_or(Value::NULL)
    };
    set_hidden(vm, host, obj, "__ks_xml_doc", doc)?;
    set_hidden(vm, host, obj, "__ks_xml_ready", Value::TRUE)?;
    Ok(doc)
}

fn xhr_apply_fields(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    reply: &XhrReply<'_>,
) -> Result<(), JsError> {
    let this = Value::from_object(obj);
    let override_mime = get_hidden_string(vm, host, obj, "__ks_mime")?.unwrap_or_default();
    let override_set = get_hidden(vm, host, obj, "__ks_mime_set")
        .map(|value| to_bool(vm, value))
        .unwrap_or(false);
    let header_type = reply
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    let (content_type, final_charset) =
        resolve_response_mime(override_set, &override_mime, &header_type);
    let content_type_val = str_value(vm, &content_type);
    set_hidden(vm, host, obj, "__ks_content_type", content_type_val)?;
    let charset_value = match final_charset.as_deref() {
        Some(charset) => str_value(vm, charset),
        None => Value::NULL,
    };
    set_hidden(vm, host, obj, "__ks_charset", charset_value)?;
    let body_bytes = bytes_to_uint8_array(vm, host, reply.body);
    set_hidden(vm, host, obj, "__ks_body_bytes", body_bytes)?;
    reset_xml_cache(vm, host, obj);
    let response_type = xhr_response_type(vm, host, obj);
    let label = final_charset;
    let text = match response_type.as_str() {
        "" | "text" => decode_text(reply.body, label.as_deref()),
        "json" => {
            let raw = String::from_utf8_lossy(reply.body);
            raw.strip_prefix('\u{FEFF}').unwrap_or(&raw).to_owned()
        }
        _ => String::new(),
    };
    match response_type.as_str() {
        "json" => {
            let parsed = json_parse(vm, host, &text).unwrap_or(Value::NULL);
            set_hidden(vm, host, obj, "__ks_response", parsed)?;
        }
        "arraybuffer" => {
            let view = make_uint8_array(vm, host, reply.body)?;
            let buffer = get_prop_named(vm, host, view, "buffer").unwrap_or(Value::NULL);
            set_hidden(vm, host, obj, "__ks_response", buffer)?;
        }
        "blob" => {
            let blob = new_blob_object(vm, host, reply.body, &content_type)?;
            set_hidden(vm, host, obj, "__ks_response", Value::from_object(blob))?;
        }
        "document" => {
            set_hidden(vm, host, obj, "__ks_response", Value::NULL)?;
        }
        _ => {
            let text_val = str_value(vm, &text);
            set_hidden(vm, host, obj, "__ks_response_text", text_val)?;
        }
    }
    let _ = set_prop_named(
        vm,
        host,
        this,
        "status",
        Value::from_u32(u32::from(reply.status)),
    );
    let status_text_val = str_value(vm, reply.status_text);
    let _ = set_prop_named(vm, host, this, "statusText", status_text_val);
    let response_url = reply
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("x-kitesurf-final-url"))
        .map(|(_, v)| v.as_str())
        .unwrap_or(reply.url);
    let response_url_val = str_value(vm, response_url);
    let _ = set_prop_named(vm, host, this, "responseURL", response_url_val);
    let mut flat = Vec::with_capacity(reply.headers.len() * 2);
    for (k, v) in reply.headers {
        if k.to_ascii_lowercase().starts_with("x-kitesurf-") {
            continue;
        }
        flat.push(k.clone());
        flat.push(v.clone());
    }
    set_hidden_string_array(vm, host, obj, "__ks_resp_headers", &flat)?;
    set_hidden(vm, host, obj, "__ks_done", Value::TRUE)?;
    let _ = set_prop_named(vm, host, this, "readyState", Value::from_i32(2));
    xhr_dispatch(vm, host, obj, "readystatechange");
    let _ = set_prop_named(vm, host, this, "readyState", Value::from_i32(3));
    xhr_dispatch(vm, host, obj, "readystatechange");
    let _ = set_prop_named(vm, host, this, "readyState", Value::from_i32(4));
    Ok(())
}

pub(super) fn xhr_apply_response(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    response: Option<crate::state::FetchResponse>,
    url: &str,
) -> Result<(), JsError> {
    let (status, status_text, headers, body) = match response {
        Some(resp) => {
            let mut headers = Vec::new();
            if !resp.content_type.is_empty() {
                headers.push(("content-type".to_owned(), resp.content_type));
            }
            (
                resp.status,
                status_text_for(resp.status).to_owned(),
                headers,
                resp.body,
            )
        }
        None => (0u16, String::new(), Vec::new(), Vec::new()),
    };
    let reply = XhrReply {
        ok: true,
        status,
        status_text: &status_text,
        headers: &headers,
        body: &body,
        url,
    };
    xhr_apply_fields(vm, host, obj, &reply)
}

/// Applies one host-delivered async XHR reply and dispatches its completion events.
pub(crate) fn xhr_deliver_async(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    reply: &XhrReply<'_>,
) -> Result<(), JsError> {
    let aborted = get_hidden(vm, host, obj, "__ks_aborted")?;
    if to_bool(vm, aborted) {
        return Ok(());
    }
    if reply.ok {
        xhr_apply_fields(vm, host, obj, reply)?;
        xhr_dispatch(vm, host, obj, "readystatechange");
        xhr_dispatch(vm, host, obj, "load");
        xhr_dispatch(vm, host, obj, "loadend");
    } else {
        let this = Value::from_object(obj);
        let _ = set_prop_named(vm, host, this, "status", Value::from_u32(0));
        let empty = str_value(vm, "");
        let _ = set_prop_named(vm, host, this, "statusText", empty);
        let _ = set_prop_named(vm, host, this, "responseURL", empty);
        set_hidden(vm, host, obj, "__ks_response_text", empty)?;
        set_hidden(vm, host, obj, "__ks_response", Value::NULL)?;
        set_hidden(vm, host, obj, "__ks_content_type", empty)?;
        set_hidden(vm, host, obj, "__ks_charset", Value::NULL)?;
        let empty_bytes = make_js_array(vm, host, &[], None);
        set_hidden(vm, host, obj, "__ks_body_bytes", empty_bytes)?;
        reset_xml_cache(vm, host, obj);
        set_hidden(vm, host, obj, "__ks_done", Value::TRUE)?;
        let _ = set_prop_named(vm, host, this, "readyState", Value::from_i32(4));
        xhr_dispatch(vm, host, obj, "readystatechange");
        xhr_dispatch(vm, host, obj, "error");
        xhr_dispatch(vm, host, obj, "loadend");
    }
    Ok(())
}

fn percent_decode_bytes(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        if bytes[i] < 0x80 {
            out.push(bytes[i]);
            i += 1;
        } else {
            let ch = text[i..].chars().next().unwrap_or('\u{FFFD}');
            let mut buf = [0u8; 4];
            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            i += ch.len_utf8();
        }
    }
    out
}

fn xhr_local_response(method: &str, url: &str) -> Option<FetchResponse> {
    let lower = url.get(..5).unwrap_or("").to_ascii_lowercase();
    if lower == "data:" {
        let rest = &url[5..];
        let (meta, payload) = rest.split_once(',')?;
        let meta_lower = meta.to_ascii_lowercase();
        let decoded = percent_decode_bytes(payload);
        let bytes = if meta_lower.ends_with(";base64") {
            let text = String::from_utf8_lossy(&decoded);
            crate::state::base64_decode(&text)
        } else {
            decoded
        };
        let content_type = if meta.is_empty() {
            "text/plain;charset=US-ASCII".to_owned()
        } else {
            meta.to_owned()
        };
        return Some(FetchResponse {
            status: 200,
            content_type,
            body: bytes,
        });
    }
    if url.starts_with("blob:") {
        if method != "GET" && method != "HEAD" {
            return None;
        }
        let (content_type, bytes) = blob_url_lookup(url)?;
        return Some(FetchResponse {
            status: 200,
            content_type,
            body: bytes,
        });
    }
    None
}

fn xhr_timeout_callback(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(obj) = arg(args, 0).as_object() else {
        return Ok(Value::UNDEFINED);
    };
    let this = Value::from_object(obj);
    let done = get_hidden(vm, host, obj, "__ks_done")
        .map(|value| to_bool(vm, value))
        .unwrap_or(false);
    let aborted = get_hidden(vm, host, obj, "__ks_aborted")
        .map(|value| to_bool(vm, value))
        .unwrap_or(false);
    if done || aborted {
        return Ok(Value::UNDEFINED);
    }
    set_hidden(vm, host, obj, "__ks_done", Value::TRUE)?;
    set_hidden(vm, host, obj, "__ks_aborted", Value::TRUE)?;
    set_hidden(vm, host, obj, "__ks_sent", Value::FALSE)?;
    let _ = set_prop_named(vm, host, this, "status", Value::from_u32(0));
    let empty = str_value(vm, "");
    let _ = set_prop_named(vm, host, this, "statusText", empty);
    let _ = set_prop_named(vm, host, this, "responseURL", empty);
    set_hidden(vm, host, obj, "__ks_response_text", empty)?;
    set_hidden(vm, host, obj, "__ks_response", Value::NULL)?;
    set_hidden(vm, host, obj, "__ks_content_type", empty)?;
    set_hidden(vm, host, obj, "__ks_charset", Value::NULL)?;
    let empty_bytes = make_js_array(vm, host, &[], None);
    set_hidden(vm, host, obj, "__ks_body_bytes", empty_bytes)?;
    reset_xml_cache(vm, host, obj);
    let _ = set_prop_named(vm, host, this, "readyState", Value::from_i32(4));
    xhr_dispatch(vm, host, obj, "readystatechange");
    xhr_dispatch(vm, host, obj, "timeout");
    xhr_dispatch(vm, host, obj, "loadend");
    Ok(Value::UNDEFINED)
}

pub(super) fn xhr_finish_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<(), JsError> {
    let aborted = get_hidden(vm, host, obj, "__ks_aborted")?;
    if to_bool(vm, aborted) {
        return Ok(());
    }
    let method =
        get_hidden_string(vm, host, obj, "__ks_method")?.unwrap_or_else(|| "GET".to_owned());
    let url = get_hidden_string(vm, host, obj, "__ks_url")?.unwrap_or_default();
    let resolved = with_state(|s| {
        s.resolve_url(&url)
            .map(|u| u.to_string())
            .unwrap_or_else(|| url.clone())
    });
    let response = if let Some(local) = xhr_local_response(&method, &resolved) {
        Some(local)
    } else {
        with_state_mut(|s| s.fetch_resource(&method, &resolved))
    };
    xhr_apply_response(vm, host, obj, response, &resolved)?;
    xhr_dispatch(vm, host, obj, "readystatechange");
    xhr_dispatch(vm, host, obj, "load");
    xhr_dispatch(vm, host, obj, "loadend");
    Ok(())
}

pub(super) fn xhr_finish_callback(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some(obj) = arg(args, 0).as_object() {
        xhr_finish_object(vm, host, obj)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn xhr_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "XMLHttpRequest")?;
    let obj = new_object_with_proto(vm, proto);
    define_prop(vm, host, obj, "readyState", Value::from_i32(0));
    define_prop(vm, host, obj, "status", Value::from_i32(0));
    define_str_prop(vm, host, obj, "statusText", "");
    define_str_prop(vm, host, obj, "responseURL", "");
    define_hidden_str(vm, host, obj, "__ks_response_type", "");
    define_hidden_str(vm, host, obj, "__ks_response_text", "");
    define_hidden_str(vm, host, obj, "__ks_content_type", "");
    define_hidden(vm, host, obj, "__ks_charset", Value::NULL);
    define_hidden_str(vm, host, obj, "__ks_mime", "");
    define_hidden(vm, host, obj, "__ks_mime_set", Value::FALSE);
    define_hidden(vm, host, obj, "__ks_response", Value::NULL);
    define_hidden(vm, host, obj, "__ks_xml_ready", Value::FALSE);
    define_hidden(vm, host, obj, "__ks_xml_doc", Value::NULL);
    define_hidden(vm, host, obj, "__ks_sent", Value::FALSE);
    define_hidden(vm, host, obj, "__ks_with_credentials", Value::FALSE);
    define_hidden(vm, host, obj, "__ks_generation", Value::from_i32(0));
    let empty_body = make_js_array(vm, host, &[], None);
    define_hidden(vm, host, obj, "__ks_body_bytes", empty_body);
    define_prop(vm, host, obj, "timeout", Value::from_i32(0));
    define_hidden_str(vm, host, obj, "__ks_method", "GET");
    define_hidden_str(vm, host, obj, "__ks_url", "");
    define_hidden(vm, host, obj, "__ks_async", Value::TRUE);
    define_hidden(vm, host, obj, "__ks_aborted", Value::FALSE);
    define_hidden(vm, host, obj, "__ks_done", Value::FALSE);
    let __req_headers = make_js_array(vm, host, &[], None);
    define_hidden(vm, host, obj, "__ks_req_headers", __req_headers);
    let __resp_headers = make_js_array(vm, host, &[], None);
    define_hidden(vm, host, obj, "__ks_resp_headers", __resp_headers);
    let upload_proto = registry_get(vm, host, "xhrUploadProto")
        .ok()
        .and_then(|value| value.as_object())
        .or_else(|| with_state(|s| s.protos.event_target));
    let upload = new_object_with_proto(vm, upload_proto);
    define_hidden(vm, host, obj, "__ks_upload", Value::from_object(upload));
    Ok(Value::from_object(obj))
}

pub(super) fn xhr_open(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let method = arg_string(vm, host, args, 0)?.trim().to_ascii_uppercase();
    if matches!(method.as_str(), "CONNECT" | "TRACE" | "TRACK") {
        return Err(throw_dom_exception(
            vm,
            host,
            "SecurityError",
            "Forbidden method",
        ));
    }
    let url = arg_string(vm, host, args, 1)?;
    if with_state(|s| s.resolve_url(&url)).is_none() {
        return Err(throw_dom_exception(vm, host, "SyntaxError", "Invalid URL"));
    }
    let is_async = if arg(args, 2).is_undefined() {
        true
    } else {
        to_bool(vm, arg(args, 2))
    };
    let method_val = str_value(vm, &method);
    let url_val = str_value(vm, &url);
    set_hidden(vm, host, obj, "__ks_method", method_val)?;
    set_hidden(vm, host, obj, "__ks_url", url_val)?;
    set_hidden(vm, host, obj, "__ks_async", bool_val(is_async))?;
    set_hidden(vm, host, obj, "__ks_aborted", Value::FALSE)?;
    set_hidden(vm, host, obj, "__ks_done", Value::FALSE)?;
    set_hidden(vm, host, obj, "__ks_sent", Value::FALSE)?;
    let _ = xhr_bump_generation(vm, host, obj)?;
    let empty_headers = make_js_array(vm, host, &[], None);
    set_hidden(vm, host, obj, "__ks_req_headers", empty_headers)?;
    let empty_resp_headers = make_js_array(vm, host, &[], None);
    set_hidden(vm, host, obj, "__ks_resp_headers", empty_resp_headers)?;
    let empty = str_value(vm, "");
    set_hidden(vm, host, obj, "__ks_response_text", empty)?;
    set_hidden(vm, host, obj, "__ks_response", Value::NULL)?;
    set_hidden(vm, host, obj, "__ks_content_type", empty)?;
    set_hidden(vm, host, obj, "__ks_charset", Value::NULL)?;
    let empty_body = make_js_array(vm, host, &[], None);
    set_hidden(vm, host, obj, "__ks_body_bytes", empty_body)?;
    reset_xml_cache(vm, host, obj);
    let _ = set_prop_named(vm, host, this, "readyState", Value::from_i32(1));
    let _ = set_prop_named(vm, host, this, "status", Value::from_i32(0));
    let _ = set_prop_named(vm, host, this, "statusText", empty);
    let _ = set_prop_named(vm, host, this, "responseURL", empty);
    xhr_dispatch(vm, host, obj, "readystatechange");
    Ok(Value::UNDEFINED)
}

pub(super) fn xhr_set_request_header(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?.trim().to_ascii_lowercase();
    let value = arg_string(vm, host, args, 1)?;
    let ready = xhr_ready_state(vm, host, this);
    let sent = get_hidden(vm, host, obj, "__ks_sent")
        .map(|v| to_bool(vm, v))
        .unwrap_or(false);
    if ready != 1 || sent {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "Invalid state",
        ));
    }
    let mut flat = get_hidden_string_array(vm, host, obj, "__ks_req_headers")?;
    flat.push(name);
    flat.push(value);
    set_hidden_string_array(vm, host, obj, "__ks_req_headers", &flat)?;
    Ok(Value::UNDEFINED)
}

fn xhr_try_queue_async(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    this: Value,
    args: &[Value],
) -> Result<bool, JsError> {
    let method =
        get_hidden_string(vm, host, obj, "__ks_method")?.unwrap_or_else(|| "GET".to_owned());
    let url = get_hidden_string(vm, host, obj, "__ks_url")?.unwrap_or_default();
    let resolved = with_state(|s| {
        s.resolve_url(&url)
            .map(|u| u.to_string())
            .unwrap_or_else(|| url.clone())
    });
    let eligible = with_state(|s| {
        if !s.async_fetch_enabled || s.fetch_hook.is_some() {
            return false;
        }
        if resolved.starts_with("data:") || resolved.starts_with("blob:") {
            return false;
        }
        if s.preloaded_resources.contains_key(&resolved) {
            return false;
        }
        if let Some((base, _)) = resolved.split_once('#')
            && s.preloaded_resources.contains_key(base)
        {
            return false;
        }
        true
    });
    if !eligible {
        return Ok(false);
    }
    let flat = get_hidden_string_array(vm, host, obj, "__ks_req_headers")?;
    let mut headers = Vec::with_capacity(flat.len() / 2 + 4);
    let mut i = 0;
    while i + 1 < flat.len() {
        let name = flat[i].clone();
        if !name.to_ascii_lowercase().starts_with("x-kitesurf-") {
            headers.push((name, flat[i + 1].clone()));
        }
        i += 2;
    }
    headers.push(("x-kitesurf-resource-type".to_owned(), "XHR".to_owned()));
    let credentials = if get_prop_bool(vm, host, this, "withCredentials") {
        "include"
    } else {
        "same-origin"
    };
    headers.push(("x-kitesurf-credentials".to_owned(), credentials.to_owned()));
    headers.push(("x-kitesurf-mode".to_owned(), "cors".to_owned()));
    let page_origin = with_state(|s| s.url.origin().ascii_serialization());
    if !page_origin.is_empty() && page_origin != "null" {
        let cross_origin = with_state(|s| {
            s.resolve_url(&resolved)
                .map(|u| u.origin().ascii_serialization() != s.url.origin().ascii_serialization())
                .unwrap_or(false)
        });
        if cross_origin || (method != "GET" && method != "HEAD") {
            headers.retain(|(k, _)| !k.eq_ignore_ascii_case("origin"));
            headers.push(("origin".to_owned(), page_origin));
        }
    }
    let body = if method == "GET" || method == "HEAD" {
        Vec::new()
    } else {
        let (bytes, content_type) = body_value_parts(vm, host, arg(args, 0))?;
        if let Some(ct) = content_type {
            set_header_if_missing(&mut headers, "content-type", &ct);
        }
        bytes
    };
    with_state_mut(|s| {
        s.next_xhr_id = s.next_xhr_id.wrapping_add(1).max(1);
        let id = s.next_xhr_id;
        s.pending_xhrs.push(PendingXhr {
            id,
            url: resolved,
            method,
            headers,
            body,
            xhr_obj: this,
            emitted: false,
        });
    });
    Ok(true)
}

pub(super) fn xhr_send(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ready = get_prop_named(vm, host, this, "readyState")?
        .as_i32()
        .unwrap_or(0);
    let sent = get_hidden(vm, host, obj, "__ks_sent")
        .map(|v| to_bool(vm, v))
        .unwrap_or(false);
    if ready != 1 || sent {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "Invalid state",
        ));
    }
    set_hidden(vm, host, obj, "__ks_sent", Value::TRUE)?;
    let generation = xhr_bump_generation(vm, host, obj)?;
    xhr_dispatch(vm, host, obj, "loadstart");
    if !xhr_send_still_current(vm, host, obj, generation) {
        return Ok(Value::UNDEFINED);
    }
    let is_async = {
        let __v = get_hidden(vm, host, obj, "__ks_async")?;
        to_bool(vm, __v)
    };
    if is_async {
        let timeout_ms = get_prop_named(vm, host, this, "timeout")
            .ok()
            .and_then(|value| value_to_number(vm, host, value).ok())
            .unwrap_or(0.0);
        if timeout_ms > 0.0
            && let Ok(callback) = registry_get(vm, host, "xhrTimeout")
        {
            let _ = timer_schedule(vm, timeout_ms, None, callback, vec![this], false);
        }
        if xhr_try_queue_async(vm, host, obj, this, args)? {
            return Ok(Value::UNDEFINED);
        }
        let deliver = registry_get(vm, host, "xhrFinish")?;
        let _ = timer_schedule(vm, 0.0, None, deliver, vec![this], false);
    } else {
        xhr_finish_object(vm, host, obj)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn xhr_abort(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ready = xhr_ready_state(vm, host, this);
    let sent = get_hidden(vm, host, obj, "__ks_sent")
        .map(|value| to_bool(vm, value))
        .unwrap_or(false);
    set_hidden(vm, host, obj, "__ks_aborted", Value::TRUE)?;
    if ready == 0 || (ready == 1 && !sent) {
        let _ = set_prop_named(vm, host, this, "readyState", Value::from_i32(0));
        return Ok(Value::UNDEFINED);
    }
    set_hidden(vm, host, obj, "__ks_sent", Value::FALSE)?;
    if ready == 1 || ready == 2 || ready == 3 {
        let _ = set_prop_named(vm, host, this, "readyState", Value::from_i32(4));
        xhr_dispatch(vm, host, obj, "readystatechange");
        xhr_dispatch(vm, host, obj, "abort");
        xhr_dispatch(vm, host, obj, "loadend");
    }
    let _ = set_prop_named(vm, host, this, "readyState", Value::from_i32(0));
    Ok(Value::UNDEFINED)
}

pub(super) fn xhr_get_response_header(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let name = arg_string(vm, host, args, 0)?.trim().to_ascii_lowercase();
    let flat = get_hidden_string_array(vm, host, obj, "__ks_resp_headers")?;
    let mut i = 0;
    while i + 1 < flat.len() {
        if flat[i] == name {
            let value = str_value(vm, &flat[i + 1]);
            return Ok(value);
        }
        i += 2;
    }
    Ok(Value::NULL)
}

pub(super) fn xhr_get_all_response_headers(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let flat = get_hidden_string_array(vm, host, obj, "__ks_resp_headers")?;
    let mut out = String::new();
    let mut i = 0;
    while i + 1 < flat.len() {
        out.push_str(&flat[i]);
        out.push_str(": ");
        out.push_str(&flat[i + 1]);
        out.push_str("\r\n");
        i += 2;
    }
    Ok(str_value(vm, &out))
}

pub(super) fn xhr_override_mime_type(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let ready = xhr_ready_state(vm, host, this);
    if ready == 3 || ready == 4 {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "Invalid state",
        ));
    }
    let mime = arg_string(vm, host, args, 0)?;
    let value = str_value(vm, &mime);
    set_hidden(vm, host, obj, "__ks_mime", value)?;
    set_hidden(vm, host, obj, "__ks_mime_set", Value::TRUE)?;
    reset_xml_cache(vm, host, obj);
    Ok(Value::UNDEFINED)
}

pub(super) fn xhr_response_type_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let value = xhr_response_type(vm, host, obj);
    Ok(str_value(vm, &value))
}

pub(super) fn xhr_response_type_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let value = arg_string(vm, host, args, 0)?;
    if !matches!(
        value.as_str(),
        "" | "arraybuffer" | "blob" | "document" | "json" | "text"
    ) {
        return Ok(Value::UNDEFINED);
    }
    let ready = xhr_ready_state(vm, host, this);
    if ready == 3 || ready == 4 {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "Invalid state",
        ));
    }
    let is_async = get_hidden(vm, host, obj, "__ks_async")
        .map(|value| to_bool(vm, value))
        .unwrap_or(true);
    if !is_async {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidAccessError",
            "Synchronous XMLHttpRequest cannot set responseType",
        ));
    }
    let text = str_value(vm, &value);
    set_hidden(vm, host, obj, "__ks_response_type", text)?;
    reset_xml_cache(vm, host, obj);
    Ok(Value::UNDEFINED)
}

pub(super) fn xhr_response_text_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let response_type = xhr_response_type(vm, host, obj);
    if !response_type.is_empty() && response_type != "text" {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "responseText is not available for this responseType",
        ));
    }
    let ready = xhr_ready_state(vm, host, this);
    if ready != 3 && ready != 4 {
        return Ok(str_value(vm, ""));
    }
    let text = get_hidden_string(vm, host, obj, "__ks_response_text")?.unwrap_or_default();
    Ok(str_value(vm, &text))
}

pub(super) fn xhr_response_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let response_type = xhr_response_type(vm, host, obj);
    match response_type.as_str() {
        "" | "text" => xhr_response_text_getter(vm, host, this, &[]),
        "document" => xhr_compute_response_xml(vm, host, obj),
        _ => get_hidden(vm, host, obj, "__ks_response"),
    }
}

pub(super) fn xhr_response_xml_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let response_type = xhr_response_type(vm, host, obj);
    if !response_type.is_empty() && response_type != "document" {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "responseXML is not available for this responseType",
        ));
    }
    xhr_compute_response_xml(vm, host, obj)
}

fn xhr_upload_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    get_hidden(vm, host, obj, "__ks_upload")
}

pub(super) fn install_xhr(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let parent = with_state(|s| s.protos.event_target);
    let event_target_proto = make_proto(vm, parent);
    let _ = install_ctor(
        vm,
        host,
        "XMLHttpRequestEventTarget",
        event_target_proto,
        illegal_constructor,
    );
    let proto = make_proto(vm, Some(event_target_proto));
    with_state_mut(|s| s.protos.xhr = Some(proto));
    let upload_proto = make_proto(vm, Some(event_target_proto));
    let _ = install_ctor(
        vm,
        host,
        "XMLHttpRequestUpload",
        upload_proto,
        illegal_constructor,
    );
    let _ = registry_set(vm, host, "xhrUploadProto", Value::from_object(upload_proto));
    let ctor = install_ctor(vm, host, "XMLHttpRequest", proto, xhr_ctor);
    for (index, &(attr, _)) in XHR_EVENT_HANDLERS.iter().enumerate() {
        if attr == "onreadystatechange" {
            install_xhr_handler_accessor(vm, host, proto, index);
        } else {
            install_xhr_handler_accessor(vm, host, event_target_proto, index);
        }
    }
    install_accessor(vm, host, proto, "upload", Some(xhr_upload_getter), None);
    install_accessor(
        vm,
        host,
        proto,
        "withCredentials",
        Some(xhr_with_credentials_get),
        Some(xhr_with_credentials_set),
    );
    install_method(vm, host, proto, "open", xhr_open);
    install_method(vm, host, proto, "setRequestHeader", xhr_set_request_header);
    install_method(vm, host, proto, "send", xhr_send);
    install_method(vm, host, proto, "abort", xhr_abort);
    install_method(
        vm,
        host,
        proto,
        "getResponseHeader",
        xhr_get_response_header,
    );
    install_method(
        vm,
        host,
        proto,
        "getAllResponseHeaders",
        xhr_get_all_response_headers,
    );
    install_method(vm, host, proto, "overrideMimeType", xhr_override_mime_type);
    install_accessor(
        vm,
        host,
        proto,
        "responseType",
        Some(xhr_response_type_getter),
        Some(xhr_response_type_setter),
    );
    install_accessor(vm, host, proto, "response", Some(xhr_response_getter), None);
    install_accessor(
        vm,
        host,
        proto,
        "responseText",
        Some(xhr_response_text_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        proto,
        "responseXML",
        Some(xhr_response_xml_getter),
        None,
    );
    for (name, value) in [
        ("UNSENT", 0),
        ("OPENED", 1),
        ("HEADERS_RECEIVED", 2),
        ("LOADING", 3),
        ("DONE", 4),
    ] {
        install_data(
            vm,
            host,
            ctor,
            name,
            Value::from_i32(value),
            false,
            true,
            false,
        );
        install_data(
            vm,
            host,
            proto,
            name,
            Value::from_i32(value),
            false,
            true,
            false,
        );
    }
    let finish = {
        let __a = vm.intern("__ks_xhrFinish");
        vm.register_native(__a, xhr_finish_callback)
    };
    let _ = registry_set(vm, host, "xhrFinish", finish);
    let timeout = {
        let __a = vm.intern("__ks_xhrTimeout");
        vm.register_native(__a, xhr_timeout_callback)
    };
    let _ = registry_set(vm, host, "xhrTimeout", timeout);
}
