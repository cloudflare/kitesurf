// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Direct-to-heap JSON parsing and SWAR/SIMD-escaped JSON serialization.
use smallvec::SmallVec;

use crate::atom::{Atom, AtomTable};
use crate::error::{ErrorKind, JsError};

use super::json_errors::{fault, unexpected_token};
use crate::heap::{ElementsKind, FLAG_CALLABLE, Heap, ObjHeader, ObjectKind, SlabClass};
use crate::shape::{DictObject, MAX_SHAPE_PROPS, PropertyFlags};
use crate::value::{ObjectId, ShapeId, StringId, Value};
#[path = "json_members.rs"]
mod members;
#[path = "json_shape_cache.rs"]
mod shape_cache;
#[path = "json_stringify.rs"]
mod stringify;
use shape_cache::{NO_HINT, ShapeCache, ShapeHint};
pub use stringify::json_stringify_value;
pub(crate) use stringify::{DirectResult, json_stringify_direct};

/// Maximum object/array nesting accepted by [`json_parse_into_heap`].
pub const MAX_JSON_DEPTH: usize = 512;
/// Source text recorded for one parsed primitive property value.
pub struct JsonSource {
    pub owner: ObjectId,
    pub key: String,
    pub value: Value,
    pub source: String,
}
#[rustfmt::skip]
impl JsonSource {
    fn new(owner: ObjectId, key: String, value: Value, source: String) -> Self {
        Self { owner, key, value, source } }
}
/// Source text table collected by [`json_parse_into_heap_with_sources`].
#[derive(Default)]
pub struct JsonSources {
    pub entries: Vec<JsonSource>,
    pub root: Option<(Value, String)>,
    index: rustc_hash::FxHashMap<ObjectId, rustc_hash::FxHashMap<String, usize>>,
}
impl JsonSources {
    fn push_entry(&mut self, entry: JsonSource) {
        let position = self.entries.len();
        self.index
            .entry(entry.owner)
            .or_default()
            .insert(entry.key.clone(), position);
        self.entries.push(entry);
    }
    #[rustfmt::skip]
    fn record(&mut self, owner: ObjectId, key: String, value: Value, source: String) {
        self.push_entry(JsonSource::new(owner, key, value, source)); }
    #[rustfmt::skip]
    pub fn attach_root(&mut self, owner: ObjectId, key: String) {
        if let Some((value, source)) = self.root.take() {
            self.push_entry(JsonSource::new(owner, key, value, source));
        }
    }
    pub fn find(&self, owner: ObjectId, key: &str) -> Option<&JsonSource> {
        let position = *self.index.get(&owner)?.get(key)?;
        self.entries.get(position)
    }
}
const SWAR_H: u64 = 0x8080_8080_8080_8080;
const SWAR_ONES: u64 = 0x0101_0101_0101_0101;
const SWAR16_H: u64 = 0x8000_8000_8000_8000;
const SWAR16_ONES: u64 = 0x0001_0001_0001_0001;
const HEX: &[u8; 16] = b"0123456789abcdef";
#[cold]
#[inline(never)]
fn type_error(message: &str) -> JsError {
    JsError::new(ErrorKind::TypeError, message)
}
fn load_u64(chunk: &[u8]) -> u64 {
    let mut buffer = [0u8; 8];
    buffer.copy_from_slice(chunk);
    u64::from_le_bytes(buffer)
}
#[inline]
fn swar_eq_ascii(word: u64, byte: u8) -> u64 {
    let x = word ^ (u64::from(byte) * SWAR_ONES);
    let nonzero = (x | SWAR_H).wrapping_sub(SWAR_ONES) & SWAR_H;
    SWAR_H & !nonzero & !x
}
#[inline]
fn swar_lt20(word: u64) -> u64 {
    let ge = (word | SWAR_H).wrapping_sub(0x2020_2020_2020_2020) & SWAR_H;
    SWAR_H & !ge & !word
}
#[inline]
fn swar16_eq(word: u64, value: u16) -> u64 {
    let x = word ^ (u64::from(value) * SWAR16_ONES);
    let nonzero = (x | SWAR16_H).wrapping_sub(SWAR16_ONES) & SWAR16_H;
    SWAR16_H & !nonzero & !x
}
#[inline]
fn swar16_lt20(word: u64) -> u64 {
    let ge = (word | SWAR16_H).wrapping_sub(0x0020_0020_0020_0020) & SWAR16_H;
    SWAR16_H & !ge & !word
}
#[inline]
fn swar16_stop(word: u64) -> u64 {
    let surrogate = swar16_eq(word & 0xF800_F800_F800_F800, 0xD800);
    swar16_eq(word, 0x22) | swar16_eq(word, 0x5C) | swar16_lt20(word) | surrogate
}
fn scan_ascii_stop<const HIGH: bool>(bytes: &[u8]) -> usize {
    let mut offset = 0;
    for chunk in bytes.chunks_exact(8) {
        let word = load_u64(chunk);
        let mut stop = swar_eq_ascii(word, b'"') | swar_eq_ascii(word, b'\\') | swar_lt20(word);
        if HIGH {
            stop |= word & SWAR_H;
        }
        if stop != 0 {
            return offset + (stop.trailing_zeros() / 8) as usize;
        }
        offset += 8;
    }
    for &byte in &bytes[offset..] {
        if byte == b'"' || byte == b'\\' || byte < 0x20 || (HIGH && byte >= 0x80) {
            break;
        }
        offset += 1;
    }
    offset
}
fn scan_utf16_stop(units: &[u16]) -> usize {
    let mut offset = 0;
    for chunk in units.chunks_exact(4) {
        let word = u64::from(chunk[0])
            | (u64::from(chunk[1]) << 16)
            | (u64::from(chunk[2]) << 32)
            | (u64::from(chunk[3]) << 48);
        let stop = swar16_stop(word);
        if stop != 0 {
            return offset + (stop.trailing_zeros() / 16) as usize;
        }
        offset += 4;
    }
    for &unit in &units[offset..] {
        if unit == 0x22 || unit == 0x5C || unit < 0x20 || (0xD800..=0xDFFF).contains(&unit) {
            break;
        }
        offset += 1;
    }
    offset
}
fn push_utf8_units(text: &str, out: &mut Vec<u16>) {
    for character in text.chars() {
        if (character as u32) <= 0x7F {
            out.push(character as u16);
        } else if let Some(unit) = crate::parser::surrogate_placeholder_unit(character) {
            out.push(unit);
        } else {
            let mut buffer = [0u16; 2];
            out.extend_from_slice(character.encode_utf16(&mut buffer));
        }
    }
}
fn simple_escape(byte: u8) -> Option<u16> {
    let index = b"\"\\/bfnrt".iter().position(|&b| b == byte)?;
    Some([0x22, 0x5C, 0x2F, 0x08, 0x0C, 0x0A, 0x0D, 0x09][index])
}
fn hex_value(byte: u8) -> Option<u16> {
    char::from(byte).to_digit(16).map(|value| value as u16)
}
#[rustfmt::skip]
fn scan_number(input: &str, bytes: &[u8], start: usize) -> Result<usize, JsError> {
    let mut pos = start;
    if bytes.get(pos) == Some(&b'-') { pos += 1; }
    match bytes.get(pos) {
        Some(b'0') => {
            pos += 1;
            if matches!(bytes.get(pos), Some(b'0'..=b'9')) { return Err(fault(input, "Unexpected number", pos)); }
        }
        Some(b'1'..=b'9') => pos += 1,
        _ => return Err(fault(input, "No number after minus sign", pos)),
    }
    while matches!(bytes.get(pos), Some(b'0'..=b'9')) { pos += 1; }
    if bytes.get(pos) == Some(&b'.') {
        pos += 1;
        if !matches!(bytes.get(pos), Some(b'0'..=b'9')) { return Err(fault(input, "Unterminated fractional number", pos)); }
        while matches!(bytes.get(pos), Some(b'0'..=b'9')) { pos += 1; }
    }
    if matches!(bytes.get(pos), Some(b'e' | b'E')) {
        pos += 1;
        if matches!(bytes.get(pos), Some(b'+' | b'-')) { pos += 1; }
        if !matches!(bytes.get(pos), Some(b'0'..=b'9')) { return Err(fault(input, "Exponent part is missing a number", pos)); }
        while matches!(bytes.get(pos), Some(b'0'..=b'9')) { pos += 1; }
    }
    Ok(pos)
}
enum ParsedStr<'a> {
    Ascii(&'a str),
    Plain(&'a str),
    Units(Vec<u16>),
}
struct Parser<'a> {
    input: &'a str,
    bytes: &'a [u8],
    pos: usize,
    heap: &'a mut Heap,
    atoms: &'a mut AtomTable,
    proto_obj: Option<ObjectId>,
    proto_arr: Option<ObjectId>,
    sources: Option<&'a mut JsonSources>,
    entries: SmallVec<[(Atom, Value); 8]>,
    entry_sources: Vec<(usize, String)>,
    array_values: SmallVec<[Value; 8]>,
    shape_cache: Option<Box<ShapeCache>>,
    objects_seen: u32,
}
enum CacheOutcome {
    Hit(ObjectId, ShapeHint),
    Continue { is_first: bool },
    Closed,
}
impl<'a> Parser<'a> {
    #[inline]
    fn record_array_source(&mut self, owner: ObjectId, index: u32, value: Value, start: usize) {
        if self.sources.is_none() || value.is_object() {
            return;
        }
        self.record_array_source_slow(owner, index, value, start);
    }

