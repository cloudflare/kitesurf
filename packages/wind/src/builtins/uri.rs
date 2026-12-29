// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMA-262 URI encoding, decoding, and Annex B `escape`/`unescape`.

#[cfg(not(any(feature = "local-uri", feature = "host-delegation")))]
compile_error!("URI functions need local-uri or host-delegation");

#[cfg(feature = "local-uri")]
use alloc::vec::Vec;

#[cfg(feature = "local-uri")]
use crate::builtins::string_ops::{is_lead, is_trail};
#[cfg(feature = "local-uri")]
use crate::error::{ErrorKind, JsError};
#[cfg(feature = "local-uri")]
use crate::heap::Heap;
#[cfg(feature = "local-uri")]
use crate::string::{
    JsStringData, MAX_STRING_UNITS, SHORT_ASCII, Text, check_string_limit, invalid_string_length,
    reserve_string_exact, reserve_string_units,
};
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
const fn is_uri_reserved(byte: u8) -> bool {
    matches!(
        byte,
        b';' | b'/' | b'?' | b':' | b'@' | b'&' | b'=' | b'+' | b'$' | b','
    )
}

#[cfg(feature = "local-uri")]
const fn is_uri_mark(byte: u8) -> bool {
    matches!(
        byte,
        b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
    )
}

#[cfg(feature = "local-uri")]
const fn is_encode_unescaped(byte: u8, include_reserved: bool) -> bool {
    byte.is_ascii_alphanumeric()
        || is_uri_mark(byte)
        || (include_reserved && (is_uri_reserved(byte) || byte == b'#'))
}

#[cfg(feature = "local-uri")]
const fn build_encode_extra(include_reserved: bool) -> [u8; 256] {
    let mut table = [5u8; 256];
    let mut b = 0usize;
    while b < 128 {
        table[b] = if is_encode_unescaped(b as u8, include_reserved) {
            0
        } else {
            2
        };
        b += 1;
    }
    table
}

#[cfg(feature = "local-uri")]
const COMP_EXTRA: [u8; 256] = build_encode_extra(false);
#[cfg(feature = "local-uri")]
const URI_EXTRA: [u8; 256] = build_encode_extra(true);

#[cfg(feature = "local-uri")]
const fn build_hex_pairs() -> [[u8; 2]; 256] {
    let mut table = [[0u8; 2]; 256];
    let mut b = 0usize;
    while b < 256 {
        table[b] = [HEX[b >> 4], HEX[b & 0x0F]];
        b += 1;
    }
    table
}

#[cfg(feature = "local-uri")]
const HEX_PAIR: [[u8; 2]; 256] = build_hex_pairs();

/// Packs each ASCII byte's output (low 24 bits) and length 1 or 3 (top 2 bits).
/// Top-two-bit length shifts in one op and proves `<= 3` to elide slice bounds checks.
#[cfg(feature = "local-uri")]
const fn build_encode_quad(extra: &[u8; 256]) -> [u32; 128] {
    let mut table = [0u32; 128];
    let mut b = 0usize;
    while b < 128 {
        if extra[b] == 0 {
            table[b] = (b as u32) | (1u32 << 30);
        } else {
            table[b] = (b'%' as u32)
                | ((HEX[b >> 4] as u32) << 8)
                | ((HEX[b & 0x0F] as u32) << 16)
                | (3u32 << 30);
        }
        b += 1;
    }
    table
}

#[cfg(feature = "local-uri")]
const COMP_QUAD: [u32; 128] = build_encode_quad(&COMP_EXTRA);
#[cfg(feature = "local-uri")]
const URI_QUAD: [u32; 128] = build_encode_quad(&URI_EXTRA);

