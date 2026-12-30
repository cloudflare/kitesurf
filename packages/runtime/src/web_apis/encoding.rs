// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Base64, `TextEncoder`, `TextDecoder` and `structuredClone` bindings.

use std::cell::{Cell, RefCell};
use std::fmt::Write as _;

use encoding_rs::{CoderResult, Decoder, DecoderResult, EncoderResult, Encoding, UTF_8};
use markup5ever::LocalName;
use rustc_hash::FxHashMap;
use wind::builtins::typed_array::view::{buffer_bytes, buffer_slice, view_parts};
use wind::builtins::typed_array_ops::TypedArrayKind;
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
    proto_of_global, set_prop_named, str_value, this_obj, value_to_number,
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

pub(crate) fn base64_encode(bytes: &[u8]) -> String {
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

// WHATWG Infra forgiving-base64 decode: strips ASCII whitespace, strips 1-2 trailing '=' when
// length is divisible by 4, rejects remainder 1 or interior '=', and accepts unpadded inputs.
pub(super) fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut cleaned: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if cleaned.len().is_multiple_of(4) {
        if cleaned.ends_with(b"==") {
            cleaned.truncate(cleaned.len() - 2);
        } else if cleaned.ends_with(b"=") {
            cleaned.pop();
        }
    }
    if cleaned.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity((cleaned.len() * 3) / 4);
    let mut chunks = cleaned.chunks_exact(4);
    for chunk in &mut chunks {
        let c0 = base64_decode_char(chunk[0])?;
        let c1 = base64_decode_char(chunk[1])?;
        let c2 = base64_decode_char(chunk[2])?;
        let c3 = base64_decode_char(chunk[3])?;
        let n = ((c0 as u32) << 18) | ((c1 as u32) << 12) | ((c2 as u32) << 6) | (c3 as u32);
        out.push(((n >> 16) & 0xFF) as u8);
        out.push(((n >> 8) & 0xFF) as u8);
        out.push((n & 0xFF) as u8);
    }
    match chunks.remainder() {
        [] => {}
        [b0, b1] => {
            let c0 = base64_decode_char(*b0)?;
            let c1 = base64_decode_char(*b1)?;
            out.push((c0 << 2) | (c1 >> 4));
        }
        [b0, b1, b2] => {
            let c0 = base64_decode_char(*b0)?;
            let c1 = base64_decode_char(*b1)?;
            let c2 = base64_decode_char(*b2)?;
            out.push((c0 << 2) | (c1 >> 4));
            out.push(((c1 & 0x0F) << 4) | (c2 >> 2));
        }
        _ => return None,
    }
    Some(out)
}

