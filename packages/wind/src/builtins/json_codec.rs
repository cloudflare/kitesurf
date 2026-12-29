// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Direct-to-heap JSON parsing and SWAR/SIMD-escaped JSON serialization.
use core::cell::Cell;

use crate::atom::{Atom, AtomTable};
use crate::error::{ErrorKind, JsError, Span};
use crate::vm::Vm;

use super::json_errors::{fault, unexpected_token};
use crate::heap::{ElementsKind, FLAG_CALLABLE, Heap, ObjHeader, ObjectKind, SlabClass};
use crate::shape::{DictObject, MAX_SHAPE_PROPS, PropertyFlags};
#[path = "json_scan.rs"]
mod scan;
#[path = "json_raw.rs"]
mod raw;
#[path = "json_picked.rs"]
mod picked;
pub use raw::json_stringify_value;
pub(crate) use picked::json_stringify_picked_direct;
pub(crate) use members::read_plain_property_fast;
pub(crate) use buf::JsonBuf;
pub(crate) use stringify::{
    DirectResult, Indent, json_stringify_direct, push_f64_buf, push_i32_buf, write_string,
};
    hex_value, push_utf8_units, scan_ascii_stop, scan_utf16_stop, short_ascii_clean, simple_escape,

/// Index of the first byte at or after `start` that ends a plain JSON string run: a control byte
/// (`< 0x20`), `"`, `\\`, or a non-ASCII byte (`>= 0x80`). Returns `bytes.len()` if none matches.
#[inline]
pub(crate) fn find_json_special_ascii(bytes: &[u8], start: usize) -> usize {
    start + scan_ascii_stop::<true>(&bytes[start..])
}
/// Maximum object/array nesting accepted by [`json_parse_into_heap`].
pub const MAX_JSON_DEPTH: usize = 512;
/// Source text recorded for one parsed primitive property value.
pub struct JsonSource {
    pub value: Value,
    pub source: Span,
}
/// Source text table collected during JSON parsing.
#[derive(Default)]
pub struct JsonSources {
    pub entries: Vec<JsonSource>,
    root: Option<(Value, Span)>,
    text: String,
}
impl JsonSources {
    fn set_input(&mut self, input: &str) {
        self.text.push_str(input);
    }
    pub fn source_text(&self, entry: &JsonSource) -> &str { self.text.get(entry.source.start as usize..entry.source.end as usize).unwrap_or("") }
    #[optimize(size)]
    fn push_entry(&mut self, owner: ObjectId, key: Atom, value: Value, source: Span) {
        let position = self.entries.len();
        self.index.entry(owner).or_default().insert(key, position);
        self.entries.push(JsonSource { value, source });
    }
    #[optimize(size)]
    pub fn attach_root(&mut self, owner: ObjectId, key: Atom) {
    }
    #[optimize(size)]
    pub fn find(&self, owner: ObjectId, key: Atom) -> Option<&JsonSource> {
        let position = *self.index.get(&owner)?.get(&key)?; self.entries.get(position)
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
    ScratchAscii,
    Plain(&'a str),
    ScratchUnits,
}
    heap: &'a mut Heap, atoms: &'a mut AtomTable, scratch: &'a mut ParseScratch,
    entries: Vec<(Atom, Value)>, entry_sources: Vec<(usize, Span)>,
}
            return;
        }
        let source = Span::new(start as u32, self.pos as u32);
        let key = self.atoms.intern_u32(index);
        if let Some(sources) = self.sources.as_deref_mut() {
            sources.push_entry(owner, key, value, source);
        }
    }
    #[optimize(size)]
    fn fault(&self, what: &str) -> JsError {
    }
    #[inline]
    fn root_value(&mut self, _value: Value) {
        #[cfg(feature = "gc_zeal")]
        self.heap.roots.push(_value);
    }
    fn skip_ws(&mut self) {
        while let Some(&byte) = self.bytes.get(self.pos) {
            self.pos += 1;
        }
    }
    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }
    fn parse_document(&mut self) -> Result<Value, JsError> {
        self.skip_ws();
        let start = self.pos;
        if !value.is_object() && self.sources.is_some() { let source = Span::new(start as u32, self.pos as u32);
        self.skip_ws();
        if self.pos != self.bytes.len() {
        Ok(value)
    }
    fn parse_value(&mut self, depth: usize) -> Result<Value, JsError> {
        match byte {
            b'[' => self.parse_array(depth + 1),
            b'"' => self.parse_string_value(),
            b't' => self.expect_literal(b"true", Value::TRUE),
            b'f' => self.expect_literal(b"false", Value::FALSE),
            b'n' => self.expect_literal(b"null", Value::NULL),
            b'-' | b'0'..=b'9' => self.parse_number(),
        }
    }
    fn expect_literal(&mut self, literal: &[u8], value: Value) -> Result<Value, JsError> {
        let rest = self.bytes.get(self.pos..).unwrap_or_default();
        if rest.starts_with(literal) {
            self.pos += literal.len();
            Ok(value)
        } else {
            let same = rest.iter().zip(literal).take_while(|(a, b)| a == b);
        }
    }
    fn parse_string_parts(&mut self) -> Result<ParsedStr<'a>, JsError> {
        let start = self.pos + 1;
        let mut at = find_json_special_ascii(self.bytes, start);
        match self.bytes.get(at) {
            Some(b'\\') => {}
        }
        if self.parse_escaped_ascii(start, at).is_some() {
            return Ok(ParsedStr::ScratchAscii);
        }
        let mut units = core::mem::take(&mut self.scratch.units);
        units.clear();
        loop {
            match byte {
                b'"' => { self.pos += 1; self.scratch.units = units;
                    return Ok(ParsedStr::ScratchUnits); }
                b'\\' => self.decode_escape(&mut units)?,
                _ => {
                    let run = scan_ascii_stop::<false>(&self.bytes[self.pos..]);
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
    fn decode_escape(&mut self, units: &mut Vec<u16>) -> Result<(), JsError> {
        self.pos += 1;
        if escape != b'u' {
            let value = simple_escape(escape).ok_or_else(|| self.fault("Bad escaped character"))?;
        }
        let mut value = 0u16;
        for _ in 0..4 {
            self.pos += 1;
            value = value * 16 + nibble;
        }
    }
    fn parse_string_value(&mut self) -> Result<Value, JsError> {
        let id = match self.parse_string_parts()? {
            ParsedStr::ScratchAscii => {
                let bytes = &self.scratch.bytes;
                if matches!(self.string_cache, StringCacheSlot::Off)
                    && (2..=7).contains(&bytes.len()) {
                    self.heap.strings.intern_short_ascii(bytes)
                } else {
                    self.string_cache.intern_ascii(&mut self.heap.strings, bytes)
                }
            }
            ParsedStr::ScratchUnits => {
                let units = &self.scratch.units;
                self.heap.strings.intern_utf16(units)
    }
    fn parse_key_atom(&mut self) -> Result<Atom, JsError> {
        let atom = match self.parse_string_parts()? {
            ParsedStr::ScratchAscii => {
                let text = core::str::from_utf8(&self.scratch.bytes).unwrap_or("");
                self.atoms.intern(text)
            }
            ParsedStr::ScratchUnits => {
                let text = crate::names::from_units(&self.scratch.units);
                self.atoms.intern(&text)
            }
        };
        Ok(atom)
    }
    fn parse_number(&mut self) -> Result<Value, JsError> {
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
        self.input_str()[start..pos]
            .parse::<f64>()
            .map(Value::from_number)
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
        if self.peek() == Some(b'}') {
            self.pos += 1;
        let mut is_first = true;
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
            is_first = false;
            let atom = self.parse_key_atom()?;
            self.skip_ws();
            let start = self.pos;
            let value = self.parse_value(depth)?;
            self.root_value(value);
            self.skip_ws();
            match self.peek() {
            }
        }
        let source = Span::new(start as u32, self.pos as u32);
                }
            }
                }
            }
        }
    }
            }
        }
    }
        let Self { entries, entry_sources, sources, .. } = self;
            sources.push_entry(id, atom, value, source); }
        loop {
            self.root_value(value);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    if self.peek() == Some(b']') {
                }
            }
        }
    }
}
}
pub fn json_parse_into_heap(
) -> Result<Value, JsError> {
    let mut scratch = ParseScratch::default();
    parse_impl(input, heap, atoms, proto_obj, proto_arr, None, None, CacheSlot::Owned(None),
        &mut scratch)
    let mut scratch = ParseScratch {
        bytes: vm.scratch.take_bytes(),
        units: vm.scratch.take_u16(),
    };
    let result = parse_impl(input, heap, atoms, proto_obj, proto_arr, None, Some(proto_atom),
        CacheSlot::Borrowed(cache), &mut scratch);
    vm.scratch.put_bytes(core::mem::take(&mut scratch.bytes));
    vm.scratch.put_u16(core::mem::take(&mut scratch.units));
    result
#[optimize(size)]
    let taken = match heap.strings.try_take_parse_text(id) {
        Ok(taken) => taken,
        Err(err) => { heap.roots.pop_frame(base); return Err(err); }
    };
    let mut scratch = ParseScratch::default();
        CacheSlot::Owned(None), &mut scratch);
    let mut scratch = ParseScratch {
        bytes: vm.scratch.take_bytes(),
        units: vm.scratch.take_u16(),
    };
    let result = if let Some(src) = short_bytes {
            None, None, CacheSlot::Borrowed(cache), &mut scratch);
        result
    } else {
        let base = vm.enter_roots();
        vm.root_temp(Value::from_string(id));
        vm.heap.ensure_parse_text_room(id);
        match vm.heap.strings.try_take_parse_text(id) {
            Ok(taken) => {
                let (heap, atoms, cache) = vm.json_parse_parts();
                let result = parse_impl(taken.as_str(), heap, atoms, object_proto,
                    array_proto, None, None, CacheSlot::Borrowed(cache), &mut scratch);
                heap.strings.restore_parse_text(taken); vm.exit_roots(base); result
            }
            Err(err) => { vm.exit_roots(base); Err(err) }
        }
    };
    vm.scratch.put_bytes(core::mem::take(&mut scratch.bytes));
    vm.scratch.put_u16(core::mem::take(&mut scratch.units));
    result
#[optimize(size)]
pub(crate) fn validate_json_primitive_impl(input: &str) -> Result<(), JsError> {
    if input.is_empty() || trimmed != input {
    let mut scratch = ParseScratch::default();
        CacheSlot::Owned(None), &mut scratch)?;
    Ok(())
}

    scratch: &mut ParseScratch,
) -> Result<Value, JsError> {
        sources, reject_proto, shape_cache, scratch)
    mut sources: Option<&mut JsonSources>, reject_proto: Option<Atom>, shape_cache: CacheSlot<'b>,
    scratch: &mut ParseScratch,
    if let Some(s) = sources.as_deref_mut() { s.set_input(input.unwrap_or("")); }
    let mut parser = Parser {
        input, bytes, pos: 0, heap, atoms, scratch, proto_obj, proto_arr, sources, reject_proto,
    };
    let result = parser.parse_document();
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
pub(crate) fn is_callable(header: &ObjHeader) -> bool {
    header.flags & FLAG_CALLABLE != 0
}
#[cfg(test)]