#[cfg(feature = "local-uri")]
#[inline(always)]
fn has_percent_u64(word: u64) -> bool {
    let x = word ^ 0x2525_2525_2525_2525;
    x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080 != 0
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

#[cfg(feature = "local-uri")]
const ENCODE_STACK_CAP: usize = 128;

#[cfg(feature = "local-uri")]
#[inline(always)]
fn flat_latin1_bytes(strings: &crate::string::StringArena, id: StringId) -> Option<&[u8]> {
    match strings.get(id)? {
        JsStringData::AsciiShort { hi, bytes, .. } => bytes.get(..usize::from(*hi >> 4)),
        JsStringData::AsciiLong { text, .. } => Some(text.as_bytes()),
        JsStringData::Latin1 { bytes, .. } => Some(bytes),
        JsStringData::Slice { .. } => match strings.text(id) {
            Some(Text::Latin1(bytes)) => Some(bytes),
            _ => None,
        },
        JsStringData::Utf16 { .. } | JsStringData::Rope { .. } => None,
    }
}

/// Encodes Latin-1 bytes into `dst` in one pass with no allocations or unwind pads.
/// Returns `None` if the encoded output does not fit in `dst`.
#[cfg(feature = "local-uri")]
#[inline]
fn encode_latin1_into_slice(
    bytes: &[u8],
    first: usize,
    quad: &[u32; 128],
    dst: &mut [u8],
) -> Option<usize> {
    let total = dst.len();
    if first > total {
        return None;
    }
    let len = bytes.len();
    let (mut i, mut out) = if first < 4 && len >= 4 && total >= 16 {
        (0, 0)
    } else {
        if first > 8 {
            dst[..first].copy_from_slice(&bytes[..first]);
        } else if first > 0 && len >= 8 && total >= 8 {
            dst[..8].copy_from_slice(&bytes[..8]);
        } else if first > 0 {
            for (slot, &byte) in dst[..first].iter_mut().zip(&bytes[..first]) {
                *slot = byte;
            }
        }
        (first, first)
    };
    if len >= 4 && total >= 16 {
        let src_end = len - 4;
        let dst_end = total - 16;
        while i <= src_end && out <= dst_end {
            let word = u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap_or([0; 4]));
            if word & 0x8080_8080 != 0 {
                break;
            }
            let e0 = quad[(word & 0x7F) as usize];
            let e1 = quad[((word >> 8) & 0x7F) as usize];
            let e2 = quad[((word >> 16) & 0x7F) as usize];
            let e3 = quad[((word >> 24) & 0x7F) as usize];
            let l0 = (e0 >> 30) as usize;
            let l1 = (e1 >> 30) as usize;
            let l2 = (e2 >> 30) as usize;
            let l3 = (e3 >> 30) as usize;
            let o1 = l0;
            let o2 = l0 + l1;
            let o3 = o2 + l2;
            let used = o2 + (l2 + l3);
            let chunk = &mut dst[out..out + 16];
            chunk[0..4].copy_from_slice(&e0.to_le_bytes());
            chunk[o1..o1 + 4].copy_from_slice(&e1.to_le_bytes());
            chunk[o2..o2 + 4].copy_from_slice(&e2.to_le_bytes());
            chunk[o3..o3 + 4].copy_from_slice(&e3.to_le_bytes());
            out += used;
            i += 4;
        }
    }
    let mut rest = &mut dst[out..];
    for &byte in &bytes[i..] {
        if byte < 128 {
            let entry = quad[usize::from(byte)];
            if (entry >> 30) == 1 {
                let (slot, next) = rest.split_first_mut()?;
                *slot = byte;
                rest = next;
            } else {
                let (slot, next) = rest.split_first_chunk_mut::<3>()?;
                let raw = entry.to_le_bytes();
                *slot = [raw[0], raw[1], raw[2]];
                rest = next;
            }
        } else {
            let (slot, next) = rest.split_first_chunk_mut::<6>()?;
            let [a0, a1] = HEX_PAIR[usize::from(0xC0 | (byte >> 6))];
            let [b0, b1] = HEX_PAIR[usize::from(0x80 | (byte & 0x3F))];
            *slot = [b'%', a0, a1, b'%', b0, b1];
            rest = next;
        }
    }
    Some(total - rest.len())
}