    #[cold]
    #[inline(never)]
    fn record_array_source_slow(
        &mut self,
        owner: ObjectId,
        index: u32,
        value: Value,
        start: usize,
    ) {
        let source = self.input[start..self.pos].to_owned();
        if let Some(sources) = self.sources.as_deref_mut() {
            sources.record(owner, index.to_string(), value, source);
        }
    }
    #[inline]
    fn root_value(&mut self, _value: Value) {
        #[cfg(feature = "gc_zeal")]
        self.heap.roots.push(_value);
    }
    #[inline(always)]
    #[rustfmt::skip]
    fn skip_ws(&mut self) {
        if self.bytes.get(self.pos).is_none_or(|&byte| byte > b' ') { return; }
        self.skip_ws_slow();
    }

    #[cold]
    #[inline(never)]
    #[rustfmt::skip]
    fn skip_ws_slow(&mut self) {
        while let Some(&byte) = self.bytes.get(self.pos) {
            if !matches!(byte, b' ' | b'\t' | b'\n' | b'\r') { break; }
            self.pos += 1;
        }
    }
    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }
    #[rustfmt::skip]
    fn parse_document(&mut self) -> Result<Value, JsError> {
        self.skip_ws();
        if self.pos >= self.bytes.len() { return Err(unexpected_token(self.input, self.pos)); }
        let start = self.pos;
        let value = self.parse_value(0)?;
        if !value.is_object() && self.sources.is_some() {
            let source = self.input[start..self.pos].to_owned();
            if let Some(sources) = self.sources.as_deref_mut() {
                sources.root = Some((value, source));
            }
        }
        self.skip_ws();
        if self.pos != self.bytes.len() {
            let message = "Unexpected non-whitespace character after JSON";
            return Err(fault(self.input, message, self.pos));
        }
        Ok(value)
    }
    #[rustfmt::skip]
    fn parse_value(&mut self, depth: usize) -> Result<Value, JsError> {
        let byte = self.peek().ok_or_else(|| unexpected_token(self.input, self.pos))?;
        match byte {
            b'{' => self.parse_object_hint(depth + 1, ShapeHint::NONE).map(|(v, _)| v),
            b'[' => self.parse_array(depth + 1),
            b'"' => self.parse_string_value(),
            b't' => self.expect_literal(b"true", Value::TRUE),
            b'f' => self.expect_literal(b"false", Value::FALSE),
            b'n' => self.expect_literal(b"null", Value::NULL),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(unexpected_token(self.input, self.pos)),
        }
    }
    fn expect_literal(&mut self, literal: &[u8], value: Value) -> Result<Value, JsError> {
        let rest = self.bytes.get(self.pos..).unwrap_or_default();
        if rest.starts_with(literal) {
            self.pos += literal.len();
            Ok(value)
        } else {
            let same = rest.iter().zip(literal).take_while(|(a, b)| a == b);
            Err(unexpected_token(self.input, self.pos + same.count()))
        }
    }
    #[rustfmt::skip]
    fn parse_string_parts(&mut self) -> Result<ParsedStr<'a>, JsError> {
        let start = self.pos + 1;
        let mut at = start + scan_ascii_stop::<true>(&self.bytes[start..]);
        if self.bytes.get(at) == Some(&b'"') {
            self.pos = at + 1;
            return Ok(ParsedStr::Ascii(&self.input[start..at]));
        }
        if matches!(self.bytes.get(at), Some(&byte) if byte >= 0x80) {
            at += scan_ascii_stop::<false>(&self.bytes[at..]);
        }
        match self.bytes.get(at) {
            None => return Err(fault(self.input, "Unterminated string", at)),
            Some(b'"') => {
                self.pos = at + 1;
                return Ok(ParsedStr::Plain(&self.input[start..at]));
            }
            Some(b'\\') => {}
            Some(_) => {
                return Err(fault(self.input, "Bad control character in string literal", at));
            }
        }
        let mut units = Vec::new();
        push_utf8_units(&self.input[start..at], &mut units);
        self.pos = at;
        loop {
            let byte = self.bytes.get(self.pos).copied()
                .ok_or_else(|| fault(self.input, "Unterminated string", self.pos))?;
            match byte {
                b'"' => { self.pos += 1; return Ok(ParsedStr::Units(units)); }
                b'\\' => self.decode_escape(&mut units)?,
                0..=0x1F => return Err(fault(
                    self.input, "Bad control character in string literal", self.pos)),
                _ => {
                    let run = scan_ascii_stop::<false>(&self.bytes[self.pos..]);
                    push_utf8_units(&self.input[self.pos..self.pos + run], &mut units);
                    self.pos += run;
                }
            }
        }
    }
    #[rustfmt::skip]
    fn decode_escape(&mut self, units: &mut Vec<u16>) -> Result<(), JsError> {
        self.pos += 1;
        let escape = self.peek().ok_or_else(|| unexpected_token(self.input, self.pos))?;
        if escape != b'u' {
            let value = simple_escape(escape)
                .ok_or_else(|| fault(self.input, "Bad escaped character", self.pos))?;
            self.pos += 1;
            units.push(value);
            return Ok(());
        }
        let mut value = 0u16;
        for _ in 0..4 {
            self.pos += 1;
            let nibble = self.peek().and_then(hex_value)
                .ok_or_else(|| fault(self.input, "Bad Unicode escape", self.pos))?;
            value = value * 16 + nibble;
        }
        self.pos += 1;
        units.push(value);
        Ok(())
    }
    fn parse_string_value(&mut self) -> Result<Value, JsError> {
        let id = match self.parse_string_parts()? {
            ParsedStr::Ascii(text) => self.heap.strings.intern_ascii(text),
            ParsedStr::Plain(text) => self.heap.strings.intern_name(text),
            ParsedStr::Units(units) => self.heap.strings.intern_utf16(&units),
        };
        Ok(Value::from_string(id))
    }
    fn parse_key_atom(&mut self) -> Result<Atom, JsError> {
        let atom = match self.parse_string_parts()? {
            ParsedStr::Ascii(text) | ParsedStr::Plain(text) => self.atoms.intern(text),
            ParsedStr::Units(units) => {
                let text = crate::names::from_units(&units);
                self.atoms.intern(&text)
            }
        };
        Ok(atom)
    }
    #[rustfmt::skip]
    fn parse_number(&mut self) -> Result<Value, JsError> {
        let (start, bytes) = (self.pos, self.bytes);
        let mut pos = start;
        let negative = bytes.get(pos) == Some(&b'-');
        if negative { pos += 1; }
        let Some(&first) = bytes.get(pos) else {
            return Err(fault(self.input, "No number after minus sign", pos));
        };
        if first == b'0' {
            pos += 1;
            return match bytes.get(pos) {
                Some(b'0'..=b'9') => Err(fault(self.input, "Unexpected number", pos)),
                Some(b'.' | b'e' | b'E') => self.parse_float(start, pos),
                _ => {
                    self.pos = pos;
                    Ok(if negative { Value::from_f64(-0.0) } else { Value::ZERO })
                }
            };
        }
        if !matches!(first, b'1'..=b'9') {
            return Err(fault(self.input, "No number after minus sign", pos));
        }
        let (mut acc, mut digits) = (u64::from(first - b'0'), 1u32);
        pos += 1;
        while let Some(&byte) = bytes.get(pos) {
            let digit = byte.wrapping_sub(b'0');
            if digit > 9 { break; }
            if digits < 10 { acc = acc * 10 + u64::from(digit); }
            digits = digits.saturating_add(1);
            pos += 1;
        }
        if matches!(bytes.get(pos), Some(b'.' | b'e' | b'E')) || digits > 10 {
            return self.parse_float(start, pos);
        }
        let limit = i32::MAX as u64 + u64::from(negative);
        if acc <= limit {
            self.pos = pos;
            let value = if negative { 0u32.wrapping_sub(acc as u32) as i32 } else { acc as i32 };
            return Ok(Value::from_i32(value));
        }
        self.parse_float(start, pos)
    }

    #[inline(never)]
    #[rustfmt::skip]
    fn parse_float(&mut self, start: usize, mut pos: usize) -> Result<Value, JsError> {
        let bytes = self.bytes;
        if bytes.get(pos) == Some(&b'.') {
            pos += 1;
            if !matches!(bytes.get(pos), Some(b'0'..=b'9')) {
                return Err(fault(self.input, "Unterminated fractional number", pos));
            }
            while matches!(bytes.get(pos), Some(b'0'..=b'9')) { pos += 1; }
        }
        if matches!(bytes.get(pos), Some(b'e' | b'E')) {
            pos += 1;
            if matches!(bytes.get(pos), Some(b'+' | b'-')) { pos += 1; }
            if !matches!(bytes.get(pos), Some(b'0'..=b'9')) {
                return Err(fault(self.input, "Exponent part is missing a number", pos));
            }
            while matches!(bytes.get(pos), Some(b'0'..=b'9')) { pos += 1; }
        }
        self.pos = pos;
        let text = &self.input[start..pos];
        fast_float2::parse::<f64, _>(text)
            .or_else(|_| text.parse::<f64>())
            .map(Value::from_number)
            .map_err(|_| fault(self.input, "No number after minus sign", start))
    }
    fn alloc_object(&mut self, class: SlabClass, compound: bool) -> ObjectId {
        let (kind, shape, proto) = if compound {
            (ObjectKind::Array, ShapeId::DENSE_ARRAY, self.proto_arr)
        } else {
            (ObjectKind::Ordinary, ShapeId::EMPTY, self.proto_obj)
        };
        let mut header = ObjHeader::new(kind);
        header.shape = shape;
        header.proto = proto;
        let id = self.heap.alloc_object(class, header);
        self.root_value(Value::from_object(id));
        id
    }
    #[rustfmt::skip]
    fn parse_object_hint(
        &mut self, depth: usize, hint: ShapeHint,
    ) -> Result<(Value, ShapeHint), JsError> {
        if depth > MAX_JSON_DEPTH { return Err(fault(self.input, "Too much nesting", self.pos)); }
        self.pos += 1;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            let id = self.alloc_object(SlabClass::Class0, false);
            return Ok((Value::from_object(id), ShapeHint::NONE));
        }
        self.objects_seen = self.objects_seen.saturating_add(1);
        let (base, src_base) = (self.entries.len(), self.entry_sources.len());
        let mut is_first = true;
        if self.sources.is_none() && hint.slot != NO_HINT {
            match self.try_cached_keys(depth, base, hint.slot, hint.shape, 0)? {
                CacheOutcome::Hit(id, next) => return Ok((Value::from_object(id), next)),
                CacheOutcome::Closed => return Ok(self.finish_object(base, src_base)),
                CacheOutcome::Continue { is_first: first } => is_first = first,
            }
        }
        if let Some((id, next)) = self.parse_object_entries(depth, base, is_first)? {
            return Ok((Value::from_object(id), next));
        }
        Ok(self.finish_object(base, src_base))
    }
    #[rustfmt::skip]
    fn parse_object_entries(
        &mut self, depth: usize, base: usize, is_first: bool,
    ) -> Result<Option<(ObjectId, ShapeHint)>, JsError> {
        let (mut is_first, mut first_entry) = (is_first, is_first);
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                let what = if is_first { "Expected property name or '}'" } else {
                    "Expected double-quoted property name"
                };
                return Err(fault(self.input, what, self.pos));
            }
            is_first = false;
            let atom = self.parse_key_atom()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(fault(self.input, "Expected ':' after property name", self.pos));
            }
            self.pos += 1;
            self.skip_ws();
            let start = self.pos;
            let value = self.parse_value(depth)?;
            if self.sources.is_some() && !value.is_object() { self.push_entry_source(base, start); }
            self.root_value(value);
            self.entries.push((atom, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    if first_entry && self.sources.is_none()
                        && let Some(done) = self.try_after_first(depth, base, atom)? {
                        return Ok(Some(done));
                    }
                    first_entry = false;
                }
                Some(b'}') => { self.pos += 1; return Ok(None); }
                _ => return Err(fault(
                    self.input, "Expected ',' or '}' after property value", self.pos)),
            }
        }
    }
    #[cold]
    #[inline(never)]
    #[rustfmt::skip]
    fn push_entry_source(&mut self, base: usize, start: usize) {
        let rel = self.entries.len() - base;
        let source = self.input[start..self.pos].to_owned();
        self.entry_sources.push((rel, source));
    }
    #[rustfmt::skip]
    fn try_after_first(
        &mut self, depth: usize, base: usize, first: Atom,
    ) -> Result<Option<(ObjectId, ShapeHint)>, JsError> {
        self.skip_ws();
        let Some(cache) = self.shape_cache.as_deref() else { return Ok(None); };
        let Some((slot_idx, shape)) =
            cache.lookup_after_first(first, self.atoms, self.bytes, self.pos)
        else {
            return Ok(None);
        };
        match self.try_cached_keys(depth, base, slot_idx, shape, 1)? {
            CacheOutcome::Hit(id, hint) => Ok(Some((id, hint))),
            CacheOutcome::Closed => {
                let (value, hint) = self.finish_object(base, self.entry_sources.len());
                Ok(value.as_object().map(|id| (id, hint)))
            }
            CacheOutcome::Continue { .. } => Ok(None),
        }
    }
    #[rustfmt::skip]
    fn try_cached_keys(
        &mut self, depth: usize, base: usize, slot_idx: u8, expected: ShapeId, start_idx: usize,
    ) -> Result<CacheOutcome, JsError> {
        let header = self.shape_cache.as_deref()
            .and_then(|cache| cache.header_of(slot_idx, expected));
        let Some((count, class)) = header else {
            return Ok(CacheOutcome::Continue { is_first: start_idx == 0 });
        };
        for idx in start_idx..count {
            self.skip_ws();
            let atom = self.shape_cache.as_deref()
                .and_then(|cache| cache.atom_at(slot_idx, expected, idx));
            let Some(atom) = atom else {
                return Ok(CacheOutcome::Continue { is_first: idx == 0 });
            };
            let Some(after) = shape_cache::key_matches_at(self.atoms, atom, self.bytes, self.pos)
            else {
                return Ok(CacheOutcome::Continue { is_first: idx == 0 });
            };
            self.pos = after;
            if self.peek() == Some(b':') {
                self.pos += 1;
            } else {
                self.skip_ws();
                if self.peek() != Some(b':') {
                    return Err(fault(self.input, "Expected ':' after property name", self.pos));
                }
                self.pos += 1;
            }
            self.skip_ws();
            let value = self.parse_value(depth)?;
            self.root_value(value);
            self.entries.push((atom, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    if idx + 1 == count { return Ok(CacheOutcome::Continue { is_first: false }); }
                }
                Some(b'}') => {
                    self.pos += 1;
                    if idx + 1 == count {
                        let id = self.finish_cached_object(base, count, class, expected);
                        return Ok(CacheOutcome::Hit(id, ShapeHint::new(expected, slot_idx)));
                    }
                    return Ok(CacheOutcome::Closed);
                }
                _ => return Err(fault(
                    self.input, "Expected ',' or '}' after property value", self.pos)),
            }
        }
        Ok(CacheOutcome::Continue { is_first: start_idx == 0 })
    }
    #[rustfmt::skip]
    fn finish_cached_object(
        &mut self, base: usize, count: usize, class: SlabClass, shape: ShapeId,
    ) -> ObjectId {
        let mut header = ObjHeader::new(ObjectKind::Ordinary);
        header.shape = shape;
        header.proto = self.proto_obj;
        let id = self.heap.alloc_object(class, header);
        self.root_value(Value::from_object(id));
        for index in 0..count {
            let value = self.entries[base + index].1;
            self.heap.set_inline_value(id, index as u8, value);
        }
        self.entries.truncate(base);
        id
    }
    #[rustfmt::skip]
    fn finish_object(&mut self, base: usize, src_base: usize) -> (Value, ShapeHint) {
        let members = self.entries.len() - base;
        if members > usize::from(MAX_SHAPE_PROPS) {
            let id = self.finish_dict_object(base, src_base);
            self.entries.truncate(base);
            return (Value::from_object(id), ShapeHint::NONE);
        }
        let class = SlabClass::for_prop_count(members as u16);
        let id = self.alloc_object(class, false);
        let (cap, mut shape, mut prop_count, mut outside_reserved) =
            (usize::from(class.inline_slots()), ShapeId::EMPTY, 0u16, false);
        for index in base..self.entries.len() {
            let (atom, value) = self.entries[index];
            let offset = self.transition_or_lookup(&mut shape, &mut prop_count, atom);
            if usize::from(offset) < cap {
                self.heap.set_inline_value(id, offset as u8, value);
            } else {
                let slot = usize::from(offset) - cap;
                if !outside_reserved {
                    let count = members.saturating_sub(cap).max(slot + 1);
                    outside_reserved = self.heap.reserve_outside(id, count).is_some();
                }
                if outside_reserved { self.heap.set_outside_value(id, slot as u32, value); }
            }
        }
        self.heap.set_shape(id, shape);
        if src_base < self.entry_sources.len() { self.flush_object_sources(base, src_base, id); }
        let hint = if self.sources.is_none() && self.objects_seen >= 2
            && members <= shape_cache::MAX_CACHED_PROPS && usize::from(prop_count) == members {
            self.record_cached_shape(base, members, shape, class)
        } else {
            ShapeHint::NONE
        };
        self.entries.truncate(base);
        (Value::from_object(id), hint)
    }
    #[rustfmt::skip]
    fn record_cached_shape(
        &mut self, base: usize, members: usize, shape: ShapeId, class: SlabClass,
    ) -> ShapeHint {
        let Self { shape_cache, entries, atoms, .. } = self;
        let entries_slice = &entries[base..base + members];
        let atoms_ref: &AtomTable = atoms;
        let cache = shape_cache.get_or_insert_with(|| Box::new(ShapeCache::new()));
        cache.record(shape, class, entries_slice, atoms_ref)
    }
    #[inline]
    #[rustfmt::skip]
    fn transition_or_lookup(
        &mut self, shape: &mut ShapeId, prop_count: &mut u16, atom: Atom,
    ) -> u16 {
        if *prop_count > 0 && let Some(slot) = self.heap.shapes.lookup(*shape, atom) {
            return slot.offset;
        }
        let offset = *prop_count;
        *prop_count += 1;
        *shape = self.heap.shapes.transition(*shape, atom, PropertyFlags::DEFAULT);
        debug_assert_eq!(
            self.heap.shapes.shape(*shape).map(|s| s.last_slot().offset), Some(offset));
        offset
    }
    #[cold]
    #[inline(never)]
    #[rustfmt::skip]
    fn flush_object_sources(&mut self, base: usize, src_base: usize, id: ObjectId) {
        let Self { entries, entry_sources, atoms, sources, .. } = self;
        let Some(sources) = sources.as_deref_mut() else {
            entry_sources.truncate(src_base);
            return;
        };
        for (rel, source) in entry_sources.drain(src_base..) {
            let Some(&(atom, value)) = entries.get(base + rel) else { continue; };
            let key = atoms.resolve(atom).unwrap_or("").to_owned();
            sources.record(id, key, value, source);
        }
    }
    #[cold]
    #[inline(never)]
    #[rustfmt::skip]
    fn finish_dict_object(&mut self, base: usize, src_base: usize) -> ObjectId {
        let id = self.alloc_object(SlabClass::Class0, false);
        let dict_raw = self.heap.alloc_dict(DictObject::new()).raw();
        let mut header = self.heap.header(id);
        header.shape = ShapeId::DICT;
        header.aux = dict_raw;
        self.heap.set_header(id, &header);
        for index in base..self.entries.len() {
            let (atom, value) = self.entries[index];
            if let Some(mut dict) = self.heap.dicts.get_raw_mut(dict_raw) {
                dict.insert(atom, PropertyFlags::DEFAULT, value, Value::UNDEFINED);
            }
        }
        if src_base < self.entry_sources.len() { self.flush_object_sources(base, src_base, id); }
        id
    }
    #[rustfmt::skip]
    fn parse_array(&mut self, depth: usize) -> Result<Value, JsError> {
        if depth > MAX_JSON_DEPTH { return Err(fault(self.input, "Too much nesting", self.pos)); }
        self.pos += 1;
        self.skip_ws();
        let id = self.alloc_object(SlabClass::Class0, true);
        if self.peek() == Some(b']') { self.pos += 1; return Ok(Value::from_object(id)); }
        let (base, mut all_i32, mut all_number, mut hint) =
            (self.array_values.len(), true, true, ShapeHint::NONE);
        loop {
            self.skip_ws();
            let index = (self.array_values.len() - base) as u32;
            let start = self.pos;
            let value = if self.peek() == Some(b'{') {
                let (object, next_hint) = self.parse_object_hint(depth + 1, hint)?;
                if next_hint.slot != NO_HINT { hint = next_hint; }
                object
            } else {
                self.parse_value(depth)?
            };
            self.record_array_source(id, index, value, start);
            self.root_value(value);
            all_i32 &= value.is_i32();
            all_number &= value.is_number();
            self.array_values.push(value);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        return Err(unexpected_token(self.input, self.pos));
                    }
                }
                Some(b']') => { self.pos += 1; break; }
                _ => return Err(fault(
                    self.input, "Expected ',' or ']' after array element", self.pos)),
            }
        }
        let packed = pack_array(&self.array_values[base..], all_i32, all_number);
        let elements = self.heap.alloc_elements(packed);
        self.array_values.truncate(base);
        let mut header = self.heap.header(id);
        header.elements = Some(elements);
        self.heap.set_header(id, &header);
        Ok(Value::from_object(id))
    }
}
#[rustfmt::skip]
fn pack_array(values: &[Value], all_i32: bool, all_number: bool) -> ElementsKind {
    if all_i32 {
        ElementsKind::PackedI32(values.iter().map(|v| v.as_i32_unchecked()).collect())
    } else if all_number {
        ElementsKind::PackedF64(values.iter().map(|v| v.as_f64().unwrap_or(f64::NAN)).collect())
    } else {
        ElementsKind::PackedValues(values.to_vec())
    }
}
/// Parses JSON directly into `heap` without an intermediate syntax tree. The text can have lone
/// surrogates, written as [`crate::names`] says.
#[rustfmt::skip]
pub fn json_parse_into_heap(
    input: &str, heap: &mut Heap, atoms: &mut AtomTable,
    proto_obj: Option<ObjectId>, proto_arr: Option<ObjectId>,
) -> Result<Value, JsError> {
    parse_impl(input, heap, atoms, proto_obj, proto_arr, None)
}
/// Parses JSON and records source text for every primitive value.
#[rustfmt::skip]
pub fn json_parse_into_heap_with_sources(
    input: &str, heap: &mut Heap, atoms: &mut AtomTable,
    proto_obj: Option<ObjectId>, proto_arr: Option<ObjectId>,
) -> Result<(Value, JsonSources), JsError> {
    let mut sources = JsonSources::default();
    let value = parse_impl(input, heap, atoms, proto_obj, proto_arr, Some(&mut sources))?;
    Ok((value, sources))
}