// Convert using JS ToString so numbers match `String(x)` (Infinity, -Infinity, NaN, -0).
fn arg_string_js(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> Result<String, JsError> {
    let value = arg(args, index);
    if value.is_number() {
        let number = value_to_number(vm, host, value)?;
        if number.is_nan() {
            return Ok("NaN".to_owned());
        }
        if number.is_infinite() {
            return Ok(if number > 0.0 {
                "Infinity"
            } else {
                "-Infinity"
            }
            .to_owned());
        }
        return Ok(wind::builtins::number_ops::number_to_string(number, 10));
    }
    arg_string(vm, host, args, index)
}

pub(super) fn btoa_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let input = arg_string_js(vm, host, args, 0)?;
    let mut bytes = Vec::with_capacity(input.len());
    for c in input.chars() {
        let code = c as u32;
        if code > 255 {
            return Err(throw_dom_exception(
                vm,
                host,
                "InvalidCharacterError",
                "The string contains characters outside of the Latin1 range",
            ));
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
    let input = arg_string_js(vm, host, args, 0)?;
    let Some(bytes) = base64_decode(&input) else {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidCharacterError",
            "The string is not correctly encoded",
        ));
    };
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

fn raw_typed_array_bytes(vm: &Vm, id: ObjectId) -> Option<Vec<u8>> {
    let parts = view_parts(vm, id)?;
    let byte_len = match TypedArrayKind::from_code(parts.kind) {
        Some(kind) => (parts.length as usize).checked_mul(kind.elem_size() as usize)?,
        None if parts.kind == 0xFF => parts.length as usize,
        None => return None,
    };
    let start = parts.byte_offset as usize;
    let end = start.checked_add(byte_len)?;
    Some(buffer_slice(vm, parts.buffer, start..end)?.to_vec())
}

fn raw_source_bytes(vm: &Vm, id: ObjectId) -> Option<Vec<u8>> {
    match vm.heap.kind_of(id) {
        ObjectKind::ArrayBuffer => buffer_bytes(vm, id),
        ObjectKind::TypedArray => raw_typed_array_bytes(vm, id),
        _ => None,
    }
}

fn read_byte_source_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    byte_len: usize,
) -> Result<Vec<u8>, JsError> {
    let ctor = global_value(vm, "Uint8Array");
    if !ctor.is_object() {
        return Ok(Vec::new());
    }
    let buffer = get_prop_named(vm, host, value, "buffer").unwrap_or(Value::UNDEFINED);
    let args: Vec<Value> = if buffer.is_object() {
        let offset = get_prop_named(vm, host, value, "byteOffset")
            .ok()
            .and_then(|v| value_to_number(vm, host, v).ok())
            .unwrap_or(0.0)
            .max(0.0);
        vec![
            buffer,
            Value::from_number(offset),
            Value::from_u32(byte_len as u32),
        ]
    } else {
        vec![value]
    };
    let Ok(view) = vm.construct_value_with_target(host, ctor, &args, ctor) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(byte_len);
    for i in 0..byte_len {
        let item = get_element(vm, host, view, Value::from_i32(i as i32))?;
        let n = value_to_number(vm, host, item).unwrap_or(0.0) as i32;
        out.push(n as u8);
    }
    Ok(out)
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
        let text = vm.heap.string_lossy(sid).unwrap_or_default();
        return Ok(text.into_bytes());
    }
    let Some(id) = value.as_object() else {
        return Ok(Vec::new());
    };
    if let Some(bytes) = raw_source_bytes(vm, id) {
        return Ok(bytes);
    }
    let kind = vm.heap.kind_of(id);
    if matches!(kind, ObjectKind::ArrayBuffer | ObjectKind::TypedArray) {
        let byte_len = get_prop_named(vm, host, value, "byteLength")
            .ok()
            .and_then(|v| value_to_number(vm, host, v).ok())
            .unwrap_or(0.0)
            .max(0.0) as usize;
        return read_byte_source_slow(vm, host, value, byte_len);
    }
    let len = array_len(vm, host, value);
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let item = get_element(vm, host, value, Value::from_i32(i as i32))?;
        let n = value_to_number(vm, host, item).unwrap_or(0.0) as i32;
        out.push(n as u8);
    }
    Ok(out)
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

pub(super) fn install_text_codecs(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let encoder_proto = make_proto(vm, None);
    install_text_encoder_proto(vm, host, encoder_proto);
    let decoder_proto = make_proto(vm, None);
    install_text_decoder_proto(vm, host, decoder_proto);
    super::wasm_bridge::install_webassembly(vm, host);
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

fn data_clone_error(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, message: &str) -> JsError {
    throw_dom_exception(vm, host, "DataCloneError", message)
}

fn intrinsic_ctor(vm: &Vm, id: Option<ObjectId>) -> Value {
    id.map_or(Value::UNDEFINED, Value::from_object)
}

fn call_method_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    name: &str,
    args: &[Value],
) -> Result<Value, JsError> {
    let func = get_prop_named(vm, host, target, name)?;
    vm.call_value(func, target, args, host)
}

fn collect_iterator_values(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
) -> Result<Vec<Value>, JsError> {
    let next = get_prop_named(vm, host, iterator, "next")?;
    let mut values = Vec::new();
    loop {
        let step = vm.call_value(next, iterator, &[], host)?;
        if get_prop_named(vm, host, step, "done")?
            .as_bool()
            .unwrap_or(false)
        {
            break;
        }
        values.push(get_prop_named(vm, host, step, "value")?);
    }
    Ok(values)
}

