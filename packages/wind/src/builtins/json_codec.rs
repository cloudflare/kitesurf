// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Direct-to-heap JSON parsing and SWAR/SIMD-escaped JSON serialization.

use core::cell::Cell;

use crate::atom::{Atom, AtomTable};
use crate::error::{ErrorKind, JsError, push_i64};
use crate::vm::Vm;

use super::json_errors::{fault, unexpected_token};
use crate::heap::{ElementsKind, FLAG_CALLABLE, Heap, ObjHeader, ObjectKind, SlabClass};
use crate::shape::{DictObject, MAX_SHAPE_PROPS, PropertyFlags};
use crate::value::{ObjectId, ShapeId, StringId, Value};
#[path = "json_buf.rs"]
mod buf;
#[path = "json_fast.rs"]
mod fast;
#[path = "json_scan.rs"]
mod scan;
#[path = "json_members.rs"]
mod members;
#[path = "json_shape_cache.rs"]
mod shape_cache;
#[path = "json_string_cache.rs"]
mod string_cache;
#[path = "json_stringify.rs"]
mod stringify;
#[path = "json_picked.rs"]
mod picked;
#[path = "json_validator.rs"]
mod validator;
use shape_cache::{CacheSlot, KeyMatch, NO_HINT, ShapeHint};
use string_cache::StringCacheSlot;
pub(crate) use shape_cache::ShapeCache as JsonShapeCache;
pub(crate) use validator::validate_json_primitive;
pub use stringify::json_stringify_value;
pub(crate) use picked::json_stringify_picked_direct;
pub(crate) use stringify::{DirectResult, json_stringify_direct, push_json_string};
use scan::{
    hex_value, load_u64, push_utf8_units, scan_ascii_stop, scan_utf16_stop, short_ascii_clean,
    simple_escape,
};

/// Index of the first byte at or after `start` that ends a plain JSON string run: a control byte
/// (`< 0x20`), `"`, `\\`, or a non-ASCII byte (`>= 0x80`). Returns `bytes.len()` if none matches.
#[inline]
pub(crate) fn find_json_special_ascii(bytes: &[u8], start: usize) -> usize {
    const HIGH: u64 = 0x8080_8080_8080_8080;
    const LOW7: u64 = 0x7F7F_7F7F_7F7F_7F7F;
    const ONES: u64 = 0x0101_0101_0101_0101;
    let mut index = start;
    while index + 8 <= bytes.len() {
        let w = load_u64(&bytes[index..index + 8]);
        let high = w & HIGH;
        let ctrl = (w & LOW7).wrapping_sub(0x2020_2020_2020_2020) & !w & HIGH;
        let q = w ^ 0x2222_2222_2222_2222;
        let has_q = q.wrapping_sub(ONES) & !q & HIGH;
        let b = w ^ 0x5C5C_5C5C_5C5C_5C5C;
        let has_b = b.wrapping_sub(ONES) & !b & HIGH;
        let stop = high | ctrl | has_q | has_b;
        if stop != 0 {
            return index + (stop.trailing_zeros() >> 3) as usize;
        }
        index += 8;
    }
    while index < bytes.len() {
        let byte = bytes[index];
        if byte < 0x20 || byte == b'"' || byte == b'\\' || byte >= 0x80 {
            break;
        }
        index += 1;
    }
    index
}

/// Maximum object/array nesting accepted by [`json_parse_into_heap`].
pub const MAX_JSON_DEPTH: usize = 512;

