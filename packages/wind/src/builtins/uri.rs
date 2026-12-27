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
use crate::string::{
    JsStringData, MAX_STRING_UNITS, SHORT_ASCII, Text, check_string_limit, invalid_string_length,
    reserve_string_exact, reserve_string_units,
};
#[cfg(feature = "local-uri")]
use crate::value::StringId;
#[cfg(feature = "local-uri")]
use memchr::memchr;

#[cfg(feature = "local-uri")]
const URI_SAFE: u8 = 1 << 0;
#[cfg(feature = "local-uri")]
const COMP_SAFE: u8 = 1 << 1;
#[cfg(feature = "local-uri")]
const DECODE_RESERVED: u8 = 1 << 2;
#[cfg(feature = "local-uri")]
const ESCAPE_SAFE: u8 = 1 << 3;

#[cfg(feature = "local-uri")]
const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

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
const fn flags_for(byte: u8) -> u8 {
    let mut flags = 0u8;
    let alnum = byte.is_ascii_alphanumeric();
    if alnum || is_uri_mark(byte) {
        flags |= COMP_SAFE | URI_SAFE;
    }
    if is_uri_reserved(byte) || byte == b'#' {
        flags |= URI_SAFE | DECODE_RESERVED;
    }
    if alnum || matches!(byte, b'@' | b'*' | b'_' | b'+' | b'-' | b'.' | b'/') {
        flags |= ESCAPE_SAFE;
    }
    flags
}

#[cfg(feature = "local-uri")]
const URI_FLAGS: [u8; 128] = {
    let mut table = [0u8; 128];
    let mut index = 0usize;
    while index < 128 {
        table[index] = flags_for(index as u8);
        index += 1;
    }
    table
};

#[cfg(feature = "local-uri")]
const HEX_NIBBLE: [u8; 128] = {
    let mut table = [0xFFu8; 128];
    let mut index = 0usize;
    while index < 10 {
        table[b'0' as usize + index] = index as u8;
        index += 1;
    }
    let mut index = 0usize;
    while index < 6 {
        table[b'a' as usize + index] = 10 + index as u8;
        table[b'A' as usize + index] = 10 + index as u8;
        index += 1;
    }
    table
};

#[cfg(feature = "local-uri")]
#[inline(always)]
fn is_safe(byte: u8, flag: u8) -> bool {
    byte < 128 && URI_FLAGS[usize::from(byte)] & flag != 0
}

#[cfg(feature = "local-uri")]
fn safe_flag(include_reserved: bool) -> u8 {
    if include_reserved {
        URI_SAFE
    } else {
        COMP_SAFE
    }
}

#[cfg(feature = "local-uri")]
#[inline(always)]
fn encode_step(byte: u8, safe: u8) -> usize {
    if byte >= 0x80 {
        6
    } else if is_safe(byte, safe) {
        1
    } else {
        3
    }
}

#[cfg(feature = "local-uri")]
fn hex_nibble(unit: u16) -> Option<u8> {
    let value = *HEX_NIBBLE.get(usize::from(unit))?;
    (value != 0xFF).then_some(value)
}

#[cfg(feature = "local-uri")]
fn push_escape(out: &mut Vec<u16>, byte: u8) {
    out.push(u16::from(b'%'));
    out.push(u16::from(HEX_UPPER[usize::from(byte >> 4)]));
    out.push(u16::from(HEX_UPPER[usize::from(byte & 0x0F)]));
}

#[cfg(feature = "local-uri")]
fn read_hex_pair(input: &[u16], at: usize) -> Option<u8> {
    let high = hex_nibble(*input.get(at)?)?;
    let low = hex_nibble(*input.get(at + 1)?)?;
    Some((high << 4) | low)
}

#[cfg(feature = "local-uri")]
fn utf8_encode(code: u32, out: &mut [u8; 4]) -> usize {
    let Some(ch) = char::from_u32(code) else {
        return 0;
    };
    ch.encode_utf8(out).len()
}

