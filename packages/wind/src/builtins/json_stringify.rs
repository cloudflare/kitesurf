// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The single-pass direct JSON serializer, its primitive and string writers, and entrypoints.
//! Object member enumeration lives in `json_members.rs`.

use smallvec::SmallVec;

use super::buf::JsonBuf;
use super::members::needs_lookup;
use super::{Ctx, JsonWork, is_callable};
use crate::atom::{Atom, AtomTable};
use crate::error::JsError;
use crate::heap::{ElementsKind, FLAG_CALLABLE, Heap, ObjHeader, ObjectKind};
use crate::string::{JsStringData, Text};
use crate::value::{ObjectId, ShapeId, StringId, Value};
use crate::vm::name_lists::{JSON_LAYOUTS, JsonLayoutEntry};
use crate::vm::Vm;

pub(crate) enum DirectResult {
    Value(StringId),
    Omitted,
    Fallback,
}

pub(super) enum FastError {
    Fallback,
    Error(JsError),
}

pub(super) const DIGITS2: &[u8; 200] = b"\
00010203040506070809\
10111213141516171819\
20212223242526272829\
30313233343536373839\
40414243444546474849\
50515253545556575859\
60616263646566676869\
70717273747576777879\
80818283848586878889\
90919293949596979899";

pub(super) struct AsciiIndent {
    pub(super) gap_len: u8,
    pub(super) buf: [u8; 64],
}

impl AsciiIndent {
    pub(super) fn new(gap: &[u8]) -> Self {
        let mut buf = [0u8; 64];
        buf[0] = b',';
        buf[1] = b'\n';
        for index in 2..64 {
            buf[index] = gap[(index - 2) % gap.len()];
        }
        Self {
            gap_len: gap.len() as u8,
            buf,
        }
    }
}

pub(super) enum Mode<'a> {
    Direct {
        object_proto: Option<ObjectId>,
        array_proto: Option<ObjectId>,
        date_proto: Option<ObjectId>,
        object_proto_plain: bool,
        array_proto_plain: bool,
        date_proto_plain: bool,
        other_plain_protos: SmallVec<[ObjectId; 8]>,
    },
    Picked(&'a mut super::picked::PickedState<'a>),
    Raw,
}

impl Mode<'_> {
    pub(super) fn is_direct(&self) -> bool {
        matches!(self, Self::Direct { .. } | Self::Picked(_))
    }
}

pub(super) struct Serializer<'a> {
    pub(super) out: JsonBuf,
    pub(super) gap: &'a str,
    pub(super) indent: Option<&'a AsciiIndent>,
    pub(super) stack: SmallVec<[ObjectId; 16]>,
    pub(super) mode: Mode<'a>,
}

pub(crate) fn json_stringify_direct(
    vm: &mut Vm,
    value: Value,
    gap: &str,
) -> Result<DirectResult, JsError> {
    let object_proto = vm.intrinsics.object_proto;
    let array_proto = vm.intrinsics.array_proto;
    let date_proto = vm.intrinsics.date_proto;
    let (object_proto_plain, array_proto_plain, date_proto_plain) = if value.is_object() {
        crate::vm::name_lists::json_plain_protos(vm)
    } else {
        (true, true, true)
    };
    let indent_buf;
    let indent = if !gap.is_empty() && gap.is_ascii() {
        indent_buf = AsciiIndent::new(gap.as_bytes());
        Some(&indent_buf)
    } else {
        None
    };
    let work = JsonWork::from_vm(vm);
    let (heap, atoms, layouts, scratch) = vm.json_stringify_parts();
    let mut serializer = Serializer {
        out: JsonBuf::from_scratch(scratch),
        gap,
        indent,
        stack: SmallVec::new(),
        mode: Mode::Direct {
            object_proto,
            array_proto,
            date_proto,
            object_proto_plain,
            array_proto_plain,
            date_proto_plain,
            other_plain_protos: SmallVec::new(),
        },
    };
    let result = {
        let ctx = Ctx {
            heap: &*heap,
            atoms: &*atoms,
            work: Some(&work),
        };
        serializer.write_root_direct(value, &ctx, layouts)
    };
    let out = serializer.out;
    let outcome = match result {
        Ok(true) => {
            let (id, scratch) = out.finish(&mut heap.strings);
            vm.return_json_buf(scratch);
            Ok(DirectResult::Value(id))
        }
        Ok(false) => {
            if let Some(buf) = out.into_reusable_buf() {
                vm.return_json_buf(buf);
            }
            Ok(DirectResult::Omitted)
        }
        Err(FastError::Fallback) => {
            if let Some(buf) = out.into_reusable_buf() {
                vm.return_json_buf(buf);
            }
            Ok(DirectResult::Fallback)
        }
        Err(FastError::Error(error)) => {
            if let Some(buf) = out.into_reusable_buf() {
                vm.return_json_buf(buf);
            }
            Err(error)
        }
    };
    work.restore(vm);
    outcome
}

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
    let mut serializer = Serializer {
        out: JsonBuf::default(),
        gap,
        indent,
        stack: SmallVec::new(),
        mode: Mode::Raw,
    };
    let ctx = Ctx {
        heap,
        atoms,
        work: None,
    };
    match serializer.write_value(value, &ctx, 0, None) {
        Ok(true) => Ok(Some(serializer.out.into_lossy_string())),
        Ok(false) => Ok(None),
        Err(FastError::Error(error)) => Err(error),
        Err(FastError::Fallback) => Ok(None),
    }
}

