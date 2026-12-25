// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMA-262 URI encoding, decoding, and Annex B `escape`/`unescape`.

#[cfg(not(any(feature = "local-uri", feature = "host-delegation")))]
compile_error!("URI functions need local-uri or host-delegation");

#[cfg(feature = "local-uri")]
use crate::builtins::string_ops::{is_lead, is_trail};
#[cfg(feature = "local-uri")]
use crate::error::{ErrorKind, JsError};
#[cfg(feature = "local-uri")]
use crate::heap::Heap;
#[cfg(feature = "local-uri")]
use crate::string::{MAX_STRING_UNITS, Text, check_string_limit, reserve_string_units};
#[cfg(feature = "local-uri")]
use crate::value::StringId;
#[cfg(feature = "local-uri")]
use memchr::memchr;

#[cfg(feature = "local-uri")]
const HEX: &[u8; 16] = b"0123456789ABCDEF";

#[cfg(feature = "local-uri")]
#[cold]
#[inline(never)]
fn uri_malformed() -> JsError {
    JsError::new(ErrorKind::UriError, "URI malformed")
}

#[cfg(feature = "local-uri")]
fn is_uri_reserved(byte: u8) -> bool {
    matches!(
        byte,
        b';' | b'/' | b'?' | b':' | b'@' | b'&' | b'=' | b'+' | b'$' | b','
    )
}

#[cfg(feature = "local-uri")]
fn is_uri_mark(byte: u8) -> bool {
    matches!(
        byte,
        b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
    )
}

#[cfg(feature = "local-uri")]
fn is_encode_unescaped(byte: u8, include_reserved: bool) -> bool {
    byte.is_ascii_alphanumeric()
        || is_uri_mark(byte)
        || (include_reserved && (is_uri_reserved(byte) || byte == b'#'))
}

#[cfg(feature = "local-uri")]
fn is_decode_reserved(byte: u8) -> bool {
    is_uri_reserved(byte) || byte == b'#'
}

#[cfg(feature = "local-uri")]
fn is_escape_unescaped(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'@' | b'*' | b'_' | b'+' | b'-' | b'.' | b'/')
}

#[cfg(feature = "local-uri")]
fn push_escape(out: &mut Vec<u16>, byte: u8) {
    out.push(u16::from(b'%'));
    out.push(u16::from(HEX[usize::from(byte >> 4)]));
    out.push(u16::from(HEX[usize::from(byte & 0x0F)]));
}

#[cfg(feature = "local-uri")]
fn hex_value(unit: u16) -> Option<u8> {
    match unit {
        0x30..=0x39 => Some((unit - 0x30) as u8),
        0x41..=0x46 => Some((unit - 0x37) as u8),
        0x61..=0x66 => Some((unit - 0x57) as u8),
        _ => None,
    }
}

#[cfg(feature = "local-uri")]
fn read_hex_pair(input: &[u16], at: usize) -> Option<u8> {
    let high = hex_value(*input.get(at)?)?;
    let low = hex_value(*input.get(at + 1)?)?;
    Some((high << 4) | low)
}

#[cfg(feature = "local-uri")]
fn utf8_encode(code: u32, out: &mut [u8; 4]) -> usize {
    let Some(ch) = char::from_u32(code) else {
        return 0;
    };
    ch.encode_utf8(out).len()
}

/// Appends encoded bytes, reserving room and checking the limit only when they do not fit.
#[cfg(feature = "local-uri")]
#[inline]
fn push_encoded(out: &mut Vec<u8>, bytes: &[u8], limit: usize) -> Result<(), JsError> {
    let end = out.len() + bytes.len();
    if end > out.capacity() {
        reserve_string_units(out, bytes.len(), limit)?;
    } else {
        check_string_limit(end, limit)?;
    }
    out.extend_from_slice(bytes);
    Ok(())
}

/// The three bytes of one percent-escaped byte.
#[cfg(feature = "local-uri")]
#[inline]
fn escape_byte(byte: u8) -> [u8; 3] {
    [
        b'%',
        HEX[usize::from(byte >> 4)],
        HEX[usize::from(byte & 0x0F)],
    ]
}

