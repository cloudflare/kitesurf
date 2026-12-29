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
#[cfg(feature = "local-uri")]
use crate::value::StringId;

#[cfg(feature = "local-uri")]

#[cfg(feature = "local-uri")]
#[cold]
#[inline(never)]
fn uri_malformed() -> JsError {
    JsError::new(ErrorKind::UriError, "URI malformed")
}

#[cfg(feature = "local-uri")]
    matches!(
        byte,
        b';' | b'/' | b'?' | b':' | b'@' | b'&' | b'=' | b'+' | b'$' | b','
    )
}

#[cfg(feature = "local-uri")]
    matches!(
        byte,
        b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
    )
}

#[cfg(feature = "local-uri")]
}

#[cfg(feature = "local-uri")]
}

#[cfg(feature = "local-uri")]
}

#[cfg(feature = "local-uri")]
}

#[cfg(feature = "local-uri")]
fn push_escape(out: &mut Vec<u16>, byte: u8) {
    out.push(u16::from(b'%'));
}

#[cfg(feature = "local-uri")]
fn read_hex_pair(input: &[u16], at: usize) -> Option<u8> {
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

#[cfg(feature = "local-uri")]
}

#[cfg(feature = "local-uri")]
        }
    }
    }
    Ok(out)
}

#[cfg(feature = "local-uri")]
fn encode_impl(input: &[u16], include_reserved: bool, limit: usize) -> Result<Vec<u8>, JsError> {
        }
            return Err(uri_malformed());
        };
        }
    }
}

#[cfg(feature = "local-uri")]
    let mut index = 0usize;
        if unit != u16::from(b'%') {
            index += 1;
            continue;
        }
        let start = index;
            return Err(uri_malformed());
        };
        index += 3;
        let code = if first < 0x80 {
            u32::from(first)
        } else {
                }
            }
        } else {
        }
    }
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

/// Output length of `escape` for `input`, rejecting results past `limit`.
#[cfg(feature = "local-uri")]
fn escape_len(input: &[u16], limit: usize) -> Result<usize, JsError> {
    let mut total = 0usize;
    for &unit in input {
        let width = if unit < 0x80 && is_escape_unescaped(unit as u8) {
            1
        } else if unit < 0x100 {
            3
        } else {
            6
        };
        let Some(next) = total.checked_add(width) else {
            return Err(invalid_string_length());
        };
        total = next;
    }
    check_string_limit(total, limit)?;
    Ok(total)
}

/// Implements Annex B `escape` over UTF-16 code units.
#[cfg(feature = "local-uri")]
pub fn escape(input: &[u16]) -> Result<Vec<u16>, JsError> {
    let limit = MAX_STRING_UNITS as usize;
    let len = escape_len(input, limit)?;
    let mut out = Vec::with_capacity(len);
    for &unit in input {
            out.push(unit);
        } else if unit < 0x100 {
            push_escape(&mut out, unit as u8);
        } else {
            out.push(u16::from(b'%'));
            out.push(u16::from(b'u'));
        }
    }
    Ok(out)
}

/// Implements Annex B `unescape` over UTF-16 code units.
#[cfg(feature = "local-uri")]
pub fn unescape(input: &[u16]) -> Result<Vec<u16>, JsError> {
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
    Ok(out)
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
    let limit = MAX_STRING_UNITS as usize;
    heap: &mut Heap,
    id: StringId,
) -> Result<StringId, JsError> {
    let units = heap.strings.code_units(id);
}

    };
/// `encodeURI` over heap string handles.
#[cfg(feature = "local-uri")]
pub fn encode_uri_id(heap: &mut Heap, id: StringId) -> Result<StringId, JsError> {
}

/// `encodeURIComponent` over heap string handles.
#[cfg(feature = "local-uri")]
pub fn encode_uri_component_id(heap: &mut Heap, id: StringId) -> Result<StringId, JsError> {
}

/// `decodeURI` over heap string handles.
#[cfg(feature = "local-uri")]
pub fn decode_uri_id(heap: &mut Heap, id: StringId) -> Result<StringId, JsError> {
}

/// `decodeURIComponent` over heap string handles.
#[cfg(feature = "local-uri")]
pub fn decode_uri_component_id(heap: &mut Heap, id: StringId) -> Result<StringId, JsError> {
}

/// Annex B `escape` over heap string handles.
#[cfg(feature = "local-uri")]
pub fn escape_id(heap: &mut Heap, id: StringId) -> Result<StringId, JsError> {
    let units = heap.strings.code_units(id);
    intern_units(heap, &escape(&units)?)
}

/// Annex B `unescape` over heap string handles.
#[cfg(feature = "local-uri")]
pub fn unescape_id(heap: &mut Heap, id: StringId) -> Result<StringId, JsError> {
    let units = heap.strings.code_units(id);
    intern_units(heap, &unescape(&units)?)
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
