// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Direct-to-heap JSON parsing and SWAR/SIMD-escaped JSON serialization.
use crate::atom::{Atom, AtomTable};
use crate::error::{ErrorKind, JsError};

use super::json_errors::{fault, unexpected_token};
use crate::heap::{ElementsKind, FLAG_CALLABLE, Heap, ObjHeader, ObjectKind, SlabClass};
use crate::shape::{DictObject, MAX_SHAPE_PROPS, PropertyFlags};
use crate::string::StringKind;
use crate::value::{ObjectId, ShapeId, StringId, Value};
#[path = "json_members.rs"]
mod members;
pub(crate) use members::{needs_lookup, read_plain_property};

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
}
impl<'a> Parser<'a> {
    fn record_source(&mut self, owner: ObjectId, key: String, value: Value, start: usize) {
        if value.is_object() || self.sources.is_none() {
            return;
        }
        let source = self.input[start..self.pos].to_owned();
        if let Some(sources) = self.sources.as_deref_mut() {
            sources.record(owner, key, value, source);
        }
    }
    #[inline]
    fn root_value(&mut self, _value: Value) {
        #[cfg(feature = "gc_zeal")]
        self.heap.roots.push(_value);
    }
    fn skip_ws(&mut self) {
        while let Some(&byte) = self.bytes.get(self.pos) {
            if !matches!(byte, b' ' | b'\t' | b'\n' | b'\r') {
                break;
            }
            self.pos += 1;
        }
    }
    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }
    fn parse_document(&mut self) -> Result<Value, JsError> {
        self.skip_ws();
        if self.pos >= self.bytes.len() {
            return Err(unexpected_token(self.input, self.pos));
        }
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
            return Err(fault(
                self.input,
                "Unexpected non-whitespace character after JSON",
                self.pos,
            ));
        }
        Ok(value)
    }
    fn parse_value(&mut self, depth: usize) -> Result<Value, JsError> {
        let byte = self
            .peek()
            .ok_or_else(|| unexpected_token(self.input, self.pos))?;
        match byte {
            b'{' => self.parse_object(depth + 1),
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
    fn parse_string_parts(&mut self) -> Result<ParsedStr<'a>, JsError> {
        let start = self.pos + 1;
        let at = start + scan_ascii_stop::<false>(&self.bytes[start..]);
        match self.bytes.get(at) {
            None => return Err(fault(self.input, "Unterminated string", at)),
            Some(b'"') => {
                self.pos = at + 1;
                return Ok(ParsedStr::Plain(&self.input[start..at]));
            }
            Some(b'\\') => {}
            Some(_) => {
                return Err(fault(
                    self.input,
                    "Bad control character in string literal",
                    at,
                ));
            }
        }
        let mut units = Vec::new();
        push_utf8_units(&self.input[start..at], &mut units);
        self.pos = at;
        loop {
            let byte = self
                .bytes
                .get(self.pos)
                .copied()
                .ok_or_else(|| fault(self.input, "Unterminated string", self.pos))?;
            match byte {
                b'"' => {
                    self.pos += 1;
                    return Ok(ParsedStr::Units(units));
                }
                b'\\' => self.decode_escape(&mut units)?,
                0..=0x1F => {
                    return Err(fault(
                        self.input,
                        "Bad control character in string literal",
                        self.pos,
                    ));
                }
                _ => {
                    let run = scan_ascii_stop::<false>(&self.bytes[self.pos..]);
                    push_utf8_units(&self.input[self.pos..self.pos + run], &mut units);
                    self.pos += run;
                }
            }
        }
    }
    fn decode_escape(&mut self, units: &mut Vec<u16>) -> Result<(), JsError> {
        self.pos += 1;
        let escape = self
            .peek()
            .ok_or_else(|| unexpected_token(self.input, self.pos))?;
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
            let nibble = self
                .peek()
                .and_then(hex_value)
                .ok_or_else(|| fault(self.input, "Bad Unicode escape", self.pos))?;
            value = value * 16 + nibble;
        }
        self.pos += 1;
        units.push(value);
        Ok(())
    }
    fn parse_string_value(&mut self) -> Result<Value, JsError> {
        let id = match self.parse_string_parts()? {
            ParsedStr::Plain(text) if text.is_ascii() => self.heap.alloc_latin1(text.as_bytes()),
            ParsedStr::Plain(text) => self.heap.strings.intern_name(text),
            ParsedStr::Units(units) => self.heap.strings.intern_utf16(&units),
        };
        Ok(Value::from_string(id))
    }
    fn parse_key_atom(&mut self) -> Result<Atom, JsError> {
        let atom = match self.parse_string_parts()? {
            ParsedStr::Plain(text) => self.atoms.intern(text),
            ParsedStr::Units(units) => {
                let text = crate::names::from_units(&units);
                self.atoms.intern(&text)
            }
        };
        Ok(atom)
    }
    fn parse_number(&mut self) -> Result<Value, JsError> {
        let start = self.pos;
        self.pos = scan_number(self.input, self.bytes, start)?;
        let text = &self.input[start..self.pos];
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
    fn parse_object(&mut self, depth: usize) -> Result<Value, JsError> {
        if depth > MAX_JSON_DEPTH { return Err(fault(self.input, "Too much nesting", self.pos)); }
        self.pos += 1;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Value::from_object(self.alloc_object(SlabClass::Class0, false)));
        }
        let mut entries: Vec<(Atom, Value, Option<String>)> = Vec::new();
        let mut is_first = true;
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                let what = if is_first { "Expected property name or '}'" } else { "Expected double-quoted property name" };
                return Err(fault(self.input, what, self.pos));
            }
            is_first = false;
            let atom = self.parse_key_atom()?;
            self.skip_ws();
            if self.peek() != Some(b':') { return Err(fault(self.input, "Expected ':' after property name", self.pos)); }
            self.pos += 1;
            self.skip_ws();
            let start = self.pos;
            let value = self.parse_value(depth)?;
            let source = if self.sources.is_some() && !value.is_object() {
                Some(self.input[start..self.pos].to_owned())
            } else {
                None
            };
            self.root_value(value);
            entries.push((atom, value, source));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => { self.pos += 1; break; }
                _ => return Err(fault(self.input, "Expected ',' or '}' after property value", self.pos)),
            }
        }
        let members = entries.len();
        let use_dict = members > usize::from(MAX_SHAPE_PROPS);
        let (class, shape0) = if use_dict {
            (SlabClass::Class0, ShapeId::DICT)
        } else {
            (SlabClass::for_prop_count(members as u16), ShapeId::EMPTY)
        };
        let id = self.alloc_object(class, false);
        let mut header = self.heap.header(id);
        let mut shape = shape0;
        let mut dict_raw = 0u32;
        if use_dict {
            dict_raw = self.heap.alloc_dict(DictObject::new()).raw();
            header.shape = shape0;
            header.aux = dict_raw;
            self.heap.set_header(id, &header);
        }
        for (atom, value, source) in entries {
            if use_dict {
                if let Some(mut dict) = self.heap.dicts.get_raw_mut(dict_raw) {
                    dict.insert(atom, PropertyFlags::DEFAULT, value, Value::UNDEFINED);
                }
            } else {
                self.store_property(id, &mut header, &mut shape, atom, value, members);
            }
            if let Some(source) = source {
                let key = self.atoms.resolve(atom).unwrap_or("").to_owned();
                if let Some(sources) = self.sources.as_deref_mut() {
                    sources.record(id, key, value, source);
                }
            }
        }
        self.heap.set_header(id, &header);
        Ok(Value::from_object(id))
    }
    fn store_property(
        &mut self,
        id: ObjectId,
        header: &mut ObjHeader,
        shape: &mut ShapeId,
        atom: Atom,
        value: Value,
        members: usize,
    ) {
        let heap = &mut *self.heap;
        let offset = match heap.shapes.lookup(*shape, atom) {
            Some(slot) => slot.offset,
            None => {
                let next = heap.shapes.transition(*shape, atom, PropertyFlags::DEFAULT);
                *shape = next;
                header.shape = next;
                heap.shapes.lookup(next, atom).map_or(0, |slot| slot.offset)
            }
        };
        let cap = usize::from(header.inline_cap);
        if usize::from(offset) < cap {
            heap.set_inline(id, offset as u8, value);
        } else {
            let index = usize::from(offset) - cap;
            let count = members.saturating_sub(cap).max(index + 1);
            if let Some(buffer) = heap.reserve_outside(id, count) {
                header.aux = buffer.raw();
                heap.set_outside_value(id, index as u32, value);
            }
        }
        heap.set_header(id, header);
    }
    fn parse_array(&mut self, depth: usize) -> Result<Value, JsError> {
        if depth > MAX_JSON_DEPTH {
            return Err(fault(self.input, "Too much nesting", self.pos));
        }
        self.pos += 1;
        self.skip_ws();
        let id = self.alloc_object(SlabClass::Class0, true);
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Value::from_object(id));
        }
        let mut values = Vec::new();
        loop {
            self.skip_ws();
            let index = values.len() as u32;
            let start = self.pos;
            let value = self.parse_value(depth)?;
            self.record_source(id, index.to_string(), value, start);
            self.root_value(value);
            values.push(value);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        return Err(unexpected_token(self.input, self.pos));
                    }
                }
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                _ => {
                    return Err(fault(
                        self.input,
                        "Expected ',' or ']' after array element",
                        self.pos,
                    ));
                }
            }
        }
        let elements = self.heap.alloc_elements(pack_array(values));
        let mut header = self.heap.header(id);
        header.elements = Some(elements);
        self.heap.set_header(id, &header);
        Ok(Value::from_object(id))
    }
}
fn pack_array(values: Vec<Value>) -> ElementsKind {
    if values.iter().all(|value| value.is_i32()) {
        let packed = values.iter().map(|v| v.as_i32_unchecked()).collect();
        ElementsKind::PackedI32(packed)
    } else if values.iter().all(|value| value.is_number()) {
        let mut packed = Vec::with_capacity(values.len());
        for value in &values {
            packed.push(value.as_f64().unwrap_or(f64::NAN));
        }
        ElementsKind::PackedF64(packed)
    } else {
        ElementsKind::PackedValues(values)
    }
}
/// Parses JSON directly into `heap` without an intermediate syntax tree. The text can have lone
/// surrogates, written as [`crate::names`] says.
pub fn json_parse_into_heap(
    input: &str,
    heap: &mut Heap,
    atoms: &mut AtomTable,
    proto_obj: Option<ObjectId>,
    proto_arr: Option<ObjectId>,
) -> Result<Value, JsError> {
    parse_impl(input, heap, atoms, proto_obj, proto_arr, None)
}
/// Parses JSON and records source text for every primitive value.
pub fn json_parse_into_heap_with_sources(
    input: &str,
    heap: &mut Heap,
    atoms: &mut AtomTable,
    proto_obj: Option<ObjectId>,
    proto_arr: Option<ObjectId>,
) -> Result<(Value, JsonSources), JsError> {
    let mut sources = JsonSources::default();
    let value = parse_impl(input, heap, atoms, proto_obj, proto_arr, Some(&mut sources))?;
    Ok((value, sources))
}
fn parse_impl(
    input: &str,
    heap: &mut Heap,
    atoms: &mut AtomTable,
    proto_obj: Option<ObjectId>,
    proto_arr: Option<ObjectId>,
    sources: Option<&mut JsonSources>,
) -> Result<Value, JsError> {
    let base = heap.roots.push_frame();
    let mut parser = Parser {
        input,
        bytes: input.as_bytes(),
        pos: 0,
        heap,
        atoms,
        proto_obj,
        proto_arr,
        sources,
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
struct Serializer<'a> {
    out: String,
    gap: &'a str,
    stack: Vec<ObjectId>,
    layouts: members::Layouts,
}
impl Serializer<'_> {
    fn newline_indent(&mut self, depth: usize) {
        if self.gap.is_empty() {
            return;
        }
        self.out.push('\n');
        for _ in 0..depth {
            self.out.push_str(self.gap);
        }
    }
    fn write_member_separator(&mut self, first: bool, depth: usize) {
        if !first {
            self.out.push(',');
        }
        self.newline_indent(depth + 1);
    }
    fn write_value(&mut self, value: Value, ctx: &Ctx<'_>, depth: usize) -> Result<bool, JsError> {
        super::check_json_depth(depth)?;
        if value.is_undefined() || value.is_symbol() {
            return Ok(false);
        }
        if value.is_null() {
            self.out.push_str("null");
            return Ok(true);
        }
        if value.is_bool() {
            let text = ["false", "true"][usize::from(value == Value::TRUE)];
            self.out.push_str(text);
            return Ok(true);
        }
        if value.is_i32() {
            push_i32(&mut self.out, value.as_i32_unchecked());
            return Ok(true);
        }
        if value.is_f64() {
            push_f64(&mut self.out, value.as_f64_unchecked());
            return Ok(true);
        }
        if let Some(id) = value.as_string() {
            self.write_string(id, ctx.heap);
            return Ok(true);
        }
        if value.is_bigint() {
            return Err(type_error("Do not know how to serialize a BigInt"));
        }
        match value.as_object() {
            Some(id) => self.write_object(id, ctx, depth),
            None => Ok(false),
        }
    }
    fn write_object(&mut self, id: ObjectId, ctx: &Ctx<'_>, depth: usize) -> Result<bool, JsError> {
        super::check_json_depth(depth)?;
        let header = ctx.heap.header(id);
        if is_callable(&header) {
            return Ok(false);
        }
        if self.stack.contains(&id) {
            return Err(type_error("Converting circular structure to JSON"));
        }
        self.stack.push(id);
        let result = if header.kind == ObjectKind::Array || header.shape == ShapeId::DENSE_ARRAY {
            self.write_array(&header, ctx, depth)
        } else {
            self.write_plain_object(id, &header, ctx, depth)
        };
        self.stack.pop();
        result.map(|()| true)
    }
    fn write_array(
        &mut self,
        header: &ObjHeader,
        ctx: &Ctx<'_>,
        depth: usize,
    ) -> Result<(), JsError> {
        let length = header
            .elements
            .map_or(0, |elements| ctx.heap.elements.len(elements));
        self.out.push('[');
        for index in 0..length {
            if index > 0 {
                self.out.push(',');
            }
            self.newline_indent(depth + 1);
            let value = header
                .elements
                .and_then(|elements| ctx.heap.elements.get_elem(elements, index));
            if let Some(value) = value {
                if !self.write_value(value, ctx, depth + 1)? {
                    self.out.push_str("null");
                }
            } else {
                self.out.push_str("null");
            }
        }
        if length > 0 {
            self.newline_indent(depth);
        }
        self.out.push(']');
        Ok(())
    }
    fn write_string(&mut self, id: StringId, heap: &Heap) {
        if !id.is_gc_managed() {
            self.out.push('"');
            if id.0 > 0 && id.0 <= 128 {
                push_ascii_escape(&mut self.out, (id.0 - 1) as u8);
            }
            self.out.push('"');
            return;
        }
        match heap.strings.get(id).map(|data| &data.kind) {
            Some(StringKind::Ascii(text)) => write_latin1_json(&mut self.out, text.as_bytes()),
            Some(StringKind::Latin1(bytes)) => write_latin1_json(&mut self.out, bytes),
            Some(StringKind::Utf16(units)) => write_utf16_json(&mut self.out, units),
            _ => {
                let units = heap.strings.code_units(id);
                write_utf16_json(&mut self.out, &units);
            }
        }
    }
}
pub(crate) fn is_callable(header: &ObjHeader) -> bool {
    header.flags & FLAG_CALLABLE != 0
        || matches!(
            header.kind,
            ObjectKind::Closure | ObjectKind::NativeFn | ObjectKind::BoundFn
        )
}
fn push_i32(out: &mut String, value: i32) {
    use core::fmt::Write as _;
    let _ = write!(out, "{value}");
}
fn push_f64(out: &mut String, value: f64) {
    if !value.is_finite() {
        out.push_str("null");
    } else if value == 0.0 {
        out.push('0');
    } else {
        let mut buffer = ryu_js::Buffer::new();
        out.push_str(buffer.format_finite(value));
    }
}
fn push_control_escape(out: &mut String, byte: u8) {
    match byte {
        0x08 => out.push_str("\\b"),
        0x09 => out.push_str("\\t"),
        0x0A => out.push_str("\\n"),
        0x0C => out.push_str("\\f"),
        0x0D => out.push_str("\\r"),
        _ => {
            out.push_str("\\u00");
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0F)]));
        }
    }
}
fn push_ascii_escape(out: &mut String, byte: u8) {
    match byte {
        b'"' => out.push_str("\\\""),
        b'\\' => out.push_str("\\\\"),
        0..=0x1F => push_control_escape(out, byte),
        _ => out.push(char::from(byte)),
    }
}
fn push_unicode_escape(out: &mut String, unit: u16) {
    out.push_str("\\u");
    for shift in [12, 8, 4, 0] {
        out.push(char::from(HEX[usize::from((unit >> shift) & 0x0F)]));
    }
}
fn write_latin1_json(out: &mut String, bytes: &[u8]) {
    out.push('"');
    let mut index = 0;
    while index < bytes.len() {
        let run = scan_ascii_stop::<true>(&bytes[index..]);
        if run > 0 {
            if let Ok(text) = std::str::from_utf8(&bytes[index..index + run]) {
                out.push_str(text);
            }
            index += run;
        }
        if index >= bytes.len() {
            break;
        }
        let byte = bytes[index];
        match byte {
            b'"' | b'\\' => push_ascii_escape(out, byte),
            0..=0x1F => push_control_escape(out, byte),
            _ => out.push(char::from(byte)),
        }
        index += 1;
    }
    out.push('"');
}
fn write_utf16_json(out: &mut String, units: &[u16]) {
    out.push('"');
    let mut index = 0;
    while index < units.len() {
        let plain = scan_utf16_stop(&units[index..]);
        for &unit in &units[index..index + plain] {
            if let Some(character) = char::from_u32(u32::from(unit)) {
                out.push(character);
            }
        }
        index += plain;
        if index >= units.len() {
            break;
        }
        let unit = units[index];
        if unit == 0x22 || unit == 0x5C {
            push_ascii_escape(out, unit as u8);
            index += 1;
        } else if unit < 0x20 {
            push_control_escape(out, unit as u8);
            index += 1;
        } else {
            index += write_surrogate(out, units, index);
        }
    }
    out.push('"');
}
fn write_surrogate(out: &mut String, units: &[u16], index: usize) -> usize {
    let high = units[index];
    if let Some(&low) = units.get(index + 1)
        && (0xD800..=0xDBFF).contains(&high)
        && (0xDC00..=0xDFFF).contains(&low)
    {
        let scalar = 0x10000 + ((u32::from(high) - 0xD800) << 10) + (u32::from(low) - 0xDC00);
        if let Some(character) = char::from_u32(scalar) {
            out.push(character);
            return 2;
        }
    }
    push_unicode_escape(out, high);
    1
}
fn write_json_key(out: &mut String, key: &str) {
    if key.is_ascii() {
        write_latin1_json(out, key.as_bytes());
    } else {
        write_utf16_json(out, &crate::names::to_units(key));
    }
}
/// Serializes `value` as JSON, returning `None` for top-level omitted values.
pub fn json_stringify_value(
    value: Value,
    heap: &Heap,
    atoms: &AtomTable,
    space: Option<&str>,
) -> Result<Option<String>, JsError> {
    let mut serializer = Serializer {
        out: String::new(),
        gap: space.unwrap_or(""),
        stack: Vec::new(),
        layouts: members::Layouts::default(),
    };
    let ctx = Ctx { heap, atoms };
    let wrote = serializer.write_value(value, &ctx, 0)?;
    Ok(wrote.then_some(serializer.out))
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