/// Encodes Latin-1 text without widening it to UTF-16. A byte below 0x80 is its own UTF-8
/// encoding, and the rest are the two UTF-8 bytes of their code point.
#[cfg(feature = "local-uri")]
fn encode_latin1(bytes: &[u8], include_reserved: bool, limit: usize) -> Result<Vec<u8>, JsError> {
    let mut out = Vec::new();
    reserve_string_units(&mut out, bytes.len().min(limit), limit)?;
    let mut rest = bytes;
    while let Some(&byte) = rest.first() {
        let run = rest
            .iter()
            .take_while(|&&byte| byte < 0x80 && is_encode_unescaped(byte, include_reserved))
            .count();
        if run > 0 {
            push_encoded(&mut out, &rest[..run], limit)?;
            rest = &rest[run..];
            continue;
        }
        rest = &rest[1..];
        if byte < 0x80 {
            push_encoded(&mut out, &escape_byte(byte), limit)?;
            continue;
        }
        let mut pair = [0u8; 6];
        let utf8 = [0xC0 | (byte >> 6), 0x80 | (byte & 0x3F)];
        for (slot, &part) in pair.chunks_exact_mut(3).zip(utf8.iter()) {
            slot.copy_from_slice(&escape_byte(part));
        }
        push_encoded(&mut out, &pair, limit)?;
    }
    Ok(out)
}

#[cfg(feature = "local-uri")]
fn encode_impl(input: &[u16], include_reserved: bool, limit: usize) -> Result<Vec<u8>, JsError> {
    let mut out = Vec::new();
    reserve_string_units(&mut out, input.len().min(limit), limit)?;
    let mut index = 0usize;
    while index < input.len() {
        let unit = input[index];
        if unit < 0x80 && is_encode_unescaped(unit as u8, include_reserved) {
            push_encoded(&mut out, &[unit as u8], limit)?;
            index += 1;
            continue;
        }
        let code = if is_lead(unit) {
            let Some(&next) = input.get(index + 1).filter(|&&next| is_trail(next)) else {
                return Err(uri_malformed());
            };
            index += 2;
            0x10000 + ((u32::from(unit) - 0xD800) << 10) + (u32::from(next) - 0xDC00)
        } else if is_trail(unit) {
            return Err(uri_malformed());
        } else {
            index += 1;
            u32::from(unit)
        };
        let mut bytes = [0u8; 4];
        let byte_len = utf8_encode(code, &mut bytes);
        for &byte in &bytes[..byte_len] {
            push_encoded(&mut out, &escape_byte(byte), limit)?;
        }
    }
    Ok(out)
}

#[cfg(feature = "local-uri")]
fn decode_impl(input: &[u16], preserve_reserved: bool) -> Result<Vec<u16>, JsError> {
    let mut out = Vec::with_capacity(input.len());
    let mut index = 0usize;
    while index < input.len() {
        let unit = input[index];
        if unit != u16::from(b'%') {
            out.push(unit);
            index += 1;
            continue;
        }
        let start = index;
        let Some(first) = read_hex_pair(input, index + 1) else {
            return Err(uri_malformed());
        };
        index += 3;
        let code = if first < 0x80 {
            u32::from(first)
        } else {
            let leading = first.leading_ones();
            if !(2..=4).contains(&leading) {
                return Err(uri_malformed());
            }
            let mut value = u32::from(first & (0x7F >> leading));
            for _ in 1..leading {
                if input.get(index) != Some(&u16::from(b'%')) {
                    return Err(uri_malformed());
                }
                let Some(byte) = read_hex_pair(input, index + 1) else {
                    return Err(uri_malformed());
                };
                if byte & 0xC0 != 0x80 {
                    return Err(uri_malformed());
                }
                value = (value << 6) | u32::from(byte & 0x3F);
                index += 3;
            }
            let minimum = [0x80u32, 0x800, 0x10000][leading as usize - 2];
            if value < minimum || value > 0x10FFFF || (0xD800..=0xDFFF).contains(&value) {
                return Err(uri_malformed());
            }
            value
        };
        if preserve_reserved && code < 0x80 && is_decode_reserved(code as u8) {
            out.extend_from_slice(&input[start..index]);
        } else if code <= 0xFFFF {
            out.push(code as u16);
        } else {
            let lowered = code - 0x10000;
            out.push(0xD800 + (lowered >> 10) as u16);
            out.push(0xDC00 + (lowered & 0x3FF) as u16);
        }
    }
    Ok(out)
}

