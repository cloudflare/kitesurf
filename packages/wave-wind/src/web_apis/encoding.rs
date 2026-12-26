// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Base64, `TextEncoder`, `TextDecoder` and `structuredClone` bindings.

#[path = "encoding_tables.rs"]
mod encoding_tables;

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
use crate::state::{make_js_array, make_proto, type_error};
use crate::wind_interface;

use super::dom_exception::throw_dom_exception;
use super::helpers::{
    arg, arg_string, array_len, bool_val, define_hidden, define_hidden_str, define_prop,
    get_hidden, get_hidden_string, get_prop_named, global_value, new_object_with_proto,
    proto_of_global, set_hidden, str_value, this_obj, value_to_number,
};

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

fn trim_ascii_whitespace(label: &str) -> &str {
    label.trim_matches(['\t', '\n', '\x0C', '\r', ' '])
}

fn encoding_from_label(label: &str) -> Option<&'static str> {
    match label {
        "unicode-1-1-utf-8" | "unicode11utf8" | "unicode20utf8" | "utf-8" | "utf8"
        | "x-unicode20utf8" => Some("utf-8"),
        "866" | "cp866" | "csibm866" | "ibm866" => Some("ibm866"),
        "csisolatin2" | "iso-8859-2" | "iso-ir-101" | "iso8859-2" | "iso88592" | "iso_8859-2"
        | "iso_8859-2:1987" | "l2" | "latin2" => Some("iso-8859-2"),
        "csisolatin3" | "iso-8859-3" | "iso-ir-109" | "iso8859-3" | "iso88593" | "iso_8859-3"
        | "iso_8859-3:1988" | "l3" | "latin3" => Some("iso-8859-3"),
        "csisolatin4" | "iso-8859-4" | "iso-ir-110" | "iso8859-4" | "iso88594" | "iso_8859-4"
        | "iso_8859-4:1988" | "l4" | "latin4" => Some("iso-8859-4"),
        "csisolatincyrillic" | "cyrillic" | "iso-8859-5" | "iso-ir-144" | "iso8859-5"
        | "iso88595" | "iso_8859-5" | "iso_8859-5:1988" => Some("iso-8859-5"),
        "arabic" | "asmo-708" | "csiso88596e" | "csiso88596i" | "csisolatinarabic" | "ecma-114"
        | "iso-8859-6" | "iso-8859-6-e" | "iso-8859-6-i" | "iso-ir-127" | "iso8859-6"
        | "iso88596" | "iso_8859-6" | "iso_8859-6:1987" => Some("iso-8859-6"),
        "csisolatingreek" | "ecma-118" | "elot_928" | "greek" | "greek8" | "iso-8859-7"
        | "iso-ir-126" | "iso8859-7" | "iso88597" | "iso_8859-7" | "iso_8859-7:1987"
        | "sun_eu_greek" => Some("iso-8859-7"),
        "csiso88598e" | "csisolatinhebrew" | "hebrew" | "iso-8859-8" | "iso-8859-8-e"
        | "iso-ir-138" | "iso8859-8" | "iso88598" | "iso_8859-8" | "iso_8859-8:1988" | "visual" => {
            Some("iso-8859-8")
        }
        "csiso88598i" | "iso-8859-8-i" | "logical" => Some("iso-8859-8-i"),
        "csisolatin6" | "iso-8859-10" | "iso-ir-157" | "iso8859-10" | "iso885910" | "l6"
        | "latin6" => Some("iso-8859-10"),
        "iso-8859-13" | "iso8859-13" | "iso885913" => Some("iso-8859-13"),
        "iso-8859-14" | "iso8859-14" | "iso885914" => Some("iso-8859-14"),
        "csisolatin9" | "iso-8859-15" | "iso8859-15" | "iso885915" | "iso_8859-15" | "l9" => {
            Some("iso-8859-15")
        }
        "iso-8859-16" => Some("iso-8859-16"),
        "cskoi8r" | "koi" | "koi8" | "koi8-r" | "koi8_r" => Some("koi8-r"),
        "koi8-ru" | "koi8-u" => Some("koi8-u"),
        "csmacintosh" | "mac" | "macintosh" | "x-mac-roman" => Some("macintosh"),
        "dos-874" | "iso-8859-11" | "iso8859-11" | "iso885911" | "tis-620" | "windows-874" => {
            Some("windows-874")
        }
        "cp1250" | "windows-1250" | "x-cp1250" => Some("windows-1250"),
        "cp1251" | "windows-1251" | "x-cp1251" => Some("windows-1251"),
        "ansi_x3.4-1968" | "ascii" | "cp1252" | "cp819" | "csisolatin1" | "ibm819"
        | "iso-8859-1" | "iso-ir-100" | "iso8859-1" | "iso88591" | "iso_8859-1"
        | "iso_8859-1:1987" | "l1" | "latin1" | "us-ascii" | "windows-1252" | "x-cp1252" => {
            Some("windows-1252")
        }
        "cp1253" | "windows-1253" | "x-cp1253" => Some("windows-1253"),
        "cp1254" | "csisolatin5" | "iso-8859-9" | "iso-ir-148" | "iso8859-9" | "iso88599"
        | "iso_8859-9" | "iso_8859-9:1989" | "l5" | "latin5" | "windows-1254" | "x-cp1254" => {
            Some("windows-1254")
        }
        "cp1255" | "windows-1255" | "x-cp1255" => Some("windows-1255"),
        "cp1256" | "windows-1256" | "x-cp1256" => Some("windows-1256"),
        "cp1257" | "windows-1257" | "x-cp1257" => Some("windows-1257"),
        "cp1258" | "windows-1258" | "x-cp1258" => Some("windows-1258"),
        "x-mac-cyrillic" | "x-mac-ukrainian" => Some("x-mac-cyrillic"),
        "chinese" | "csgb2312" | "csiso58gb231280" | "gb2312" | "gb_2312" | "gb_2312-80"
        | "gbk" | "iso-ir-58" | "x-gbk" => Some("gbk"),
        "gb18030" => Some("gb18030"),
        "big5" | "big5-hkscs" | "cn-big5" | "csbig5" | "x-x-big5" => Some("big5"),
        "cseucpkdfmtjapanese" | "euc-jp" | "x-euc-jp" => Some("euc-jp"),
        "csiso2022jp" | "iso-2022-jp" => Some("iso-2022-jp"),
        "csshiftjis" | "ms932" | "ms_kanji" | "shift-jis" | "shift_jis" | "sjis"
        | "windows-31j" | "x-sjis" => Some("shift_jis"),
        "cseuckr" | "csksc56011987" | "euc-kr" | "iso-ir-149" | "korean" | "ks_c_5601-1987"
        | "ks_c_5601-1989" | "ksc5601" | "ksc_5601" | "windows-949" => Some("euc-kr"),
        "unicodefffe" | "utf-16be" => Some("utf-16be"),
        "csunicode" | "iso-10646-ucs-2" | "ucs-2" | "unicode" | "unicodefeff" | "utf-16"
        | "utf-16le" => Some("utf-16le"),
        "x-user-defined" => Some("x-user-defined"),
        "utf-32" | "utf-32le" => Some("utf-32"),
        _ => None,
    }
}