#[cold]
#[inline(never)]
fn reserve_json_entries_room(heap: &mut Heap, entries: &Vec<(Atom, Value)>) {
    let cap = entries.capacity();
    let elem = core::mem::size_of::<(Atom, Value)>();
    let old_bytes = cap.saturating_mul(elem);
    let new_bytes = cap.max(4).saturating_mul(2).saturating_mul(elem);
    if new_bytes >= 128 * 1024 {
        heap.ensure_growth_room_below(entries.as_ptr() as usize, old_bytes, new_bytes);
    }
}
/// Source text recorded for one parsed primitive property value.
pub struct JsonSource {
    pub value: Value,
    pub source: String,
}
/// Source text table collected during JSON parsing.
#[derive(Default)]
pub struct JsonSources {
    pub entries: Vec<JsonSource>,
    root: Option<(Value, String)>,
    index: rustc_hash::FxHashMap<ObjectId, rustc_hash::FxHashMap<String, usize>>,
}
#[rustfmt::skip]
impl JsonSources {
    #[optimize(size)]
    fn push_entry(&mut self, owner: ObjectId, key: String, value: Value, source: String) {
        let position = self.entries.len();
        self.index.entry(owner).or_default().insert(key, position);
        self.entries.push(JsonSource { value, source });
    }
    #[optimize(size)]
    pub fn attach_root(&mut self, owner: ObjectId, key: String) {
        if let Some((v, s)) = self.root.take() { self.push_entry(owner, key, v, s); }
    }
    #[optimize(size)]
    pub fn find(&self, owner: ObjectId, key: &str) -> Option<&JsonSource> {
        let position = *self.index.get(&owner)?.get(key)?; self.entries.get(position)
    }
}
const HEX: &[u8; 16] = b"0123456789abcdef";
#[cold]
#[inline(never)]
pub(crate) fn type_error(message: &str) -> JsError {
    JsError::new(ErrorKind::TypeError, message)
}
#[derive(Default)]
struct ParseScratch {
    bytes: Vec<u8>,
    units: Vec<u16>,
}
enum ParsedStr<'a> {
    Ascii(&'a [u8]),
    ScratchAscii,
    Plain(&'a str),
    ScratchUnits,
}
#[rustfmt::skip]
struct Parser<'a, 'b> {
    input: Option<&'a str>, bytes: &'a [u8], pos: usize,
    heap: &'a mut Heap, atoms: &'a mut AtomTable, scratch: &'a mut ParseScratch,
    proto_obj: Option<ObjectId>, proto_arr: Option<ObjectId>,
    sources: Option<&'a mut JsonSources>, reject_proto: Option<Atom>,
    entries: Vec<(Atom, Value)>, entry_sources: Vec<(usize, String)>,
    array_values: Vec<Value>, shape_cache: CacheSlot<'b>,
    string_cache: StringCacheSlot, objects_seen: u32,
}
enum CacheOutcome {
    Hit(ObjectId, ShapeHint),
    Continue { is_first: bool },
    Closed,
}
impl<'a, 'b> Parser<'a, 'b> {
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
        let source = self.input_str()[start..self.pos].to_owned();
        if let Some(sources) = self.sources.as_deref_mut() {
            sources.push_entry(owner, index.to_string(), value, source);
        }
    }
    #[optimize(size)]
    fn fault(&self, what: &str) -> JsError {
        fault(self.input_str(), what, self.pos)
    }

    #[cold]
    fn input_str(&self) -> &'a str {
        self.input
            .unwrap_or_else(|| core::str::from_utf8(self.bytes).unwrap_or(""))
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
        if self.pos >= self.bytes.len() {
            return Err(unexpected_token(self.input_str(), self.pos)); }
        let start = self.pos;
        let value = if self.bytes.get(self.pos) == Some(&b'{') && self.sources.is_none() {
            let root = self.shape_cache.as_deref().map_or(ShapeHint::NONE, |c| c.last_root);
            let (value, hint) = self.parse_object_hint(1, root)?;
            if hint.slot != NO_HINT && let Some(cache) = self.shape_cache.as_deref_mut() {
                cache.last_root = hint; }
            value
        } else { self.parse_value(0)? };
        if !value.is_object() && self.sources.is_some() { let source = self.input_str()[start..self.pos].to_owned();
            if let Some(sources) = self.sources.as_deref_mut() { sources.root = Some((value, source)); } }
        self.skip_ws();
        if self.pos != self.bytes.len() {
            let message = "Unexpected non-whitespace character after JSON";
            return Err(fault(self.input_str(), message, self.pos)); }
        Ok(value)
    }
    #[rustfmt::skip]
    fn parse_value(&mut self, depth: usize) -> Result<Value, JsError> {
        let byte = self.peek().ok_or_else(|| unexpected_token(self.input_str(), self.pos))?;
        match byte {
            b'{' => self.parse_object_hint(depth + 1, ShapeHint::NONE).map(|(v, _)| v),
            b'[' => self.parse_array(depth + 1),
            b'"' => self.parse_string_value(),
            b't' => self.expect_literal(b"true", Value::TRUE),
            b'f' => self.expect_literal(b"false", Value::FALSE),
            b'n' => self.expect_literal(b"null", Value::NULL),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(unexpected_token(self.input_str(), self.pos)),
        }
    }
    fn expect_literal(&mut self, literal: &[u8], value: Value) -> Result<Value, JsError> {
        let rest = self.bytes.get(self.pos..).unwrap_or_default();
        if rest.starts_with(literal) {
            self.pos += literal.len();
            Ok(value)
        } else {
            let same = rest.iter().zip(literal).take_while(|(a, b)| a == b);
            Err(unexpected_token(self.input_str(), self.pos + same.count()))
        }
    }
    #[rustfmt::skip]
    fn parse_string_parts(&mut self) -> Result<ParsedStr<'a>, JsError> {
        let start = self.pos + 1;
        let mut at = find_json_special_ascii(self.bytes, start);
        if self.bytes.get(at) == Some(&b'"') {
            self.pos = at + 1;
            return Ok(ParsedStr::Ascii(&self.bytes[start..at]));
        }
        if matches!(self.bytes.get(at), Some(&byte) if byte >= 0x80) {
            at += scan_ascii_stop::<false>(&self.bytes[at..]);
        }
        match self.bytes.get(at) {
            None => return Err(fault(self.input_str(), "Unterminated string", at)),
            Some(b'"') => { self.pos = at + 1;
                return Ok(ParsedStr::Plain(&self.input_str()[start..at])); }
            Some(b'\\') => {}
            Some(_) => return Err(fault(
                self.input_str(), "Bad control character in string literal", at)),
        }
        if self.parse_escaped_ascii(start, at).is_some() {
            return Ok(ParsedStr::ScratchAscii);
        }
        let mut units = core::mem::take(&mut self.scratch.units);
        units.clear();
        push_utf8_units(&self.input_str()[start..at], &mut units); self.pos = at;
        loop {
            let byte = self.bytes.get(self.pos).copied()
                .ok_or_else(|| fault(self.input_str(), "Unterminated string", self.pos))?;
            match byte {
                b'"' => { self.pos += 1; self.scratch.units = units;
                    return Ok(ParsedStr::ScratchUnits); }
                b'\\' => self.decode_escape(&mut units)?,
                0..=0x1F => return Err(fault(
                    self.input_str(), "Bad control character in string literal", self.pos)),
                _ => {
                    let run = scan_ascii_stop::<false>(&self.bytes[self.pos..]);
                    push_utf8_units(&self.input_str()[self.pos..self.pos + run], &mut units);
                    self.pos += run; }
            }
        }
    }
    #[rustfmt::skip]
    fn parse_escaped_ascii(&mut self, start: usize, at: usize) -> Option<()> {
        let prefix = self.bytes.get(start..at)?;
        if !prefix.is_ascii() { return None; }
        let out = &mut self.scratch.bytes;
        out.clear();
        out.reserve(prefix.len() + 8);
        out.extend_from_slice(prefix);
        let mut pos = at;
        loop {
            let byte = *self.bytes.get(pos)?;
            let value = match byte {
                b'"' => { self.pos = pos + 1; return Some(()); }
                b'\\' => {
                    pos += 1;
                    let escape = *self.bytes.get(pos)?;
                    if escape == b'u' {
                        let mut value = 0u16;
                        for offset in 1..=4 {
                            value = value * 16
                                + self.bytes.get(pos + offset).and_then(|&b| hex_value(b))?;
                        }
                        pos += 5; value
                    } else { pos += 1; simple_escape(escape)? }
                }
                0..=0x1F | 0x80..=0xFF => return None,
                _ => { out.push(byte); pos += 1; continue; }
            };
            if value >= 0x80 { return None; }
            out.push(value as u8);
        }
    }
    #[optimize(size)]
    #[rustfmt::skip]
    fn decode_escape(&mut self, units: &mut Vec<u16>) -> Result<(), JsError> {
        self.pos += 1;
        let escape = self.peek().ok_or_else(|| unexpected_token(self.input_str(), self.pos))?;
        if escape != b'u' {
            let value = simple_escape(escape).ok_or_else(|| self.fault("Bad escaped character"))?;
            self.pos += 1; units.push(value); return Ok(());
        }
        let mut value = 0u16;
        for _ in 0..4 {
            self.pos += 1;
            let nibble = self.peek().and_then(hex_value)
                .ok_or_else(|| fault(self.input_str(), "Bad Unicode escape", self.pos))?;
            value = value * 16 + nibble;
        }
        self.pos += 1; units.push(value); Ok(())
    }
    #[rustfmt::skip]
    fn parse_string_value(&mut self) -> Result<Value, JsError> {
        if self.heap.strings.dynamic.at_capacity_for_room() {
            self.heap.ensure_strings_slot_room();
        }
        let id = match self.parse_string_parts()? {
            ParsedStr::Ascii(bytes) => if matches!(self.string_cache, StringCacheSlot::Off)
                && (2..=7).contains(&bytes.len()) {
                self.heap.strings.intern_short_ascii(bytes)
            } else { self.string_cache.intern_ascii(&mut self.heap.strings, bytes) },
            ParsedStr::ScratchAscii => {
                let bytes = &self.scratch.bytes;
                if matches!(self.string_cache, StringCacheSlot::Off)
                    && (2..=7).contains(&bytes.len()) {
                    self.heap.strings.intern_short_ascii(bytes)
                } else {
                    self.string_cache.intern_ascii(&mut self.heap.strings, bytes)
                }
            }
            ParsedStr::Plain(text) => {
                if text.len() >= 128 * 1024 {
                    self.heap.ensure_room_below(text.len());
                }
                self.heap.strings.intern_name(text)
            }
            ParsedStr::ScratchUnits => {
                let units = &self.scratch.units;
                if units.len().saturating_mul(2) >= 128 * 1024 {
                    self.heap.ensure_room_below(units.len().saturating_mul(2));
                }
                self.heap.strings.intern_utf16(units)
            }
        }; Ok(Value::from_string(id))
    }
    fn parse_key_atom(&mut self) -> Result<Atom, JsError> {
        let atom = match self.parse_string_parts()? {
            ParsedStr::Ascii(bytes) => self.atoms.intern(core::str::from_utf8(bytes).unwrap_or("")),
            ParsedStr::ScratchAscii => {
                let text = core::str::from_utf8(&self.scratch.bytes).unwrap_or("");
                self.atoms.intern(text)
            }
            ParsedStr::Plain(text) => self.atoms.intern(text),
            ParsedStr::ScratchUnits => {
                let text = crate::names::from_units(&self.scratch.units);
                self.atoms.intern(&text)
            }
        };
        Ok(atom)
    }
    #[inline(always)]
    fn try_parse_small_uint(&mut self) -> Option<i32> {
        let bytes = self.bytes;
        let mut pos = self.pos;
        let first = *bytes.get(pos)?;
        if first == b'0' {
            if matches!(bytes.get(pos + 1), Some(b'0'..=b'9' | b'.' | b'e' | b'E')) {
                return None;
            }
            self.pos = pos + 1;
            return Some(0);
        }
        if !matches!(first, b'1'..=b'9') {
            return None;
        }
        let (mut acc, mut digits) = (i32::from(first - b'0'), 1u8);
        pos += 1;
        while let Some(&b) = bytes.get(pos) {
            let d = b.wrapping_sub(b'0');
            if d > 9 {
                if matches!(b, b'.' | b'e' | b'E') {
                    return None;
                }
                break;
            }
            if digits >= 9 {
                return None;
            }
            acc = acc * 10 + i32::from(d);
            digits += 1;
            pos += 1;
        }
        self.pos = pos;
        Some(acc)
    }
    #[rustfmt::skip]
    fn parse_number(&mut self) -> Result<Value, JsError> {
        let (start, bytes) = (self.pos, self.bytes);
        let mut pos = start;
        let negative = bytes.get(pos) == Some(&b'-');
        if negative { pos += 1; }
        let Some(&first) = bytes.get(pos) else {
            return Err(fault(self.input_str(), "No number after minus sign", pos));
        };
        if first == b'0' {
            pos += 1;
            return match bytes.get(pos) {
                Some(b'0'..=b'9') => Err(fault(self.input_str(), "Unexpected number", pos)),
                Some(b'.' | b'e' | b'E') => self.parse_float(start, pos),
                _ => {
                    self.pos = pos;
                    Ok(if negative { Value::from_f64(-0.0) } else { Value::ZERO })
                }
            };
        }
        if !matches!(first, b'1'..=b'9') {
            return Err(fault(self.input_str(), "No number after minus sign", pos));
        }
        let (mut acc, mut digits) = (u64::from(first - b'0'), 1u32);
        pos += 1;
        while let Some(&byte) = bytes.get(pos) {
            let digit = byte.wrapping_sub(b'0');
            if digit > 9 { break; }
            if digits < 10 { acc = acc * 10 + u64::from(digit); }
            digits = digits.saturating_add(1); pos += 1;
        }
        if matches!(bytes.get(pos), Some(b'.' | b'e' | b'E')) || digits > 10 {
            return self.parse_float(start, pos); }
        let limit = i32::MAX as u64 + u64::from(negative);
        if acc <= limit {
            self.pos = pos;
            let value = if negative { 0u32.wrapping_sub(acc as u32) as i32 } else { acc as i32 };
            return Ok(Value::from_i32(value)); }
        self.parse_float(start, pos)
    }
    #[inline(never)]
    #[rustfmt::skip]
    fn parse_float(&mut self, start: usize, mut pos: usize) -> Result<Value, JsError> {
        let bytes = self.bytes;
        if bytes.get(pos) == Some(&b'.') {
            pos += 1;
            if !matches!(bytes.get(pos), Some(b'0'..=b'9')) {
                return Err(fault(self.input_str(), "Unterminated fractional number", pos)); }
            while matches!(bytes.get(pos), Some(b'0'..=b'9')) { pos += 1; }
        }
        if matches!(bytes.get(pos), Some(b'e' | b'E')) {
            pos += 1;
            if matches!(bytes.get(pos), Some(b'+' | b'-')) { pos += 1; }
            if !matches!(bytes.get(pos), Some(b'0'..=b'9')) {
                return Err(fault(self.input_str(), "Exponent part is missing a number", pos)); }
            while matches!(bytes.get(pos), Some(b'0'..=b'9')) { pos += 1; }
        }
        match fast_float2::parse::<f64, _>(&self.bytes[start..pos]) {
            Ok(value) => {
                self.pos = pos;
                Ok(Value::from_number(value))
            }
            Err(_) => self.parse_float_slow(start, pos),
        }
    }
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn parse_float_slow(&mut self, start: usize, pos: usize) -> Result<Value, JsError> {
        self.pos = pos;
        self.input_str()[start..pos]
            .parse::<f64>()
            .map(Value::from_number)
            .map_err(|_| fault(self.input_str(), "No number after minus sign", start))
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
        if depth > MAX_JSON_DEPTH {
            return Err(fault(self.input_str(), "Too much nesting", self.pos)); }
        self.pos += 1; self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            let id = self.alloc_object(SlabClass::Class0, false);
            return Ok((Value::from_object(id), ShapeHint::NONE)); }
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
            return Ok((Value::from_object(id), next)); }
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
                let what = if is_first { "Expected property name or '}'" }
                    else { "Expected double-quoted property name" };
                return Err(self.fault(what)); }
            is_first = false;
            let atom = self.parse_key_atom()?;
            if self.reject_proto == Some(atom) {
                return Err(fault(self.input_str(), "__proto__ key", self.pos)); }
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(fault(self.input_str(), "Expected ':' after property name", self.pos)); }
            self.pos += 1; self.skip_ws();
            let start = self.pos;
            let value = self.parse_value(depth)?;
            if self.sources.is_some() && !value.is_object() { self.push_entry_source(base, start); }
            self.root_value(value);
            if self.entries.len() == self.entries.capacity() {
                reserve_json_entries_room(self.heap, &self.entries);
            }
            self.entries.push((atom, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    if first_entry && self.sources.is_none()
                        && let Some(done) = self.try_after_first(depth, base, atom)? {
                        return Ok(Some(done)); }
                    first_entry = false;
                }
                Some(b'}') => { self.pos += 1; return Ok(None); }
                _ => return Err(fault(
                    self.input_str(), "Expected ',' or '}' after property value", self.pos)),
            }
        }
    }
    #[cold]
    #[inline(never)]
    #[rustfmt::skip]
    fn push_entry_source(&mut self, base: usize, start: usize) {
        let rel = self.entries.len() - base;
        let source = self.input_str()[start..self.pos].to_owned();
        self.entry_sources.push((rel, source));
    }
    #[rustfmt::skip]
    fn try_after_first(
        &mut self, depth: usize, base: usize, first: Atom,
    ) -> Result<Option<(ObjectId, ShapeHint)>, JsError> {
        self.skip_ws();
        let (bytes, pos) = (self.bytes, self.pos);
        let Some(cache) = self.shape_cache.as_deref() else { return Ok(None); };
        let Some((slot_idx, shape)) = cache.lookup_after_first(first, bytes, pos) else {
            return Ok(None); };
        match self.try_cached_keys(depth, base, slot_idx, shape, 1)? {
            CacheOutcome::Hit(id, hint) => Ok(Some((id, hint))),
            CacheOutcome::Closed => {
                let (value, hint) = self.finish_object(base, self.entry_sources.len());
                Ok(value.as_object().map(|id| (id, hint))) }
            CacheOutcome::Continue { .. } => Ok(None),
        }
    }
    #[rustfmt::skip]
    fn try_cached_keys(
        &mut self, depth: usize, base: usize, slot_idx: u8, expected: ShapeId, start_idx: usize,
    ) -> Result<CacheOutcome, JsError> {
        let header = self.shape_cache.as_deref()
            .and_then(|cache| cache.header_meta(slot_idx, expected));
        let Some((count, class, has_proto)) = header else {
            return Ok(CacheOutcome::Continue { is_first: start_idx == 0 });
        };
        if has_proto && self.reject_proto.is_some() {
            return Ok(CacheOutcome::Continue { is_first: start_idx == 0 });
        }
        let mut vals = [Value::UNDEFINED; shape_cache::MAX_CACHED_PROPS];
        for idx in start_idx..count {
            self.skip_ws();
            let (bytes, pos) = (self.bytes, self.pos);
            let matched = self.shape_cache.as_deref().map_or(KeyMatch::Miss, |cache| {
                cache.match_key_at(slot_idx, expected, idx, bytes, pos)
            });
            match matched {
                KeyMatch::Colon(after) => self.pos = after,
                KeyMatch::KeyOnly(after) => {
                    self.pos = after; self.skip_ws();
                    if self.peek() != Some(b':') { return Err(fault(self.input_str(),
                        "Expected ':' after property name", self.pos)); }
                    self.pos += 1;
                }
                KeyMatch::Miss => {
                    self.flush_cached_miss(expected, count, start_idx, idx, &vals);
                    return Ok(CacheOutcome::Continue { is_first: idx == 0 }); }
            }
            self.skip_ws();
            let value = match self.peek() {
                Some(b'{') => {
                    let child = self.shape_cache.as_deref()
                        .map_or(ShapeHint::NONE, |c| c.child_hint(slot_idx, expected, idx));
                    let (value, next) = self.parse_object_hint(depth + 1, child)?;
                    if next.slot != NO_HINT && (next.slot != child.slot || next.shape != child.shape)
                        && let Some(c) = self.shape_cache.as_deref_mut()
                    { c.set_child_hint(slot_idx, expected, idx, next); }
                    value
                }
                Some(b'[') => self.parse_array(depth + 1)?,
                Some(b'"') => self.parse_string_value()?,
                Some(b'0'..=b'9') => match self.try_parse_small_uint() {
                    Some(int) => Value::from_i32(int),
                    None => self.parse_value(depth)?,
                },
                _ => self.parse_value(depth)?,
            };
            self.root_value(value);
            vals[idx] = value;
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    if idx + 1 == count {
                        self.flush_cached_miss(expected, count, start_idx, count, &vals);
                        return Ok(CacheOutcome::Continue { is_first: false }); }
                }
                Some(b'}') => {
                    self.pos += 1;
                    if idx + 1 == count {
                        if start_idx == 1 {
                            vals[0] = self.entries[base].1; self.entries.truncate(base);
                        }
                        let id = self.finish_cached_object(&vals, class, expected);
                        return Ok(CacheOutcome::Hit(id, ShapeHint::new(expected, slot_idx))); }
                    self.flush_cached_miss(expected, count, start_idx, idx + 1, &vals);
                    return Ok(CacheOutcome::Closed);
                }
                _ => return Err(fault(
                    self.input_str(), "Expected ',' or '}' after property value", self.pos)),
            }
        }
        Ok(CacheOutcome::Continue { is_first: start_idx == 0 })
    }
    #[cold]
    #[inline(never)]
    #[rustfmt::skip]
    fn flush_cached_miss(
        &mut self, expected: ShapeId, count: usize, start_idx: usize, end_idx: usize,
        vals: &[Value; shape_cache::MAX_CACHED_PROPS],
    ) {
        let mut atoms = [Atom::INVALID; shape_cache::MAX_CACHED_PROPS];
        let mut cursor = expected;
        for index in (0..count).rev() {
            let Some(data) = self.heap.shapes.shape(cursor) else { break; };
            atoms[index] = data.last_atom(); cursor = data.parent().unwrap_or(ShapeId::EMPTY);
        }
        for index in start_idx..end_idx { self.entries.push((atoms[index], vals[index])); }
    }
    #[inline]
    #[rustfmt::skip]
    fn finish_cached_object(
        &mut self, values: &[Value; shape_cache::MAX_CACHED_PROPS],
        class: SlabClass, shape: ShapeId,
    ) -> ObjectId {
        let mut header = ObjHeader::new(ObjectKind::Ordinary);
        header.shape = shape; header.proto = self.proto_obj;
        let id = self.heap.alloc_object_inline_array(class, header, values);
        self.root_value(Value::from_object(id)); id
    }
    #[rustfmt::skip]
    fn finish_object(&mut self, base: usize, src_base: usize) -> (Value, ShapeHint) {
        let members = self.entries.len() - base;
        if members > usize::from(MAX_SHAPE_PROPS) {
            let id = self.finish_dict_object(base, src_base);
            self.entries.truncate(base);
            return (Value::from_object(id), ShapeHint::NONE); }
        let class = SlabClass::for_prop_count(members as u16);
        let id = self.alloc_object(class, false);
        let (cap, mut shape, mut prop_count, mut outside_reserved) =
            (usize::from(class.inline_slots()), ShapeId::EMPTY, 0u16, false);
        for index in base..self.entries.len() {
            let (atom, value) = self.entries[index];
            let Some(offset) = self.transition_or_lookup(&mut shape, &mut prop_count, atom) else {
                self.heap.set_shape_admitted(id, shape);
                let dict_raw = self.heap.convert_shaped_to_dict(id);
                self.insert_dict_entries(dict_raw, index);
                if src_base < self.entry_sources.len() {
                    self.flush_object_sources(base, src_base, id); }
                self.entries.truncate(base);
                return (Value::from_object(id), ShapeHint::NONE); };
            if usize::from(offset) < cap {
                self.heap.set_inline_fresh(id, offset as u8, value);
            } else {
                let slot = usize::from(offset) - cap;
                if !outside_reserved {
                    let count = members.saturating_sub(cap).max(slot + 1);
                    outside_reserved = self.heap.reserve_outside_exact(id, count).is_some(); }
                if outside_reserved { self.heap.set_outside_admitted(id, slot as u32, value); }
            }
        }
        self.heap.set_shape_admitted(id, shape);
        if src_base < self.entry_sources.len() { self.flush_object_sources(base, src_base, id); }
        let persistent = self.shape_cache.is_persistent();
        let hint = if self.sources.is_none() && (self.objects_seen >= 2 || persistent)
            && members <= shape_cache::MAX_CACHED_PROPS && usize::from(prop_count) == members {
            self.record_cached_shape(base, members, shape, class)
        } else { ShapeHint::NONE };
        self.entries.truncate(base); (Value::from_object(id), hint)
    }
    #[rustfmt::skip]
    fn record_cached_shape(
        &mut self, base: usize, members: usize, shape: ShapeId, class: SlabClass,
    ) -> ShapeHint {
        let Self { shape_cache, entries, atoms, .. } = self;
        let entries_slice = &entries[base..base + members]; let atoms_ref: &AtomTable = atoms;
        shape_cache.get_or_init().record(shape, class, entries_slice, atoms_ref)
    }
    #[inline]
    #[rustfmt::skip]
    fn transition_or_lookup(
        &mut self, shape: &mut ShapeId, prop_count: &mut u16, atom: Atom,
    ) -> Option<u16> {
        if *prop_count > 0 && let Some(slot) = self.heap.shapes.lookup(*shape, atom) {
            return Some(slot.offset); }
        let offset = *prop_count;
        let next = self.heap.shapes.transition_bounded(*shape, atom, PropertyFlags::DEFAULT);
        if next == ShapeId::DICT { return None; }
        *prop_count += 1; *shape = next;
        debug_assert_eq!(
            self.heap.shapes.shape(*shape).map(|s| s.last_slot().offset), Some(offset));
        Some(offset)
    }
    #[rustfmt::skip]
    fn insert_dict_entries(&mut self, dict_raw: u32, start: usize) {
        for index in start..self.entries.len() { let (atom, value) = self.entries[index];
            if let Some(mut dict) = self.heap.dicts.get_raw_mut(dict_raw) {
                dict.insert(atom, PropertyFlags::DEFAULT, value, Value::UNDEFINED); }
        }
    }
    #[cold]
    #[inline(never)]
    #[rustfmt::skip]
    fn flush_object_sources(&mut self, base: usize, src_base: usize, id: ObjectId) {
        let Self { entries, entry_sources, atoms, sources, .. } = self;
        let Some(sources) = sources.as_deref_mut() else {
            entry_sources.truncate(src_base); return; };
        for (rel, source) in entry_sources.drain(src_base..) {
            let Some(&(atom, value)) = entries.get(base + rel) else { continue; };
            let key = atoms.resolve(atom).unwrap_or("").to_owned();
            sources.push_entry(id, key, value, source); }
    }
    #[cold]
    #[inline(never)]
    #[rustfmt::skip]
    fn finish_dict_object(&mut self, base: usize, src_base: usize) -> ObjectId {
        let id = self.alloc_object(SlabClass::Class0, false);
        let count = self.entries.len() - base;
        let need = DictObject::bytes_for_indexed_capacity(count);
        let dict = if need >= 128 * 1024 {
            self.heap.ensure_room_below(need.saturating_add(64));
            DictObject::with_indexed_capacity(count)
        } else {
            DictObject::new()
        };
        let dict_raw = self.heap.alloc_dict(dict).raw();
        let mut header = self.heap.header(id);
        header.shape = ShapeId::DICT; header.aux = dict_raw;
        self.heap.set_header(id, &header);
        self.insert_dict_entries(dict_raw, base);
        if src_base < self.entry_sources.len() { self.flush_object_sources(base, src_base, id); }
        id
    }
    #[inline(never)]
    #[rustfmt::skip]
    fn parse_array(&mut self, depth: usize) -> Result<Value, JsError> {
        if depth > MAX_JSON_DEPTH {
            return Err(fault(self.input_str(), "Too much nesting", self.pos)); }
        self.pos += 1; self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1; let id = self.alloc_object(SlabClass::Class0, true);
            return Ok(Value::from_object(id)); }
        // gc_zeal collects inside alloc_object and would sweep an unattached ElementsId
        // allocated beforehand, so keep the array object alive before packing elements.
        let prealloc = self.sources.is_some() || cfg!(feature = "gc_zeal");
        let id = prealloc.then(|| self.alloc_object(SlabClass::Class0, true));
        let (base, mut all_i32, mut all_number, mut hint) =
            (self.array_values.len(), true, true, ShapeHint::NONE);
        let (mut i0, mut i1, mut i2) = (0i32, 0i32, 0i32);
        let (mut inline_len, mut spilled, mut count) = (0u8, false, 0usize);
        loop {
            self.skip_ws(); let index = count as u32; let start = self.pos;
            let value = match self.peek() {
                Some(b'{') => {
                    let (object, next_hint) = self.parse_object_hint(depth + 1, hint)?;
                    if next_hint.slot != NO_HINT { hint = next_hint; }
                    object
                }
                Some(b'0'..=b'9') => match self.try_parse_small_uint() {
                    Some(int) => Value::from_i32(int),
                    None => self.parse_value(depth)?,
                },
                _ => self.parse_value(depth)?,
            };
            if let Some(id) = id { self.record_array_source(id, index, value, start); }
            self.root_value(value);
            all_i32 &= value.is_i32(); all_number &= value.is_number(); count += 1;
            if !spilled && value.is_i32() && inline_len < 3 {
                let v = value.as_i32_unchecked();
                match inline_len { 0 => i0 = v, 1 => i1 = v, _ => i2 = v }
                inline_len += 1;
            } else {
                if !spilled {
                    if inline_len >= 1 { self.array_values.push(Value::from_i32(i0)); }
                    if inline_len >= 2 { self.array_values.push(Value::from_i32(i1)); }
                    if inline_len >= 3 { self.array_values.push(Value::from_i32(i2)); }
                    spilled = true; }
                self.array_values.push(value);
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1; self.skip_ws();
                    if self.peek() == Some(b']') {
                        return Err(unexpected_token(self.input_str(), self.pos)); }
                }
                Some(b']') => { self.pos += 1; break; }
                _ => return Err(fault(
                    self.input_str(), "Expected ',' or ']' after array element", self.pos)),
            }
        }
        #[cfg(not(feature = "gc_zeal"))]
        if !spilled && id.is_none() {
            let elem_raw = self.heap.alloc_inline_i32_slot(inline_len, i0, i1, i2);
            return Ok(self.heap.alloc_dense_array_cell_raw(elem_raw, self.proto_arr));
        }
        let elements = if spilled {
            let packed = pack_array(&self.array_values[base..], all_i32, all_number);
            self.heap.alloc_elements(packed)
        } else {
            let inline = ElementsKind::InlineI32 { len: inline_len, data: [i0, i1, i2] };
            self.heap.alloc_elements(inline)
        };
        self.array_values.truncate(base); if let Some(id) = id {
            let mut header = self.heap.header(id);
            header.elements = Some(elements); self.heap.set_header(id, &header);
            return Ok(Value::from_object(id)); }
        let mut header = ObjHeader::new(ObjectKind::Array); header.shape = ShapeId::DENSE_ARRAY;
        header.proto = self.proto_arr; header.elements = Some(elements);
        let id = self.heap.alloc_object(SlabClass::Class0, header);
        self.root_value(Value::from_object(id)); Ok(Value::from_object(id))
    }
}
#[rustfmt::skip]
fn pack_array(values: &[Value], all_i32: bool, all_number: bool) -> ElementsKind {
    ElementsKind::pack_json_values(values, all_i32, all_number)
}
/// Parses JSON directly into `heap` without an intermediate syntax tree. The text can have lone
/// surrogates, written as [`crate::names`] says.
#[rustfmt::skip]
pub fn json_parse_into_heap(
    input: &str, heap: &mut Heap, atoms: &mut AtomTable,
    proto_obj: Option<ObjectId>, proto_arr: Option<ObjectId>,
) -> Result<Value, JsError> {
    let mut scratch = ParseScratch::default();
    parse_impl(input, heap, atoms, proto_obj, proto_arr, None, None, CacheSlot::Owned(None),
        &mut scratch)
}
/// Parses a JSON-shaped JS literal into `vm` using its shape cache, failing on any decoded
/// `__proto__` key so callers fall back to the JS compiler for prototype-mutation semantics.
#[rustfmt::skip]
pub(crate) fn json_parse_js_literal(vm: &mut crate::vm::Vm, input: &str) -> Result<Value, JsError> {
    let (proto_obj, proto_arr) = (vm.intrinsics.object_proto, vm.intrinsics.array_proto);
    let mut scratch = ParseScratch {
        bytes: vm.scratch.take_bytes(),
        units: vm.scratch.take_u16(),
    };
    let (heap, atoms, cache) = vm.json_parse_parts();
    let proto_atom = atoms.intern("__proto__");
    let result = parse_impl(input, heap, atoms, proto_obj, proto_arr, None, Some(proto_atom),
        CacheSlot::Borrowed(cache), &mut scratch);
    vm.scratch.put_bytes(core::mem::take(&mut scratch.bytes));
    vm.scratch.put_u16(core::mem::take(&mut scratch.units));
    result
}
#[optimize(size)]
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
    heap.ensure_parse_text_room(id);
    let taken = heap.strings.take_parse_text(id);
    let mut scratch = ParseScratch::default();
    let result = parse_impl(taken.as_str(), heap, atoms, proto_obj, proto_arr, sources, None,
        CacheSlot::Owned(None), &mut scratch);
    heap.strings.restore_parse_text(taken);
    heap.roots.pop_frame(base);
    result
}