#[rustfmt::skip]
pub(crate) fn json_parse_string(
    id: StringId, heap: &mut Heap, atoms: &mut AtomTable,
    proto_obj: Option<ObjectId>, proto_arr: Option<ObjectId>,
) -> Result<Value, JsError> {
    parse_string_impl(id, heap, atoms, proto_obj, proto_arr, None)
}

#[rustfmt::skip]
pub(crate) fn json_parse_string_with_sources(
    id: StringId, heap: &mut Heap, atoms: &mut AtomTable,
    proto_obj: Option<ObjectId>, proto_arr: Option<ObjectId>,
) -> Result<(Value, JsonSources), JsError> {
    let mut sources = JsonSources::default();
    let value = parse_string_impl(id, heap, atoms, proto_obj, proto_arr, Some(&mut sources))?;
    Ok((value, sources))
}

#[rustfmt::skip]
fn parse_string_impl(
    id: StringId, heap: &mut Heap, atoms: &mut AtomTable,
    proto_obj: Option<ObjectId>, proto_arr: Option<ObjectId>,
    sources: Option<&mut JsonSources>,
) -> Result<Value, JsError> {
    let base = heap.roots.push_frame();
    heap.roots.push(Value::from_string(id));
    let taken = heap.strings.take_parse_text(id);
    let result = parse_impl(taken.as_str(), heap, atoms, proto_obj, proto_arr, sources);
    heap.strings.restore_parse_text(taken);
    heap.roots.pop_frame(base);
    result
}

