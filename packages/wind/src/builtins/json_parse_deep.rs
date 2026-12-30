// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Iterative parser for JSON nested deeper than `MAX_JSON_DEPTH`, keeping the
//! recursive fast path untouched for ordinary documents.

use alloc::vec::Vec;

use crate::atom::Atom;
use crate::error::{ErrorKind, JsError, Span};
use crate::heap::{ElementsKind, Heap, ObjHeader, ObjectKind, SlabClass};
use crate::value::{ObjectId, ShapeId, Value};

use super::super::json_errors::unexpected_token;
use super::shape_cache::ShapeHint;
use super::{ParsedStr, Parser};

enum DeepFrame {
    Array {
        base: u32,
        root_base: u32,
        all_i32: bool,
        all_number: bool,
    },
    Object {
        base: u32,
        root_base: u32,
        key: Atom,
    },
}

impl DeepFrame {
    fn is_object(&self) -> bool {
        matches!(self, Self::Object { .. })
    }
}

enum DeepStep {
    Entered,
    Value(Value, usize),
}

#[cold]
#[inline(never)]
fn stack_limit_error() -> JsError {
    JsError::new(ErrorKind::RangeError, "Maximum call stack size exceeded")
}

#[cold]
#[inline(never)]
fn grow_deep_vec<T>(heap: &mut Heap, list: &mut Vec<T>) -> Result<(), JsError> {
    let cap = list.capacity();
    let elem = core::mem::size_of::<T>();
    let old_bytes = cap.saturating_mul(elem);
    let add = cap.max(64);
    let new_bytes = cap.saturating_add(add).saturating_mul(elem);
    if new_bytes >= 128 * 1024 {
        heap.ensure_growth_room_below(list.as_ptr() as usize, old_bytes, new_bytes);
    }
    list.try_reserve(add).map_err(|_| stack_limit_error())
}

#[inline]
fn push_deep<T>(heap: &mut Heap, list: &mut Vec<T>, item: T) -> Result<(), JsError> {
    if list.len() == list.capacity() {
        grow_deep_vec(heap, list)?;
    }
    list.push(item);
    Ok(())
}

fn to_u32(len: usize) -> Result<u32, JsError> {
    u32::try_from(len).map_err(|_| stack_limit_error())
}

fn pop_src_base(src_bases: &mut Vec<u32>, has_sources: bool) -> usize {
    if has_sources {
        src_bases.pop().unwrap_or(0) as usize
    } else {
        0
    }
}

#[optimize(size)]
fn pack_deep_array(values: &[Value], all_i32: bool, all_number: bool) -> ElementsKind {
    if all_i32 && !values.is_empty() && values.len() <= 3 {
        let mut data = [0; 3];
        for (slot, value) in data.iter_mut().zip(values) {
            *slot = value.as_i32_unchecked();
        }
        return ElementsKind::InlineI32 {
            len: values.len() as u8,
            data,
        };
    }
    if all_i32 {
        return ElementsKind::PackedI32(
            values
                .iter()
                .map(|value| value.as_i32_unchecked())
                .collect(),
        );
    }
    if let [value] = values
        && !value.is_empty()
    {
        return ElementsKind::InlineValue(*value);
    }
    if all_number {
        return ElementsKind::PackedF64(
            values
                .iter()
                .map(|value| value.as_f64().unwrap_or(f64::NAN))
                .collect(),
        );
    }
    ElementsKind::PackedValues(values.to_vec())
}

impl Parser<'_, '_> {
    #[optimize(size)]
    fn alloc_deep_object(&mut self, compound: bool) -> ObjectId {
        let (kind, shape, proto) = if compound {
            (ObjectKind::Array, ShapeId::DENSE_ARRAY, self.proto_arr)
        } else {
            (ObjectKind::Ordinary, ShapeId::EMPTY, self.proto_obj)
        };
        let mut header = ObjHeader::new(kind);
        header.shape = shape;
        header.proto = proto;
        let id = self.heap.alloc_object(SlabClass::Class0, header);
        self.root_value(Value::from_object(id));
        id
    }

