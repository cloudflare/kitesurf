// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Base64, `TextEncoder`, `TextDecoder` and `structuredClone` bindings.

use std::cell::{Cell, RefCell};
use std::fmt::Write as _;

use encoding_rs::{CoderResult, Decoder, DecoderResult, EncoderResult, Encoding, UTF_8};
use markup5ever::LocalName;
use rustc_hash::FxHashMap;
use wind::error::{ErrorKind, JsError};
use wind::heap::ObjectKind;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{
    Vm, get_element, get_property, is_callable, own_property_keys, set_element, set_property,
};

use crate::binding_macros::{FromJs, IntoJs};
use crate::idl::BindingContext;
use crate::idl::types::{
    TextDecodeOptions, TextDecoderIdl, TextDecoderOptions, TextEncoderEncodeIntoResult,
    TextEncoderIdl,
};
use crate::state::{WaveWindState, make_js_array, make_proto, type_error, with_state};
use crate::traits::{WaveDocument, WaveElement};
use crate::wind_interface;

use super::dom_exception::throw_dom_exception;
use super::helpers::{
    arg, arg_string, array_len, bool_val, define_hidden, define_hidden_str, define_prop,
    get_hidden, get_hidden_string, get_prop_named, global_value, new_object_with_proto,
    proto_of_global, str_value, this_obj, value_to_number,
};

// ---------------------------------------------------------------------------
// Document character encoding (WHATWG Encoding Standard)
// ---------------------------------------------------------------------------

const HEX_ALPHABET: &[u8; 16] = b"0123456789ABCDEF";

/// Extracts a `charset=...` label from a Content-Type header or meta content.
fn extract_charset_label(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let pos = lower.find("charset")?;
    let rest = text[pos + "charset".len()..].trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    let quote = match rest.as_bytes().first() {
        Some(b'"') => Some('"'),
        Some(b'\'') => Some('\''),
        _ => None,
    };
    let body = if quote.is_some() { &rest[1..] } else { rest };
    let end = body
        .find(|c: char| match quote {
            Some(q) => c == q,
            None => c == ';' || c == '>' || c.is_ascii_whitespace(),
        })
        .unwrap_or(body.len());
    let label = body[..end].trim();
    if label.is_empty() {
        None
    } else {
        Some(label.to_owned())
    }
}

/// Resolves a `<meta>` encoding label; UTF-16 labels map to UTF-8 per spec.
fn meta_label_encoding(label: &str) -> Option<&'static Encoding> {
    let enc = Encoding::for_label(label.trim().as_bytes())?;
    if enc == encoding_rs::UTF_16LE || enc == encoding_rs::UTF_16BE {
        return Some(UTF_8);
    }
    Some(enc)
}

/// Prescans up to the first 64 `<meta>` elements for a character encoding.
fn meta_document_encoding(state: &WaveWindState) -> Option<&'static Encoding> {
    let root = state.page.document_root();
    let nodes = state.page.get_elements_by_tag_name(root, "meta");
    for node in nodes.into_iter().take(64) {
        if let Some((_, value)) = state.page.get_attribute(node, &LocalName::from("charset"))
            && let Some(enc) = meta_label_encoding(value)
        {
            return Some(enc);
        }
        let is_content_type = state
            .page
            .get_attribute(node, &LocalName::from("http-equiv"))
            .is_some_and(|(_, value)| value.trim().eq_ignore_ascii_case("content-type"));
        if is_content_type
            && let Some((_, content)) = state.page.get_attribute(node, &LocalName::from("content"))
            && let Some(label) = extract_charset_label(content)
            && let Some(enc) = meta_label_encoding(&label)
        {
            return Some(enc);
        }
    }
    None
}

/// Returns the active document's encoding from its response or `<meta>` prescan.
pub(crate) fn current_document_encoding() -> &'static Encoding {
    with_state(|state| {
        if let Some(response) = state.preloaded_resources.get(state.url.as_str())
            && let Some(label) = extract_charset_label(&response.content_type)
            && let Some(enc) = Encoding::for_label(label.trim().as_bytes())
        {
            return enc;
        }
        meta_document_encoding(state).unwrap_or(UTF_8)
    })
}