#[rustfmt::skip]
fn parse_impl(
    input: &str, heap: &mut Heap, atoms: &mut AtomTable,
    proto_obj: Option<ObjectId>, proto_arr: Option<ObjectId>,
    sources: Option<&mut JsonSources>,
) -> Result<Value, JsError> {
    let base = heap.roots.push_frame();
    let mut parser = Parser {
        input, bytes: input.as_bytes(), pos: 0, heap, atoms, proto_obj, proto_arr, sources,
        entries: SmallVec::new(), entry_sources: Vec::new(), array_values: SmallVec::new(),
        shape_cache: None, objects_seen: 0,
    };
    let result = parser.parse_document();
    parser.heap.roots.pop_frame(base);
    result
}
#[rustfmt::skip]
struct Validator<'a> { input: &'a str, bytes: &'a [u8], pos: usize }
#[rustfmt::skip]
impl<'a> Validator<'a> {
    #[inline]
    fn peek(&self) -> Option<u8> { self.bytes.get(self.pos).copied() }
    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) { self.pos += 1; }
    }
    fn validate_escape(&mut self) -> Result<(), JsError> {
        self.pos += 1;
        let escape = self.peek().ok_or_else(|| unexpected_token(self.input, self.pos))?;
        if escape != b'u' {
            if simple_escape(escape).is_none() { return Err(fault(self.input, "Bad escaped character", self.pos)); }
            self.pos += 1;
            return Ok(());
        }
        for _ in 0..4 {
            self.pos += 1;
            if self.peek().and_then(hex_value).is_none() { return Err(fault(self.input, "Bad Unicode escape", self.pos)); }
        }
        self.pos += 1;
        Ok(())
    }
    fn validate_string(&mut self) -> Result<(), JsError> {
        let start = self.pos + 1;
        let at = start + scan_ascii_stop::<false>(&self.bytes[start..]);
        match self.bytes.get(at) {
            None => return Err(fault(self.input, "Unterminated string", at)),
            Some(b'"') => { self.pos = at + 1; return Ok(()); }
            Some(b'\\') => self.pos = at,
            Some(_) => return Err(fault(self.input, "Bad control character in string literal", at)),
        }
        loop {
            match self.peek() {
                None => return Err(fault(self.input, "Unterminated string", self.pos)),
                Some(b'"') => { self.pos += 1; return Ok(()); }
                Some(b'\\') => self.validate_escape()?,
                Some(0..=0x1F) => return Err(fault(self.input, "Bad control character in string literal", self.pos)),
                Some(_) => { let run = scan_ascii_stop::<false>(&self.bytes[self.pos..]); self.pos += run; }
            }
        }
    }
    fn validate_literal(&mut self, literal: &[u8]) -> Result<(), JsError> {
        let rest = self.bytes.get(self.pos..).unwrap_or_default();
        if rest.starts_with(literal) { self.pos += literal.len(); return Ok(()); }
        let same = rest.iter().zip(literal).take_while(|(a, b)| a == b);
        Err(unexpected_token(self.input, self.pos + same.count()))
    }
    fn validate_value(&mut self) -> Result<(), JsError> {
        let byte = self.peek().ok_or_else(|| unexpected_token(self.input, self.pos))?;
        match byte {
            b'{' | b'[' => Err(JsError::new(ErrorKind::SyntaxError, "JSON.rawJSON requires a primitive value")),
            b'"' => self.validate_string(),
            b't' => self.validate_literal(b"true"),
            b'f' => self.validate_literal(b"false"),
            b'n' => self.validate_literal(b"null"),
            b'-' | b'0'..=b'9' => { self.pos = scan_number(self.input, self.bytes, self.pos)?; Ok(()) }
            _ => Err(unexpected_token(self.input, self.pos)),
        }
    }
}
/// Checks that `input` is one JSON primitive with no leading or trailing whitespace.
#[rustfmt::skip]
pub(crate) fn validate_json_primitive(input: &str) -> Result<(), JsError> {
    let trimmed = input.trim_matches(|character| matches!(character, ' ' | '\t' | '\n' | '\r'));
    if input.is_empty() || trimmed != input { return Err(JsError::new(ErrorKind::SyntaxError, "invalid JSON.rawJSON text")); }
    let bytes = input.as_bytes();
    if matches!(bytes[0], b'{' | b'[') { return Err(JsError::new(ErrorKind::SyntaxError, "JSON.rawJSON requires a primitive value")); }
    let mut validator = Validator { input, bytes, pos: 0 };
    validator.validate_value()?;
    validator.skip_ws();
    if validator.pos != bytes.len() {
        return Err(fault(input, "Unexpected non-whitespace character after JSON", validator.pos));
    }
    Ok(())
}
struct Ctx<'a> {
    heap: &'a Heap,
    atoms: &'a AtomTable,
}
pub(crate) fn is_callable(header: &ObjHeader) -> bool {
    header.flags & FLAG_CALLABLE != 0
        || matches!(
            header.kind,
            ObjectKind::Closure | ObjectKind::NativeFn | ObjectKind::BoundFn
        )
}

