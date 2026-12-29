// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The single-pass direct JSON serializer, its primitive and string writers, and entrypoints.
//! Object member enumeration lives in `json_members.rs`.

use alloc::vec::Vec;

use smallvec::SmallVec;

use super::buf::{JsonBuf, is_plain_ordinary};
use super::members::needs_lookup;
use super::{Ctx, JsonWork, is_callable};
use crate::atom::Atom;
use crate::error::JsError;
use crate::heap::{DenseView, Heap, ObjHeader, ObjectKind};
use crate::string::{ChunkCursor, JsStringData, Text};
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

struct AsciiIndent {
    gap_len: u8,
    buf: [u8; 64],
}

impl AsciiIndent {
    fn new(gap: &[u8]) -> Self {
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

/// The `space` argument: member and indent separators, precomputed for ASCII gaps.
pub(crate) struct Indent<'a> {
    gap: &'a str,
    ascii: Option<AsciiIndent>,
}

impl<'a> Indent<'a> {
    pub(crate) fn new(gap: &'a str) -> Self {
        let ascii = (!gap.is_empty() && gap.is_ascii()).then(|| AsciiIndent::new(gap.as_bytes()));
        Self { gap, ascii }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.gap.is_empty()
    }

    pub(crate) fn newline(&self, out: &mut JsonBuf, depth: usize) {
        if self.gap.is_empty() {
            return;
        }
        if let Some(ind) = self.ascii.as_ref() {
            let end = 2 + depth * usize::from(ind.gap_len);
            if end <= ind.buf.len() {
                out.push_ascii(&ind.buf[1..end]);
                return;
            }
        }
        self.newline_slow(out, depth);
    }

    #[cold]
    #[inline(never)]
    fn newline_slow(&self, out: &mut JsonBuf, depth: usize) {
        out.push_byte(b'\n');
        for _ in 0..depth {
            if out.is_failed() {
                return;
            }
            out.push_utf8(self.gap);
        }
    }

    pub(crate) fn member_separator(&self, out: &mut JsonBuf, first: bool, depth: usize) {
        if self.gap.is_empty() {
            if !first {
                out.push_byte(b',');
            }
            return;
        }
        if let Some(ind) = self.ascii.as_ref() {
            let end = 2 + (depth + 1) * usize::from(ind.gap_len);
            if end <= ind.buf.len() {
                out.push_ascii(&ind.buf[usize::from(first)..end]);
                return;
            }
        }
        self.member_separator_slow(out, first, depth);
    }

    #[cold]
    #[inline(never)]
    fn member_separator_slow(&self, out: &mut JsonBuf, first: bool, depth: usize) {
        if !first {
            out.push_byte(b',');
        }
        self.newline_slow(out, depth + 1);
    }

    #[optimize(size)]
    pub(crate) fn colon(&self, out: &mut JsonBuf) {
        out.push_byte(b':');
        if !self.gap.is_empty() {
            out.push_byte(b' ');
        }
    }

    pub(super) fn array_separator(&self, out: &mut JsonBuf, index: usize, depth: usize) {
        if index > 0 {
            out.push_byte(b',');
        }
        self.newline(out, depth + 1);
    }
}

pub(super) struct Serializer<'a> {
    pub(super) out: JsonBuf,
    pub(super) indent: Indent<'a>,
    pub(super) stack: SmallVec<[ObjectId; 8]>,
    pub(super) object_proto: Option<ObjectId>,
    pub(super) array_proto: Option<ObjectId>,
    pub(super) date_proto: Option<ObjectId>,
    pub(super) object_proto_plain: bool,
    pub(super) array_proto_plain: bool,
    pub(super) date_proto_plain: bool,
    pub(super) other_plain_protos: SmallVec<[ObjectId; 8]>,
    pub(super) picked: Option<super::picked::PickedState<'a>>,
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
    let work = JsonWork::from_vm(vm);
    let string_limit = vm.heap.strings.max_string_units() as usize;
    let (heap, atoms, layouts, scratch) = vm.json_stringify_parts();
    let mut serializer = Serializer {
        out: JsonBuf::from_scratch(scratch).with_limit(string_limit),
        indent: Indent::new(gap),
        stack: SmallVec::new(),
        object_proto,
        array_proto,
        date_proto,
        object_proto_plain,
        array_proto_plain,
        date_proto_plain,
        other_plain_protos: SmallVec::new(),
        picked: None,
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
    let outcome = out.finish_direct(vm, result);
    work.restore(vm);
    outcome
}

impl Serializer<'_> {
    pub(super) fn newline_indent(&mut self, depth: usize) {
        self.indent.newline(&mut self.out, depth);
    }