/// Percent-encodes `bytes` for a URL query or `application/x-www-form-urlencoded`.
fn push_percent_encoded_bytes(out: &mut String, bytes: &[u8], form_urlencoded: bool) {
    for &byte in bytes {
        let safe = if form_urlencoded {
            matches!(
                byte,
                b'*' | b'-' | b'.' | b'0'..=b'9' | b'A'..=b'Z' | b'_' | b'a'..=b'z'
            )
        } else {
            (0x20..=0x7E).contains(&byte)
                && !matches!(byte, b' ' | b'"' | b'#' | b'<' | b'>' | b'\'')
        };
        if form_urlencoded && byte == b' ' {
            out.push('+');
        } else if safe {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX_ALPHABET[(byte >> 4) as usize] as char);
            out.push(HEX_ALPHABET[(byte & 0x0F) as usize] as char);
        }
    }
}

/// Encodes `input` with `enc` and percent-encodes the resulting bytes.
pub(crate) fn encode_with_encoding_and_percent(
    input: &str,
    enc: &'static Encoding,
    form_urlencoded: bool,
) -> String {
    let out_enc = enc.output_encoding();
    let mut out = String::with_capacity(input.len());
    if out_enc == UTF_8 {
        push_percent_encoded_bytes(&mut out, input.as_bytes(), form_urlencoded);
        return out;
    }
    let mut encoder = out_enc.new_encoder();
    let mut buf = [0u8; 256];
    let mut rest = input;
    loop {
        let (result, read, written) =
            encoder.encode_from_utf8_without_replacement(rest, &mut buf, true);
        if written > 0 {
            push_percent_encoded_bytes(&mut out, &buf[..written], form_urlencoded);
        }
        rest = &rest[read..];
        match result {
            EncoderResult::InputEmpty => break,
            EncoderResult::OutputFull => continue,
            EncoderResult::Unmappable(ch) => {
                let _ = write!(out, "%26%23{}%3B", ch as u32);
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Base64, TextEncoder, TextDecoder, structuredClone
// ---------------------------------------------------------------------------

pub(super) const B64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub(super) fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(B64_ALPHABET[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64_ALPHABET[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64_ALPHABET[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub(super) fn base64_decode_char(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

pub(super) fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let cleaned: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !cleaned.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(cleaned.len() / 4 * 3);
    for chunk in cleaned.chunks(4) {
        let c0 = base64_decode_char(chunk[0])?;
        let c1 = base64_decode_char(chunk[1])?;
        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';
        let c2 = if pad2 {
            0
        } else {
            base64_decode_char(chunk[2])?
        };
        let c3 = if pad3 {
            0
        } else {
            base64_decode_char(chunk[3])?
        };
        let n = ((c0 as u32) << 18) | ((c1 as u32) << 12) | ((c2 as u32) << 6) | (c3 as u32);
        out.push(((n >> 16) & 0xFF) as u8);
        if !pad2 {
            out.push(((n >> 8) & 0xFF) as u8);
        }
        if !pad3 {
            out.push((n & 0xFF) as u8);
        }
    }
    Some(out)
}

pub(super) fn btoa_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let input = arg_string(vm, host, args, 0)?;
    let mut bytes = Vec::with_capacity(input.len());
    for c in input.chars() {
        let code = c as u32;
        if code > 255 {
            return Err(JsError::new(ErrorKind::Error, "InvalidCharacterError"));
        }
        bytes.push(code as u8);
    }
    let encoded = base64_encode(&bytes);
    Ok(str_value(vm, &encoded))
}

pub(super) fn atob_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let input = arg_string(vm, host, args, 0)?;
    let bytes = base64_decode(&input)
        .ok_or_else(|| JsError::new(ErrorKind::Error, "InvalidCharacterError"))?;
    let text: String = bytes.into_iter().map(|b| b as char).collect();
    Ok(str_value(vm, &text))
}

pub(super) fn make_uint8_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    bytes: &[u8],
) -> Result<Value, JsError> {
    let ctor = global_value(vm, "Uint8Array");
    if !ctor.is_object() {
        return Ok(Value::UNDEFINED);
    }
    let array =
        vm.construct_value_with_target(host, ctor, &[Value::from_u32(bytes.len() as u32)], ctor)?;
    for (i, &byte) in bytes.iter().enumerate() {
        set_element(
            vm,
            host,
            array,
            Value::from_i32(i as i32),
            Value::from_i32(i32::from(byte)),
            false,
        )?;
    }
    Ok(array)
}

pub(super) fn read_bytes_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Vec<u8>, JsError> {
    if value.is_nullish() {
        return Ok(Vec::new());
    }
    if let Some(sid) = value.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(sid);
        return Ok(text.into_bytes());
    }
    if !value.is_object() {
        return Ok(Vec::new());
    }
    let length = get_prop_named(vm, host, value, "length").ok();
    if let Some(len_val) = length
        && !len_val.is_undefined()
        && (len_val.is_number() || len_val.is_i32())
    {
        let len = value_to_number(vm, host, len_val).unwrap_or(0.0).max(0.0) as usize;
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            let item = get_element(vm, host, value, Value::from_i32(i as i32))?;
            let n = value_to_number(vm, host, item).unwrap_or(0.0) as i32;
            out.push(n as u8);
        }
        return Ok(out);
    }
    let byte_len = get_prop_named(vm, host, value, "byteLength").ok();
    if let Some(bl) = byte_len
        && !bl.is_undefined()
    {
        let len = value_to_number(vm, host, bl).unwrap_or(0.0);
        if let Some(bytes) = read_byte_view(vm, host, value, len) {
            return Ok(bytes);
        }
    }
    Ok(Vec::new())
}

fn read_byte_view(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    byte_len: f64,
) -> Option<Vec<u8>> {
    let ctor = global_value(vm, "Uint8Array");
    if !ctor.is_object() {
        return None;
    }
    let buffer = get_prop_named(vm, host, value, "buffer").unwrap_or(Value::UNDEFINED);
    if buffer.is_object() {
        return read_data_view_bytes(vm, host, buffer, value, byte_len);
    }
    let view = vm
        .construct_value_with_target(host, ctor, &[value], ctor)
        .ok()?;
    read_bytes_value(vm, host, view).ok()
}

fn read_data_view_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    buffer: Value,
    value: Value,
    byte_len: f64,
) -> Option<Vec<u8>> {
    let offset_val = get_prop_named(vm, host, value, "byteOffset").ok()?;
    let offset = value_to_number(vm, host, offset_val).ok()?.max(0.0) as u32;
    let len = byte_len.max(0.0) as u32;
    let ctor = global_value(vm, "Uint8Array");
    if !ctor.is_object() {
        return None;
    }
    let view = vm
        .construct_value_with_target(
            host,
            ctor,
            &[buffer, Value::from_u32(offset), Value::from_u32(len)],
            ctor,
        )
        .ok()?;
    read_bytes_value(vm, host, view).ok()
}

pub(super) fn text_encoder_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let proto = proto_of_global(vm, host, "TextEncoder")?;
    let obj = new_object_with_proto(vm, proto);
    Ok(Value::from_object(obj))
}

struct TextEncoderBinding<'a> {
    ctx: BindingContext<'a>,
}