/// Implements `encodeURI`.
#[cfg(feature = "local-uri")]
pub fn encode_uri(input: &[u16]) -> Result<Vec<u8>, JsError> {
    encode_impl(input, true, MAX_STRING_UNITS as usize)
}

/// Implements `encodeURIComponent`.
#[cfg(feature = "local-uri")]
pub fn encode_uri_component(input: &[u16]) -> Result<Vec<u8>, JsError> {
    encode_impl(input, false, MAX_STRING_UNITS as usize)
}

/// Implements `decodeURI`; reserved characters stay percent-encoded.
#[cfg(feature = "local-uri")]
pub fn decode_uri(input: &[u16]) -> Result<Vec<u16>, JsError> {
    decode_impl(input, true)
}

/// Implements `decodeURIComponent`.
#[cfg(feature = "local-uri")]
pub fn decode_uri_component(input: &[u16]) -> Result<Vec<u16>, JsError> {
    decode_impl(input, false)
}

/// Implements Annex B `escape` over UTF-16 code units.
#[cfg(feature = "local-uri")]
pub fn escape(input: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(input.len());
    for &unit in input {
        if unit < 0x80 && is_escape_unescaped(unit as u8) {
            out.push(unit);
        } else if unit < 0x100 {
            push_escape(&mut out, unit as u8);
        } else {
            out.push(u16::from(b'%'));
            out.push(u16::from(b'u'));
            out.push(u16::from(HEX[usize::from((unit >> 12) & 0x0F)]));
            out.push(u16::from(HEX[usize::from((unit >> 8) & 0x0F)]));
            out.push(u16::from(HEX[usize::from((unit >> 4) & 0x0F)]));
            out.push(u16::from(HEX[usize::from(unit & 0x0F)]));
        }
    }
    out
}

/// Implements Annex B `unescape` over UTF-16 code units.
#[cfg(feature = "local-uri")]
pub fn unescape(input: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(input.len());
    let mut index = 0usize;
    while index < input.len() {
        if input[index] != u16::from(b'%') {
            out.push(input[index]);
            index += 1;
            continue;
        }
        if input.get(index + 1) == Some(&u16::from(b'u'))
            && let Some(code) = read_hex_quad(input, index + 2)
        {
            out.push(code);
            index += 6;
            continue;
        }
        if let Some(byte) = read_hex_pair(input, index + 1) {
            out.push(u16::from(byte));
            index += 3;
            continue;
        }
        out.push(input[index]);
        index += 1;
    }
    out
}

#[cfg(feature = "local-uri")]
fn read_hex_quad(input: &[u16], at: usize) -> Option<u16> {
    let high = read_hex_pair(input, at)?;
    let low = read_hex_pair(input, at + 2)?;
    Some((u16::from(high) << 8) | u16::from(low))
}

#[cfg(feature = "local-uri")]
fn intern_units(heap: &mut Heap, units: &[u16]) -> Result<StringId, JsError> {
    check_string_limit(units.len(), MAX_STRING_UNITS as usize)?;
    Ok(heap.strings.intern_utf16(units))
}

#[cfg(feature = "local-uri")]
fn apply_id(heap: &mut Heap, id: StringId, include_reserved: bool) -> Result<StringId, JsError> {
    let limit = MAX_STRING_UNITS as usize;
    let out = match heap.strings.text(id) {
        Some(Text::Latin1(bytes)) => encode_latin1(bytes, include_reserved, limit)?,
        _ => {
            let units = heap.strings.code_units(id);
            encode_impl(&units, include_reserved, limit)?
        }
    };
    Ok(heap.strings.adopt_latin1(out))
}

