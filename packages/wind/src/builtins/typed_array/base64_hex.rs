// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ES2025 Uint8Array base64 and hex encoding builtins.

use crate::builtins::typed_array::bytes::{alloc_ta_from_bytes, copy_view_as, store_bytes};
use super::{ResolvedView, buffer_is_immutable, resolve_ta, sync_view_buffer, ta_checked, te};
use crate::builtins::object::define_data;
use crate::builtins::typed_array_ops::TypedArrayKind as Kind;
use crate::builtins::{arg, fresh_object, method, to_bool, with_roots};
use crate::error::{ErrorKind, JsError};
use crate::heap::{ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::string::{MAX_STRING_UNITS, invalid_string_length, reserve_string_exact};
use crate::value::{ShapeId, Value};
use crate::vm::{Vm, get_property};

const STD_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";
const WHITESPACE: [u16; 5] = [0x09, 0x0A, 0x0C, 0x0D, 0x20];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Alphabet {
    Base64,
    Base64Url,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LastChunkHandling {
    Loose,
    Strict,
    StopBeforePartial,
}

struct Decoded {
    bytes: Vec<u8>,
    read: usize,
    failed: bool,
}

fn done(bytes: Vec<u8>, read: usize) -> Decoded {
    Decoded {
        bytes,
        read,
        failed: false,
    }
}

fn failed(bytes: Vec<u8>, read: usize) -> Decoded {
    Decoded {
        bytes,
        read,
        failed: true,
    }
}

fn padding_end(bytes: Vec<u8>, handling: LastChunkHandling, at: (usize, usize)) -> Decoded {
    if handling == LastChunkHandling::StopBeforePartial {
        done(bytes, at.0)
    } else {
        failed(bytes, at.1)
    }
}

fn syntax_error() -> JsError {
    JsError::new(ErrorKind::SyntaxError, "invalid base64 or hex input")
}

fn is_ascii_whitespace(unit: u16) -> bool {
    WHITESPACE.contains(&unit)
}

fn decode_char(unit: u16, alphabet: Alphabet) -> Option<u8> {
    let value = match unit {
        0x41..=0x5A => unit - 0x41,
        0x61..=0x7A => unit - 0x61 + 26,
        0x30..=0x39 => unit - 0x30 + 52,
        0x2B if alphabet == Alphabet::Base64 => 62,
        0x2F if alphabet == Alphabet::Base64 => 63,
        0x2D if alphabet == Alphabet::Base64Url => 62,
        0x5F if alphabet == Alphabet::Base64Url => 63,
        _ => return None,
    };
    Some(value as u8)
}

fn hex_nibble(unit: u16) -> Option<u8> {
    match unit {
        0x30..=0x39 => Some((unit - 0x30) as u8),
        0x41..=0x46 => Some((unit - 0x41 + 10) as u8),
        0x61..=0x66 => Some((unit - 0x61 + 10) as u8),
        _ => None,
    }
}

fn read_string(vm: &Vm, value: Value) -> crate::builtins::R<Vec<u16>> {
    let id = value
        .as_string()
        .ok_or_else(|| te("argument must be a string"))?;
    Ok(vm.heap.strings.code_units(id))
}

fn require_object(options: Value) -> crate::builtins::R<bool> {
    if options.is_undefined() {
        return Ok(false);
    }
    if !options.is_object() {
        return Err(te("options must be an object"));
    }
    Ok(true)
}

fn option_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Value,
    name: &str,
) -> crate::builtins::R<Value> {
    let atom = vm.atoms.intern(name);
    get_property(vm, host, options, atom)
}

fn read_alphabet(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Value,
) -> crate::builtins::R<Alphabet> {
    if !require_object(options)? {
        return Ok(Alphabet::Base64);
    }
    let value = option_value(vm, host, options, "alphabet")?;
    if value.is_undefined() {
        return Ok(Alphabet::Base64);
    }
    let id = value
        .as_string()
        .ok_or_else(|| te("alphabet must be a string"))?;
    let strings = &vm.heap.strings;
    if strings.eq_str(id, "base64") {
        Ok(Alphabet::Base64)
    } else if strings.eq_str(id, "base64url") {
        Ok(Alphabet::Base64Url)
    } else {
        Err(te("invalid base64 alphabet"))
    }
}

fn read_last_chunk(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Value,
) -> crate::builtins::R<LastChunkHandling> {
    if !require_object(options)? {
        return Ok(LastChunkHandling::Loose);
    }
    let value = option_value(vm, host, options, "lastChunkHandling")?;
    if value.is_undefined() {
        return Ok(LastChunkHandling::Loose);
    }
    let id = value
        .as_string()
        .ok_or_else(|| te("lastChunkHandling must be a string"))?;
    let strings = &vm.heap.strings;
    if strings.eq_str(id, "loose") {
        Ok(LastChunkHandling::Loose)
    } else if strings.eq_str(id, "strict") {
        Ok(LastChunkHandling::Strict)
    } else if strings.eq_str(id, "stop-before-partial") {
        Ok(LastChunkHandling::StopBeforePartial)
    } else {
        Err(te("invalid lastChunkHandling option"))
    }
}

fn read_omit_padding(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Value,
) -> crate::builtins::R<bool> {
    if !require_object(options)? {
        return Ok(false);
    }
    let value = option_value(vm, host, options, "omitPadding")?;
    Ok(to_bool(vm, value))
}

fn decode_base64(
    units: &[u16],
    alphabet: Alphabet,
    handling: LastChunkHandling,
    max_length: usize,
) -> Decoded {
    let len = units.len();
    let mut read = 0usize;
    let mut bytes = Vec::new();
    let mut last_boundary = 0usize;
    let mut chunk = [0u8; 4];
    let mut have = 0usize;
    if max_length == 0 {
        return done(bytes, 0);
    }
    while read < len {
        let unit = units[read];
        read += 1;
        if is_ascii_whitespace(unit) {
            continue;
        }
        if unit == 0x3D {
            if have < 2 {
                return failed(bytes, read);
            }
            let need_padding = 4 - have;
            let mut pads = 1usize;
            let mut cursor = read;
            while pads < need_padding {
                if cursor >= len {
                    return padding_end(bytes, handling, (last_boundary, read));
                }
                let next = units[cursor];
                cursor += 1;
                if is_ascii_whitespace(next) {
                    continue;
                }
                if next == 0x3D {
                    pads += 1;
                    continue;
                }
                return failed(bytes, cursor);
            }
            let mut trailing = cursor;
            while trailing < len && is_ascii_whitespace(units[trailing]) {
                trailing += 1;
            }
            if trailing < len {
                return failed(bytes, cursor);
            }
            let Some((decoded, count)) = decode_padded(&chunk, have, handling) else {
                return failed(bytes, cursor);
            };
            if bytes.len() + count > max_length {
                return done(bytes, last_boundary);
            }
            bytes.extend_from_slice(&decoded[..count]);
            return done(bytes, trailing);
        }
        let Some(value) = decode_char(unit, alphabet) else {
            return failed(bytes, read);
        };
        chunk[have] = value;
        have += 1;
        if have == 4 {
            if bytes.len() + 3 > max_length {
                return done(bytes, last_boundary);
            }
            bytes.push((chunk[0] << 2) | (chunk[1] >> 4));
            bytes.push(((chunk[1] & 0x0F) << 4) | (chunk[2] >> 2));
            bytes.push(((chunk[2] & 0x03) << 6) | chunk[3]);
            last_boundary = read;
            have = 0;
            if bytes.len() == max_length {
                return done(bytes, read);
            }
        }
    }
    if have == 0 {
        return done(bytes, read);
    }
    if handling == LastChunkHandling::StopBeforePartial {
        return done(bytes, last_boundary);
    }
    if handling == LastChunkHandling::Strict || have == 1 {
        return failed(bytes, read);
    }
    let count = have - 1;
    if bytes.len() + count > max_length {
        return done(bytes, last_boundary);
    }
    let first = (chunk[0] << 2) | (chunk[1] >> 4);
    bytes.push(first);
    if have == 3 {
        bytes.push(((chunk[1] & 0x0F) << 4) | (chunk[2] >> 2));
    }
    done(bytes, read)
}

fn decode_padded(
    chunk: &[u8; 4],
    have: usize,
    handling: LastChunkHandling,
) -> Option<([u8; 2], usize)> {
    let strict = handling == LastChunkHandling::Strict;
    let first = (chunk[0] << 2) | (chunk[1] >> 4);
    if have == 2 {
        if strict && chunk[1] & 0x0F != 0 {
            return None;
        }
        return Some(([first, 0], 1));
    }
    if strict && chunk[2] & 0x03 != 0 {
        return None;
    }
    let second = ((chunk[1] & 0x0F) << 4) | (chunk[2] >> 2);
    Some(([first, second], 2))
}

fn decode_hex(units: &[u16], max_length: usize) -> Decoded {
    let len = units.len();
    if !len.is_multiple_of(2) {
        return failed(Vec::new(), 0);
    }
    let mut bytes = Vec::with_capacity((len / 2).min(max_length));
    let mut read = 0usize;
    while read + 1 < len && bytes.len() < max_length {
        let (Some(high), Some(low)) = (hex_nibble(units[read]), hex_nibble(units[read + 1])) else {
            return failed(bytes, read);
        };
        bytes.push((high << 4) | low);
        read += 2;
    }
    done(bytes, read)
}

fn base64_len(len: usize, omit_padding: bool) -> Option<usize> {
    let full = (len / 3).checked_mul(4)?;
    let tail = match len % 3 {
        0 => 0,
        1 => {
            if omit_padding {
                2
            } else {
                4
            }
        }
        _ => {
            if omit_padding {
                3
            } else {
                4
            }
        }
    };
    full.checked_add(tail)
}

fn encode_base64_with_limit(
    bytes: &[u8],
    alphabet: Alphabet,
    omit_padding: bool,
    limit: usize,
) -> crate::builtins::R<Vec<u8>> {
    let table = match alphabet {
        Alphabet::Base64 => STD_ALPHABET,
        Alphabet::Base64Url => URL_ALPHABET,
    };
    let len = base64_len(bytes.len(), omit_padding).ok_or_else(invalid_string_length)?;
    let mut out = Vec::new();
    reserve_string_exact(&mut out, len, limit)?;
    for chunk in bytes.chunks(3) {
        let first = chunk[0];
        out.push(table[(first >> 2) as usize]);
        match chunk.len() {
            1 => {
                out.push(table[((first & 0x03) << 4) as usize]);
                if !omit_padding {
                    out.push(b'=');
                    out.push(b'=');
                }
            }
            2 => {
                let second = chunk[1];
                out.push(table[(((first & 0x03) << 4) | (second >> 4)) as usize]);
                out.push(table[((second & 0x0F) << 2) as usize]);
                if !omit_padding {
                    out.push(b'=');
                }
            }
            _ => {
                let second = chunk[1];
                let third = chunk[2];
                out.push(table[(((first & 0x03) << 4) | (second >> 4)) as usize]);
                out.push(table[(((second & 0x0F) << 2) | (third >> 6)) as usize]);
                out.push(table[(third & 0x3F) as usize]);
            }
        }
    }
    Ok(out)
}

fn encode_base64(
    bytes: &[u8],
    alphabet: Alphabet,
    omit_padding: bool,
) -> crate::builtins::R<Vec<u8>> {
    encode_base64_with_limit(bytes, alphabet, omit_padding, MAX_STRING_UNITS as usize)
}

fn encode_hex_with_limit(bytes: &[u8], limit: usize) -> crate::builtins::R<Vec<u8>> {
    let len = bytes
        .len()
        .checked_mul(2)
        .ok_or_else(invalid_string_length)?;
    let mut out = Vec::new();
    reserve_string_exact(&mut out, len, limit)?;
    for &byte in bytes {
        out.push(HEX_DIGITS[(byte >> 4) as usize]);
        out.push(HEX_DIGITS[(byte & 0x0F) as usize]);
    }
    Ok(out)
}

fn encode_hex(bytes: &[u8]) -> crate::builtins::R<Vec<u8>> {
    encode_hex_with_limit(bytes, MAX_STRING_UNITS as usize)
}

fn uint8_kind(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> crate::builtins::R<ResolvedView> {
    if let Some(id) = this.as_object() {
        sync_view_buffer(vm, host, id);
    }
    let parts = resolve_ta(vm, this)?;
    if parts.kind != Kind::Uint8 {
        return Err(te("receiver is not a Uint8Array"));
    }
    Ok(parts)
}

fn uint8_attached(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> crate::builtins::R<ResolvedView> {
    uint8_kind(vm, host, this)?;
    ta_checked(vm, this)
}

fn uint8_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> crate::builtins::R<Vec<u8>> {
    let parts = uint8_attached(vm, host, this)?;
    copy_view_as(vm, host, &parts, Kind::Uint8)
}

fn uint8_writable(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> crate::builtins::R<ResolvedView> {
    let parts = uint8_attached(vm, host, this)?;
    if buffer_is_immutable(vm, parts.buf) {
        return Err(te("immutable ArrayBuffer"));
    }
    Ok(parts)
}

fn make_uint8_array(vm: &mut Vm, bytes: Vec<u8>) -> crate::builtins::R<Value> {
    let proto = vm.intrinsics.uint8_array_proto;
    alloc_ta_from_bytes(vm, Kind::Uint8, proto, bytes)
}

fn result_pair(vm: &mut Vm, read: usize, written: usize) -> crate::builtins::R<Value> {
    with_roots(vm, |vm| {
        let id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class3,
            ShapeId::EMPTY,
            vm.intrinsics.object_proto,
        );
        let value = Value::from_object(id);
        vm.root_temp(value);
        let read_atom = vm.atoms.intern("read");
        let written_atom = vm.atoms.intern("written");
        let read_value = Value::from_number(read as f64);
        let written_value = Value::from_number(written as f64);
        let flags = PropertyFlags::DEFAULT;
        define_data(vm, id, read_atom, read_value, flags)?;
        define_data(vm, id, written_atom, written_value, flags)?;
        Ok(value)
    })
}

fn from_base64(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> crate::builtins::R<Value> {
    let units = read_string(vm, arg(args, 0))?;
    let options = arg(args, 1);
    let alphabet = read_alphabet(vm, host, options)?;
    let handling = read_last_chunk(vm, host, options)?;
    let decoded = decode_base64(&units, alphabet, handling, usize::MAX);
    if decoded.failed {
        return Err(syntax_error());
    }
    make_uint8_array(vm, decoded.bytes)
}

fn from_hex(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> crate::builtins::R<Value> {
    let units = read_string(vm, arg(args, 0))?;
    let decoded = decode_hex(&units, usize::MAX);
    if decoded.failed {
        return Err(syntax_error());
    }
    make_uint8_array(vm, decoded.bytes)
}

fn to_base64(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> crate::builtins::R<Value> {
    let _ = uint8_kind(vm, host, this)?;
    let options = arg(args, 0);
    let alphabet = read_alphabet(vm, host, options)?;
    let omit_padding = read_omit_padding(vm, host, options)?;
    let bytes = uint8_bytes(vm, host, this)?;
    let text = encode_base64(&bytes, alphabet, omit_padding)?;
    let id = vm.heap.strings.adopt_latin1(text);
    Ok(Value::from_string(id))
}

fn to_hex(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> crate::builtins::R<Value> {
    let bytes = uint8_bytes(vm, host, this)?;
    let text = encode_hex(&bytes)?;
    let id = vm.heap.strings.adopt_latin1(text);
    Ok(Value::from_string(id))
}

fn set_from_base64(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> crate::builtins::R<Value> {
    uint8_writable(vm, host, this)?;
    let units = read_string(vm, arg(args, 0))?;
    let options = arg(args, 1);
    let alphabet = read_alphabet(vm, host, options)?;
    let handling = read_last_chunk(vm, host, options)?;
    let parts = uint8_attached(vm, host, this)?;
    let max_length = parts.view.length() as usize;
    let decoded = decode_base64(&units, alphabet, handling, max_length);
    let start = parts.view.byte_offset() as usize;
    store_bytes(vm, host, parts.buf, start, &decoded.bytes)?;
    if decoded.failed {
        return Err(syntax_error());
    }
    result_pair(vm, decoded.read, decoded.bytes.len())
}

fn set_from_hex(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> crate::builtins::R<Value> {
    let parts = uint8_writable(vm, host, this)?;
    let units = read_string(vm, arg(args, 0))?;
    let max_length = parts.view.length() as usize;
    let decoded = decode_hex(&units, max_length);
    let start = parts.view.byte_offset() as usize;
    store_bytes(vm, host, parts.buf, start, &decoded.bytes)?;
    if decoded.failed {
        return Err(syntax_error());
    }
    result_pair(vm, decoded.read, decoded.bytes.len())
}

/// Installs the Uint8Array base64 and hex static and prototype methods.
pub(super) fn install(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let Some(ctor) = named_ctor(vm, host, "Uint8Array") else {
        return;
    };
    let proto_atom = crate::atom::Atom::PROTOTYPE;
    let Ok(proto_value) = get_property(vm, host, ctor, proto_atom) else {
        return;
    };
    let Some(_proto) = proto_value.as_object() else {
        return;
    };
    method(vm, host, ctor, "fromBase64", from_base64);
    method(vm, host, ctor, "fromHex", from_hex);
    method(vm, host, proto_value, "toBase64", to_base64);
    method(vm, host, proto_value, "toHex", to_hex);
    method(vm, host, proto_value, "setFromBase64", set_from_base64);
    method(vm, host, proto_value, "setFromHex", set_from_hex);
}

fn named_ctor(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, name: &str) -> Option<Value> {
    let atom = vm.atoms.intern(name);
    vm.global_binding(atom)
        .map(|binding| binding.value)
        .filter(|value| value.is_object())
}

#[cfg(test)]
mod tests {
    use super::{Alphabet, encode_base64_with_limit, encode_hex_with_limit};
    use crate::error::ErrorKind;

    fn check(source: &str, expected: &str) {
        assert_eq!(
            crate::eval_fresh(source).unwrap_or_else(|e| panic!("{e}")),
            expected
        );
    }

    fn failure(source: &str) -> ErrorKind {
        crate::eval_fresh(source).expect_err(source).kind
    }

    fn syntax_failures(sources: &[&str]) {
        for source in sources {
            assert_eq!(failure(source), ErrorKind::SyntaxError, "{source}");
        }
    }

    #[test]
    fn from_base64_decodes_alphabets_whitespace_and_options() {
        check(
            "Array.from(Uint8Array.fromBase64('Z g==')).join(',')",
            "102",
        );
        check(
            "Array.from(Uint8Array.fromBase64('x+/y')).join(',')",
            "199,239,242",
        );
        let url = "Array.from(Uint8Array.fromBase64('x-_y', { alphabet: 'base64url' })).join(',')";
        check(url, "199,239,242");
        let stop = "var s = 'ZXhhZg'; [Array.from(Uint8Array.fromBase64(s)).join(','), \
                    Array.from(Uint8Array.fromBase64(s, \
                    { lastChunkHandling: 'stop-before-partial' })).join(',')].join('|')";
        check(stop, "101,120,97,102|101,120,97");
        check(
            "Uint8Array.fromBase64('Zg==', { lastChunkHandling: 'strict' }).length",
            "1",
        );
    }

    #[test]
    fn from_base64_rejects_invalid_inputs_with_syntax_error() {
        syntax_failures(&[
            "Uint8Array.fromBase64('x+/y', { alphabet: 'base64url' })",
            "Uint8Array.fromBase64('x-_y')",
            "Uint8Array.fromBase64('Zg=')",
            "Uint8Array.fromBase64('Zg===')",
            "Uint8Array.fromBase64('A')",
            "Uint8Array.fromBase64('ZXhhZg', { lastChunkHandling: 'strict' })",
            "Uint8Array.fromBase64('ZXhhZh==', { lastChunkHandling: 'strict' })",
            "Uint8Array.fromBase64('Zm.9v')",
            "Uint8Array.fromBase64('Zg\\u00A0==')",
        ]);
        let bad_option = "Uint8Array.fromBase64('Zg==', { alphabet: 'other' })";
        assert_eq!(failure(bad_option), ErrorKind::TypeError);
        let object_arg = "Uint8Array.fromBase64({ toString: function() { return 'Zg=='; } })";
        assert_eq!(failure(object_arg), ErrorKind::TypeError);
    }

    #[test]
    fn from_hex_decodes_and_rejects_invalid_inputs() {
        check(
            "Array.from(Uint8Array.fromHex('666f6F')).join(',')",
            "102,111,111",
        );
        check("Uint8Array.fromHex('').length", "0");
        syntax_failures(&[
            "Uint8Array.fromHex('a')",
            "Uint8Array.fromHex('a.a')",
            "Uint8Array.fromHex('a a')",
            "Uint8Array.fromHex('a\\u00A0a')",
        ]);
        assert_eq!(failure("Uint8Array.fromHex(66)"), ErrorKind::TypeError);
    }

    #[test]
    fn to_base64_encodes_alphabets_padding_and_options() {
        let results = "[new Uint8Array([102]).toBase64(), \
                       new Uint8Array([102, 111]).toBase64(), \
                       new Uint8Array([102, 111, 111]).toBase64()].join('|')";
        check(results, "Zg==|Zm8=|Zm9v");
        let options = "[new Uint8Array([199, 239, 242]).toBase64({ alphabet: 'base64url' }), \
                       new Uint8Array([199, 239]).toBase64({ omitPadding: true }), \
                       new Uint8Array([255]).toBase64({ omitPadding: 1 })].join('|')";
        check(options, "x-_y|x+8|/w");
        let alphabet = "new Uint8Array(2).toBase64({ alphabet: 'other' })";
        assert_eq!(failure(alphabet), ErrorKind::TypeError);
        let receiver = "Uint8Array.prototype.toBase64.call(new Int8Array(2))";
        assert_eq!(failure(receiver), ErrorKind::TypeError);
    }

    #[test]
    fn to_hex_encodes_and_rejects_other_receivers() {
        let values = "[new Uint8Array([]).toHex(), new Uint8Array([102, 111]).toHex()].join('|')";
        check(values, "|666f");
        assert_eq!(
            failure("Uint8Array.prototype.toHex.call([1, 2])"),
            ErrorKind::TypeError
        );
        let detached = "var a = new Uint8Array(2); a.buffer.transfer(); a.toHex()";
        assert_eq!(failure(detached), ErrorKind::TypeError);
    }

    #[test]
    fn set_from_base64_writes_returns_pair_and_reports_partial_data() {
        let plain = "var t = new Uint8Array([255, 255, 255, 255]); \
                     var r = t.setFromBase64('x+/y'); \
                     [r.read, r.written, Array.from(t).join(',')].join('|')";
        check(plain, "4|3|199,239,242,255");
        let url = "var t = new Uint8Array([255, 255, 255, 255]); \
                   var r = t.setFromBase64('x-_y', { alphabet: 'base64url' }); \
                   [r.read, r.written, Array.from(t).join(',')].join('|')";
        check(url, "4|3|199,239,242,255");
        let stop = "var t = new Uint8Array([255, 255, 255, 255, 255, 255]); \
                    var r = t.setFromBase64('ZXhhZg', \
                    { lastChunkHandling: 'stop-before-partial' }); \
                    [r.read, r.written, Array.from(t).join(',')].join('|')";
        check(stop, "4|3|101,120,97,255,255,255");
        let small = "var t = new Uint8Array([255, 255, 255, 255, 255]); \
                     var r = t.setFromBase64('Zm9vYmFy'); [r.read, r.written].join('|')";
        check(small, "4|3");
        let empty = "var t = new Uint8Array(0); \
                     var r = t.setFromBase64('#'); [r.read, r.written].join('|')";
        check(empty, "0|0");
        let bad = "var t = new Uint8Array([255,255,255,255,255]); t.setFromBase64('MjYyZm.9v')";
        assert_eq!(failure(bad), ErrorKind::SyntaxError);
        let partial = "var t = new Uint8Array([255,255,255,255,255]); \
                       try { t.setFromBase64('MjYyZm.9v'); } catch (e) {} \
                       Array.from(t).join(',')";
        check(partial, "50,54,50,255,255");
        let excess = "var t = new Uint8Array([255,255,255,255,255]); \
                      try { t.setFromBase64('MjYyZg==='); } catch (e) {} \
                      Array.from(t).join(',')";
        assert_eq!(
            failure("var t = new Uint8Array([255,255,255,255,255]); t.setFromBase64('MjYyZg===')"),
            ErrorKind::SyntaxError
        );
        check(excess, "50,54,50,255,255");
    }

    #[test]
    fn set_from_hex_writes_returns_pair_and_reports_partial_data() {
        let plain = "var t = new Uint8Array([255, 255, 255, 255]); \
                     var r = t.setFromHex('666f'); \
                     [r.read, r.written, Array.from(t).join(',')].join('|')";
        check(plain, "4|2|102,111,255,255");
        let small = "var t = new Uint8Array([255, 255]); var r = t.setFromHex('aabbcc'); \
                     [r.read, r.written, Array.from(t).join(',')].join('|')";
        check(small, "4|2|170,187");
        let partial = "var t = new Uint8Array([255,255,255,255,255]); \
                       try { t.setFromHex('aaa '); } catch (e) {} Array.from(t).join(',')";
        check(partial, "170,255,255,255,255");
        assert_eq!(
            failure("var t = new Uint8Array(0); t.setFromHex('1')"),
            ErrorKind::SyntaxError
        );
        assert_eq!(
            failure("var t = new Uint8Array(5); t.setFromHex('aaag')"),
            ErrorKind::SyntaxError
        );
    }

    #[test]
    fn base64_hex_method_metadata_and_bytes_per_element_descriptors() {
        let lengths = "[Uint8Array.fromBase64.length, Uint8Array.fromHex.length, \
                       Uint8Array.prototype.toBase64.length, Uint8Array.prototype.toHex.length, \
                       Uint8Array.prototype.setFromBase64.length, \
                       Uint8Array.prototype.setFromHex.length].join(',')";
        check(lengths, "1,1,0,0,1,1");
        let desc = "var d = Object.getOwnPropertyDescriptor(Uint8Array, 'BYTES_PER_ELEMENT'); \
                    var p = Object.getOwnPropertyDescriptor(Uint8Array.prototype, \
                    'BYTES_PER_ELEMENT'); [d.value, d.writable, d.enumerable, d.configurable, \
                    p.value, p.writable, p.enumerable, p.configurable].join(',')";
        check(desc, "1,false,false,false,1,false,false,false");
    }

    #[test]
    fn encoders_respect_the_string_limit() {
        let bytes = vec![0xFFu8; 8];
        let hex = encode_hex_with_limit(&bytes, 16).expect("hex fits");
        assert_eq!(hex.len(), 16);
        let error = encode_hex_with_limit(&bytes, 15).expect_err("hex too long");
        assert_eq!(error.kind, ErrorKind::RangeError);
        assert_eq!(error.message, "Invalid string length");
        let base64 =
            encode_base64_with_limit(&bytes, Alphabet::Base64, false, 12).expect("base64 fits");
        assert_eq!(base64.len(), 12);
        let error = encode_base64_with_limit(&bytes, Alphabet::Base64, false, 11)
            .expect_err("base64 too long");
        assert_eq!(error.kind, ErrorKind::RangeError);
        assert_eq!(error.message, "Invalid string length");
        let unpadded =
            encode_base64_with_limit(&bytes, Alphabet::Base64Url, true, 11).expect("unpadded fits");
        assert_eq!(unpadded.len(), 11);
        let error = encode_base64_with_limit(&bytes, Alphabet::Base64Url, true, 10)
            .expect_err("unpadded too long");
        assert_eq!(error.kind, ErrorKind::RangeError);
        assert_eq!(error.message, "Invalid string length");
    }
}