impl<'a> TextEncoderBinding<'a> {
    fn new(vm: &'a mut Vm, host: &'a mut dyn HostHooks<Vm>) -> Self {
        Self {
            ctx: BindingContext::new(vm, host),
        }
    }
}

fn write_encoded_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    bytes: &[u8],
    destination: Value,
) -> Result<usize, JsError> {
    let cap = array_len(vm, host, destination);
    let written = bytes.len().min(cap);
    for (i, &byte) in bytes.iter().take(written).enumerate() {
        set_element(
            vm,
            host,
            destination,
            Value::from_i32(i as i32),
            Value::from_i32(i32::from(byte)),
            false,
        )?;
    }
    Ok(written)
}

#[allow(non_snake_case)]
impl TextEncoderIdl for TextEncoderBinding<'_> {
    fn encode(&self, input: Option<String>) -> Result<Value, JsError> {
        self.ctx.with(|vm, host| {
            let text = input.unwrap_or_default();
            make_uint8_array(vm, host, text.as_bytes())
        })
    }

    fn encodeInto(
        &self,
        source: String,
        destination: Value,
    ) -> Result<TextEncoderEncodeIntoResult, JsError> {
        self.ctx.with(|vm, host| {
            let written = write_encoded_bytes(vm, host, source.as_bytes(), destination)?;
            Ok(TextEncoderEncodeIntoResult {
                read: Some(source.chars().count() as u64),
                written: Some(written as u64),
            })
        })
    }

    fn encoding(&self) -> Result<String, JsError> {
        Ok("utf-8".to_owned())
    }
}

