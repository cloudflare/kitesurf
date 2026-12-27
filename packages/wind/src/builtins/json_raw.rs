// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cold heap-only JSON serializer for the slow path.

use smallvec::SmallVec;

use super::buf::JsonBuf;
use super::fast::{write_f64_to_buf, write_i32_to_buf};
use super::members::read_plain_property_fast;
use super::stringify::{AsciiIndent, FastError, write_json_key, write_string, write_utf16_json};
use super::{is_callable, type_error};
use crate::atom::{Atom, AtomTable, format_u32};
use crate::error::JsError;
use crate::heap::{DenseView, ElementsKind, Heap, ObjHeader, ObjectKind};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};

/// Serializes `value` as JSON, returning `None` for top-level omitted values.
/// Lossy conversion is safe because lone surrogates are escaped before reaching the builder.
pub fn json_stringify_value(
    value: Value,
    heap: &Heap,
    atoms: &AtomTable,
    space: Option<&str>,
) -> Result<Option<String>, JsError> {
    let gap = space.unwrap_or("");
    let indent_buf;
    let indent = if !gap.is_empty() && gap.is_ascii() {
        indent_buf = AsciiIndent::new(gap.as_bytes());
        Some(&indent_buf)
    } else {
        None
    };
    let mut raw = Raw {
        out: JsonBuf::default(),
        gap,
        indent,
        stack: SmallVec::new(),
        heap,
        atoms,
    };
    let written = match raw.write_value(value, 0) {
        Ok(written) => written,
        Err(FastError::Error(error)) => return Err(error),
        Err(FastError::Fallback) => return Ok(None),
    };
    if !written {
        return Ok(None);
    }
    raw.out.check().map_err(into_js)?;
    Ok(Some(raw.out.into_lossy_string()))
}

fn into_js(error: FastError) -> JsError {
    match error {
        FastError::Error(error) => error,
        FastError::Fallback => type_error("JSON serialization failed"),
    }
}

struct Raw<'a> {
    out: JsonBuf,
    gap: &'a str,
    indent: Option<&'a AsciiIndent>,
    stack: SmallVec<[ObjectId; 8]>,
    heap: &'a Heap,
    atoms: &'a AtomTable,
}