#[rustfmt::skip]
pub(crate) fn json_parse_string_vm(
    vm: &mut crate::vm::Vm, id: StringId,
) -> Result<Value, JsError> {
    let mut scratch = ParseScratch {
        bytes: vm.scratch.take_bytes(),
        units: vm.scratch.take_u16(),
    };
    let (object_proto, array_proto) = (vm.intrinsics.object_proto, vm.intrinsics.array_proto);
    let short_bytes = if !id.is_gc_managed() {
        vm.heap.strings.text(id).and_then(|t| match t {
            crate::string::Text::Latin1(b) => Some(b), _ => None,
        })
    } else {
        vm.heap.strings.get(id).and_then(|data| match data {
            crate::string::JsStringData::Latin1 { bytes, .. }
                if data.is_ascii() && bytes.len() <= 128 => Some(bytes.as_ref()),
            _ => data.ascii_bytes().filter(|bytes| bytes.len() <= 128),
        })
    };
    let result = if let Some(src) = short_bytes {
        let mut buf = [0u8; 128]; let len = src.len(); buf[..len].copy_from_slice(src);
        let base = if cfg!(feature = "gc_zeal") { vm.enter_roots() } else { 0 };
        let (heap, atoms, cache) = vm.json_parse_parts();
        let result = parse_bytes_impl(None, &buf[..len], heap, atoms, object_proto, array_proto,
            None, None, CacheSlot::Borrowed(cache), &mut scratch);
        if cfg!(feature = "gc_zeal") { vm.exit_roots(base); }
        result
    } else {
        let base = vm.enter_roots();
        vm.root_temp(Value::from_string(id));
        vm.heap.ensure_parse_text_room(id); let taken = vm.heap.strings.take_parse_text(id);
        let (heap, atoms, cache) = vm.json_parse_parts();
        let result = parse_impl(taken.as_str(), heap, atoms, object_proto,
            array_proto, None, None, CacheSlot::Borrowed(cache), &mut scratch);
        heap.strings.restore_parse_text(taken); vm.exit_roots(base); result
    };
    vm.scratch.put_bytes(core::mem::take(&mut scratch.bytes));
    vm.scratch.put_u16(core::mem::take(&mut scratch.units));
    result
}
#[optimize(size)]
#[rustfmt::skip]
pub(crate) fn validate_json_primitive_impl(input: &str) -> Result<(), JsError> {
    let trimmed = input.trim_matches(|c| matches!(c, ' ' | '\t' | '\n' | '\r'));
    if input.is_empty() || trimmed != input {
        return Err(JsError::new(ErrorKind::SyntaxError, "invalid JSON.rawJSON text"));
    }
    if matches!(input.as_bytes()[0], b'{' | b'[') {
        return Err(JsError::new(ErrorKind::SyntaxError, "JSON.rawJSON requires a primitive value"));
    }
    let mut heap = Heap::new(); let mut atoms = AtomTable::new();
    let mut scratch = ParseScratch::default();
    let _ = parse_impl(input, &mut heap, &mut atoms, None, None, None, None,
        CacheSlot::Owned(None), &mut scratch)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
#[rustfmt::skip]
fn parse_impl<'b>(
    input: &str, heap: &mut Heap, atoms: &mut AtomTable,
    proto_obj: Option<ObjectId>, proto_arr: Option<ObjectId>,
    sources: Option<&mut JsonSources>, reject_proto: Option<Atom>, shape_cache: CacheSlot<'b>,
    scratch: &mut ParseScratch,
) -> Result<Value, JsError> {
    parse_bytes_impl(Some(input), input.as_bytes(), heap, atoms, proto_obj, proto_arr,
        sources, reject_proto, shape_cache, scratch)
}