fn clone_array_buffer_view(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    id: ObjectId,
    seen: &mut FxHashMap<u32, Value>,
) -> Result<Value, JsError> {
    let is_data_view = is_instance_of_global(vm, host, id, "DataView")?;
    let buffer = get_prop_named(vm, host, value, "buffer")?;
    let cloned_buffer = structured_clone_inner(vm, host, buffer, seen)?;
    let byte_offset = get_prop_named(vm, host, value, "byteOffset")?;
    let length_name = if is_data_view { "byteLength" } else { "length" };
    let length = get_prop_named(vm, host, value, length_name)?;
    let ctor = get_prop_named(vm, host, value, "constructor")?;
    if !ctor.is_object() || !is_callable(vm, ctor) {
        return Err(data_clone_error(vm, host, "Object cannot be cloned"));
    }
    let clone =
        vm.construct_value_with_target(host, ctor, &[cloned_buffer, byte_offset, length], ctor)?;
    seen.insert(id.raw(), clone);
    Ok(clone)
}

fn clone_regexp(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    id: ObjectId,
    seen: &mut FxHashMap<u32, Value>,
) -> Result<Value, JsError> {
    let source = get_prop_named(vm, host, value, "source")?;
    let flags = get_prop_named(vm, host, value, "flags")?;
    let ctor = intrinsic_ctor(vm, vm.intrinsics.regexp_ctor);
    let clone = vm.construct_value_with_target(host, ctor, &[source, flags], ctor)?;
    seen.insert(id.raw(), clone);
    Ok(clone)
}

fn clone_map(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    id: ObjectId,
    seen: &mut FxHashMap<u32, Value>,
) -> Result<Value, JsError> {
    let ctor = intrinsic_ctor(vm, vm.intrinsics.map_ctor);
    let clone = vm.construct_value_with_target(host, ctor, &[], ctor)?;
    seen.insert(id.raw(), clone);
    let iterator = call_method_value(vm, host, value, "entries", &[])?;
    for pair in collect_iterator_values(vm, host, iterator)? {
        let key = get_element(vm, host, pair, Value::from_i32(0))?;
        let item = get_element(vm, host, pair, Value::from_i32(1))?;
        let cloned_key = structured_clone_inner(vm, host, key, seen)?;
        let cloned_item = structured_clone_inner(vm, host, item, seen)?;
        call_method_value(vm, host, clone, "set", &[cloned_key, cloned_item])?;
    }
    Ok(clone)
}

fn clone_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    id: ObjectId,
    seen: &mut FxHashMap<u32, Value>,
) -> Result<Value, JsError> {
    let ctor = intrinsic_ctor(vm, vm.intrinsics.set_ctor);
    let clone = vm.construct_value_with_target(host, ctor, &[], ctor)?;
    seen.insert(id.raw(), clone);
    let iterator = call_method_value(vm, host, value, "values", &[])?;
    for item in collect_iterator_values(vm, host, iterator)? {
        let cloned = structured_clone_inner(vm, host, item, seen)?;
        call_method_value(vm, host, clone, "add", &[cloned])?;
    }
    Ok(clone)
}

fn clone_own_properties(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    target: Value,
    seen: &mut FxHashMap<u32, Value>,
) -> Result<(), JsError> {
    let keys = own_property_keys(vm, host, source)?;
    for key in keys {
        let Some(sid) = key.as_string() else {
            continue;
        };
        let key_text = vm.heap.string_lossy(sid).unwrap_or_default();
        let atom = vm.intern(&key_text);
        let item = get_property(vm, host, source, atom)?;
        let cloned = structured_clone_inner(vm, host, item, seen)?;
        let _ = set_property(vm, host, target, atom, cloned, false);
    }
    Ok(())
}

fn clone_error(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    id: ObjectId,
    seen: &mut FxHashMap<u32, Value>,
    is_dom_exception: bool,
) -> Result<Value, JsError> {
    let message = get_prop_named(vm, host, value, "message")?;
    let clone = if is_dom_exception {
        let name = get_prop_named(vm, host, value, "name")?;
        let name_text = value_to_string(vm, host, name)?;
        let message_text = value_to_string(vm, host, message)?;
        super::dom_exception::make_dom_exception(vm, host, &name_text, &message_text)?
    } else {
        let mut ctor = get_prop_named(vm, host, value, "constructor")?;
        if !ctor.is_object() || !is_callable(vm, ctor) {
            let message_text = value_to_string(vm, host, message)?;
            wind::builtins::error::error_value(
                vm,
                host,
                wind::error::ErrorKind::Error,
                &message_text,
            )?
        } else {
            vm.construct_value_with_target(host, ctor, &[message], ctor)?
        }
    };
    seen.insert(id.raw(), clone);
    clone_own_properties(vm, host, value, clone, seen)?;
    Ok(clone)
}