#[cfg(feature = "local-uri")]
const HEX_VAL: [u8; 256] = {
    let mut table = [0xFFu8; 256];
    let mut i = 0;
    while i < 10 {
        table[b'0' as usize + i] = i as u8;
        i += 1;
    }
    let mut i = 0;
    while i < 6 {
        table[b'a' as usize + i] = 10 + i as u8;
        table[b'A' as usize + i] = 10 + i as u8;
        i += 1;
    }
    table
};

#[cfg(feature = "local-uri")]
#[inline(always)]
fn read_hex_byte(bytes: &[u8], at: usize) -> Option<u8> {
    let hi = HEX_VAL[usize::from(*bytes.get(at)?)];
    let lo = HEX_VAL[usize::from(*bytes.get(at + 1)?)];
    ((hi | lo) < 16).then_some((hi << 4) | lo)
}

#[cfg(feature = "local-uri")]
#[cold]
#[inline(never)]
fn decode_utf8_percent(bytes: &[u8], start: usize, first: u8) -> Result<(u32, usize), JsError> {
    let leading = first.leading_ones();
    if !(2..=4).contains(&leading) {
        return Err(uri_malformed());
    }
    let mut index = start + 3;
    let mut value = u32::from(first & (0x7F >> leading));
    for _ in 1..leading {
        if bytes.get(index) != Some(&b'%') {
            return Err(uri_malformed());
        }
        let Some(byte) = read_hex_byte(bytes, index + 1) else {
            return Err(uri_malformed());
        };
        if byte & 0xC0 != 0x80 {
            return Err(uri_malformed());
        }
        value = (value << 6) | u32::from(byte & 0x3F);
        index += 3;
    }
    let minimum = [0x80u32, 0x800, 0x10000][leading as usize - 2];
    if value < minimum || value > 0x10FFFF || (0xD800..=0xDFFF).contains(&value) {
        return Err(uri_malformed());
    }
    Ok((value, index))
}

#[cfg(feature = "local-uri")]
fn decode_latin1_vec(
    bytes: &[u8],
    first_pct: usize,
    preserve_reserved: bool,
    out: &mut Vec<u8>,
) -> Result<Option<bool>, JsError> {
    out.extend_from_slice(&bytes[..first_pct]);
    let mut all_ascii = bytes.is_ascii();
    let mut index = first_pct;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            let run_end = memchr(b'%', &bytes[index..]).map_or(bytes.len(), |at| index + at);
            out.extend_from_slice(&bytes[index..run_end]);
            index = run_end;
            continue;
        }
        let Some(first) = read_hex_byte(bytes, index + 1) else {
            return Err(uri_malformed());
        };
        let (code, next) = if first < 0x80 {
            (u32::from(first), index + 3)
        } else {
            decode_utf8_percent(bytes, index, first)?
        };
        if preserve_reserved && code < 0x80 && is_decode_reserved(code as u8) {
            out.extend_from_slice(&bytes[index..next]);
        } else if code < 0x80 {
            out.push(code as u8);
        } else if code <= 0xFF {
            all_ascii = false;
            out.push(code as u8);
        } else {
            return Ok(None);
        }
        index = next;
    }
    Ok(Some(all_ascii))
}

#[cfg(feature = "local-uri")]
#[cold]
#[inline(never)]
fn decode_long_latin1(
    heap: &mut Heap,
    id: StringId,
    preserve_reserved: bool,
) -> Result<StringId, JsError> {
    let Some(Text::Latin1(bytes)) = heap.strings.text(id) else {
        return decode_id_utf16(heap, id, preserve_reserved);
    };
    let Some(first_pct) = memchr(b'%', bytes) else {
        return Ok(id);
    };
    let mut out = Vec::with_capacity(bytes.len());
    if let Some(all_ascii) = decode_latin1_vec(bytes, first_pct, preserve_reserved, &mut out)? {
        return Ok(if all_ascii {
            heap.strings.adopt_ascii(out)
        } else {
            heap.strings.adopt_latin1(out)
        });
    }
    decode_id_utf16(heap, id, preserve_reserved)
}