impl Raw<'_> {
    fn newline_indent(&mut self, depth: usize) {
        if self.gap.is_empty() {
            return;
        }
        if let Some(indent) = self.indent {
            let end = 2 + depth * usize::from(indent.gap_len);
            if end <= indent.buf.len() {
                self.out.push_ascii(&indent.buf[1..end]);
                return;
            }
        }
        self.out.push_byte(b'\n');
        for _ in 0..depth {
            push_utf8(&mut self.out, self.gap);
        }
    }

    fn write_member_separator(&mut self, first: bool, depth: usize) {
        if self.gap.is_empty() {
            if !first {
                self.out.push_byte(b',');
            }
            return;
        }
        if let Some(indent) = self.indent {
            let end = 2 + (depth + 1) * usize::from(indent.gap_len);
            if end <= indent.buf.len() {
                self.out.push_ascii(&indent.buf[usize::from(first)..end]);
                return;
            }
        }
        if !first {
            self.out.push_byte(b',');
        }
        self.newline_indent(depth + 1);
    }

    fn write_colon(&mut self) {
        self.out.push_byte(b':');
        if !self.gap.is_empty() {
            self.out.push_byte(b' ');
        }
    }

    fn push_i32(&mut self, value: i32) {
        let mut buffer = [0u8; 12];
        let end = write_i32_to_buf(&mut buffer, 0, value);
        self.out.push_ascii(&buffer[..end]);
    }

    fn push_f64(&mut self, value: f64) {
        let mut buffer = [0u8; 32];
        let end = write_f64_to_buf(&mut buffer, 0, value);
        self.out.push_ascii(&buffer[..end]);
    }

    fn write_value(&mut self, value: Value, depth: usize) -> Result<bool, FastError> {
        let written = self.write_value_body(value, depth)?;
        self.out.check()?;
        Ok(written)
    }

    fn write_value_body(&mut self, value: Value, depth: usize) -> Result<bool, FastError> {
        crate::builtins::check_json_depth(depth).map_err(FastError::Error)?;
        if value.is_undefined() || value.is_symbol() {
            return Ok(false);
        }
        if value.is_null() {
            self.out.push_ascii(b"null");
            return Ok(true);
        }
        if let Some(flag) = value.as_bool() {
            let text: &[u8] = if flag { b"true" } else { b"false" };
            self.out.push_ascii(text);
            return Ok(true);
        }
        if value.is_i32() {
            self.push_i32(value.as_i32_unchecked());
            return Ok(true);
        }
        if value.is_f64() {
            self.push_f64(value.as_f64_unchecked());
            return Ok(true);
        }
        if let Some(id) = value.as_string() {
            write_string(&mut self.out, id, self.heap);
            return Ok(true);
        }
        if value.is_bigint() {
            return Err(FastError::Error(type_error(
                "Do not know how to serialize a BigInt",
            )));
        }
        let Some(id) = value.as_object() else {
            return Ok(false);
        };
        self.write_object(id, depth)
    }

    fn write_object(&mut self, id: ObjectId, depth: usize) -> Result<bool, FastError> {
        let header = self.heap.header(id);
        if is_callable(&header) {
            return Ok(false);
        }
        if self.stack.contains(&id) {
            return Err(FastError::Error(type_error(
                "Converting circular structure to JSON",
            )));
        }
        self.stack.push(id);
        let result = self.write_object_body(id, &header, depth);
        self.stack.pop();
        result.map(|()| true)
    }

    fn write_object_body(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        depth: usize,
    ) -> Result<(), FastError> {
        if header.kind == ObjectKind::Array || header.shape == ShapeId::DENSE_ARRAY {
            return self.write_array(header, depth);
        }
        self.write_plain_object(id, header, depth)
    }

    fn write_array(&mut self, header: &ObjHeader, depth: usize) -> Result<(), FastError> {
        let kind = header.elements.and_then(|id| self.heap.elements.get(id));
        let Some(kind) = kind else {
            self.out.push_ascii(b"[]");
            return Ok(());
        };
        if kind.is_empty() {
            self.out.push_ascii(b"[]");
            return Ok(());
        }
        let Some(dense) = kind.as_dense() else {
            return self.write_sparse_array(kind, depth);
        };
        match dense {
            DenseView::Empty => {
                self.out.push_ascii(b"[]");
                Ok(())
            }
            DenseView::I32(items) => {
                self.write_i32_array(items, depth);
                Ok(())
            }
            DenseView::F64(items) => {
                self.write_f64_array(items, depth);
                Ok(())
            }
            DenseView::Values(items) => self.write_value_array(items, depth),
        }
    }

    fn write_array_separator(&mut self, index: usize, depth: usize) {
        if index > 0 {
            self.out.push_byte(b',');
        }
        self.newline_indent(depth + 1);
    }

    fn write_i32_array(&mut self, items: &[i32], depth: usize) {
        self.out.push_ascii_byte(b'[');
        if self.gap.is_empty() {
            for (index, &item) in items.iter().enumerate() {
                if index > 0 {
                    self.out.push_ascii_byte(b',');
                }
                self.push_i32(item);
            }
        } else {
            for (index, &item) in items.iter().enumerate() {
                self.write_array_separator(index, depth);
                self.push_i32(item);
            }
            self.newline_indent(depth);
        }
        self.out.push_ascii_byte(b']');
    }

    fn write_f64_array(&mut self, items: &[f64], depth: usize) {
        self.out.push_ascii_byte(b'[');
        if self.gap.is_empty() {
            for (index, &item) in items.iter().enumerate() {
                if index > 0 {
                    self.out.push_ascii_byte(b',');
                }
                self.push_f64(item);
            }
        } else {
            for (index, &item) in items.iter().enumerate() {
                self.write_array_separator(index, depth);
                self.push_f64(item);
            }
            self.newline_indent(depth);
        }
        self.out.push_ascii_byte(b']');
    }

    fn write_value_array(&mut self, items: &[Value], depth: usize) -> Result<(), FastError> {
        self.out.push_ascii_byte(b'[');
        let compact = self.gap.is_empty();
        for (index, &value) in items.iter().enumerate() {
            if compact {
                if index > 0 {
                    self.out.push_ascii_byte(b',');
                }
            } else {
                self.write_array_separator(index, depth);
            }
            if value.is_empty() || !self.write_value(value, depth + 1)? {
                self.out.push_ascii(b"null");
            }
        }
        if !compact {
            self.newline_indent(depth);
        }
        self.out.push_ascii_byte(b']');
        Ok(())
    }

    fn write_sparse_array(&mut self, kind: &ElementsKind, depth: usize) -> Result<(), FastError> {
        let length = kind.len();
        self.out.push_ascii_byte(b'[');
        for index in 0..length {
            self.out.check()?;
            self.write_array_separator(index as usize, depth);
            if let Some(value) = kind.get(index)
                && self.write_value(value, depth + 1)?
            {
                continue;
            }
            self.out.push_ascii(b"null");
        }
        self.newline_indent(depth);
        self.out.push_ascii_byte(b']');
        Ok(())
    }

    fn write_plain_object(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        depth: usize,
    ) -> Result<(), FastError> {
        if header.shape == ShapeId::EMPTY && header.elements.is_none() {
            self.out.push_ascii(b"{}");
            return Ok(());
        }
        self.out.push_ascii_byte(b'{');
        let mut first = true;
        if header.elements.is_none() && header.shape != ShapeId::DICT {
            self.write_planned_object(id, header, depth, &mut first)?;
        } else {
            self.write_indexed_object(id, header, depth, &mut first)?;
        }
        if !first && !self.gap.is_empty() {
            self.newline_indent(depth);
        }
        self.out.push_ascii_byte(b'}');
        Ok(())
    }

    fn write_planned_object(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        depth: usize,
        first: &mut bool,
    ) -> Result<(), FastError> {
        let slots = collect_shape_slots(self.heap, header.shape)?;
        if slots.iter().any(|(atom, _)| {
            self.atoms
                .resolve(*atom)
                .is_some_and(|key| array_index(key).is_some())
        }) {
            return self.write_indexed_object(id, header, depth, first);
        }
        for (atom, offset) in slots {
            let Some(key) = self.atoms.resolve(atom) else {
                continue;
            };
            let value = read_plain_property_fast(self.heap, id, header, offset);
            if is_omitted(value, self.heap) {
                continue;
            }
            self.write_member_separator(*first, depth);
            *first = false;
            write_json_key(&mut self.out, key);
            self.write_colon();
            self.write_value(value, depth + 1)?;
        }
        Ok(())
    }

    fn write_indexed_object(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        depth: usize,
        first: &mut bool,
    ) -> Result<(), FastError> {
        if header.kind == ObjectKind::BoxedString {
            self.write_characters(id, depth, first);
        }
        let named = named_members(self.heap, id, header)?;
        let indexed = indexed_members(self.heap, self.atoms, header, &named);
        for (index, value) in indexed {
            if is_omitted(value, self.heap) {
                continue;
            }
            self.write_member_separator(*first, depth);
            *first = false;
            self.push_index_key(index);
            self.write_colon();
            self.write_value(value, depth + 1)?;
        }
        for (atom, value) in named {
            let Some(key) = self.atoms.resolve(atom) else {
                continue;
            };
            if array_index(key).is_some() || is_omitted(value, self.heap) {
                continue;
            }
            self.write_member_separator(*first, depth);
            *first = false;
            write_json_key(&mut self.out, key);
            self.write_colon();
            self.write_value(value, depth + 1)?;
        }
        Ok(())
    }

    fn write_characters(&mut self, id: ObjectId, depth: usize, first: &mut bool) {
        let text = self.heap.get_inline(id, 0).and_then(Value::as_string);
        let units = text.map_or_else(Vec::new, |text| self.heap.strings.code_units(text));
        for (index, &unit) in units.iter().enumerate() {
            self.write_member_separator(*first, depth);
            *first = false;
            self.push_index_key(index as u32);
            self.write_colon();
            write_utf16_json(&mut self.out, &[unit]);
        }
    }

    fn push_index_key(&mut self, index: u32) {
        let mut buffer = [0u8; 10];
        let digits = format_u32(index, &mut buffer);
        self.out.push_ascii_byte(b'"');
        self.out.push_ascii(digits.as_bytes());
        self.out.push_ascii_byte(b'"');
    }
}