fn clone_blob(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    id: ObjectId,
    seen: &mut FxHashMap<u32, Value>,
    is_file: bool,
) -> Result<Value, JsError> {
    let bytes_value = get_hidden(vm, host, id, "__ks_blob_bytes")?;
    if !bytes_value.is_object() {
        return Err(data_clone_error(vm, host, "Object cannot be cloned"));
    }
    let bytes = read_bytes_value(vm, host, bytes_value)?;
    let type_text = get_hidden_string(vm, host, id, "__ks_blob_type")?.unwrap_or_default();
    let uint8 = make_uint8_array(vm, host, &bytes)?;
    let parts = make_js_array(vm, host, &[uint8], None);
    let options = new_object_with_proto(vm, None);
    let options_value = Value::from_object(options);
    let type_value = str_value(vm, &type_text);
    set_prop_named(vm, host, options_value, "type", type_value)?;
    let clone = if is_file {
        let name = get_prop_named(vm, host, value, "name")?;
        let last_modified = get_prop_named(vm, host, value, "lastModified")?;
        set_prop_named(vm, host, options_value, "lastModified", last_modified)?;
        let ctor = global_value(vm, "File");
        vm.construct_value_with_target(host, ctor, &[parts, name, options_value], ctor)?
    } else {
        let ctor = global_value(vm, "Blob");
        vm.construct_value_with_target(host, ctor, &[parts, options_value], ctor)?
    };
    seen.insert(id.raw(), clone);
    Ok(clone)
}

fn clone_plain_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    id: ObjectId,
    seen: &mut FxHashMap<u32, Value>,
) -> Result<Value, JsError> {
    let clone_id = {
        let __p = vm.intrinsics.object_proto;
        new_object_with_proto(vm, __p)
    };
    let clone = Value::from_object(clone_id);
    seen.insert(id.raw(), clone);
    clone_own_properties(vm, host, value, clone, seen)?;
    Ok(clone)
}

fn clone_default_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    id: ObjectId,
    seen: &mut FxHashMap<u32, Value>,
) -> Result<Value, JsError> {
    if is_instance_of_global(vm, host, id, "DOMException")? {
        return clone_error(vm, host, value, id, seen, true);
    }
    if is_instance_of_global(vm, host, id, "Error")? {
        return clone_error(vm, host, value, id, seen, false);
    }
    if is_instance_of_global(vm, host, id, "File")? {
        return clone_blob(vm, host, value, id, seen, true);
    }
    if is_instance_of_global(vm, host, id, "Blob")? {
        return clone_blob(vm, host, value, id, seen, false);
    }
    clone_plain_object(vm, host, value, id, seen)
}

fn collect_transfer_list(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Value,
    replacements: &mut FxHashMap<u32, Value>,
    originals: &mut Vec<Value>,
) -> Result<(), JsError> {
    if options.is_nullish() {
        return Ok(());
    }
    if !options.is_object() {
        return Err(data_clone_error(vm, host, "options must be an object"));
    }
    let transfer = get_prop_named(vm, host, options, "transfer")?;
    if transfer.is_undefined() {
        return Ok(());
    }
    if !transfer.is_object() {
        return Err(data_clone_error(vm, host, "transfer is not a sequence"));
    }
    let len = array_len(vm, host, transfer);
    for i in 0..len {
        let entry = get_element(vm, host, transfer, Value::from_i32(i as i32))?;
        let Some(entry_id) = entry.as_object() else {
            return Err(data_clone_error(
                vm,
                host,
                "Transferable is not an ArrayBuffer",
            ));
        };
        if vm.heap.kind_of(entry_id) != ObjectKind::ArrayBuffer
            || is_instance_of_global(vm, host, entry_id, "SharedArrayBuffer")?
        {
            return Err(data_clone_error(
                vm,
                host,
                "Transferable is not an ArrayBuffer",
            ));
        }
        if replacements.contains_key(&entry_id.raw()) {
            return Err(data_clone_error(
                vm,
                host,
                "Duplicate transferable in transfer list",
            ));
        }
        let detached = get_prop_named(vm, host, entry, "detached")?
            .as_bool()
            .unwrap_or(false);
        if detached {
            return Err(data_clone_error(
                vm,
                host,
                "ArrayBuffer is already detached",
            ));
        }
        let bytes = read_bytes_value(vm, host, entry)?;
        let view = make_uint8_array(vm, host, &bytes)?;
        let buffer = get_prop_named(vm, host, view, "buffer")?;
        replacements.insert(entry_id.raw(), buffer);
        originals.push(entry);
    }
    Ok(())
}