fn canonical_encoding(label: &str) -> Option<&'static str> {
    let lower = trim_ascii_whitespace(label).to_ascii_lowercase();
    encoding_from_label(&lower)
}

const U16_NO_BYTE: u16 = 0x100;

struct DecodeState {
    stream: bool,
    bom_seen: bool,
    pending: Vec<u8>,
    u16_lead: u16,
    u16_sur: u16,
    big5_lead: u16,
}

impl DecodeState {
    fn fresh() -> Self {
        Self {
            stream: false,
            bom_seen: false,
            pending: Vec::new(),
            u16_lead: U16_NO_BYTE,
            u16_sur: 0,
            big5_lead: 0,
        }
    }
}

struct Utf16State {
    lead_byte: u16,
    lead_sur: u16,
}

fn hidden_u16(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    name: &str,
    default: u16,
) -> Result<u16, JsError> {
    let value = get_hidden(vm, host, obj, name)?;
    if let Some(i) = value.as_i32() {
        return Ok(i as u16);
    }
    if let Some(f) = value.as_f64() {
        return Ok(f as u16);
    }
    Ok(default)
}

fn load_decoder_state(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<DecodeState, JsError> {
    let stream = get_hidden(vm, host, obj, "__ks_td_stream")?
        .as_bool()
        .unwrap_or(false);
    let bom_seen = get_hidden(vm, host, obj, "__ks_td_bom")?
        .as_bool()
        .unwrap_or(false);
    let pending = get_hidden_string(vm, host, obj, "__ks_td_pending")?
        .map(|text| text.chars().map(|c| c as u8).collect())
        .unwrap_or_default();
    let u16_lead = hidden_u16(vm, host, obj, "__ks_td_u16_lead", U16_NO_BYTE)?;
    let u16_sur = hidden_u16(vm, host, obj, "__ks_td_u16_sur", 0)?;
    let big5_lead = hidden_u16(vm, host, obj, "__ks_td_big5_lead", 0)?;
    Ok(DecodeState {
        stream,
        bom_seen,
        pending,
        u16_lead,
        u16_sur,
        big5_lead,
    })
}

fn save_decoder_state(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    state: &DecodeState,
) -> Result<(), JsError> {
    set_hidden(vm, host, obj, "__ks_td_stream", bool_val(state.stream))?;
    set_hidden(vm, host, obj, "__ks_td_bom", bool_val(state.bom_seen))?;
    let pending: String = state.pending.iter().map(|&b| b as char).collect();
    let pending_val = str_value(vm, &pending);
    set_hidden(vm, host, obj, "__ks_td_pending", pending_val)?;
    let lead_val = Value::from_u32(u32::from(state.u16_lead));
    set_hidden(vm, host, obj, "__ks_td_u16_lead", lead_val)?;
    let sur_val = Value::from_u32(u32::from(state.u16_sur));
    set_hidden(vm, host, obj, "__ks_td_u16_sur", sur_val)?;
    let big5_val = Value::from_u32(u32::from(state.big5_lead));
    set_hidden(vm, host, obj, "__ks_td_big5_lead", big5_val)?;
    Ok(())
}

fn push_decode_error(fatal: bool, out: &mut String) -> Result<(), JsError> {
    if fatal {
        return Err(type_error("The encoded data was not valid"));
    }
    out.push('\u{FFFD}');
    Ok(())
}

fn decode_utf8_stream(
    bytes: &[u8],
    fatal: bool,
    flush: bool,
) -> Result<(String, Vec<u8>), JsError> {
    let mut out = String::with_capacity(bytes.len());
    let mut pending = Vec::new();
    let mut needed: u8 = 0;
    let mut seen: u8 = 0;
    let mut code_point: u32 = 0;
    let mut lower: u8 = 0x80;
    let mut upper: u8 = 0xBF;
    let mut partial = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if needed == 0 {
            i += 1;
            match byte {
                0x00..=0x7F => out.push(char::from(byte)),
                0xC2..=0xDF => {
                    needed = 1;
                    code_point = u32::from(byte & 0x1F);
                    partial.clear();
                    partial.push(byte);
                }
                0xE0..=0xEF => {
                    if byte == 0xE0 {
                        lower = 0xA0;
                    }
                    if byte == 0xED {
                        upper = 0x9F;
                    }
                    needed = 2;
                    code_point = u32::from(byte & 0x0F);
                    partial.clear();
                    partial.push(byte);
                }
                0xF0..=0xF4 => {
                    if byte == 0xF0 {
                        lower = 0x90;
                    }
                    if byte == 0xF4 {
                        upper = 0x8F;
                    }
                    needed = 3;
                    code_point = u32::from(byte & 0x07);
                    partial.clear();
                    partial.push(byte);
                }
                _ => push_decode_error(fatal, &mut out)?,
            }
            continue;
        }
        if byte < lower || byte > upper {
            needed = 0;
            seen = 0;
            code_point = 0;
            lower = 0x80;
            upper = 0xBF;
            partial.clear();
            push_decode_error(fatal, &mut out)?;
            continue;
        }
        i += 1;
        partial.push(byte);
        lower = 0x80;
        upper = 0xBF;
        code_point = (code_point << 6) | u32::from(byte & 0x3F);
        seen += 1;
        if seen == needed {
            if let Some(ch) = char::from_u32(code_point) {
                out.push(ch);
            }
            needed = 0;
            seen = 0;
            code_point = 0;
            partial.clear();
        }
    }
    if needed != 0 {
        if !flush {
            pending = partial;
        } else {
            push_decode_error(fatal, &mut out)?;
        }
    }
    Ok((out, pending))
}