pub(super) fn text_encoder_encoding_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = TextEncoderBinding::new(vm, host);
        <TextEncoderBinding as TextEncoderIdl>::encoding(&binding)?
    };
    value.into_js(vm, host)
}

pub(super) fn text_encoder_encode(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let input = if arg(args, 0).is_undefined() {
        None
    } else {
        Some(arg_string(vm, host, args, 0)?)
    };
    let value = {
        let binding = TextEncoderBinding::new(vm, host);
        <TextEncoderBinding as TextEncoderIdl>::encode(&binding, input)?
    };
    value.into_js(vm, host)
}

pub(super) fn text_encoder_encode_into(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let text = arg_string(vm, host, args, 0)?;
    let dest = arg(args, 1);
    let result = {
        let binding = TextEncoderBinding::new(vm, host);
        <TextEncoderBinding as TextEncoderIdl>::encodeInto(&binding, text, dest)?
    };
    let obj = new_object_with_proto(vm, None);
    let read = result.read.unwrap_or(0) as u32;
    define_prop(vm, host, obj, "read", Value::from_u32(read));
    let written = result.written.unwrap_or(0) as u32;
    define_prop(vm, host, obj, "written", Value::from_u32(written));
    Ok(Value::from_object(obj))
}

struct TextDecoderState {
    decoder: Decoder,
}

thread_local! {
    static TEXT_DECODER_STATES: RefCell<FxHashMap<u32, TextDecoderState>> =
        RefCell::new(FxHashMap::default());
    static NEXT_TEXT_DECODER_ID: Cell<u32> = const { Cell::new(1) };
}

fn next_text_decoder_id() -> u32 {
    NEXT_TEXT_DECODER_ID.with(|cell| {
        let id = cell.get();
        cell.set(id.wrapping_add(1).max(1));
        id
    })
}

fn new_text_decoder(encoding: &str, ignore_bom: bool) -> Decoder {
    let encoding = Encoding::for_label(encoding.as_bytes()).unwrap_or(UTF_8);
    if ignore_bom {
        encoding.new_decoder_without_bom_handling()
    } else {
        encoding.new_decoder_with_bom_removal()
    }
}

fn reserve_decode_output(out: &mut String, decoder: &Decoder, remaining: usize, fatal: bool) {
    let needed = if fatal {
        decoder.max_utf8_buffer_length_without_replacement(remaining)
    } else {
        decoder.max_utf8_buffer_length(remaining)
    };
    let additional = needed.unwrap_or_else(|| remaining.saturating_mul(4).saturating_add(16));
    out.reserve(additional.max(4));
}

fn decode_chunk_replacement(decoder: &mut Decoder, bytes: &[u8], last: bool) -> String {
    let mut out = String::new();
    let mut rest = bytes;
    loop {
        reserve_decode_output(&mut out, decoder, rest.len(), false);
        let (result, read, _had_errors) = decoder.decode_to_string(rest, &mut out, last);
        rest = &rest[read..];
        if result == CoderResult::InputEmpty {
            return out;
        }
    }
}