/// The three bytes of one percent-escaped byte.
#[cfg(feature = "local-uri")]
#[inline]
fn escape_byte(byte: u8) -> [u8; 3] {
    [
        b'%',
        HEX_UPPER[usize::from(byte >> 4)],
        HEX_UPPER[usize::from(byte & 0x0F)],
    ]
}

/// Appends encoded bytes, reserving room and checking the limit only when they do not fit.
#[cfg(feature = "local-uri")]
#[inline]
#[optimize(size)]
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
const ENCODE_STACK_CAP: usize = 128;

#[cfg(feature = "local-uri")]
#[derive(Clone, Copy)]
enum Units<'a> {
    Latin1(&'a [u8]),
    Utf16(&'a [u16]),
}

#[cfg(feature = "local-uri")]
impl<'a> Units<'a> {
    fn len(self) -> usize {
        match self {
            Self::Latin1(bytes) => bytes.len(),
            Self::Utf16(units) => units.len(),
        }
    }

    fn unit(self, at: usize) -> Option<u16> {
        match self {
            Self::Latin1(bytes) => bytes.get(at).map(|&byte| u16::from(byte)),
            Self::Utf16(units) => units.get(at).copied(),
        }
    }

    fn hex(self, at: usize) -> Option<u8> {
        let high = hex_nibble(self.unit(at)?)?;
        let low = hex_nibble(self.unit(at + 1)?)?;
        Some((high << 4) | low)
    }
}

#[cfg(feature = "local-uri")]
enum DecodedStr {
    Latin1 { bytes: Vec<u8>, ascii: bool },
    Utf16(Vec<u16>),
}

#[cfg(feature = "local-uri")]
enum DecodeOut {
    Bytes { bytes: Vec<u8>, ascii: bool },
    Wide(Vec<u16>),
}

#[cfg(feature = "local-uri")]
impl DecodeOut {
    fn new(wide: bool, capacity: usize) -> Self {
        if wide {
            Self::Wide(Vec::with_capacity(capacity))
        } else {
            Self::Bytes {
                bytes: Vec::with_capacity(capacity),
                ascii: true,
            }
        }
    }

    fn push_unit(&mut self, unit: u16) {
        match self {
            Self::Wide(out) => out.push(unit),
            Self::Bytes { bytes, ascii } if unit <= 0xFF => {
                if unit >= 0x80 {
                    *ascii = false;
                }
                bytes.push(unit as u8);
            }
            Self::Bytes { .. } => {
                let mut wide: Vec<u16> = match self {
                    Self::Bytes { bytes, .. } => bytes.iter().map(|&b| u16::from(b)).collect(),
                    Self::Wide(out) => out.clone(),
                };
                wide.push(unit);
                *self = Self::Wide(wide);
            }
        }
    }

    fn push_code(&mut self, code: u32) {
        if code <= 0xFFFF {
            self.push_unit(code as u16);
        } else {
            let lowered = code - 0x10000;
            self.push_unit(0xD800 + (lowered >> 10) as u16);
            self.push_unit(0xDC00 + (lowered & 0x3FF) as u16);
        }
    }

    fn finish(self) -> DecodedStr {
        match self {
            Self::Bytes { bytes, ascii } => DecodedStr::Latin1 { bytes, ascii },
            Self::Wide(units) => DecodedStr::Utf16(units),
        }
    }
}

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

#[cfg(feature = "local-uri")]
fn decode_code_point(units: &[u16], index: &mut usize) -> Result<u32, JsError> {
    let unit = units[*index];
    if is_lead(unit) {
        let Some(&next) = units.get(*index + 1).filter(|&&next| is_trail(next)) else {
            return Err(uri_malformed());
        };
        *index += 2;
        Ok(0x10000 + ((u32::from(unit) - 0xD800) << 10) + (u32::from(next) - 0xDC00))
    } else if is_trail(unit) {
        Err(uri_malformed())
    } else {
        *index += 1;
        Ok(u32::from(unit))
    }
}

#[cfg(feature = "local-uri")]
#[inline]
fn encode_latin1_byte(out: &mut Vec<u8>, byte: u8, safe: u8, limit: usize) -> Result<(), JsError> {
    if byte < 0x80 {
        if is_safe(byte, safe) {
            return push_encoded(out, &[byte], limit);
        }
        return push_encoded(out, &escape_byte(byte), limit);
    }
    let high = escape_byte(0xC0 | (byte >> 6));
    let low = escape_byte(0x80 | (byte & 0x3F));
    let mut pair = [0u8; 6];
    pair[..3].copy_from_slice(&high);
    pair[3..].copy_from_slice(&low);
    push_encoded(out, &pair, limit)
}

/// Encodes any unit sequence in one pass; used by the wide path and public helpers.
#[cfg(feature = "local-uri")]
#[optimize(size)]
fn encode_units(
    units: Units<'_>,
    include_reserved: bool,
    limit: usize,
) -> Result<Vec<u8>, JsError> {
    let safe = safe_flag(include_reserved);
    let mut out = Vec::new();
    reserve_string_units(&mut out, units.len().min(limit), limit)?;
    match units {
        Units::Latin1(bytes) => {
            for &byte in bytes {
                encode_latin1_byte(&mut out, byte, safe, limit)?;
            }
        }
        Units::Utf16(input) => {
            let mut index = 0usize;
            while index < input.len() {
                let unit = input[index];
                if unit < 0x80 && is_safe(unit as u8, safe) {
                    push_encoded(&mut out, &[unit as u8], limit)?;
                    index += 1;
                    continue;
                }
                let code = decode_code_point(input, &mut index)?;
                let mut bytes = [0u8; 4];
                let byte_len = utf8_encode(code, &mut bytes);
                for &byte in &bytes[..byte_len] {
                    push_encoded(&mut out, &escape_byte(byte), limit)?;
                }
            }
        }
    }
    Ok(out)
}

#[cfg(feature = "local-uri")]
#[optimize(size)]
fn encode_impl(input: &[u16], include_reserved: bool, limit: usize) -> Result<Vec<u8>, JsError> {
    encode_units(Units::Utf16(input), include_reserved, limit)
}

#[cfg(feature = "local-uri")]
#[optimize(size)]
fn decode_utf8_units(units: Units<'_>, start: usize, first: u8) -> Result<(u32, usize), JsError> {
    let leading = first.leading_ones();
    if !(2..=4).contains(&leading) {
        return Err(uri_malformed());
    }
    let mut index = start + 3;
    let mut value = u32::from(first & (0x7F >> leading));
    for _ in 1..leading {
        if units.unit(index) != Some(u16::from(b'%')) {
            return Err(uri_malformed());
        }
        let Some(byte) = units.hex(index + 1) else {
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

/// Decodes percent-escaped UTF-8 in one pass, widening Latin-1 output to UTF-16 on demand.
#[cfg(feature = "local-uri")]
#[optimize(size)]
fn decode_units(units: Units<'_>, preserve_reserved: bool) -> Result<DecodedStr, JsError> {
    let wide = matches!(units, Units::Utf16(_));
    let mut out = DecodeOut::new(wide, units.len());
    let mut index = 0usize;
    while let Some(unit) = units.unit(index) {
        if unit != u16::from(b'%') {
            out.push_unit(unit);
            index += 1;
            continue;
        }
        let start = index;
        let Some(first) = units.hex(index + 1) else {
            return Err(uri_malformed());
        };
        index += 3;
        let code = if first < 0x80 {
            u32::from(first)
        } else {
            let (code, next) = decode_utf8_units(units, start, first)?;
            index = next;
            code
        };
        if preserve_reserved && code < 0x80 && is_safe(code as u8, DECODE_RESERVED) {
            for at in start..index {
                if let Some(unit) = units.unit(at) {
                    out.push_unit(unit);
                }
            }
        } else {
            out.push_code(code);
        }
    }
    Ok(out.finish())
}

#[cfg(feature = "local-uri")]
#[optimize(size)]
fn decode_impl(input: &[u16], preserve_reserved: bool) -> Result<Vec<u16>, JsError> {
    let decoded = decode_units(Units::Utf16(input), preserve_reserved)?;
    Ok(match decoded {
        DecodedStr::Utf16(units) => units,
        DecodedStr::Latin1 { bytes, .. } => bytes.into_iter().map(u16::from).collect(),
    })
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
#[optimize(size)]
pub fn escape(input: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(input.len());
    for &unit in input {
        if unit < 0x80 && is_safe(unit as u8, ESCAPE_SAFE) {
            out.push(unit);
        } else if unit < 0x100 {
            push_escape(&mut out, unit as u8);
        } else {
            out.push(u16::from(b'%'));
            out.push(u16::from(b'u'));
            out.push(u16::from(HEX_UPPER[usize::from((unit >> 12) & 0x0F)]));
            out.push(u16::from(HEX_UPPER[usize::from((unit >> 8) & 0x0F)]));
            out.push(u16::from(HEX_UPPER[usize::from((unit >> 4) & 0x0F)]));
            out.push(u16::from(HEX_UPPER[usize::from(unit & 0x0F)]));
        }
    }
    out
}

/// Implements Annex B `unescape` over UTF-16 code units.
#[cfg(feature = "local-uri")]
#[optimize(size)]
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
#[optimize(size)]
fn store_decoded(heap: &mut Heap, _id: StringId, decoded: DecodedStr) -> Result<StringId, JsError> {
    match decoded {
        DecodedStr::Latin1 { bytes, ascii } => Ok(if ascii {
            heap.strings.adopt_latin1_chunk(bytes, true)
        } else {
            heap.strings.adopt_latin1(bytes)
        }),
        DecodedStr::Utf16(units) => intern_units(heap, &units),
    }
}

/// Encodes Latin-1 bytes into `dst` in one pass with no allocations or unwind pads.
/// Returns `None` if the encoded output does not fit in `dst`.
#[cfg(feature = "local-uri")]
#[optimize(size)]
fn encode_latin1_into_slice(bytes: &[u8], first: usize, safe: u8, dst: &mut [u8]) -> Option<usize> {
    let total = dst.len();
    if first > total {
        return None;
    }
    let (head, mut rest) = dst.split_at_mut(first);
    if first <= 8 {
        for (slot, &byte) in head.iter_mut().zip(&bytes[..first]) {
            *slot = byte;
        }
    } else {
        head.copy_from_slice(&bytes[..first]);
    }
    for &byte in &bytes[first..] {
        if byte < 0x80 && is_safe(byte, safe) {
            let (slot, next) = rest.split_first_mut()?;
            *slot = byte;
            rest = next;
        } else if byte < 0x80 {
            let (slot, next) = rest.split_first_chunk_mut::<3>()?;
            *slot = escape_byte(byte);
            rest = next;
        } else {
            let (slot, next) = rest.split_first_chunk_mut::<6>()?;
            let high = escape_byte(0xC0 | (byte >> 6));
            let low = escape_byte(0x80 | (byte & 0x3F));
            slot[..3].copy_from_slice(&high);
            slot[3..].copy_from_slice(&low);
            rest = next;
        }
    }
    Some(total - rest.len())
}

#[cfg(feature = "local-uri")]
#[cold]
#[inline(never)]
#[optimize(size)]
fn encode_latin1_long(
    bytes: &[u8],
    first: usize,
    safe: u8,
    limit: usize,
) -> Result<Vec<u8>, JsError> {
    let mut out_len = first;
    for &byte in &bytes[first..] {
        out_len = out_len
            .checked_add(encode_step(byte, safe))
            .ok_or_else(invalid_string_length)?;
    }
    let mut out = Vec::new();
    reserve_string_exact(&mut out, out_len, limit)?;
    out.resize(out_len, 0);
    let _ = encode_latin1_into_slice(bytes, first, safe, &mut out);
    Ok(out)
}

#[cfg(feature = "local-uri")]
#[cold]
#[inline(never)]
#[optimize(size)]
fn encode_id_wide(
    heap: &mut Heap,
    id: StringId,
    include_reserved: bool,
) -> Result<StringId, JsError> {
    let limit = MAX_STRING_UNITS as usize;
    let safe = safe_flag(include_reserved);
    let out = match heap.strings.read(id) {
        Text::Latin1(bytes) => {
            let Some(first) = bytes.iter().position(|&byte| encode_step(byte, safe) != 1) else {
                return Ok(id);
            };
            Some(encode_latin1_long(bytes, first, safe, limit)?)
        }
        Text::Utf16(units) => {
            if units
                .iter()
                .all(|&unit| unit < 128 && is_safe(unit as u8, safe))
            {
                None
            } else {
                Some(encode_units(Units::Utf16(units), include_reserved, limit)?)
            }
        }
        Text::Wide(wide) => {
            let units = wide.to_vec();
            Some(encode_units(Units::Utf16(&units), include_reserved, limit)?)
        }
    };
    Ok(match out {
        None => id,
        Some(bytes) => heap.strings.adopt_latin1_chunk(bytes, true),
    })
}

#[cfg(feature = "local-uri")]
#[optimize(size)]
fn encode_id_fast(
    heap: &mut Heap,
    id: StringId,
    include_reserved: bool,
) -> Result<StringId, JsError> {
    let safe = safe_flag(include_reserved);
    if !id.is_gc_managed() {
        if id.0 == 0 {
            return Ok(id);
        }
        let byte = (id.0 - 1) as u8;
        if is_safe(byte, safe) {
            return Ok(id);
        }
        let [_, h0, h1] = escape_byte(byte);
        let mut buf = [0u8; SHORT_ASCII];
        buf[0] = b'%';
        buf[1] = h0;
        buf[2] = h1;
        return Ok(heap.strings.alloc_short_ascii(buf, 3));
    }
    let Some(bytes) = flat_latin1_bytes(&heap.strings, id) else {
        return encode_id_wide(heap, id, include_reserved);
    };
    let Some(first) = bytes.iter().position(|&byte| encode_step(byte, safe) != 1) else {
        return Ok(id);
    };
    if bytes.len() <= ENCODE_STACK_CAP {
        let mut buf = [0u8; ENCODE_STACK_CAP];
        if let Some(out_len) = encode_latin1_into_slice(bytes, first, safe, &mut buf) {
            return Ok(heap.strings.intern_known_ascii(&buf[..out_len]));
        }
    }
    let out = encode_latin1_long(bytes, first, safe, MAX_STRING_UNITS as usize)?;
    Ok(heap.strings.adopt_latin1_chunk(out, true))
}

#[cfg(feature = "local-uri")]
#[inline(never)]
#[optimize(size)]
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
#[cold]
#[inline(never)]
#[optimize(size)]
fn decode_id_utf16(
    heap: &mut Heap,
    id: StringId,
    preserve_reserved: bool,
) -> Result<StringId, JsError> {
    if let Some(Text::Utf16(units)) = heap.strings.text(id) {
        if !units.contains(&u16::from(b'%')) {
            return Ok(id);
        }
        let decoded = decode_units(Units::Utf16(units), preserve_reserved)?;
        return store_decoded(heap, id, decoded);
    }
    let units = heap.strings.code_units(id);
    if !units.contains(&u16::from(b'%')) {
        return Ok(id);
    }
    let decoded = decode_units(Units::Utf16(&units), preserve_reserved)?;
    store_decoded(heap, id, decoded)
}

#[cfg(feature = "local-uri")]
#[optimize(size)]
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
    let Some(bytes) = flat_latin1_bytes(&heap.strings, id) else {
        return decode_id_utf16(heap, id, preserve_reserved);
    };
    if memchr(b'%', bytes).is_none() {
        return Ok(id);
    }
    let decoded = decode_units(Units::Latin1(bytes), preserve_reserved)?;
    store_decoded(heap, id, decoded)
}

#[cfg(feature = "local-uri")]
#[inline(never)]
#[optimize(size)]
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