    #[optimize(size)]
    fn parse_deep_key_atom(&mut self) -> Result<Atom, JsError> {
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

    #[cold]
    #[inline(never)]
    pub(super) fn parse_deep_object(&mut self) -> Result<(Value, ShapeHint), JsError> {
        self.parse_deep().map(|value| (value, ShapeHint::NONE))
    }

    #[cold]
    #[inline(never)]
    pub(super) fn parse_deep_array(&mut self) -> Result<Value, JsError> {
        self.parse_deep()
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn parse_deep(&mut self) -> Result<Value, JsError> {
        // JS literal fast-parsing falls back to the JS compiler past MAX_JSON_DEPTH
        // so source nesting limits stay enforced by the JS parser.
        if self.reject_proto.is_some() {
            return Err(self.fault("Too much nesting"));
        }
        let deep_roots = self.heap.roots.push_frame();
        let (entry_base, src_base, arr_base) = (
            self.entries.len(),
            self.entry_sources.len(),
            self.array_values.len(),
        );
        let result = self.parse_deep_inner();
        if result.is_err() {
            self.entries.truncate(entry_base);
            self.entry_sources.truncate(src_base);
            self.array_values.truncate(arr_base);
        }
        self.heap.roots.pop_frame(deep_roots);
        result
    }

    #[optimize(size)]
    fn parse_deep_inner(&mut self) -> Result<Value, JsError> {
        let mut frames: Vec<DeepFrame> = Vec::new();
        let mut src_bases: Vec<u32> = Vec::new();
        loop {
            let (value, start) = match self.open_or_parse_deep(&mut frames, &mut src_bases)? {
                DeepStep::Entered => continue,
                DeepStep::Value(value, start) => (value, start),
            };
            if let Some(root) = self.deliver_deep(&mut frames, &mut src_bases, value, start)? {
                return Ok(root);
            }
        }
    }

    #[optimize(size)]
    fn open_or_parse_deep(
        &mut self,
        frames: &mut Vec<DeepFrame>,
        src_bases: &mut Vec<u32>,
    ) -> Result<DeepStep, JsError> {
        self.skip_ws();
        let start = self.pos;
        let byte = self
            .peek()
            .ok_or_else(|| unexpected_token(self.input_str(), self.pos))?;
        match byte {
            b'{' => self.open_deep_object(frames, src_bases),
            b'[' => self.open_deep_array(frames, src_bases),
            _ => Ok(DeepStep::Value(self.parse_value(0)?, start)),
        }
    }

    #[optimize(size)]
    fn open_deep_object(
        &mut self,
        frames: &mut Vec<DeepFrame>,
        src_bases: &mut Vec<u32>,
    ) -> Result<DeepStep, JsError> {
        self.pos += 1;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            let id = self.alloc_deep_object(false);
            return Ok(DeepStep::Value(Value::from_object(id), 0));
        }
        let key = self.parse_deep_key(true)?;
        let base = to_u32(self.entries.len())?;
        let root_base = to_u32(self.heap.roots.len())?;
        if self.sources.is_some() {
            let sb = to_u32(self.entry_sources.len())?;
            push_deep(self.heap, src_bases, sb)?;
        }
        push_deep(
            self.heap,
            frames,
            DeepFrame::Object {
                base,
                root_base,
                key,
            },
        )?;
        Ok(DeepStep::Entered)
    }

    #[optimize(size)]
    fn open_deep_array(
        &mut self,
        frames: &mut Vec<DeepFrame>,
        src_bases: &mut Vec<u32>,
    ) -> Result<DeepStep, JsError> {
        self.pos += 1;
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            let id = self.alloc_deep_object(true);
            return Ok(DeepStep::Value(Value::from_object(id), 0));
        }
        let base = to_u32(self.array_values.len())?;
        let root_base = to_u32(self.heap.roots.len())?;
        if self.sources.is_some() {
            let sb = to_u32(self.entry_sources.len())?;
            push_deep(self.heap, src_bases, sb)?;
        }
        push_deep(
            self.heap,
            frames,
            DeepFrame::Array {
                base,
                root_base,
                all_i32: true,
                all_number: true,
            },
        )?;
        Ok(DeepStep::Entered)
    }

    #[optimize(size)]
    fn parse_deep_key(&mut self, is_first: bool) -> Result<Atom, JsError> {
        if self.peek() != Some(b'"') {
            let what = if is_first {
                "Expected property name or '}'"
            } else {
                "Expected double-quoted property name"
            };
            return Err(self.fault(what));
        }
        let atom = self.parse_deep_key_atom()?;
        self.skip_ws();
        if self.peek() != Some(b':') {
            return Err(self.fault("Expected ':' after property name"));
        }
        self.pos += 1;
        self.skip_ws();
        Ok(atom)
    }

    #[optimize(size)]
    fn deliver_deep(
        &mut self,
        frames: &mut Vec<DeepFrame>,
        src_bases: &mut Vec<u32>,
        mut value: Value,
        start: usize,
    ) -> Result<Option<Value>, JsError> {
        loop {
            let Some(is_object) = frames.last().map(DeepFrame::is_object) else {
                return Ok(Some(value));
            };
            let closed = if is_object {
                self.deliver_deep_object(frames, src_bases, value, start)?
            } else {
                self.deliver_deep_array(frames, src_bases, value, start)?
            };
            let Some(next) = closed else {
                return Ok(None);
            };
            value = next;
        }
    }