fn join_utf16_bytes(first: u8, second: u8, big_endian: bool) -> u16 {
    if big_endian {
        (u16::from(first) << 8) | u16::from(second)
    } else {
        u16::from(first) | (u16::from(second) << 8)
    }
}

fn consume_surrogate_pair(
    out: &mut String,
    state: &mut Utf16State,
    unit: u16,
    fatal: bool,
) -> Result<bool, JsError> {
    let lead = state.lead_sur;
    state.lead_sur = 0;
    if (0xDC00..=0xDFFF).contains(&unit) {
        let scalar = 0x10000 + ((u32::from(lead) - 0xD800) << 10) + (u32::from(unit) - 0xDC00);
        if let Some(ch) = char::from_u32(scalar) {
            out.push(ch);
        }
        return Ok(true);
    }
    push_decode_error(fatal, out)?;
    Ok(false)
}

fn push_utf16_unit(
    out: &mut String,
    state: &mut Utf16State,
    unit: u16,
    fatal: bool,
) -> Result<(), JsError> {
    if (0xD800..=0xDBFF).contains(&unit) {
        state.lead_sur = unit;
        return Ok(());
    }
    if (0xDC00..=0xDFFF).contains(&unit) {
        return push_decode_error(fatal, out);
    }
    out.push(char::from_u32(u32::from(unit)).unwrap_or('\u{FFFD}'));
    Ok(())
}