impl Serializer<'_> {
    pub(super) fn newline_indent(&mut self, depth: usize) {
        if self.gap.is_empty() {
            return;
        }
        if let Some(ind) = self.indent {
            let end = 2 + depth * usize::from(ind.gap_len);
            if end <= ind.buf.len() {
                self.out.push_ascii(&ind.buf[1..end]);
                return;
            }
        }
        self.newline_indent_slow(depth);
    }

    #[cold]
    #[inline(never)]
    fn newline_indent_slow(&mut self, depth: usize) {
        self.out.push_byte(b'\n');
        for _ in 0..depth {
            push_utf8(&mut self.out, self.gap);
        }
    }

    pub(super) fn write_member_separator(&mut self, first: bool, depth: usize) {
        if self.gap.is_empty() {
            if !first {
                self.out.push_byte(b',');
            }
            return;
        }
        if let Some(ind) = self.indent {
            let end = 2 + (depth + 1) * usize::from(ind.gap_len);
            if end <= ind.buf.len() {
                self.out.push_ascii(&ind.buf[usize::from(first)..end]);
                return;
            }
        }
        self.write_member_separator_slow(first, depth);
    }

    #[cold]
    #[inline(never)]
    fn write_member_separator_slow(&mut self, first: bool, depth: usize) {
        if !first {
            self.out.push_byte(b',');
        }
        self.newline_indent_slow(depth + 1);
    }

    #[optimize(size)]
    pub(super) fn write_colon(&mut self) {
        self.out.push_byte(b':');
        if !self.gap.is_empty() {
            self.out.push_byte(b' ');
        }
    }

    #[inline(never)]
    pub(super) fn write_date_iso(&mut self, t: f64) {
        let mut buf = [0u8; 29];
        match crate::builtins::date_math::format_iso_json_bytes(t, &mut buf) {
            Some(len) => self.out.push_ascii(&buf[..len]),
            None => self.out.push_ascii(b"null"),
        }
    }

    pub(super) fn write_value(
        &mut self,
        value: Value,
        ctx: &Ctx<'_>,
        depth: usize,
        layouts: Option<&mut [JsonLayoutEntry; JSON_LAYOUTS]>,
    ) -> Result<bool, FastError> {
        let written = self.write_value_body(value, ctx, depth, layouts)?;
        self.out.check()?;
        Ok(written)
    }

    fn write_value_body(
        &mut self,
        value: Value,
        ctx: &Ctx<'_>,
        depth: usize,
        layouts: Option<&mut [JsonLayoutEntry; JSON_LAYOUTS]>,
    ) -> Result<bool, FastError> {
        crate::builtins::check_json_depth(depth).map_err(FastError::Error)?;
        if value.is_undefined() || value.is_symbol() {
            return Ok(false);
        }
        if value.is_null() {
            self.out.push_ascii(b"null");
            return Ok(true);
        }
        if value.is_bool() {
            let text: &[u8] = if value == Value::TRUE {
                b"true"
            } else {
                b"false"
            };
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
            write_string(&mut self.out, id, ctx.heap);
            return Ok(true);
        }
        if value.is_bigint() {
            return self.bigint_error();
        }
        match value.as_object() {
            Some(id) => {
                ctx.charge_work(1).map_err(FastError::Error)?;
                self.write_object(id, ctx, depth, layouts)
            }
            None => Ok(false),
        }
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    pub(super) fn push_i32(&mut self, value: i32) {
        if (0..10).contains(&value) {
            self.out.push_ascii_byte(b'0' + value as u8);
            return;
        }
        if (10..100).contains(&value) {
            let index = (value as usize) * 2;
            self.out.push_ascii(&DIGITS2[index..index + 2]);
            return;
        }
        if (100..1000).contains(&value) {
            let hi = (value / 100) as u8;
            let rest = (value % 100) as usize * 2;
            let bytes = [b'0' + hi, DIGITS2[rest], DIGITS2[rest + 1]];
            self.out.push_ascii(&bytes);
            return;
        }
        self.push_i32_rest(value);
    }

    #[inline(never)]
    fn push_i32_rest(&mut self, value: i32) {
        let mut buf = [0u8; 12];
        let negative = value < 0;
        let mut n = value.unsigned_abs();
        let mut pos = buf.len();
        while n >= 100 {
            let rem = (n % 100) as usize * 2;
            pos -= 2;
            buf[pos] = DIGITS2[rem];
            buf[pos + 1] = DIGITS2[rem + 1];
            n /= 100;
        }
        if n >= 10 {
            let rem = n as usize * 2;
            pos -= 2;
            buf[pos] = DIGITS2[rem];
            buf[pos + 1] = DIGITS2[rem + 1];
        } else {
            pos -= 1;
            buf[pos] = b'0' + n as u8;
        }
        if negative {
            pos -= 1;
            buf[pos] = b'-';
        }
        self.out.push_ascii(&buf[pos..]);
    }

    #[inline]
    pub(super) fn push_f64(&mut self, value: f64) {
        if let Some((cur, pos)) = self.out.ensure_ascii_room(24) {
            let end = super::fast::write_f64_to_buf(cur, pos, value);
            self.out.set_pos(end);
            return;
        }
        let mut buffer = [0u8; 32];
        let end = super::fast::write_f64_to_buf(&mut buffer, 0, value);
        self.out.push_ascii(&buffer[..end]);
    }

    #[optimize(size)]
    pub(super) fn bigint_error<T>(&self) -> Result<T, FastError> {
        if self.mode.is_direct() {
            return Err(FastError::Fallback);
        }
        Err(FastError::Error(super::type_error(
            "Do not know how to serialize a BigInt",
        )))
    }

    fn write_object(
        &mut self,
        id: ObjectId,
        ctx: &Ctx<'_>,
        depth: usize,
        layouts: Option<&mut [JsonLayoutEntry; JSON_LAYOUTS]>,
    ) -> Result<bool, FastError> {
        let header = ctx.heap.header(id);
        self.write_object_with_header(id, &header, ctx, depth, layouts)
    }

    #[rustfmt::skip]
    pub(super) fn write_object_with_header(
        &mut self, id: ObjectId, header: &ObjHeader, ctx: &Ctx<'_>, depth: usize,
        layouts: Option<&mut [JsonLayoutEntry; JSON_LAYOUTS]>,
    ) -> Result<bool, FastError> {
        // write_layout calls this directly without re-entering write_value,
        // so the depth limit has to be enforced here as well.
        crate::builtins::check_json_depth(depth).map_err(FastError::Error)?;
        let direct = match &self.mode {
            Mode::Direct {
                object_proto, array_proto, object_proto_plain, array_proto_plain, ..
            } => Some((*object_proto, *array_proto, *object_proto_plain, *array_proto_plain)),
            Mode::Raw | Mode::Picked(_) => None,
        };
        if let Some((object_proto, array_proto, object_proto_plain, array_proto_plain)) = direct {
            let plain = header.kind == ObjectKind::Ordinary && header.aux_u32 == 0
                && (header.flags & FLAG_CALLABLE) == 0 && header.shape.is_dynamic()
                && header.elements.is_none() && header.proto == object_proto && object_proto_plain;
            if plain {
                self.write_cached_plain_object(id, header, ctx, depth, layouts)?;
                return Ok(true);
            }
            if header.kind == ObjectKind::Array && header.shape == ShapeId::DENSE_ARRAY
                && header.proto == array_proto && array_proto_plain {
                self.push_stack(id)?;
                let result = self.write_array(header, ctx, depth, layouts);
                self.pop_stack();
                return result.map(|()| true);
            }
        }
        self.write_object_slow(id, header, ctx, depth, layouts)
    }

    fn write_object_slow(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        ctx: &Ctx<'_>,
        depth: usize,
        layouts: Option<&mut [JsonLayoutEntry; JSON_LAYOUTS]>,
    ) -> Result<bool, FastError> {
        if header.kind == ObjectKind::Date && header.shape == ShapeId::EMPTY {
            let date_ok = match &self.mode {
                Mode::Direct {
                    date_proto,
                    date_proto_plain,
                    ..
                } => header.proto == *date_proto && *date_proto_plain,
                Mode::Picked(state) => header.proto == state.date_proto && state.date_proto_plain,
                Mode::Raw => false,
            };
            if date_ok {
                self.write_date_iso(f64::from_bits(header.payload));
                return Ok(true);
            }
        }
        if matches!(&self.mode, Mode::Picked(_)) {
            return self.write_picked_object_entry(id, header, ctx, depth);
        }
        if self.mode.is_direct()
            && (is_exotic(header)
                || is_raw_json_header(header)
                || is_boxed_wrapper_header(header)
                || needs_lookup(header)
                || !self.is_plain_proto(ctx.heap, header.proto))
        {
            return Err(FastError::Fallback);
        }
        if is_callable(header) {
            if self.mode.is_direct() && has_own(ctx.heap, header, Atom::TO_JSON) {
                return Err(FastError::Fallback);
            }
            return Ok(false);
        }
        let is_array = header.kind == ObjectKind::Array || header.shape == ShapeId::DENSE_ARRAY;
        if is_array
            && self.mode.is_direct()
            && header.shape != ShapeId::DENSE_ARRAY
            && has_own(ctx.heap, header, Atom::TO_JSON)
        {
            return Err(FastError::Fallback);
        }
        self.push_stack(id)?;
        let result = if is_array {
            self.write_array(header, ctx, depth, layouts)
        } else {
            self.write_plain_object(id, header, ctx, depth, layouts)
        };
        self.pop_stack();
        result.map(|()| true)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    pub(super) fn push_stack(&mut self, id: ObjectId) -> Result<(), FastError> {
        if !self.stack.is_empty() && self.stack.contains(&id) {
            return Err(circular_error());
        }
        self.stack.push(id);
        Ok(())
    }

    #[inline(always)]
    pub(super) fn pop_stack(&mut self) {
        self.stack.pop();
    }

    pub(super) fn is_plain_proto(&mut self, heap: &Heap, proto: Option<ObjectId>) -> bool {
        let Some(id) = proto else {
            return true;
        };
        let (object_proto, array_proto, object_proto_plain, array_proto_plain, other_plain_protos) =
            match &mut self.mode {
                Mode::Direct {
                    object_proto,
                    array_proto,
                    object_proto_plain,
                    array_proto_plain,
                    other_plain_protos,
                    ..
                } => (
                    *object_proto,
                    *array_proto,
                    *object_proto_plain,
                    *array_proto_plain,
                    other_plain_protos,
                ),
                Mode::Picked(state) => {
                    let state = &mut **state;
                    (
                        state.object_proto,
                        state.array_proto,
                        state.object_proto_plain,
                        state.array_proto_plain,
                        &mut state.other_plain_protos,
                    )
                }
                Mode::Raw => return true,
            };
        if Some(id) == object_proto {
            return object_proto_plain;
        }
        if Some(id) == array_proto {
            return array_proto_plain;
        }
        if other_plain_protos.contains(&id) {
            return true;
        }
        let mut current = Some(id);
        while let Some(current_id) = current {
            let header = heap.header(current_id);
            if is_exotic(&header) || has_own(heap, &header, Atom::TO_JSON) {
                return false;
            }
            current = header.proto;
        }
        if other_plain_protos.len() < 8 {
            other_plain_protos.push(id);
        }
        true
    }

    pub(super) fn write_array(
        &mut self,
        header: &ObjHeader,
        ctx: &Ctx<'_>,
        depth: usize,
        layouts: Option<&mut [JsonLayoutEntry; JSON_LAYOUTS]>,
    ) -> Result<(), FastError> {
        let kind = header.elements.and_then(|id| ctx.heap.elements.get(id));
        let Some(kind) = kind else {
            self.out.push_ascii(b"[]");
            return Ok(());
        };
        if kind.is_empty() {
            self.out.push_ascii(b"[]");
            return Ok(());
        }
        match kind {
            ElementsKind::Empty => {
                self.out.push_ascii(b"[]");
                Ok(())
            }
            ElementsKind::PackedI32(items) => {
                self.write_i32_array(items, depth);
                Ok(())
            }
            ElementsKind::PackedF64(items) => {
                self.write_f64_array(items, depth);
                Ok(())
            }
            ElementsKind::PackedValues(items) => self.write_value_array(items, ctx, depth, layouts),
            ElementsKind::InlineI32 { len, data } => {
                let items = ElementsKind::inline_i32_slice(*len, data);
                self.write_i32_array(items, depth);
                Ok(())
            }
            ElementsKind::InlineValue(value) => {
                self.write_value_array(core::slice::from_ref(value), ctx, depth, layouts)
            }
            ElementsKind::Sparse(_) => self.write_sparse_array(kind, ctx, depth, layouts),
        }
    }

    fn write_array_separator(&mut self, index: usize, depth: usize) {
        if index > 0 {
            self.out.push_byte(b',');
        }
        self.newline_indent(depth + 1);
    }

    pub(super) fn write_i32_array(&mut self, items: &[i32], depth: usize) {
        if self.gap.is_empty()
            && items.len() <= 4096
            && let Some((cur, mut pos)) = self.out.ensure_ascii_room(items.len() * 12 + 2)
        {
            cur[pos] = b'[';
            pos += 1;
            for (index, &item) in items.iter().enumerate() {
                if index > 0 {
                    cur[pos] = b',';
                    pos += 1;
                }
                pos = super::fast::write_i32_to_buf(cur, pos, item);
            }
            cur[pos] = b']';
            self.out.set_pos(pos + 1);
            return;
        }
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

    pub(super) fn write_f64_array(&mut self, items: &[f64], depth: usize) {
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

    fn write_value_array(
        &mut self,
        items: &[Value],
        ctx: &Ctx<'_>,
        depth: usize,
        mut layouts: Option<&mut [JsonLayoutEntry; JSON_LAYOUTS]>,
    ) -> Result<(), FastError> {
        self.out.push_ascii_byte(b'[');
        let compact = self.gap.is_empty();
        if compact
            && self.mode.is_direct()
            && let Some(arr) = layouts.as_deref_mut()
        {
            self.write_value_array_fast(items, ctx, depth, arr)?;
            self.out.push_ascii_byte(b']');
            return Ok(());
        }
        for (index, &value) in items.iter().enumerate() {
            if compact {
                if index > 0 {
                    self.out.push_ascii_byte(b',');
                }
            } else {
                self.write_array_separator(index, depth);
            }
            if value.is_empty() {
                if self.mode.is_direct() {
                    return Err(FastError::Fallback);
                }
                self.out.push_ascii(b"null");
                continue;
            }
            if !self.write_value(value, ctx, depth + 1, layouts.as_deref_mut())? {
                self.out.push_ascii(b"null");
            }
        }
        if !compact {
            self.newline_indent(depth);
        }
        self.out.push_ascii_byte(b']');
        Ok(())
    }

    #[optimize(size)]
    fn write_sparse_array(
        &mut self,
        kind: &ElementsKind,
        ctx: &Ctx<'_>,
        depth: usize,
        mut layouts: Option<&mut [JsonLayoutEntry; JSON_LAYOUTS]>,
    ) -> Result<(), FastError> {
        if self.mode.is_direct() {
            return Err(FastError::Fallback);
        }
        let length = kind.len();
        self.out.push_ascii_byte(b'[');
        for index in 0..length {
            ctx.charge_work(1).map_err(FastError::Error)?;
            self.out.check()?;
            self.write_array_separator(index as usize, depth);
            let value = kind.get(index);
            if let Some(value) = value
                && self.write_value(value, ctx, depth + 1, layouts.as_deref_mut())?
            {
                continue;
            }
            self.out.push_ascii(b"null");
        }
        self.newline_indent(depth);
        self.out.push_ascii_byte(b']');
        Ok(())
    }
}

/// Appends a JSON string literal to `out` for ASCII strings, without a temporary buffer.
pub(crate) fn push_json_string(out: &mut String, value: Value, heap: &Heap) -> bool {
    let Some(id) = value.as_string() else {
        return false;
    };
    let Some(Text::Latin1(bytes)) = heap.strings.text(id) else {
        return false;
    };
    if !bytes.is_ascii() {
        return false;
    }
    out.push('"');
    for &byte in bytes {
        match byte {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            0..=0x1F => {
                let (escape, len) = control_escape(byte);
                out.push_str(core::str::from_utf8(&escape[..len]).unwrap_or(""));
            }
            _ => out.push(char::from(byte)),
        }
    }
    out.push('"');
    true
}

#[cfg_attr(not(debug_assertions), inline(always))]
pub(super) fn write_string(out: &mut JsonBuf, id: StringId, heap: &Heap) {
    if !id.is_gc_managed() {
        if id == StringId::EMPTY {
            out.push_ascii(b"\"\"");
            return;
        }
        if id.0 <= 128 {
            let byte = (id.0 - 1) as u8;
            if byte >= 0x20 && byte != b'"' && byte != b'\\' {
                out.push_ascii(&[b'"', byte, b'"']);
                return;
            }
        }
        if let Some(Text::Latin1(bytes)) = heap.strings.text(id) {
            write_ascii_json(out, bytes);
        }
        return;
    }
    let Some(data) = heap.strings.get(id) else {
        return write_string_slow(out, id, heap);
    };
    if let Some((w0, w1, len)) = data.short_words()
        && super::short_ascii_clean(w0, w1, len)
    {
        out.push_quoted_short_words(w0, w1, usize::from(len));
        return;
    }
    match data {
        data @ (JsStringData::AsciiShort { .. } | JsStringData::AsciiLong { .. }) => {
            write_ascii_json(out, data.ascii_bytes().unwrap_or(&[]))
        }
        JsStringData::Latin1 { bytes, .. } => {
            if data.is_ascii() {
                write_ascii_json(out, bytes);
            } else {
                write_latin1_json(out, bytes);
            }
        }
        JsStringData::Utf16 { units, .. } => write_utf16_json(out, units),
        _ => write_string_slow(out, id, heap),
    }
}

#[cold]
#[inline(never)]
fn circular_error() -> FastError {
    FastError::Error(super::type_error("Converting circular structure to JSON"))
}

#[cold]
#[inline(never)]
fn write_string_slow(out: &mut JsonBuf, id: StringId, heap: &Heap) {
    match heap.strings.text(id) {
        Some(Text::Latin1(bytes)) => {
            if bytes.is_ascii() {
                write_ascii_json(out, bytes);
            } else {
                write_latin1_json(out, bytes);
            }
        }
        Some(Text::Utf16(units)) => write_utf16_json(out, units),
        Some(Text::Wide(wide)) => write_utf16_json(out, &wide.to_vec()),
        None => {
            let units = heap.strings.code_units(id);
            write_utf16_json(out, &units);
        }
    }
}

#[optimize(size)]
fn push_utf8(out: &mut JsonBuf, text: &str) {
    if text.is_ascii() {
        out.push_ascii(text.as_bytes());
        return;
    }
    for character in text.chars() {
        let mut buffer = [0u16; 2];
        let units = character.encode_utf16(&mut buffer);
        out.push_utf16(units);
    }
}

fn write_ascii_json(out: &mut JsonBuf, bytes: &[u8]) {
    debug_assert!(bytes.is_ascii());
    super::fast::write_ascii_json_fused(out, bytes);
}

fn write_latin1_json(out: &mut JsonBuf, bytes: &[u8]) {
    out.push_ascii_byte(b'"');
    let mut index = 0;
    while index < bytes.len() {
        let run = super::scan_ascii_stop::<false>(&bytes[index..]);
        if run > 0 {
            out.push_latin1(&bytes[index..index + run]);
            index += run;
        }
        if index >= bytes.len() {
            break;
        }
        let byte = bytes[index];
        match byte {
            b'"' | b'\\' => push_ascii_escape(out, byte),
            0..=0x1F => push_control_escape(out, byte),
            _ => out.push_byte(byte),
        }
        index += 1;
    }
    out.push_ascii_byte(b'"');
}

#[optimize(size)]
pub(super) fn write_utf16_json(out: &mut JsonBuf, units: &[u16]) {
    out.push_byte(b'"');
    let mut index = 0;
    while index < units.len() {
        let plain = super::scan_utf16_stop(&units[index..]);
        if plain > 0 {
            out.push_utf16(&units[index..index + plain]);
            index += plain;
        }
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
        } else if let Some(&low) = units.get(index + 1)
            && (0xD800..=0xDBFF).contains(&unit)
            && (0xDC00..=0xDFFF).contains(&low)
        {
            out.push_utf16(&units[index..index + 2]);
            index += 2;
        } else {
            push_unicode_escape(out, unit);
            index += 1;
        }
    }
    out.push_byte(b'"');
}

pub(super) fn control_escape(byte: u8) -> ([u8; 6], usize) {
    match byte {
        0x08 => (*b"\\b\0\0\0\0", 2),
        0x09 => (*b"\\t\0\0\0\0", 2),
        0x0A => (*b"\\n\0\0\0\0", 2),
        0x0C => (*b"\\f\0\0\0\0", 2),
        0x0D => (*b"\\r\0\0\0\0", 2),
        _ => (
            [
                b'\\',
                b'u',
                b'0',
                b'0',
                super::HEX[usize::from(byte >> 4)],
                super::HEX[usize::from(byte & 0x0F)],
            ],
            6,
        ),
    }
}

pub(super) fn push_control_escape(out: &mut JsonBuf, byte: u8) {
    let (escape, len) = control_escape(byte);
    out.push_ascii(&escape[..len]);
}

pub(super) fn push_ascii_escape(out: &mut JsonBuf, byte: u8) {
    match byte {
        b'"' => out.push_ascii(b"\\\""),
        b'\\' => out.push_ascii(b"\\\\"),
        0..=0x1F => push_control_escape(out, byte),
        _ => out.push_byte(byte),
    }
}

#[optimize(size)]
fn push_unicode_escape(out: &mut JsonBuf, unit: u16) {
    let escape = [
        b'\\',
        b'u',
        super::HEX[usize::from((unit >> 12) & 0x0F)],
        super::HEX[usize::from((unit >> 8) & 0x0F)],
        super::HEX[usize::from((unit >> 4) & 0x0F)],
        super::HEX[usize::from(unit & 0x0F)],
    ];
    out.push_ascii(&escape);
}

pub(super) fn write_json_key(out: &mut JsonBuf, key: &str) {
    if key.is_ascii() {
        write_ascii_json(out, key.as_bytes());
    } else if is_latin1_key(key) {
        out.push_byte(b'"');
        for character in key.chars() {
            push_ascii_escape(out, character as u8);
        }
        out.push_byte(b'"');
    } else {
        write_utf16_json(out, &crate::names::to_units(key));
    }
}

#[optimize(size)]
pub(super) fn is_latin1_key(key: &str) -> bool {
    key.chars().all(|character| (character as u32) <= 0xFF)
}

pub(super) fn is_exotic(header: &ObjHeader) -> bool {
    matches!(header.kind, ObjectKind::Proxy | ObjectKind::Host) || header.shape == ShapeId::PROXY
}

pub(super) fn is_raw_json_header(header: &ObjHeader) -> bool {
    header.kind == ObjectKind::Ordinary && header.aux_u32 == crate::builtins::json::RAW_JSON_TAG
}

pub(super) fn is_boxed_wrapper_header(header: &ObjHeader) -> bool {
    header.kind == ObjectKind::BoxedString
        || (crate::builtins::number::may_be_boxed(*header)
            && (0x4b53_6201..=0x4b53_6205).contains(&header.aux_u32))
}

pub(super) fn has_own(heap: &Heap, header: &ObjHeader, atom: Atom) -> bool {
    if header.shape == ShapeId::DICT {
        return heap
            .dict_of(header)
            .and_then(|dict| heap.dicts.get_raw(dict.raw()))
            .is_some_and(|dict| dict.contains_key(atom));
    }
    heap.shapes.lookup(header.shape, atom).is_some()
}
