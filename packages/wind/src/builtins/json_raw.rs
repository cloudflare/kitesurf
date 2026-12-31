// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cold heap-only JSON serializer for the slow path.

use alloc::string::String;

use smallvec::SmallVec;

use super::buf::JsonBuf;
use super::members::{
    array_index, collect_shape_slots, has_index_key, indexed_members, named_members,
    push_index_key, read_plain_property_fast, write_characters,
};
use super::stringify::{
    FastError, Indent, PrimitiveOutcome, push_f64_buf, push_i32_buf, write_json_key,
    write_number_array, write_primitive_json,
};
use super::{is_callable, type_error};
use crate::atom::AtomTable;
use crate::error::JsError;
use crate::heap::{DenseView, ElementsKind, Heap, ObjHeader, ObjectKind};
use crate::value::{ObjectId, ShapeId, Value};

/// Serializes `value` as JSON, returning `None` for top-level omitted values.
/// Lossy conversion is safe because lone surrogates are escaped before reaching the builder.
pub fn json_stringify_value(
    value: Value,
    heap: &Heap,
    atoms: &AtomTable,
    space: Option<&str>,
) -> Result<Option<String>, JsError> {
    let mut raw = Raw {
        out: JsonBuf::default().with_limit(heap.strings.max_string_units() as usize),
        indent: Indent::new(space.unwrap_or("")),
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
    indent: Indent<'a>,
    stack: SmallVec<[ObjectId; 8]>,
    heap: &'a Heap,
    atoms: &'a AtomTable,
}

impl Raw<'_> {
    fn write_value(&mut self, value: Value, depth: usize) -> Result<bool, FastError> {
        let written = self.write_value_body(value, depth)?;
        self.out.check()?;
        Ok(written)
    }

    fn write_value_body(&mut self, value: Value, depth: usize) -> Result<bool, FastError> {
        crate::builtins::check_json_depth(depth).map_err(FastError::Error)?;
        match write_primitive_json(&mut self.out, value, self.heap) {
            PrimitiveOutcome::Written => Ok(true),
            PrimitiveOutcome::Omitted => Ok(false),
            PrimitiveOutcome::BigInt => Err(FastError::Error(type_error(
                "Do not know how to serialize a BigInt",
            ))),
            PrimitiveOutcome::Object(id) => self.write_object(id, depth),
        }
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
            return self.write_array(id, header, depth);
        }
        self.write_plain_object(id, header, depth)
    }

    fn write_array(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        depth: usize,
    ) -> Result<(), FastError> {
        if header.kind == ObjectKind::Array
            && header.elements.is_none()
            && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0
        {
            return self.write_inline_array(id, header.aux_u32, depth);
        }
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

    #[inline(never)]
    fn write_inline_array(
        &mut self,
        id: ObjectId,
        len: u32,
        depth: usize,
    ) -> Result<(), FastError> {
        let mut buf = [Value::EMPTY; 4];
        let items = self.heap.copy_inline_elements(id, len, &mut buf);
        self.write_value_array(items, depth)
    }

    fn write_i32_array(&mut self, items: &[i32], depth: usize) {
        write_number_array(&mut self.out, &self.indent, depth, items, push_i32_buf);
    }

    fn write_f64_array(&mut self, items: &[f64], depth: usize) {
        write_number_array(&mut self.out, &self.indent, depth, items, push_f64_buf);
    }

    fn write_value_array(&mut self, items: &[Value], depth: usize) -> Result<(), FastError> {
        self.out.push_ascii_byte(b'[');
        let compact = self.indent.is_empty();
        for (index, &value) in items.iter().enumerate() {
            if compact {
                if index > 0 {
                    self.out.push_ascii_byte(b',');
                }
            } else {
                self.indent.array_separator(&mut self.out, index, depth);
            }
            if value.is_empty() || !self.write_value(value, depth + 1)? {
                self.out.push_ascii(b"null");
            }
        }
        if !compact {
            self.indent.newline(&mut self.out, depth);
        }
        self.out.push_ascii_byte(b']');
        Ok(())
    }

    fn write_sparse_array(&mut self, kind: &ElementsKind, depth: usize) -> Result<(), FastError> {
        let length = kind.len();
        self.out.push_ascii_byte(b'[');
        for index in 0..length {
            self.out.check()?;
            self.indent
                .array_separator(&mut self.out, index as usize, depth);
            if let Some(value) = kind.get(index)
                && self.write_value(value, depth + 1)?
            {
                continue;
            }
            self.out.push_ascii(b"null");
        }
        self.indent.newline(&mut self.out, depth);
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
        if !first {
            self.indent.newline(&mut self.out, depth);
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
        let slots = collect_shape_slots(self.heap, header.shape, false)?;
        if has_index_key(self.atoms, &slots) {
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
            self.indent.member_separator(&mut self.out, *first, depth);
            *first = false;
            write_json_key(&mut self.out, key);
            self.indent.colon(&mut self.out);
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
            write_characters(&mut self.out, &self.indent, self.heap, id, depth, first);
        }
        let named = named_members(self.heap, id, header, false)?;
        let indexed = indexed_members(self.heap, self.atoms, id, header, &named);
        for (index, value) in indexed {
            if is_omitted(value, self.heap) {
                continue;
            }
            self.indent.member_separator(&mut self.out, *first, depth);
            *first = false;
            push_index_key(&mut self.out, index);
            self.indent.colon(&mut self.out);
            self.write_value(value, depth + 1)?;
        }
        for (atom, value) in named {
            let Some(key) = self.atoms.resolve(atom) else {
                continue;
            };
            if array_index(key).is_some() || is_omitted(value, self.heap) {
                continue;
            }
            self.indent.member_separator(&mut self.out, *first, depth);
            *first = false;
            write_json_key(&mut self.out, key);
            self.indent.colon(&mut self.out);
            self.write_value(value, depth + 1)?;
        }
        Ok(())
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