fn decode_chunk_fatal(decoder: &mut Decoder, bytes: &[u8], last: bool) -> Result<String, JsError> {
    let mut out = String::new();
    let mut rest = bytes;
    loop {
        reserve_decode_output(&mut out, decoder, rest.len(), true);
        let (result, read) = decoder.decode_to_string_without_replacement(rest, &mut out, last);
        rest = &rest[read..];
        match result {
            DecoderResult::InputEmpty => return Ok(out),
            DecoderResult::OutputFull => continue,
            DecoderResult::Malformed(_, _) => {
                return Err(type_error("The encoded data was not valid"));
            }
        }
    }
}

fn decode_text_decoder(
    slot_id: u32,
    encoding: &str,
    fatal: bool,
    ignore_bom: bool,
    stream: bool,
    bytes: &[u8],
) -> Result<String, JsError> {
    TEXT_DECODER_STATES.with(|cell| {
        let mut states = cell.borrow_mut();
        let result = {
            let state = states.entry(slot_id).or_insert_with(|| TextDecoderState {
                decoder: new_text_decoder(encoding, ignore_bom),
            });
            if fatal {
                decode_chunk_fatal(&mut state.decoder, bytes, !stream)
            } else {
                Ok(decode_chunk_replacement(&mut state.decoder, bytes, !stream))
            }
        };
        if result.is_err() || !stream {
            states.remove(&slot_id);
        }
        result
    })
}

fn hidden_u32(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    name: &str,
) -> Result<Option<u32>, JsError> {
    let value = get_hidden(vm, host, obj, name)?;
    if let Some(i) = value.as_i32() {
        return Ok(Some(i as u32));
    }
    if let Some(f) = value.as_f64() {
        return Ok(Some(f as u32));
    }
    Ok(None)
}

pub(super) fn text_decoder_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let label = if arg(args, 0).is_undefined() {
        "utf-8".to_owned()
    } else {
        arg_string(vm, host, args, 0)?
    };
    let options = TextDecoderOptions::from_js(vm, host, arg(args, 1))?;
    let fatal = options.fatal;
    let ignore_bom = options.ignoreBOM;
    let encoding = Encoding::for_label_no_replacement(label.as_bytes())
        .ok_or_else(|| JsError::new(ErrorKind::RangeError, "The encoding label is not valid"))?;
    let canonical = encoding.name().to_ascii_lowercase();
    let proto = proto_of_global(vm, host, "TextDecoder")?;
    let obj = new_object_with_proto(vm, proto);
    define_hidden_str(vm, host, obj, "__ks_td_encoding", &canonical);
    define_hidden(vm, host, obj, "__ks_td_fatal", bool_val(fatal));
    define_hidden(vm, host, obj, "__ks_td_ignore_bom", bool_val(ignore_bom));
    define_hidden(
        vm,
        host,
        obj,
        "__ks_td_id",
        Value::from_u32(next_text_decoder_id()),
    );
    Ok(Value::from_object(obj))
}

struct TextDecoderBinding<'a> {
    ctx: BindingContext<'a>,
    this: Value,
}

impl<'a> TextDecoderBinding<'a> {
    fn new(vm: &'a mut Vm, host: &'a mut dyn HostHooks<Vm>, this: Value) -> Self {
        Self {
            ctx: BindingContext::new(vm, host),
            this,
        }
    }
}

fn decoder_hidden_bool(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    name: &str,
) -> Result<bool, JsError> {
    let value = get_hidden(vm, host, obj, name)?;
    if value.is_undefined() {
        return Err(type_error("Illegal invocation"));
    }
    Ok(value.as_bool().unwrap_or(false))
}

