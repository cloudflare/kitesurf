use super::buf::{JsonBuf, is_plain_ordinary};
use super::{Ctx, JsonWork, is_callable};
use crate::atom::Atom;
use crate::heap::{DenseView, Heap, ObjHeader, ObjectKind};
use crate::string::{ChunkCursor, JsStringData, Text};
struct AsciiIndent {
    gap_len: u8,
    buf: [u8; 64],
    fn new(gap: &[u8]) -> Self {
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
    let work = JsonWork::from_vm(vm);
    let string_limit = vm.heap.strings.max_string_units() as usize;
        out: JsonBuf::from_scratch(scratch).with_limit(string_limit),
        indent: Indent::new(gap),
        object_proto,
        array_proto,
        date_proto,
        object_proto_plain,
        array_proto_plain,
        date_proto_plain,
        other_plain_protos: SmallVec::new(),
        picked: None,
            work: Some(&work),
    let outcome = out.finish_direct(vm, result);
    work.restore(vm);
    outcome
        self.indent.newline(&mut self.out, depth);
        self.indent.member_separator(&mut self.out, first, depth);
        self.indent.colon(&mut self.out);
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
        match write_primitive_json(&mut self.out, value, ctx.heap) {
            PrimitiveOutcome::Written => Ok(true),
            PrimitiveOutcome::Omitted => Ok(false),
            PrimitiveOutcome::BigInt => self.bigint_error(),
            PrimitiveOutcome::Object(id) => {
                ctx.charge_work(1).map_err(FastError::Error)?;
                self.write_object(id, ctx, depth, layouts)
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
        Err(FastError::Fallback)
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
            let result = self.write_array(header, ctx, depth, layouts);
            self.pop_stack();
            return result.map(|()| true);
        if header.kind == ObjectKind::Date
            && header.shape == ShapeId::EMPTY
            && header.proto == self.date_proto
            && self.date_proto_plain
        {
            self.write_date_iso(f64::from_bits(header.payload));
            return Ok(true);
        if is_exotic(header)
            || is_raw_json_header(header)
            || is_boxed_wrapper_header(header)
            || needs_lookup(header)
            || !self.is_plain_proto(ctx.heap, header.proto)
            if has_own(ctx.heap, header, Atom::TO_JSON) {
        if Some(id) == self.object_proto {
            return self.object_proto_plain;
        if Some(id) == self.array_proto {
            return self.array_proto_plain;
        if self.other_plain_protos.contains(&id) {
        if self.other_plain_protos.len() < 8 {
            self.other_plain_protos.push(id);
        let Some(dense) = kind.as_dense() else {
            return Err(FastError::Fallback);
        };
        match dense {
            DenseView::Empty => {
            DenseView::I32(items) => {
            DenseView::F64(items) => {
            DenseView::Values(items) => self.write_value_array(items, ctx, depth, layouts),
        self.indent.array_separator(&mut self.out, index, depth);
        if self.indent.is_empty()
        write_number_array(&mut self.out, &self.indent, depth, items, push_i32_buf);
        write_number_array(&mut self.out, &self.indent, depth, items, push_f64_buf);
        let compact = self.indent.is_empty();
        if compact && let Some(arr) = layouts.as_deref_mut() {
                return Err(FastError::Fallback);
}
pub(crate) fn write_string(out: &mut JsonBuf, id: StringId, heap: &Heap) {
        None => write_rope_json(out, id, heap),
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
        let run = super::scan_ascii_stop::<HIGH>(&bytes[index..]);
            if HIGH {
                sink.push_ascii_run(&bytes[index..index + run]);
            } else {
                sink.push_latin1_run(&bytes[index..index + run]);
            }
        sink.push_escaped(bytes[index]);
}

fn write_ascii_json(out: &mut JsonBuf, bytes: &[u8]) {
    debug_assert!(bytes.is_ascii());
    super::fast::write_ascii_json_fused(out, bytes);
}

fn write_latin1_json(out: &mut JsonBuf, bytes: &[u8]) {
    out.push_ascii_byte(b'"');
    write_escaped::<JsonBuf, false>(out, bytes);
#[optimize(size)]
        if out.is_failed() {
            return;
        }
pub(super) fn control_escape(byte: u8) -> ([u8; 6], usize) {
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
    let (escape, len) = control_escape(byte);
#[optimize(size)]
#[optimize(size)]
