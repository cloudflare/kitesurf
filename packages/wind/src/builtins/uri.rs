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
fn decode_id(
    heap: &mut Heap,
    id: StringId,
    decode: fn(&[u16]) -> Result<Vec<u16>, JsError>,
) -> Result<StringId, JsError> {
    let units = heap.strings.code_units(id);
    let out = decode(&units)?;
    intern_units(heap, &out)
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
    decode_id(heap, id, decode_uri)
}

/// `decodeURIComponent` over heap string handles.
#[cfg(feature = "local-uri")]
pub fn decode_uri_component_id(heap: &mut Heap, id: StringId) -> Result<StringId, JsError> {
    decode_id(heap, id, decode_uri_component)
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
        let wide = heap.strings.intern_utf16(&[0x61, 0x20, 0x62, 0x2F, 0xE9, 0xFF]);
        let narrow = encode_uri_component_id(&mut heap, latin).expect("narrow");
        let wide_id = encode_uri_component_id(&mut heap, wide).expect("wide");
        assert_eq!(
            ok(&heap.strings.code_units(narrow)),
            "a%20b%2F%C3%A9%C3%BF"
        );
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