fn decode_utf16_stream(
    bytes: &[u8],
    big_endian: bool,
    fatal: bool,
    flush: bool,
    state: &mut Utf16State,
) -> Result<String, JsError> {
    let mut out = String::with_capacity(bytes.len() / 2);
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        i += 1;
        if state.lead_byte == U16_NO_BYTE {
            state.lead_byte = u16::from(byte);
            continue;
        }
        let first = state.lead_byte as u8;
        state.lead_byte = U16_NO_BYTE;
        let unit = join_utf16_bytes(first, byte, big_endian);
        if state.lead_sur != 0 && consume_surrogate_pair(&mut out, state, unit, fatal)? {
            continue;
        }
        push_utf16_unit(&mut out, state, unit, fatal)?;
    }
    if flush && (state.lead_byte != U16_NO_BYTE || state.lead_sur != 0) {
        state.lead_byte = U16_NO_BYTE;
        state.lead_sur = 0;
        push_decode_error(fatal, &mut out)?;
    }
    Ok(out)
}

fn single_byte_table(encoding: &str) -> Option<&'static [u16; 128]> {
    use encoding_tables as t;
    match encoding {
        "ibm866" => Some(&t::IBM866),
        "iso-8859-2" => Some(&t::ISO_8859_2),
        "iso-8859-3" => Some(&t::ISO_8859_3),
        "iso-8859-4" => Some(&t::ISO_8859_4),
        "iso-8859-5" => Some(&t::ISO_8859_5),
        "iso-8859-6" => Some(&t::ISO_8859_6),
        "iso-8859-7" => Some(&t::ISO_8859_7),
        "iso-8859-8" | "iso-8859-8-i" => Some(&t::ISO_8859_8),
        "iso-8859-10" => Some(&t::ISO_8859_10),
        "iso-8859-13" => Some(&t::ISO_8859_13),
        "iso-8859-14" => Some(&t::ISO_8859_14),
        "iso-8859-15" => Some(&t::ISO_8859_15),
        "iso-8859-16" => Some(&t::ISO_8859_16),
        "koi8-r" => Some(&t::KOI8_R),
        "koi8-u" => Some(&t::KOI8_U),
        "macintosh" => Some(&t::MACINTOSH),
        "windows-874" => Some(&t::WINDOWS_874),
        "windows-1250" => Some(&t::WINDOWS_1250),
        "windows-1251" => Some(&t::WINDOWS_1251),
        "windows-1252" => Some(&t::WINDOWS_1252),
        "windows-1253" => Some(&t::WINDOWS_1253),
        "windows-1254" => Some(&t::WINDOWS_1254),
        "windows-1255" => Some(&t::WINDOWS_1255),
        "windows-1256" => Some(&t::WINDOWS_1256),
        "windows-1257" => Some(&t::WINDOWS_1257),
        "windows-1258" => Some(&t::WINDOWS_1258),
        "x-mac-cyrillic" => Some(&t::X_MAC_CYRILLIC),
        _ => None,
    }
}

fn decode_single_byte(table: &[u16; 128], bytes: &[u8], fatal: bool) -> Result<String, JsError> {
    let mut out = String::with_capacity(bytes.len());
    for &byte in bytes {
        if byte < 0x80 {
            out.push(char::from(byte));
            continue;
        }
        let code = table[usize::from(byte - 0x80)];
        if code == 0 {
            push_decode_error(fatal, &mut out)?;
            continue;
        }
        out.push(char::from_u32(u32::from(code)).unwrap_or('\u{FFFD}'));
    }
    Ok(out)
}

fn decode_x_user_defined(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &byte in bytes {
        if byte < 0x80 {
            out.push(char::from(byte));
            continue;
        }
        let code = 0xF780 + u32::from(byte - 0x80);
        out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
    }
    out
}

fn decode_big5_stream(
    bytes: &[u8],
    fatal: bool,
    flush: bool,
    lead: &mut u16,
) -> Result<String, JsError> {
    let mut out = String::with_capacity(bytes.len());
    for &byte in bytes {
        if *lead != 0 {
            *lead = 0;
            push_decode_error(fatal, &mut out)?;
            if byte < 0x80 {
                out.push(char::from(byte));
            }
            continue;
        }
        match byte {
            0x00..=0x7F => out.push(char::from(byte)),
            0x81..=0xFE => *lead = u16::from(byte),
            _ => push_decode_error(fatal, &mut out)?,
        }
    }
    if flush && *lead != 0 {
        *lead = 0;
        push_decode_error(fatal, &mut out)?;
    }
    Ok(out)
}