#[cfg(feature = "local-uri")]
#[cold]
#[inline(never)]
fn decode_id_utf16(
    heap: &mut Heap,
    id: StringId,
    preserve_reserved: bool,
) -> Result<StringId, JsError> {
    if let Some(Text::Utf16(units)) = heap.strings.text(id)
        && !units.contains(&u16::from(b'%'))
    {
        return Ok(id);
    }
    let units = heap.strings.code_units(id);
    if !units.contains(&u16::from(b'%')) {
        return Ok(id);
    }
    let out = decode_impl(&units, preserve_reserved)?;
    intern_units(heap, &out)
}

#[cfg(feature = "local-uri")]
fn decode_id_fast(
    heap: &mut Heap,
    id: StringId,
    preserve_reserved: bool,
) -> Result<StringId, JsError> {
    let Some(Text::Latin1(bytes)) = heap.strings.text(id) else {
        return decode_id_utf16(heap, id, preserve_reserved);
    };
    if bytes.len() > 32 {
        return decode_long_latin1(heap, id, preserve_reserved);
    }
    let mut buf = [0u8; 32];
    let mut out_len = 0usize;
    let mut non_ascii = 0u8;
    let mut i = 0usize;
    let mut needs_wide = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b != b'%' {
            non_ascii |= b;
            buf[out_len] = b;
            out_len += 1;
            i += 1;
            continue;
        }
        let Some(first) = read_hex_byte(bytes, i + 1) else {
            return Err(uri_malformed());
        };
        if first < 0x80 {
            if preserve_reserved && is_decode_reserved(first) {
                buf[out_len] = b'%';
                buf[out_len + 1] = bytes[i + 1];
                buf[out_len + 2] = bytes[i + 2];
                out_len += 3;
            } else {
                buf[out_len] = first;
                out_len += 1;
            }
            i += 3;
            continue;
        }
        let (code, next) = decode_utf8_percent(bytes, i, first)?;
        if code > 0xFF {
            needs_wide = true;
            break;
        }
        non_ascii |= 0x80;
        buf[out_len] = code as u8;
        out_len += 1;
        i = next;
    }
    if needs_wide {
        return decode_id_utf16(heap, id, preserve_reserved);
    }
    if out_len == bytes.len() {
        return Ok(id);
    }
    let out = &buf[..out_len];
    Ok(if non_ascii & 0x80 == 0 {
        heap.strings.intern_ascii(out)
    } else {
        heap.strings.intern_latin1(out)
    })
}

#[cfg(feature = "local-uri")]
#[inline(never)]
pub(crate) fn decode_uri_shortcut(
    vm: &mut crate::vm::Vm,
    argc: u8,
    first: crate::value::Value,
    preserve_reserved: bool,
) -> crate::value::Value {
    if argc == 0 {
        return crate::value::Value::EMPTY;
    }
    let Some(id) = first.as_string() else {
        return crate::value::Value::EMPTY;
    };
    if vm.fuel != u64::MAX && vm.charge_work(u64::from(vm.heap.strings.len(id))).is_err() {
        return crate::value::Value::EMPTY;
    }
    match decode_id_fast(&mut vm.heap, id, preserve_reserved) {
        Ok(out) => crate::value::Value::from_string(out),
        Err(_) => crate::value::Value::EMPTY,
    }
}

/// `encodeURI` over heap string handles.
#[cfg(feature = "local-uri")]
pub fn encode_uri_id(heap: &mut Heap, id: StringId) -> Result<StringId, JsError> {
    apply_id(heap, id, true)
}

/// `encodeURIComponent` over heap string handles.
#[cfg(feature = "local-uri")]
pub fn encode_uri_component_id(heap: &mut Heap, id: StringId) -> Result<StringId, JsError> {
    apply_id(heap, id, false)
}

/// `decodeURI` over heap string handles.
#[cfg(feature = "local-uri")]
pub fn decode_uri_id(heap: &mut Heap, id: StringId) -> Result<StringId, JsError> {
    decode_id_fast(heap, id, true)
}