#[allow(clippy::too_many_arguments)]
#[rustfmt::skip]
fn parse_bytes_impl<'a, 'b>(
    input: Option<&'a str>, bytes: &'a [u8], heap: &mut Heap, atoms: &mut AtomTable,
    proto_obj: Option<ObjectId>, proto_arr: Option<ObjectId>,
    sources: Option<&mut JsonSources>, reject_proto: Option<Atom>, shape_cache: CacheSlot<'b>,
    scratch: &mut ParseScratch,
) -> Result<Value, JsError> {
    let base = if cfg!(feature = "gc_zeal") { heap.roots.push_frame() } else { 0 };
    let mut parser = Parser {
        input, bytes, pos: 0, heap, atoms, scratch, proto_obj, proto_arr, sources, reject_proto,
        entries: Vec::new(), entry_sources: Vec::new(), array_values: Vec::new(),
        shape_cache, string_cache: StringCacheSlot::for_input(bytes.len()), objects_seen: 0,
    };
    let result = parser.parse_document();
    if cfg!(feature = "gc_zeal") { parser.heap.roots.pop_frame(base); }
    result
}
pub(super) struct JsonWork(Cell<(u64, u64)>);

impl JsonWork {
    pub(super) fn from_vm(vm: &Vm) -> Self {
        Self(Cell::new((vm.fuel, vm.work_remainder)))
    }
    fn charge(&self, units: u64) -> Result<(), JsError> {
        let (fuel, remainder) = self.0.get();
        if units == 0 || fuel == u64::MAX {
            return Ok(());
        }
        let total = remainder.saturating_add(units);
        let steps = total / crate::vm::NATIVE_WORK_PER_STEP;
        self.0.set((
            fuel.saturating_sub(steps),
            total % crate::vm::NATIVE_WORK_PER_STEP,
        ));
        if fuel <= steps {
            let message = crate::vm::FUEL_EXHAUSTED_MESSAGE;
            let error = crate::error::error(ErrorKind::InternalError, message);
            return Err(error);
        }
        Ok(())
    }
    pub(super) fn restore(self, vm: &mut Vm) {
        let (fuel, remainder) = self.0.get();
        vm.fuel = fuel;
        vm.work_remainder = remainder;
    }
}