fn decoder_decode_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    input: Option<Value>,
    options: Option<TextDecodeOptions>,
) -> Result<String, JsError> {
    let bytes = match input {
        Some(value) => read_bytes_value(vm, host, value)?,
        None => Vec::new(),
    };
    let stream = options.is_some_and(|options| options.stream);
    let obj = this.as_object();
    let encoding = match obj {
        Some(id) => get_hidden_string(vm, host, id, "__ks_td_encoding")?
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "utf-8".to_owned()),
        None => "utf-8".to_owned(),
    };
    let fatal = match obj {
        Some(id) => get_hidden(vm, host, id, "__ks_td_fatal")?
            .as_bool()
            .unwrap_or(false),
        None => false,
    };
    let ignore_bom = match obj {
        Some(id) => get_hidden(vm, host, id, "__ks_td_ignore_bom")?
            .as_bool()
            .unwrap_or(false),
        None => false,
    };
    let slot_id = match obj {
        Some(id) => hidden_u32(vm, host, id, "__ks_td_id")?.unwrap_or(0),
        None => 0,
    };
    decode_text_decoder(slot_id, &encoding, fatal, ignore_bom, stream, &bytes)
}

#[allow(non_snake_case)]
impl TextDecoderIdl for TextDecoderBinding<'_> {
    fn decode(
        &self,
        input: Option<Value>,
        options: Option<TextDecodeOptions>,
    ) -> Result<String, JsError> {
        self.ctx
            .with(|vm, host| decoder_decode_impl(vm, host, self.this, input, options))
    }

    fn encoding(&self) -> Result<String, JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            get_hidden_string(vm, host, obj, "__ks_td_encoding")?
                .ok_or_else(|| type_error("Illegal invocation"))
        })
    }

    fn fatal(&self) -> Result<bool, JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            decoder_hidden_bool(vm, host, obj, "__ks_td_fatal")
        })
    }

    fn ignoreBOM(&self) -> Result<bool, JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            decoder_hidden_bool(vm, host, obj, "__ks_td_ignore_bom")
        })
    }
}

pub(super) fn text_decoder_encoding_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = TextDecoderBinding::new(vm, host, this);
        <TextDecoderBinding as TextDecoderIdl>::encoding(&binding)?
    };
    value.into_js(vm, host)
}

pub(super) fn text_decoder_fatal_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = TextDecoderBinding::new(vm, host, this);
        <TextDecoderBinding as TextDecoderIdl>::fatal(&binding)?
    };
    value.into_js(vm, host)
}

pub(super) fn text_decoder_ignore_bom_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = TextDecoderBinding::new(vm, host, this);
        <TextDecoderBinding as TextDecoderIdl>::ignoreBOM(&binding)?
    };
    value.into_js(vm, host)
}

pub(super) fn text_decoder_decode(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let input = if arg(args, 0).is_undefined() {
        None
    } else {
        Some(arg(args, 0))
    };
    let options = match args.get(1).copied() {
        Some(value) if !value.is_undefined() => Some(TextDecodeOptions::from_js(vm, host, value)?),
        _ => None,
    };
    let value = {
        let binding = TextDecoderBinding::new(vm, host, this);
        <TextDecoderBinding as TextDecoderIdl>::decode(&binding, input, options)?
    };
    value.into_js(vm, host)
}

wind_interface! {
    fn install_text_encoder_proto(vm, host, proto) {
        ctor "TextEncoder" => text_encoder_ctor;
        readonly "encoding" => text_encoder_encoding_get;
        method "encode" => text_encoder_encode;
        method "encodeInto" => text_encoder_encode_into;
    }
}

wind_interface! {
    fn install_text_decoder_proto(vm, host, proto) {
        ctor "TextDecoder" => text_decoder_ctor;
        readonly "encoding" => text_decoder_encoding_get;
        readonly "fatal" => text_decoder_fatal_get;
        readonly "ignoreBOM" => text_decoder_ignore_bom_get;
        method "decode" => text_decoder_decode;
    }
}

const GLOBAL_WEBASSEMBLY_JS: &str = r#"(function(g){
if(typeof g.WebAssembly!=="undefined")return;
function Memory(opts){
if(!(this instanceof Memory)){throw new TypeError("Failed to construct 'Memory'");}
opts=opts||{};
var initial=Number(opts.initial)||0;
var ctor=opts.shared?g.SharedArrayBuffer:g.ArrayBuffer;
this.buffer=new ctor(initial*65536);
}
g.WebAssembly={Memory:Memory};
})(globalThis);"#;