fn detach_transferred_buffers(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    originals: &[Value],
) -> Result<(), JsError> {
    for &original in originals {
        let transfer = get_prop_named(vm, host, original, "transfer")?;
        if is_callable(vm, transfer) {
            let _ = vm.call_value(transfer, original, &[], host)?;
        }
    }
    Ok(())
}

pub(super) fn structured_clone_inner(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    seen: &mut FxHashMap<u32, Value>,
) -> Result<Value, JsError> {
    if value.is_symbol() {
        return Err(data_clone_error(vm, host, "Symbol cannot be cloned"));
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
        return Err(data_clone_error(vm, host, "Function cannot be cloned"));
    }
    if is_instance_of_global(vm, host, id, "Event")?
        || is_instance_of_global(vm, host, id, "URL")?
        || is_instance_of_global(vm, host, id, "URLSearchParams")?
    {
        return Err(data_clone_error(vm, host, "Object cannot be cloned"));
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
        ObjectKind::ArrayBuffer => {
            let bytes = read_bytes_value(vm, host, value)?;
            let view = make_uint8_array(vm, host, &bytes)?;
            let buffer = get_prop_named(vm, host, view, "buffer")?;
            seen.insert(id.raw(), buffer);
            Ok(buffer)
        }
        ObjectKind::TypedArray => clone_array_buffer_view(vm, host, value, id, seen),
        ObjectKind::Date => {
            let get_time = get_prop_named(vm, host, value, "getTime")?;
            let time = vm.call_value(get_time, value, &[], host)?;
            let date_ctor = intrinsic_ctor(vm, vm.intrinsics.date_ctor);
            let clone = vm.construct_value_with_target(host, date_ctor, &[time], date_ctor)?;
            seen.insert(id.raw(), clone);
            Ok(clone)
        }
        ObjectKind::RegExp => clone_regexp(vm, host, value, id, seen),
        ObjectKind::Map => clone_map(vm, host, value, id, seen),
        ObjectKind::Set => clone_set(vm, host, value, id, seen),
        ObjectKind::Host | ObjectKind::DomNode => {
            Err(data_clone_error(vm, host, "Object cannot be cloned"))
        }
        _ => clone_default_object(vm, host, value, id, seen),
    }
}

pub(super) fn structured_clone_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let mut seen = FxHashMap::default();
    let mut originals = Vec::new();
    collect_transfer_list(vm, host, arg(args, 1), &mut seen, &mut originals)?;
    let result = structured_clone_inner(vm, host, arg(args, 0), &mut seen)?;
    detach_transferred_buffers(vm, host, &originals)?;
    Ok(result)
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

    #[test]
    fn forgiving_base64_decode_accepts_unpadded_and_rejects_invalid() {
        // Clerk publishable key payload ("clerk.tldraw.com$" = 17 bytes -> 23 unpadded chars).
        assert_eq!(
            base64_decode("Y2xlcmsudGxkcmF3LmNvbSQ").as_deref(),
            Some(b"clerk.tldraw.com$".as_slice())
        );
        assert_eq!(
            base64_decode("Y2xlcmsudGxkcmF3LmNvbSQ=").as_deref(),
            Some(b"clerk.tldraw.com$".as_slice())
        );
        assert_eq!(base64_decode("YQ").as_deref(), Some(b"a".as_slice()));
        assert_eq!(base64_decode("YQ==").as_deref(), Some(b"a".as_slice()));
        assert_eq!(base64_decode(" Y Q \n ").as_deref(), Some(b"a".as_slice()));
        assert_eq!(base64_decode("Y"), None);
        assert_eq!(base64_decode("YQ="), None);
        assert_eq!(base64_decode("Y=Q="), None);
    }
}