    pub(super) fn write_member_separator(&mut self, first: bool, depth: usize) {
        self.indent.member_separator(&mut self.out, first, depth);
    }

    pub(super) fn write_colon(&mut self) {
        self.indent.colon(&mut self.out);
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
        match write_primitive_json(&mut self.out, value, ctx.heap) {
            PrimitiveOutcome::Written => Ok(true),
            PrimitiveOutcome::Omitted => Ok(false),
            PrimitiveOutcome::BigInt => self.bigint_error(),
            PrimitiveOutcome::Object(id) => {
                ctx.charge_work(1).map_err(FastError::Error)?;
                self.write_object(id, ctx, depth, layouts)
            }
        }
    }

    #[inline]
    pub(super) fn write_scalar_fast(
        &mut self,
        value: Value,
        ctx: &Ctx<'_>,
        depth: usize,
    ) -> Result<(), FastError> {
        match write_primitive_json(&mut self.out, value, ctx.heap) {
            PrimitiveOutcome::Written | PrimitiveOutcome::Omitted => Ok(()),
            PrimitiveOutcome::BigInt => self.bigint_error::<()>(),
            PrimitiveOutcome::Object(_) => {
                self.write_value(value, ctx, depth + 1, None)?;
                Ok(())
            }
        }
    }

