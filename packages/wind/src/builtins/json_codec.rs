// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Direct-to-heap JSON parsing and SWAR/SIMD-escaped JSON serialization.
use memchr::memchr2;
use crate::atom::{Atom, AtomTable};
use crate::error::{ErrorKind, JsError};
use crate::heap::{ElementsKind, FLAG_CALLABLE, Heap, ObjHeader, ObjectKind, SlabClass};
use crate::shape::{DictObject, MAX_SHAPE_PROPS, PropertyFlags};
use crate::string::StringKind;
use crate::value::{ObjectId, ShapeId, StringId, Value};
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
}
impl JsonSources {
    fn record(&mut self, owner: ObjectId, key: String, value: Value, source: String) {
        self.entries
            .push(JsonSource::new(owner, key, value, source));
    }
    #[rustfmt::skip]
    pub fn attach_root(&mut self, owner: ObjectId, key: String) {
        if let Some((value, source)) = self.root.take() {
            self.entries.push(JsonSource::new(owner, key, value, source));
        }
    }
    pub fn find(&self, owner: ObjectId, key: &str) -> Option<&JsonSource> {
        self.entries
            .iter()
            .rev()
            .find(|entry| entry.owner == owner && entry.key == key)
    }
}
const SWAR_H: u64 = 0x8080_8080_8080_8080;
const SWAR_ONES: u64 = 0x0101_0101_0101_0101;
const SWAR16_H: u64 = 0x8000_8000_8000_8000;
const SWAR16_ONES: u64 = 0x0001_0001_0001_0001;
const HEX: &[u8; 16] = b"0123456789abcdef";
#[cold]
#[inline(never)]
fn syntax_error(message: &str, pos: usize) -> JsError {
    JsError::new(ErrorKind::SyntaxError, format!("{message} at {pos}"))
}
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
fn skip_string_raw(bytes: &[u8], start: usize) -> Option<usize> {
    let mut index = start;
    while index < bytes.len() {
        let at = index + memchr2(b'"', b'\\', &bytes[index..])?;
        if bytes[at] == b'"' {
            return Some(at + 1);
        }
        index = at + 2;
    }
    None
}
fn push_utf8_units(text: &str, out: &mut Vec<u16>) {
    for character in text.chars() {
        if (character as u32) <= 0x7F {
            out.push(character as u16);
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
    #[inline]
    fn digit_at(&self) -> bool {
        matches!(self.bytes.get(self.pos), Some(b'0'..=b'9'))
    }
    fn consume_digits(&mut self) {
        while self.digit_at() {
            self.pos += 1;
        }
    }
    fn parse_document(&mut self) -> Result<Value, JsError> {
        self.skip_ws();
        if self.pos >= self.bytes.len() {
            return Err(syntax_error("unexpected end", self.pos));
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
            return Err(syntax_error("unexpected trailing data", self.pos));
        }
        Ok(value)
    }
    fn parse_value(&mut self, depth: usize) -> Result<Value, JsError> {
        let byte = self
            .peek()
            .ok_or_else(|| syntax_error("unexpected end", self.pos))?;
        match byte {
            b'{' => self.parse_object(depth + 1),
            b'[' => self.parse_array(depth + 1),
            b'"' => self.parse_string_value(),
            b't' => self.expect_literal(b"true", Value::TRUE),
            b'f' => self.expect_literal(b"false", Value::FALSE),
            b'n' => self.expect_literal(b"null", Value::NULL),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(syntax_error("unexpected token", self.pos)),
        }
    }
    fn expect_literal(&mut self, literal: &[u8], value: Value) -> Result<Value, JsError> {
        let rest = self.bytes.get(self.pos..).unwrap_or_default();
        if rest.starts_with(literal) {
            self.pos += literal.len();
            Ok(value)
        } else {
            Err(syntax_error("unexpected token", self.pos))
        }
    }
    fn parse_string_parts(&mut self) -> Result<ParsedStr<'a>, JsError> {
        if self.peek() != Some(b'"') {
            return Err(syntax_error("expected string", self.pos));
        }
        let start = self.pos + 1;
        let at = start + scan_ascii_stop::<false>(&self.bytes[start..]);
        match self.bytes.get(at) {
            None => return Err(syntax_error("unterminated string", at)),
            Some(b'"') => {
                self.pos = at + 1;
                return Ok(ParsedStr::Plain(&self.input[start..at]));
            }
            Some(b'\\') => {}
            Some(_) => return Err(syntax_error("bad control character", at)),
        }
        let mut units = Vec::new();
        push_utf8_units(&self.input[start..at], &mut units);
        self.pos = at;
        loop {
            let byte = self
                .bytes
                .get(self.pos)
                .copied()
                .ok_or_else(|| syntax_error("unterminated string", self.pos))?;
            match byte {
                b'"' => {
                    self.pos += 1;
                    return Ok(ParsedStr::Units(units));
                }
                b'\\' => self.decode_escape(&mut units)?,
                0..=0x1F => {
                    return Err(syntax_error("bad control character", self.pos));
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
            .bytes
            .get(self.pos)
            .copied()
            .ok_or_else(|| syntax_error("bad escape", self.pos))?;
        self.pos += 1;
        if escape != b'u' {
            let value =
                simple_escape(escape).ok_or_else(|| syntax_error("bad escape", self.pos))?;
            units.push(value);
            return Ok(());
        }
        let digits = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| syntax_error("bad escape", self.pos))?;
        let mut value = 0u16;
        for &digit in digits {
            let nibble = hex_value(digit).ok_or_else(|| syntax_error("bad escape", self.pos))?;
            value = value * 16 + nibble;
        }
        self.pos += 4;
        units.push(value);
        Ok(())
    }
    fn parse_string_value(&mut self) -> Result<Value, JsError> {
        let id = match self.parse_string_parts()? {
            ParsedStr::Plain(text) if text.is_ascii() => self.heap.alloc_latin1(text.as_bytes()),
            ParsedStr::Plain(text) => self.heap.strings.intern_str(text),
            ParsedStr::Units(units) => self.heap.strings.intern_utf16(&units),
        };
        Ok(Value::from_string(id))
    }
    fn parse_key_atom(&mut self) -> Result<Atom, JsError> {
        let atom = match self.parse_string_parts()? {
            ParsedStr::Plain(text) => self.atoms.intern(text),
            ParsedStr::Units(units) => {
                let text = String::from_utf16_lossy(&units);
                self.atoms.intern(&text)
            }
        };
        Ok(atom)
    }
    fn parse_number(&mut self) -> Result<Value, JsError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        if self.peek() == Some(b'0') {
            self.pos += 1;
            if self.digit_at() {
                return Err(syntax_error("leading zero", self.pos));
            }
        } else if self.digit_at() {
            self.consume_digits();
        } else {
            return Err(syntax_error("bad number", self.pos));
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !self.digit_at() {
                return Err(syntax_error("bad fraction", self.pos));
            }
            self.consume_digits();
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !self.digit_at() {
                return Err(syntax_error("bad exponent", self.pos));
            }
            self.consume_digits();
        }
        let text = &self.input[start..self.pos];
        fast_float2::parse::<f64, _>(text)
            .or_else(|_| text.parse::<f64>())
            .map(Value::from_number)
            .map_err(|_| syntax_error("bad number", start))
    }
    fn count_members(&self, start: usize) -> usize {
        let bytes = self.bytes;
        let (mut index, mut depth, mut count) = (start, 0usize, 1usize);
        while index < bytes.len() {
            match bytes[index] {
                b'"' => index = skip_string_raw(bytes, index + 1).unwrap_or(bytes.len()),
                b'{' | b'[' => {
                    depth += 1;
                    index += 1;
                }
                b'}' | b']' if depth == 0 => break,
                b'}' | b']' => {
                    depth -= 1;
                    index += 1;
                }
                b',' if depth == 0 => {
                    count += 1;
                    index += 1;
                }
                _ => index += 1,
            }
        }
        count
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
    fn parse_object(&mut self, depth: usize) -> Result<Value, JsError> {
        if depth > MAX_JSON_DEPTH {
            return Err(syntax_error("depth exceeded", self.pos));
        }
        self.pos += 1;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Value::from_object(
                self.alloc_object(SlabClass::Class0, false),
            ));
        }
        let members = self.count_members(self.pos);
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
        loop {
            self.skip_ws();
            let atom = self.parse_key_atom()?;
            let source_key = self.atoms.resolve(atom).unwrap_or("").to_owned();
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(syntax_error("expected colon", self.pos));
            }
            self.pos += 1;
            self.skip_ws();
            let start = self.pos;
            let value = self.parse_value(depth)?;
            self.record_source(id, source_key, value, start);
            if use_dict {
                if let Some(dict) = self.heap.dicts.get_raw_mut(dict_raw) {
                    dict.insert(atom, PropertyFlags::DEFAULT, value, Value::UNDEFINED);
                }
            } else {
                self.store_property(id, &mut header, &mut shape, atom, value, members);
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(syntax_error("expected comma or brace", self.pos)),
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
            if header.aux == 0 {
                let length = members.saturating_sub(cap).max(1);
                header.aux = heap.alloc_overflow(vec![Value::UNDEFINED; length]).raw();
            }
            let index = usize::from(offset) - cap;
            if let Some(values) = heap.overflows.get_raw_mut(header.aux)
                && let Some(slot) = values.get_mut(index)
            {
                *slot = value;
            }
        }
        heap.set_header(id, header);
    }
    fn parse_array(&mut self, depth: usize) -> Result<Value, JsError> {
        if depth > MAX_JSON_DEPTH {
            return Err(syntax_error("depth exceeded", self.pos));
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
                        return Err(syntax_error("trailing comma", self.pos));
                    }
                }
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(syntax_error("expected comma or bracket", self.pos)),
            }
        }
        let elements = self.heap.alloc_elements(pack_array(values));
        let mut header = self.heap.header(id);
        header.elements = Some(elements);
        header.aux = self.heap.elements.len(elements);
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
/// Parses JSON directly into `heap` without an intermediate syntax tree.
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
struct Ctx<'a> {
    heap: &'a Heap,
    atoms: &'a AtomTable,
}
struct Serializer<'a> {
    out: String,
    gap: &'a str,
    stack: Vec<ObjectId>,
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
        let dense = header
            .elements
            .map_or(0, |elements| ctx.heap.elements.len(elements)) as usize;
        let length = usize::from(header.aux == 0) * dense + header.aux as usize;
        self.out.push('[');
        for index in 0..length {
            if index > 0 {
                self.out.push(',');
            }
            self.newline_indent(depth + 1);
            let value = header
                .elements
                .and_then(|elements| ctx.heap.elements.get_elem(elements, index as u32));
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
    fn write_plain_object(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        ctx: &Ctx<'_>,
        depth: usize,
    ) -> Result<(), JsError> {
        self.out.push('{');
        let mut first = true;
        if header.shape == ShapeId::DICT {
            self.write_dict_entries(header, ctx, depth, &mut first)?;
        } else {
            self.write_shape_entries(id, header, ctx, depth, &mut first)?;
        }
        if !first {
            self.newline_indent(depth);
        }
        self.out.push('}');
        Ok(())
    }
    fn write_entry(
        &mut self,
        atom: Atom,
        value: Value,
        ctx: &Ctx<'_>,
        depth: usize,
        first: &mut bool,
    ) -> Result<(), JsError> {
        let Some(key) = ctx.atoms.resolve(atom) else {
            return Ok(());
        };
        if value.is_undefined() || value.is_symbol() {
            return Ok(());
        }
        if let Some(id) = value.as_object()
            && is_callable(&ctx.heap.header(id))
        {
            return Ok(());
        }
        self.write_member_separator(*first, depth);
        *first = false;
        write_json_key(&mut self.out, key);
        self.out.push(':');
        if !self.gap.is_empty() {
            self.out.push(' ');
        }
        self.write_value(value, ctx, depth + 1)?;
        Ok(())
    }
    fn write_dict_entries(
        &mut self,
        header: &ObjHeader,
        ctx: &Ctx<'_>,
        depth: usize,
        first: &mut bool,
    ) -> Result<(), JsError> {
        let Some(dict_id) = ctx.heap.dict_of(header) else {
            return Ok(());
        };
        let Some(dict) = ctx.heap.dicts.get_raw(dict_id.raw()) else {
            return Ok(());
        };
        for entry in dict.iter() {
            if !entry.flags.contains(PropertyFlags::ENUMERABLE) || entry.flags.is_accessor() {
                continue;
            }
            self.write_entry(entry.atom, entry.value, ctx, depth, first)?;
        }
        Ok(())
    }
    fn write_shape_entries(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        ctx: &Ctx<'_>,
        depth: usize,
        first: &mut bool,
    ) -> Result<(), JsError> {
        let mut properties = Vec::new();
        let mut cursor = header.shape;
        while cursor.is_dynamic() {
            let Some(shape) = ctx.heap.shapes.shape(cursor) else {
                break;
            };
            let slot = shape.last_slot();
            if slot.flags.contains(PropertyFlags::ENUMERABLE) && !slot.flags.is_accessor() {
                properties.push((shape.last_atom(), slot.offset));
            }
            cursor = shape.parent().unwrap_or(ShapeId::EMPTY);
        }
        properties.reverse();
        for (atom, offset) in properties {
            let value = read_plain_property(ctx.heap, id, header, offset);
            self.write_entry(atom, value, ctx, depth, first)?;
        }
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
            Some(StringKind::Latin1(bytes)) => write_latin1_json(&mut self.out, bytes),
            Some(StringKind::Utf16(units)) => write_utf16_json(&mut self.out, units),
            _ => {
                let units = heap.strings.code_units(id);
                write_utf16_json(&mut self.out, &units);
            }
        }
    }
}
fn is_callable(header: &ObjHeader) -> bool {
    header.flags & FLAG_CALLABLE != 0
        || matches!(
            header.kind,
            ObjectKind::Closure | ObjectKind::NativeFn | ObjectKind::BoundFn
        )
}
fn read_plain_property(heap: &Heap, id: ObjectId, header: &ObjHeader, offset: u16) -> Value {
    if offset < u16::from(header.inline_cap) {
        let inline = heap.get_inline(id, offset as u8);
        return inline.unwrap_or(Value::UNDEFINED);
    }
    let Some(overflow) = heap.overflow_of(header) else {
        return Value::UNDEFINED;
    };
    let index = usize::from(offset) - usize::from(header.inline_cap);
    heap.overflows
        .get_raw(overflow.raw())
        .and_then(|values| values.get(index).copied())
        .unwrap_or(Value::UNDEFINED)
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
        let units: Vec<u16> = key.encode_utf16().collect();
        write_utf16_json(out, &units);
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
    };
    let ctx = Ctx { heap, atoms };
    let wrote = serializer.write_value(value, &ctx, 0)?;
    Ok(wrote.then_some(serializer.out))
}