#[cfg(feature = "local-uri")]
#[cold]
#[inline(never)]
fn encode_latin1_long(
    bytes: &[u8],
    first: usize,
    table: &[u8; 256],
    limit: usize,
) -> Result<Vec<u8>, JsError> {
    let mut extra = 0usize;
    for &byte in &bytes[first..] {
        extra += usize::from(table[usize::from(byte)]);
    }
    let Some(out_len) = bytes.len().checked_add(extra) else {
        return Err(invalid_string_length());
    };
    let mut out = Vec::new();
    reserve_string_exact(&mut out, out_len, limit)?;
    out.resize(out_len, 0);
    let quad = if core::ptr::eq(table, &URI_EXTRA) {
        &URI_QUAD
    } else {
        &COMP_QUAD
    };
    let _ = encode_latin1_into_slice(bytes, first, quad, &mut out);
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
#[cold]
#[inline(never)]
fn encode_id_wide(
    heap: &mut Heap,
    id: StringId,
    include_reserved: bool,
) -> Result<StringId, JsError> {
    let limit = MAX_STRING_UNITS as usize;
    let table = if include_reserved {
        &URI_EXTRA
    } else {
        &COMP_EXTRA
    };
    let out = match heap.strings.read(id) {
        Text::Latin1(bytes) => {
            let mut first = 0usize;
            while first < bytes.len() && table[usize::from(bytes[first])] == 0 {
                first += 1;
            }
            if first == bytes.len() {
                None
            } else {
                Some(encode_latin1_long(bytes, first, table, limit)?)
            }
        }
        Text::Utf16(units) => {
            if units
                .iter()
                .all(|&u| u < 128 && table[usize::from(u as u8)] == 0)
            {
                None
            } else {
                Some(encode_impl(units, include_reserved, limit)?)
            }
        }
        Text::Wide(wide) => {
            let units = wide.to_vec();
            Some(encode_impl(&units, include_reserved, limit)?)
        }
    };
    Ok(match out {
        None => id,
        Some(bytes) => heap.strings.adopt_latin1_chunk(bytes, true),
    })
}

#[cfg(feature = "local-uri")]
fn encode_id_fast(
    heap: &mut Heap,
    id: StringId,
    include_reserved: bool,
) -> Result<StringId, JsError> {
    let (table, quad) = if include_reserved {
        (&URI_EXTRA, &URI_QUAD)
    } else {
        (&COMP_EXTRA, &COMP_QUAD)
    };
    if !id.is_gc_managed() {
        if id.0 == 0 {
            return Ok(id);
        }
        let byte = (id.0 - 1) as u8;
        if table[usize::from(byte)] == 0 {
            return Ok(id);
        }
        let [h0, h1] = HEX_PAIR[usize::from(byte)];
        let mut buf = [0u8; SHORT_ASCII];
        buf[0] = b'%';
        buf[1] = h0;
        buf[2] = h1;
        return Ok(heap.strings.alloc_short_ascii(buf, 3));
    }
    let Some(bytes) = flat_latin1_bytes(&heap.strings, id) else {
        return encode_id_wide(heap, id, include_reserved);
    };
    let mut first = 0usize;
    while first < bytes.len() && table[usize::from(bytes[first])] == 0 {
        first += 1;
    }
    if first == bytes.len() {
        return Ok(id);
    }
    if bytes.len() <= ENCODE_STACK_CAP {
        let mut buf = [0u8; ENCODE_STACK_CAP];
        if let Some(out_len) = encode_latin1_into_slice(bytes, first, quad, &mut buf) {
            return Ok(heap.strings.intern_known_ascii(&buf[..out_len]));
        }
    }
    let out = encode_latin1_long(bytes, first, table, MAX_STRING_UNITS as usize)?;
    Ok(heap.strings.adopt_latin1_chunk(out, true))
}

#[cfg(feature = "local-uri")]
#[inline(never)]
pub(crate) fn encode_uri_shortcut(
    vm: &mut crate::vm::Vm,
    argc: u8,
    first: crate::value::Value,
    include_reserved: bool,
) -> crate::value::Value {
    if argc == 0 {
        return crate::value::Value::EMPTY;
    }
    let Some(id) = first.as_string() else {
        if vm.fuel == u64::MAX
            && (first.is_i32() || first.is_bool() || first.is_null() || first.is_undefined())
        {
            return vm
                .heap
                .strings
                .primitive_text(first)
                .map_or(crate::value::Value::EMPTY, crate::value::Value::from_string);
        }
        return crate::value::Value::EMPTY;
    };
    if vm.fuel != u64::MAX && vm.charge_work(u64::from(vm.heap.strings.len(id))).is_err() {
        return crate::value::Value::EMPTY;
    }
    match encode_id_fast(&mut vm.heap, id, include_reserved) {
        Ok(out) => crate::value::Value::from_string(out),
        Err(_) => crate::value::Value::EMPTY,
    }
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
            heap.strings.adopt_latin1_chunk(out, true)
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
    if !id.is_gc_managed() {
        return if id.0 == u32::from(b'%') + 1 {
            Err(uri_malformed())
        } else {
            Ok(id)
        };
    }
    let bytes = match heap.strings.get(id) {
        Some(data @ JsStringData::AsciiShort { hi, bytes, .. }) => {
            if let Some((w0, w1, _)) = data.short_words()
                && !has_percent_u64(w0)
                && !has_percent_u64(w1)
            {
                return Ok(id);
            }
            bytes.get(..usize::from(*hi >> 4)).unwrap_or(bytes)
        }
        Some(JsStringData::AsciiLong { text, .. }) => text.as_bytes(),
        Some(JsStringData::Latin1 { bytes, .. }) => bytes,
        _ => match heap.strings.text(id) {
            Some(Text::Latin1(bytes)) => bytes,
            _ => return decode_id_utf16(heap, id, preserve_reserved),
        },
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
        heap.strings.intern_known_ascii(out)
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
    encode_id_fast(heap, id, true)
}

/// `encodeURIComponent` over heap string handles.
#[cfg(feature = "local-uri")]
pub fn encode_uri_component_id(heap: &mut Heap, id: StringId) -> Result<StringId, JsError> {
    encode_id_fast(heap, id, false)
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
    intern_units(heap, &escape(&units)?)
}

/// Annex B `unescape` over heap string handles.
#[cfg(feature = "local-uri")]
pub fn unescape_id(heap: &mut Heap, id: StringId) -> Result<StringId, JsError> {
    let units = heap.strings.code_units(id);
    intern_units(heap, &unescape(&units)?)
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
#[inline(never)]
pub(crate) fn encode_uri_shortcut(
    _vm: &mut crate::vm::Vm,
    _argc: u8,
    _first: crate::value::Value,
    _include_reserved: bool,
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
#[path = "uri_tests.rs"]
mod tests;