struct Ctx<'a> {
    heap: &'a Heap,
    atoms: &'a AtomTable,
    work: Option<&'a JsonWork>,
}

impl Ctx<'_> {
    pub(super) fn charge_work(&self, units: u64) -> Result<(), JsError> {
        match self.work {
            Some(work) => work.charge(units),
            None => Ok(()),
        }
    }
}
#[optimize(size)]
#[rustfmt::skip]
pub(crate) fn newline_indent(out: &mut String, gap: &str, depth: usize) {
    if gap.is_empty() { return; }
    out.push('\n');
    for _ in 0..depth { out.push_str(gap); }
}
#[optimize(size)]
#[rustfmt::skip]
pub(crate) fn member_separator(out: &mut String, gap: &str, first: bool, depth: usize) {
    if !first { out.push(','); }
    newline_indent(out, gap, depth + 1);
}
#[optimize(size)]
#[rustfmt::skip]
pub(crate) fn write_number_json(out: &mut String, value: Value) -> bool {
    if value.is_i32() { push_i64(out, i64::from(value.as_i32_unchecked())); return true; }
    if value.is_f64() { push_f64(out, value.as_f64_unchecked()); return true; }
    false
}
#[rustfmt::skip]
pub(crate) fn is_callable(header: &ObjHeader) -> bool {
    header.flags & FLAG_CALLABLE != 0
        || matches!(header.kind, ObjectKind::Closure | ObjectKind::NativeFn | ObjectKind::BoundFn)
}
#[optimize(size)]
#[rustfmt::skip]
fn push_f64(out: &mut String, value: f64) {
    if !value.is_finite() { out.push_str("null"); }
    else if value == 0.0 { out.push('0'); }
    else {
        let mut buffer = ryu_js::Buffer::new(); out.push_str(buffer.format_finite(value));
    }
}
#[cfg(test)]
#[path = "json_parse_tests.rs"]
mod parse_tests;
#[cfg(test)]
#[path = "json_fast_tests.rs"]
mod fast_tests;