pub(super) fn install_text_codecs(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let encoder_proto = make_proto(vm, None);
    install_text_encoder_proto(vm, host, encoder_proto);
    let decoder_proto = make_proto(vm, None);
    install_text_decoder_proto(vm, host, decoder_proto);
    let _ = vm.eval_source(GLOBAL_WEBASSEMBLY_JS, host);
}

fn is_instance_of_global(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    ctor_name: &str,
) -> Result<bool, JsError> {
    let Some(proto) = proto_of_global(vm, host, ctor_name)? else {
        return Ok(false);
    };
    let mut current = Some(id);
    let mut depth = 0;
    while let Some(cur) = current {
        if cur == proto {
            return Ok(true);
        }
        depth += 1;
        if depth > 64 {
            break;
        }
        current = vm.heap.header(cur).proto;
    }
    Ok(false)
}

pub(super) fn structured_clone_inner(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    seen: &mut FxHashMap<u32, Value>,
) -> Result<Value, JsError> {
    if value.is_symbol() {
        return Err(throw_dom_exception(
            vm,
            host,
            "DataCloneError",
            "Symbol cannot be cloned",
        ));
    }
    if !value.is_object() {
        return Ok(value);
    }
    let Some(id) = value.as_object() else {
        return Ok(value);
    };
    if let Some(&existing) = seen.get(&id.raw()) {
        return Ok(existing);
    }
    let kind = vm.heap.kind_of(id);
    if is_callable(vm, value) {
        return Err(throw_dom_exception(
            vm,
            host,
            "DataCloneError",
            "Function cannot be cloned",
        ));
    }
    if is_instance_of_global(vm, host, id, "Event")?
        || is_instance_of_global(vm, host, id, "URL")?
        || is_instance_of_global(vm, host, id, "URLSearchParams")?
    {
        return Err(throw_dom_exception(
            vm,
            host,
            "DataCloneError",
            "Object cannot be cloned",
        ));
    }
    match kind {
        ObjectKind::Array => {
            let len = array_len(vm, host, value);
            let array = make_js_array(vm, host, &[], None);
            seen.insert(id.raw(), array);
            for i in 0..len {
                let item = get_element(vm, host, value, Value::from_i32(i as i32))?;
                let cloned = structured_clone_inner(vm, host, item, seen)?;
                set_element(vm, host, array, Value::from_i32(i as i32), cloned, false)?;
            }
            Ok(array)
        }
        ObjectKind::ArrayBuffer | ObjectKind::TypedArray => {
            let bytes = read_bytes_value(vm, host, value)?;
            let view = make_uint8_array(vm, host, &bytes)?;
            if kind == ObjectKind::ArrayBuffer {
                let buffer = get_prop_named(vm, host, view, "buffer")?;
                seen.insert(id.raw(), buffer);
                Ok(buffer)
            } else {
                let ctor = get_prop_named(vm, host, value, "constructor")?;
                let len = array_len(vm, host, value);
                if ctor.is_object()
                    && is_callable(vm, ctor)
                    && let Ok(clone) = vm.construct_value_with_target(
                        host,
                        ctor,
                        &[Value::from_u32(len as u32)],
                        ctor,
                    )
                {
                    seen.insert(id.raw(), clone);
                    for i in 0..len {
                        let item = get_element(vm, host, value, Value::from_i32(i as i32))?;
                        let _ =
                            set_element(vm, host, clone, Value::from_i32(i as i32), item, false);
                    }
                    return Ok(clone);
                }
                seen.insert(id.raw(), view);
                Ok(view)
            }
        }
        ObjectKind::Date => {
            let get_time = get_prop_named(vm, host, value, "getTime")?;
            let time = vm.call_value(get_time, value, &[], host)?;
            let date_ctor = global_value(vm, "Date");
            vm.construct_value_with_target(host, date_ctor, &[time], date_ctor)
        }
        ObjectKind::Host | ObjectKind::DomNode => Err(throw_dom_exception(
            vm,
            host,
            "DataCloneError",
            "Object cannot be cloned",
        )),
        _ => {
            let clone_id = {
                let __p = vm.intrinsics.object_proto;
                new_object_with_proto(vm, __p)
            };
            let clone = Value::from_object(clone_id);
            seen.insert(id.raw(), clone);
            let keys = own_property_keys(vm, host, value)?;
            for key in keys {
                let Some(sid) = key.as_string() else {
                    continue;
                };
                let key_text = vm.heap.strings.to_rust_string_lossy(sid);
                let atom = vm.intern(&key_text);
                let item = get_property(vm, host, value, atom)?;
                let cloned = structured_clone_inner(vm, host, item, seen)?;
                let _ = set_property(vm, host, clone, atom, cloned, false);
            }
            Ok(clone)
        }
    }
}