fn decode_stream(
    encoding: &str,
    bytes: &[u8],
    fatal: bool,
    flush: bool,
    state: &mut DecodeState,
) -> Result<String, JsError> {
    let mut input = std::mem::take(&mut state.pending);
    input.extend_from_slice(bytes);
    match encoding {
        "utf-16le" | "utf-16be" => {
            let big_endian = encoding == "utf-16be";
            let mut utf16 = Utf16State {
                lead_byte: state.u16_lead,
                lead_sur: state.u16_sur,
            };
            let text = decode_utf16_stream(&input, big_endian, fatal, flush, &mut utf16)?;
            state.u16_lead = utf16.lead_byte;
            state.u16_sur = utf16.lead_sur;
            Ok(text)
        }
        "utf-32" => {
            if input.starts_with(&[0xFF, 0xFE]) {
                let mut utf16 = Utf16State {
                    lead_byte: state.u16_lead,
                    lead_sur: state.u16_sur,
                };
                let text = decode_utf16_stream(&input, false, fatal, flush, &mut utf16)?;
                state.u16_lead = utf16.lead_byte;
                state.u16_sur = utf16.lead_sur;
                Ok(text)
            } else {
                let (text, pending) = decode_utf8_stream(&input, fatal, flush)?;
                state.pending = pending;
                Ok(text)
            }
        }
        "x-user-defined" => Ok(decode_x_user_defined(&input)),
        "big5" => {
            let mut lead = state.big5_lead;
            let text = decode_big5_stream(&input, fatal, flush, &mut lead)?;
            state.big5_lead = lead;
            Ok(text)
        }
        _ => {
            if let Some(table) = single_byte_table(encoding) {
                return decode_single_byte(table, &input, fatal);
            }
            let (text, pending) = decode_utf8_stream(&input, fatal, flush)?;
            state.pending = pending;
            Ok(text)
        }
    }
}

fn apply_bom(text: String, ignore_bom: bool, bom_seen: &mut bool) -> String {
    if ignore_bom || *bom_seen || text.is_empty() {
        return text;
    }
    *bom_seen = true;
    if let Some(rest) = text.strip_prefix('\u{FEFF}') {
        return rest.to_owned();
    }
    text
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
    let encoding = canonical_encoding(&label)
        .ok_or_else(|| JsError::new(ErrorKind::RangeError, "The encoding label is not valid"))?;
    let proto = proto_of_global(vm, host, "TextDecoder")?;
    let obj = new_object_with_proto(vm, proto);
    define_hidden_str(vm, host, obj, "__ks_td_encoding", encoding);
    define_hidden(vm, host, obj, "__ks_td_fatal", bool_val(fatal));
    define_hidden(vm, host, obj, "__ks_td_ignore_bom", bool_val(ignore_bom));
    define_hidden(vm, host, obj, "__ks_td_stream", bool_val(false));
    define_hidden(vm, host, obj, "__ks_td_bom", bool_val(false));
    define_hidden_str(vm, host, obj, "__ks_td_pending", "");
    let lead_val = Value::from_u32(u32::from(U16_NO_BYTE));
    define_hidden(vm, host, obj, "__ks_td_u16_lead", lead_val);
    define_hidden(vm, host, obj, "__ks_td_u16_sur", Value::from_u32(0));
    define_hidden(vm, host, obj, "__ks_td_big5_lead", Value::from_u32(0));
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
        Some(id) => get_hidden_string(vm, host, id, "__ks_td_encoding")?.unwrap_or_default(),
        None => String::new(),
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
    let mut state = match obj {
        Some(id) => load_decoder_state(vm, host, id)?,
        None => DecodeState::fresh(),
    };
    if !state.stream {
        state = DecodeState::fresh();
    }
    state.stream = stream;
    match decode_stream(&encoding, &bytes, fatal, !stream, &mut state) {
        Ok(text) => {
            let text = apply_bom(text, ignore_bom, &mut state.bom_seen);
            if let Some(id) = obj {
                save_decoder_state(vm, host, id, &state)?;
            }
            Ok(text)
        }
        Err(err) => {
            if let Some(id) = obj {
                let _ = save_decoder_state(vm, host, id, &DecodeState::fresh());
            }
            Err(err)
        }
    }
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