fn push_utf8(out: &mut JsonBuf, text: &str) {
    if text.is_ascii() {
        out.push_ascii(text.as_bytes());
        return;
    }
    for character in text.chars() {
        let mut buffer = [0u16; 2];
        out.push_utf16(character.encode_utf16(&mut buffer));
    }
}

fn is_omitted(value: Value, heap: &Heap) -> bool {
    if value.is_undefined() || value.is_symbol() {
        return true;
    }
    value
        .as_object()
        .is_some_and(|id| is_callable(&heap.header(id)))
}

fn array_index(key: &str) -> Option<u32> {
    let digit = key.as_bytes().first()?.is_ascii_digit();
    if !digit || key.len() > 10 || (key.len() > 1 && key.starts_with('0')) {
        return None;
    }
    key.parse().ok().filter(|&index| index != u32::MAX)
}

fn collect_shape_slots(
    heap: &Heap,
    shape: ShapeId,
) -> Result<SmallVec<[(Atom, u16); 8]>, FastError> {
    let mut slots = SmallVec::new();
    let mut cursor = shape;
    while cursor.is_dynamic()
        && let Some(data) = heap.shapes.shape(cursor)
    {
        let atom = data.last_atom();
        let slot = data.last_slot();
        cursor = data.parent().unwrap_or(ShapeId::EMPTY);
        if atom.is_symbol() || !slot.flags.contains(PropertyFlags::ENUMERABLE) {
            continue;
        }
        if slot.flags.is_accessor() {
            continue;
        }
        slots.push((atom, slot.offset));
    }
    slots.reverse();
    Ok(slots)
}