/// `decodeURIComponent` over heap string handles.
#[cfg(feature = "local-uri")]
pub fn decode_uri_component_id(heap: &mut Heap, id: StringId) -> Result<StringId, JsError> {
    decode_id_fast(heap, id, false)
}

/// Annex B `escape` over heap string handles.
#[cfg(feature = "local-uri")]
pub fn escape_id(heap: &mut Heap, id: StringId) -> Result<StringId, JsError> {
    let units = heap.strings.code_units(id);
    intern_units(heap, &escape(&units))
}

/// Annex B `unescape` over heap string handles.
#[cfg(feature = "local-uri")]
pub fn unescape_id(heap: &mut Heap, id: StringId) -> Result<StringId, JsError> {
    let units = heap.strings.code_units(id);
    intern_units(heap, &unescape(&units))
}

#[cfg(not(feature = "local-uri"))]
#[inline(never)]
pub(crate) fn decode_uri_shortcut(
    _vm: &mut crate::vm::Vm,
    _argc: u8,
    _first: crate::value::Value,
    _preserve_reserved: bool,
) -> crate::value::Value {
    crate::value::Value::EMPTY
}

#[cfg(not(feature = "local-uri"))]
mod delegated {
    use crate::error::JsError;
    use crate::heap::Heap;
    use crate::value::StringId;

    macro_rules! uri_stub {
        ($name:ident) => {
            pub fn $name(_heap: &mut Heap, _id: StringId) -> Result<StringId, JsError> {
                unreachable!("URI functions delegate to the host")
            }
        };
    }
    uri_stub!(encode_uri_id);
    uri_stub!(encode_uri_component_id);
    uri_stub!(decode_uri_id);
    uri_stub!(decode_uri_component_id);
    uri_stub!(escape_id);
    uri_stub!(unescape_id);
}

#[cfg(not(feature = "local-uri"))]
pub use delegated::*;

#[cfg(all(test, feature = "local-uri"))]
mod tests {
    use super::*;