#[cfg(test)]
mod tests {
    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn reviver_sources_and_shared_stringify_stay_correct() {
        assert_eq!(
            eval(
                "var log=[]; JSON.parse('{\"a\":1,\"a\":2}', function(k,v,c){ log.push(k+':'+String(c && c.source)); return v }); log.join(',')"
            ),
            "a:2,:undefined"
        );
        assert_eq!(
            eval(
                "var log=[]; JSON.parse('42', function(k,v,c){ log.push((k||'root')+':'+c.source); return v }); log.join(',')"
            ),
            "root:42"
        );
        assert_eq!(
            eval(
                "var log=[]; JSON.parse('{\"a\":1}', function(k,v,c){ log.push((k||'root')+':'+String(c && c.source)); return v }); log.join(',')"
            ),
            "a:1,root:undefined"
        );
        assert_eq!(
            eval(
                "var shared={x:1}; var a=[]; for(var i=0;i<100;i++) a.push(shared); JSON.stringify(a).length"
            ),
            "801"
        );
        assert_eq!(
            crate::eval_fresh("var o={}; o.self=o; JSON.stringify(o)")
                .expect_err("cycle")
                .kind,
            crate::error::ErrorKind::TypeError
        );
    }
}

#[cfg(test)]
#[path = "json_parse_tests.rs"]
mod parse_tests;