    #[optimize(size)]
    fn deliver_deep_object(
        &mut self,
        frames: &mut Vec<DeepFrame>,
        src_bases: &mut Vec<u32>,
        value: Value,
        start: usize,
    ) -> Result<Option<Value>, JsError> {
        let Some(&DeepFrame::Object { base, key, .. }) = frames.last() else {
            return Ok(None);
        };
        if self.sources.is_some() && !value.is_object() {
            let rel = self.entries.len() - base as usize;
            let span = Span::new(start as u32, self.pos as u32);
            push_deep(self.heap, &mut self.entry_sources, (rel, span))?;
        }
        if value.is_gc_managed() {
            self.heap.roots.push(value);
        }
        push_deep(self.heap, &mut self.entries, (key, value))?;
        self.skip_ws();
        match self.peek() {
            Some(b',') => {
                self.pos += 1;
                self.skip_ws();
                let next_key = self.parse_deep_key(false)?;
                if let Some(DeepFrame::Object { key, .. }) = frames.last_mut() {
                    *key = next_key;
                }
                Ok(None)
            }
            Some(b'}') => {
                self.pos += 1;
                let Some(DeepFrame::Object {
                    base, root_base, ..
                }) = frames.pop()
                else {
                    return Ok(None);
                };
                let src_base = pop_src_base(src_bases, self.sources.is_some());
                let (obj, _) = self.finish_object(base as usize, src_base);
                self.heap.roots.truncate(root_base as usize);
                Ok(Some(obj))
            }
            _ => Err(self.fault("Expected ',' or '}' after property value")),
        }
    }

    #[optimize(size)]
    fn deliver_deep_array(
        &mut self,
        frames: &mut Vec<DeepFrame>,
        src_bases: &mut Vec<u32>,
        value: Value,
        start: usize,
    ) -> Result<Option<Value>, JsError> {
        let Some(DeepFrame::Array {
            base,
            all_i32,
            all_number,
            ..
        }) = frames.last_mut()
        else {
            return Ok(None);
        };
        let base_idx = *base as usize;
        *all_i32 &= value.is_i32();
        *all_number &= value.is_number();
        if self.sources.is_some() && !value.is_object() {
            let rel = self.array_values.len() - base_idx;
            let span = Span::new(start as u32, self.pos as u32);
            push_deep(self.heap, &mut self.entry_sources, (rel, span))?;
        }
        if value.is_gc_managed() {
            self.heap.roots.push(value);
        }
        push_deep(self.heap, &mut self.array_values, value)?;
        self.skip_ws();
        match self.peek() {
            Some(b',') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    return Err(unexpected_token(self.input_str(), self.pos));
                }
                Ok(None)
            }
            Some(b']') => {
                self.pos += 1;
                let Some(DeepFrame::Array {
                    base,
                    root_base,
                    all_i32,
                    all_number,
                }) = frames.pop()
                else {
                    return Ok(None);
                };
                let src_base = pop_src_base(src_bases, self.sources.is_some());
                let arr = self.finish_deep_array(base as usize, src_base, all_i32, all_number);
                self.heap.roots.truncate(root_base as usize);
                Ok(Some(arr))
            }
            _ => Err(self.fault("Expected ',' or ']' after array element")),
        }
    }

    #[optimize(size)]
    fn finish_deep_array(
        &mut self,
        base: usize,
        src_base: usize,
        all_i32: bool,
        all_number: bool,
    ) -> Value {
        let id = self.alloc_deep_object(true);
        let packed = pack_deep_array(&self.array_values[base..], all_i32, all_number);
        let elements = self.heap.alloc_elements(packed);
        let mut header = self.heap.header(id);
        header.elements = Some(elements);
        self.heap.set_header(id, &header);
        if src_base < self.entry_sources.len() {
            self.flush_array_sources(base, src_base, id);
        }
        self.array_values.truncate(base);
        Value::from_object(id)
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn flush_array_sources(&mut self, base: usize, src_base: usize, id: ObjectId) {
        let Self {
            array_values,
            entry_sources,
            sources,
            atoms,
            ..
        } = self;
        let Some(sources) = sources.as_deref_mut() else {
            entry_sources.truncate(src_base);
            return;
        };
        for (rel, source) in entry_sources.drain(src_base..) {
            let Some(&value) = array_values.get(base + rel) else {
                continue;
            };
            let key = atoms.intern_u32(rel as u32);
            sources.push_entry(id, key, value, source);
        }
    }
}

#[cfg(test)]
#[path = "json_parse_deep_tests.rs"]
mod tests;