    fn u(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }
    fn ok(units: &[u16]) -> String {
        String::from_utf16_lossy(units)
    }
    fn encoded(bytes: Vec<u8>) -> String {
        bytes.into_iter().map(char::from).collect()
    }
    fn e(text: &str) -> String {
        encoded(encode_uri(&u(text)).expect("encodeURI"))
    }
    fn ec(text: &str) -> String {
        encoded(encode_uri_component(&u(text)).expect("encodeURIComponent"))
    }
    fn d(text: &str) -> String {
        ok(&decode_uri(&u(text)).expect("decodeURI"))
    }
    fn dc(text: &str) -> String {
        ok(&decode_uri_component(&u(text)).expect("decodeURIComponent"))
    }
    #[test]
    fn encode_uri_sets_and_surrogates_are_exact() {
        assert_eq!(e(";é#"), ";%C3%A9#");
        assert_eq!(ec(";/é#"), "%3B%2F%C3%A9%23");
        assert_eq!(e("😀"), "%F0%9F%98%80");
        assert_eq!(ec("AZaz09-_.!~*'()"), "AZaz09-_.!~*'()");
        for units in [vec![0xD800], vec![0xDC00], vec![0xD800, 0x41]] {
            assert!(matches!(encode_uri(&units), Err(err) if err.kind == ErrorKind::UriError));
            assert!(
                matches!(encode_uri_component(&units), Err(err) if err.kind == ErrorKind::UriError)
            );
        }
    }
    #[test]
    fn encode_respects_the_string_limit() {
        let units: Vec<u16> = "\u{0800}".repeat(4).encode_utf16().collect();
        let fitted = encode_impl(&units, true, 36).expect("fits");
        assert_eq!(fitted.len(), 36);
        let error = encode_impl(&units, true, 35).expect_err("too long");
        assert_eq!(error.kind, ErrorKind::RangeError);
        assert_eq!(error.message, "Invalid string length");
        let ascii: Vec<u16> = "a".repeat(100).encode_utf16().collect();
        let error = encode_impl(&ascii, false, 10).expect_err("long ascii");
        assert_eq!(error.kind, ErrorKind::RangeError);
        assert_eq!(error.message, "Invalid string length");
    }
    #[test]
    fn decode_preserves_reserved_escapes_and_decodes_utf8() {
        assert_eq!(d("%2F%2f%23"), "%2F%2f%23");
        assert_eq!(dc("%2F%2f%23"), "//#");
        assert_eq!(d("/a%20b#c"), "/a b#c");
        assert_eq!(d("%E2%82%AC"), "€");
        assert_eq!(dc("%F0%9F%98%80"), "😀");
        assert_eq!(d("%25"), "%");
        assert_eq!(decode_uri(&[0xD800]), Ok(vec![0xD800]));
    }
    #[test]
    fn decode_rejects_malformed_and_invalid_utf8() {
        let bad = [
            "%",
            "%2",
            "%GG",
            "%80",
            "%C0%AF",
            "%C1%BF",
            "%E0%80%AF",
            "%ED%A0%80",
            "%F0%80%80%AF",
            "%F4%90%80%80",
            "%C2",
            "%C2%41",
            "%E2%82",
            "%F0%9F%98",
        ];
        for input in bad {
            let units = u(input);
            assert!(matches!(decode_uri(&units), Err(err) if err.kind == ErrorKind::UriError));
            assert!(
                matches!(decode_uri_component(&units), Err(err) if err.kind == ErrorKind::UriError)
            );
        }
    }
    #[test]
    fn escape_and_unescape_follow_annex_b() {
        let escaped = ok(&escape(&u("abc-_.!~*()+ /@é€😀")));
        assert_eq!(escaped, "abc-_.%21%7E*%28%29+%20/@%E9%u20AC%uD83D%uDE00");
        assert_eq!(ok(&escape(&[0xD800])), "%uD800");
        assert_eq!(
            ok(&unescape(&u("%u0041%41%uD83D%uDE00%u00e9%u"))),
            "AA😀é%u"
        );
        assert_eq!(ok(&unescape(&u("%U0041%u0041"))), "%U0041A");
        assert_eq!(ok(&unescape(&u("%u12"))), "%u12");
        let original = u("a b/é😀");
        assert_eq!(unescape(&escape(&original)), original);
    }
    #[test]
    fn decode_uri_short_medium_long_latin1_and_wide() {
        let script = r#"
            const s1 = decodeURIComponent("a%20b%26c%3Dd");
            const s2 = decodeURIComponent("plain_ascii_no_pct");
            const s3 = decodeURIComponent("caf\u00e9");
            const s4 = decodeURIComponent("caf\u00e9%20%C3%A9%C2%A0");
            const s5 = decodeURIComponent("x%E2%82%ACy%F0%9F%98%80z");
            const med = "a".repeat(40) + "%20" + "b".repeat(40) + "%C3%A9";
            const s6 = decodeURIComponent(med);
            const lng = "k".repeat(300) + "%26" + "v".repeat(50);
            const s7 = decodeURIComponent(lng);
            const lngWide = "m".repeat(300) + "%E2%82%AC" + "n".repeat(10);
            const s8 = decodeURIComponent(lngWide);
            const s9 = decodeURI("\uD800").charCodeAt(0);
            [s1, s2, s3, s4, s5, s6.length + ":" + s6.slice(39, 43) + ":" + s6.slice(-2), s7.length + ":" + s7.slice(299, 302), s8.length + ":" + s8.slice(299, 302), s9].join("|")
        "#;
        assert_eq!(
            crate::eval_fresh(script).expect("eval"),
            "a b&c=d|plain_ascii_no_pct|café|café é\u{00A0}|x€y😀z|82:a bb:bé|351:k&v|311:m€n|55296"
        );
    }

    #[test]
    fn decode_uri_preserves_reserved_case_via_shortcut() {
        let script = r#"
            const raw = "%2F%2f%3B%3b%23%2B%24%2C%3F%3A%40%26%3D%20%25";
            decodeURI(raw) + "|" + decodeURIComponent(raw) + "|" + decodeURI("%2F%2f")
        "#;
        assert_eq!(
            crate::eval_fresh(script).expect("eval"),
            "%2F%2f%3B%3b%23%2B%24%2C%3F%3A%40%26%3D %|//;;#+$,?:@&= %|%2F%2f"
        );
    }