fn named_members(
    heap: &Heap,
    id: ObjectId,
    header: &ObjHeader,
) -> Result<Vec<(Atom, Value)>, FastError> {
    if header.shape == ShapeId::DICT {
        let dict = heap
            .dict_of(header)
            .and_then(|dict| heap.dicts.get_raw(dict.raw()));
        let Some(dict) = dict else {
            return Ok(Vec::new());
        };
        let mut members = Vec::new();
        for entry in dict.iter() {
            if entry.atom.is_symbol() || !entry.flags.contains(PropertyFlags::ENUMERABLE) {
                continue;
            }
            if entry.flags.is_accessor() {
                continue;
            }
            members.push((entry.atom, entry.value));
        }
        return Ok(members);
    }
    let slots = collect_shape_slots(heap, header.shape)?;
    Ok(slots
        .into_iter()
        .map(|(atom, offset)| (atom, read_plain_property_fast(heap, id, header, offset)))
        .collect())
}

fn indexed_members(
    heap: &Heap,
    atoms: &AtomTable,
    header: &ObjHeader,
    named: &[(Atom, Value)],
) -> Vec<(u32, Value)> {
    let elements = header.elements.and_then(|id| heap.elements.get(id));
    let mut members: Vec<(u32, Value)> = match elements {
        Some(ElementsKind::Sparse(map)) => {
            map.iter().map(|(&index, &value)| (index, value)).collect()
        }
        Some(kind) => (0..kind.len())
            .filter_map(|index| Some((index, kind.get(index)?)))
            .collect(),
        None => Vec::new(),
    };
    members.retain(|(_, value)| !value.is_empty());
    members.extend(named.iter().filter_map(|&(atom, value)| {
        let index = array_index(atoms.resolve(atom)?)?;
        Some((index, value))
    }));
    members.sort_by_key(|&(index, _)| index);
    members.dedup_by_key(|&mut (index, _)| index);
    members
}