pub(super) fn structured_clone_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let mut seen = FxHashMap::default();
    structured_clone_inner(vm, host, arg(args, 0), &mut seen)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(label: &str, input: &str) -> String {
        let enc = Encoding::for_label(label.as_bytes()).expect("label");
        encode_with_encoding_and_percent(input, enc, false)
    }

    fn form(label: &str, input: &str) -> String {
        let enc = Encoding::for_label(label.as_bytes()).expect("label");
        encode_with_encoding_and_percent(input, enc, true)
    }

    #[test]
    fn shift_jis_query_and_form_encode_kanji_and_unmappable() {
        assert_eq!(query("shift_jis", "\u{4E9C}"), "%88%9F");
        assert_eq!(form("shift_jis", "\u{4E9C}"), "%88%9F");
        assert_eq!(query("shift_jis", "\u{4E02}"), "%26%2319970%3B");
        assert_eq!(form("shift_jis", "\u{4E02}"), "%26%2319970%3B");
    }

    #[test]
    fn iso_2022_jp_returns_to_ascii_and_encodes_unmappable() {
        assert_eq!(query("iso-2022-jp", "\u{3042}"), "%1B$B$%22%1B(B");
        assert_eq!(
            query("iso-2022-jp", "\u{3042}\u{0100}"),
            "%1B$B$%22%1B(B%26%23256%3B"
        );
        assert_eq!(query("iso-2022-jp", "\u{1B}"), "%26%2365533%3B");
    }

    #[test]
    fn legacy_cjk_encodings_encode_mappable_and_unmappable() {
        assert_eq!(query("euc-jp", "\u{3042}"), "%A4%A2");
        assert_eq!(query("euc-jp", "\u{1F4A9}"), "%26%23128169%3B");
        assert_eq!(query("gb18030", "\u{20AC}"), "%A2%E3");
        assert_eq!(query("gb18030", "\u{E5E5}"), "%26%2358853%3B");
        assert_eq!(query("big5", "\u{4E00}"), "%A4@");
        assert_eq!(query("big5", "\u{1F4A9}"), "%26%23128169%3B");
        assert_eq!(query("euc-kr", "\u{AC00}"), "%B0%A1");
        assert_eq!(query("euc-kr", "\u{0100}"), "%26%23256%3B");
    }

    #[test]
    fn utf8_special_query_and_form_sets_differ() {
        assert_eq!(query("utf-8", "a b&c"), "a%20b&c");
        assert_eq!(form("utf-8", "a b&c"), "a+b%26c");
    }

    #[test]
    fn charset_labels_are_extracted_from_headers_and_meta_content() {
        assert_eq!(
            extract_charset_label("text/html; charset=\"shift_jis\"").as_deref(),
            Some("shift_jis")
        );
        assert_eq!(
            extract_charset_label("text/html; CHARSET = euc-jp;").as_deref(),
            Some("euc-jp")
        );
        assert_eq!(extract_charset_label("text/html"), None);
    }
}