    #[test]
    fn decode_uri_malformed_nonstring_proxy_call_and_replaced() {
        let script = r#"
            const bad = ["%", "%2", "%GG", "%80", "%C0%AF", "%ED%A0%80", "%F4%90%80%80", "%E2%82", "%F0%9F%98"];
            const errs = bad.map((s) => { try { decodeURIComponent(s); return "ok"; } catch (e) { return e.name; } });
            const a0 = decodeURIComponent();
            const a1 = decodeURIComponent(null);
            const a2 = decodeURIComponent(42);
            let calls = 0;
            const a3 = decodeURIComponent({ toString() { calls++; return "x%20y"; } });
            const a4 = decodeURIComponent(new Proxy({}, { get(t, k) { return k === "toString" ? () => "p%21q" : undefined; } }));
            let symErr = "no";
            try { decodeURIComponent(Symbol("x")); } catch (e) { symErr = e.name; }
            const a5 = decodeURIComponent.call(null, "hi%20there");
            const orig = globalThis.decodeURIComponent;
            globalThis.decodeURIComponent = () => "REPLACED";
            const a6 = decodeURIComponent("a%20b");
            globalThis.decodeURIComponent = orig;
            const origU = globalThis.decodeURI;
            globalThis.decodeURI = () => "REPLACED_U";
            const a7 = decodeURI("a%20b");
            globalThis.decodeURI = origU;
            [errs.every((e) => e === "URIError"), errs.length, a0, a1, a2, a3, calls, a4, symErr, a5, a6, a7].map((v) => String(v)).join("|")
        "#;
        assert_eq!(
            crate::eval_fresh(script).expect("eval"),
            "true|9|undefined|null|42|x y|1|p!q|TypeError|hi there|REPLACED|REPLACED_U"
        );
    }

    #[test]
    fn heap_wrappers_roundtrip_and_report_errors() {
        let mut heap = Heap::new();
        let units = u("a b/é😀");
        let id = heap.strings.intern_utf16(&units);
        let escaped = escape_id(&mut heap, id).expect("escape");
        assert_eq!(
            ok(&heap.strings.code_units(escaped)),
            "a%20b/%E9%uD83D%uDE00"
        );
        let restored = unescape_id(&mut heap, escaped).expect("unescape");
        assert_eq!(heap.strings.code_units(restored), units);
        let source = heap.strings.intern_utf16(&u(";é#"));
        let encoded = encode_uri_id(&mut heap, source).expect("encode");
        assert_eq!(ok(&heap.strings.code_units(encoded)), ";%C3%A9#");
        let decoded = decode_uri_id(&mut heap, encoded).expect("decode");
        assert_eq!(ok(&heap.strings.code_units(decoded)), ";é#");
        let component = encode_uri_component_id(&mut heap, source).expect("component");
        assert_eq!(ok(&heap.strings.code_units(component)), "%3B%C3%A9%23");
        let lone = heap.strings.intern_utf16(&[0xD800]);
        assert!(
            matches!(encode_uri_id(&mut heap, lone), Err(err) if err.kind == ErrorKind::UriError)
        );
    }
    #[test]
    fn latin1_encoding_matches_the_wide_path_and_checks_the_limit() {
        let mut heap = Heap::new();
        let latin = heap.strings.intern_latin1(b"a b/\xE9\xFF");
        let wide = heap
            .strings
            .intern_utf16(&[0x61, 0x20, 0x62, 0x2F, 0xE9, 0xFF]);
        let narrow = encode_uri_component_id(&mut heap, latin).expect("narrow");
        let wide_id = encode_uri_component_id(&mut heap, wide).expect("wide");
        assert_eq!(ok(&heap.strings.code_units(narrow)), "a%20b%2F%C3%A9%C3%BF");
        assert_eq!(
            heap.strings.code_units(narrow),
            heap.strings.code_units(wide_id)
        );
        assert!(matches!(
            encode_latin1(b"abc", false, 2),
            Err(err) if err.kind == ErrorKind::RangeError
        ));
    }
}