    #[optimize(size)]
    pub(super) fn bigint_error<T>(&self) -> Result<T, FastError> {
        Err(FastError::Fallback)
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
        if self.picked.is_some() {
            return self.write_picked_entry(id, header, ctx, depth);
        }
        if is_plain_ordinary(header, self.object_proto, self.object_proto_plain) {
            self.write_cached_plain_object(id, header, ctx, depth, layouts)?;
            return Ok(true);
        }
        if header.kind == ObjectKind::Array
            && header.shape == ShapeId::DENSE_ARRAY
            && header.proto == self.array_proto
            && self.array_proto_plain
        {
            self.push_stack(id)?;
            let result = self.write_array(id, header, ctx, depth, layouts);
            self.pop_stack();
            return result.map(|()| true);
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
        if header.kind == ObjectKind::Date
            && header.shape == ShapeId::EMPTY
            && header.proto == self.date_proto
            && self.date_proto_plain
        {
            self.write_date_iso(f64::from_bits(header.payload));
            return Ok(true);
        }
        if is_exotic(header)
            || is_raw_json_header(header)
            || is_boxed_wrapper_header(header)
            || needs_lookup(header)
            || !self.is_plain_proto(ctx.heap, header.proto)
        {
            return Err(FastError::Fallback);
        }
        if is_callable(header) {
            if has_own(ctx.heap, header, Atom::TO_JSON) {
                return Err(FastError::Fallback);
            }
            return Ok(false);
        }
        let is_array = header.kind == ObjectKind::Array || header.shape == ShapeId::DENSE_ARRAY;
        if is_array
            && header.shape != ShapeId::DENSE_ARRAY
            && has_own(ctx.heap, header, Atom::TO_JSON)
        {
            return Err(FastError::Fallback);
        }
        self.push_stack(id)?;
        let result = if is_array {
            self.write_array(id, header, ctx, depth, layouts)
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
        if Some(id) == self.object_proto {
            return self.object_proto_plain;
        }
        if Some(id) == self.array_proto {
            return self.array_proto_plain;
        }
        if self.other_plain_protos.contains(&id) {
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
        if self.other_plain_protos.len() < 8 {
            self.other_plain_protos.push(id);
        }
        true
    }

    pub(super) fn write_array(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        ctx: &Ctx<'_>,
        depth: usize,
        layouts: Option<&mut [JsonLayoutEntry; JSON_LAYOUTS]>,
    ) -> Result<(), FastError> {
        if header.kind == ObjectKind::Array
            && header.elements.is_none()
            && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0
        {
            return self.write_inline_array(id, header.aux_u32, ctx, depth, layouts);
        }
        let kind = header.elements.and_then(|id| ctx.heap.elements.get(id));
        let Some(kind) = kind else {
            self.out.push_ascii(b"[]");
            return Ok(());
        };
        if kind.is_empty() {
            self.out.push_ascii(b"[]");
            return Ok(());
        }
        let Some(dense) = kind.as_dense() else {
            return Err(FastError::Fallback);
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
            DenseView::Values(items) => self.write_value_array(items, ctx, depth, layouts),
        }
    }

    #[inline(never)]
    fn write_inline_array(
        &mut self,
        id: ObjectId,
        len: u32,
        ctx: &Ctx<'_>,
        depth: usize,
        layouts: Option<&mut [JsonLayoutEntry; JSON_LAYOUTS]>,
    ) -> Result<(), FastError> {
        let mut buf = [Value::EMPTY; 4];
        let items = ctx.heap.copy_inline_elements(id, len, &mut buf);
        self.write_value_array(items, ctx, depth, layouts)
    }

    fn write_array_separator(&mut self, index: usize, depth: usize) {
        self.indent.array_separator(&mut self.out, index, depth);
    }

    pub(super) fn write_i32_array(&mut self, items: &[i32], depth: usize) {
        if self.indent.is_empty()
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
        write_number_array(&mut self.out, &self.indent, depth, items, push_i32_buf);
    }

    pub(super) fn write_f64_array(&mut self, items: &[f64], depth: usize) {
        write_number_array(&mut self.out, &self.indent, depth, items, push_f64_buf);
    }

    fn write_value_array(
        &mut self,
        items: &[Value],
        ctx: &Ctx<'_>,
        depth: usize,
        mut layouts: Option<&mut [JsonLayoutEntry; JSON_LAYOUTS]>,
    ) -> Result<(), FastError> {
        self.out.push_ascii_byte(b'[');
        let compact = self.indent.is_empty();
        if compact && let Some(arr) = layouts.as_deref_mut() {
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
                return Err(FastError::Fallback);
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
}

#[cfg_attr(not(debug_assertions), inline(always))]
pub(crate) fn write_string(out: &mut JsonBuf, id: StringId, heap: &Heap) {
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
        None => write_rope_json(out, id, heap),
    }
}

/// Streams a rope into the output without materializing it, so OOM cannot drop its text.
#[cold]
#[inline(never)]
fn write_rope_json(out: &mut JsonBuf, id: StringId, heap: &Heap) {
    let len = heap.strings.len(id);
    let mut cursor = ChunkCursor::new(&heap.strings, id, 0, len);
    out.push_byte(b'"');
    let mut high: Option<u16> = None;
    while let Some(unit) = cursor.next_unit() {
        if out.is_failed() {
            return;
        }
        if let Some(pending) = high.take() {
            if (0xDC00..=0xDFFF).contains(&unit) {
                out.push_utf16(&[pending, unit]);
                continue;
            }
            push_unicode_escape(out, pending);
        }
        if (0xD800..=0xDBFF).contains(&unit) {
            high = Some(unit);
            continue;
        }
        write_rope_unit(out, unit);
    }
    if let Some(pending) = high {
        push_unicode_escape(out, pending);
    }
    out.push_byte(b'"');
}

fn write_rope_unit(out: &mut JsonBuf, unit: u16) {
    if unit == 0x22 || unit == 0x5C {
        push_ascii_escape(out, unit as u8);
    } else if unit < 0x20 {
        push_control_escape(out, unit as u8);
    } else if (0xD800..=0xDFFF).contains(&unit) {
        push_unicode_escape(out, unit);
    } else {
        out.push_utf16(&[unit]);
    }
}

/// Writes the scalar JSON forms of `value`; leaves bigints and objects to the caller.
#[inline]
pub(super) fn write_primitive_json(
    out: &mut JsonBuf,
    value: Value,
    heap: &Heap,
) -> PrimitiveOutcome {
    if value.is_i32() {
        push_i32_buf(out, value.as_i32_unchecked());
        PrimitiveOutcome::Written
    } else if let Some(id) = value.as_string() {
        write_string(out, id, heap);
        PrimitiveOutcome::Written
    } else if value.is_f64() {
        push_f64_buf(out, value.as_f64_unchecked());
        PrimitiveOutcome::Written
    } else if let Some(flag) = value.as_bool() {
        out.push_ascii(if flag { b"true" } else { b"false" });
        PrimitiveOutcome::Written
    } else if value.is_null() {
        out.push_ascii(b"null");
        PrimitiveOutcome::Written
    } else if value.is_undefined() || value.is_symbol() {
        PrimitiveOutcome::Omitted
    } else if value.is_bigint() {
        PrimitiveOutcome::BigInt
    } else {
        match value.as_object() {
            Some(id) => PrimitiveOutcome::Object(id),
            None => PrimitiveOutcome::Omitted,
        }
    }
}

pub(super) enum PrimitiveOutcome {
    Written,
    Omitted,
    BigInt,
    Object(ObjectId),
}

#[inline]
pub(crate) fn push_i32_buf(out: &mut JsonBuf, value: i32) {
    if let Some((cur, pos)) = out.ensure_ascii_room(12) {
        let end = super::buf::write_i32_to_buf(cur, pos, value);
        out.set_pos(end);
        return;
    }
    let mut buffer = [0u8; 12];
    let end = super::buf::write_i32_to_buf(&mut buffer, 0, value);
    out.push_ascii(&buffer[..end]);
}

#[inline]
pub(crate) fn push_f64_buf(out: &mut JsonBuf, value: f64) {
    if let Some((cur, pos)) = out.ensure_ascii_room(24) {
        let end = super::fast::write_f64_to_buf(cur, pos, value);
        out.set_pos(end);
        return;
    }
    let mut buffer = [0u8; 32];
    let end = super::fast::write_f64_to_buf(&mut buffer, 0, value);
    out.push_ascii(&buffer[..end]);
}

/// Writes a bracketed array of numbers with one writer per item.
pub(super) fn write_number_array<T: Copy, F: FnMut(&mut JsonBuf, T)>(
    out: &mut JsonBuf,
    indent: &Indent<'_>,
    depth: usize,
    items: &[T],
    mut push: F,
) {
    out.push_ascii_byte(b'[');
    if indent.is_empty() {
        for (index, &item) in items.iter().enumerate() {
            if index > 0 {
                out.push_ascii_byte(b',');
            }
            push(out, item);
        }
    } else {
        for (index, &item) in items.iter().enumerate() {
            indent.array_separator(out, index, depth);
            push(out, item);
        }
        indent.newline(out, depth);
    }
    out.push_ascii_byte(b']');
}

/// Appends JSON string body bytes to a sink. `HIGH` stops a run at non-ASCII bytes too.
pub(super) trait JsonSink {
    fn push_ascii_run(&mut self, bytes: &[u8]);
    fn push_latin1_run(&mut self, bytes: &[u8]);
    fn push_escaped(&mut self, byte: u8);
}

impl JsonSink for JsonBuf {
    fn push_ascii_run(&mut self, bytes: &[u8]) {
        self.push_ascii(bytes);
    }

    fn push_latin1_run(&mut self, bytes: &[u8]) {
        self.push_latin1(bytes);
    }

    fn push_escaped(&mut self, byte: u8) {
        push_ascii_escape(self, byte);
    }
}

impl JsonSink for Vec<u8> {
    fn push_ascii_run(&mut self, bytes: &[u8]) {
        self.extend_from_slice(bytes);
    }

    fn push_latin1_run(&mut self, bytes: &[u8]) {
        self.extend_from_slice(bytes);
    }

    fn push_escaped(&mut self, byte: u8) {
        match byte {
            b'"' => self.extend_from_slice(b"\\\""),
            b'\\' => self.extend_from_slice(b"\\\\"),
            0..=0x1F => {
                let (escape, len) = control_escape(byte);
                self.extend_from_slice(&escape[..len]);
            }
            _ => self.push(byte),
        }
    }
}

/// Writes `bytes` with JSON string escapes; `HIGH` treats non-ASCII bytes as special.
pub(super) fn write_escaped<S: JsonSink, const HIGH: bool>(sink: &mut S, bytes: &[u8]) {
    let mut index = 0;
    while index < bytes.len() {
        let run = super::scan_ascii_stop::<HIGH>(&bytes[index..]);
        if run > 0 {
            if HIGH {
                sink.push_ascii_run(&bytes[index..index + run]);
            } else {
                sink.push_latin1_run(&bytes[index..index + run]);
            }
            index += run;
        }
        if index >= bytes.len() {
            break;
        }
        sink.push_escaped(bytes[index]);
        index += 1;
    }
}

fn write_ascii_json(out: &mut JsonBuf, bytes: &[u8]) {
    debug_assert!(bytes.is_ascii());
    super::fast::write_ascii_json_fused(out, bytes);
}

fn write_latin1_json(out: &mut JsonBuf, bytes: &[u8]) {
    out.push_ascii_byte(b'"');
    write_escaped::<JsonBuf, false>(out, bytes);
    out.push_ascii_byte(b'"');
}

#[optimize(size)]
pub(super) fn write_utf16_json(out: &mut JsonBuf, units: &[u16]) {
    out.push_byte(b'"');
    let mut index = 0;
    while index < units.len() {
        if out.is_failed() {
            return;
        }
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
