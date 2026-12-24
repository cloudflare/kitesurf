// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The single-pass direct JSON serializer, its primitive and string writers, and entrypoints.
//! Object member enumeration lives in `json_members.rs`.

use smallvec::SmallVec;

use super::members::{Layouts, needs_lookup};
use super::{Ctx, is_callable};
use crate::atom::{Atom, AtomTable};
use crate::builtins::number_ops::{INT_DIGITS, int_digits};
use crate::error::JsError;
use crate::heap::{ElementsKind, Heap, ObjHeader, ObjectKind};
use crate::string::{Text, TextBuilder};
use crate::value::{ObjectId, ShapeId, StringId, Value};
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

pub(super) struct DirectMode {
    object_proto: Option<ObjectId>,
    array_proto: Option<ObjectId>,
    object_proto_plain: bool,
    array_proto_plain: bool,
    other_plain_protos: SmallVec<[ObjectId; 8]>,
}

pub(super) enum Mode {
    Direct(DirectMode),
    Raw,
}

impl Mode {
    pub(super) fn is_direct(&self) -> bool {
        matches!(self, Self::Direct(_))
    }
}

pub(super) struct Serializer<'a> {
    pub(super) out: TextBuilder,
    pub(super) gap: &'a str,
    stack: SmallVec<[ObjectId; 16]>,
    pub(super) mode: Mode,
    pub(super) layouts: Layouts,
    pub(super) objects_seen: u32,
}

impl<'a> Serializer<'a> {
    fn new(mode: Mode, gap: &'a str) -> Self {
        Self {
            out: TextBuilder::default(),
            gap,
            stack: SmallVec::new(),
            mode,
            layouts: Layouts::default(),
            objects_seen: 0,
        }
    }
}

pub(crate) fn json_stringify_direct(
    vm: &mut Vm,
    value: Value,
    gap: &str,
) -> Result<DirectResult, JsError> {
    let object_proto = vm.intrinsics.object_proto;
    let array_proto = vm.intrinsics.array_proto;
    let (object_proto_plain, array_proto_plain) = if value.is_object() {
        (
            lacks_to_json(vm, object_proto),
            lacks_to_json(vm, array_proto),
        )
    } else {
        (true, true)
    };
    let mode = Mode::Direct(DirectMode {
        object_proto,
        array_proto,
        object_proto_plain,
        array_proto_plain,
        other_plain_protos: SmallVec::new(),
    });
    let mut serializer = Serializer::new(mode, gap);
    let result = {
        let ctx = Ctx {
            heap: &vm.heap,
            atoms: &vm.atoms,
        };
        serializer.write_value(value, &ctx, 0)
    };
    match result {
        Ok(true) => Ok(DirectResult::Value(
            serializer.out.finish(&mut vm.heap.strings),
        )),
        Ok(false) => Ok(DirectResult::Omitted),
        Err(FastError::Fallback) => Ok(DirectResult::Fallback),
        Err(FastError::Error(error)) => Err(error),
    }
}

fn lacks_to_json(vm: &mut Vm, proto: Option<ObjectId>) -> bool {
    proto.is_none_or(|id| crate::vm::plain_object::lacks_inherited(vm, id, Atom::TO_JSON))
}

/// Serializes `value` as JSON, returning `None` for top-level omitted values.
/// Lossy conversion is safe because lone surrogates are escaped before reaching the builder.
pub fn json_stringify_value(
    value: Value,
    heap: &Heap,
    atoms: &AtomTable,
    space: Option<&str>,
) -> Result<Option<String>, JsError> {
    let mut serializer = Serializer::new(Mode::Raw, space.unwrap_or(""));
    let ctx = Ctx { heap, atoms };
    match serializer.write_value(value, &ctx, 0) {
        Ok(true) => Ok(Some(serializer.out.into_lossy_string())),
        Ok(false) => Ok(None),
        Err(FastError::Error(error)) => Err(error),
        Err(FastError::Fallback) => Ok(None),
    }
}

impl Serializer<'_> {
    #[inline]
    pub(super) fn newline_indent(&mut self, depth: usize) {
        if !self.gap.is_empty() {
            self.push_newline_indent(depth);
        }
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn push_newline_indent(&mut self, depth: usize) {
        self.out.push_byte(b'\n');
        for _ in 0..depth {
            push_utf8(&mut self.out, self.gap);
        }
    }

    #[inline]
    pub(super) fn write_member_separator(&mut self, first: bool, depth: usize) {
        if !first {
            self.out.push_byte(b',');
        }
        if !self.gap.is_empty() {
            self.push_newline_indent(depth + 1);
        }
    }

    #[inline]
    pub(super) fn write_colon(&mut self) {
        self.out.push_byte(b':');
        if !self.gap.is_empty() {
            self.push_gap_space();
        }
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn push_gap_space(&mut self) {
        self.out.push_byte(b' ');
    }

    pub(super) fn write_value(
        &mut self,
        value: Value,
        ctx: &Ctx<'_>,
        depth: usize,
    ) -> Result<bool, FastError> {
        crate::builtins::check_json_depth(depth).map_err(FastError::Error)?;
        if value.is_undefined() || value.is_symbol() {
            return Ok(false);
        }
        if value.is_null() {
            self.out.push_latin1(b"null");
            return Ok(true);
        }
        if value.is_bool() {
            let text: &[u8] = if value == Value::TRUE {
                b"true"
            } else {
                b"false"
            };
            self.out.push_latin1(text);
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
            Some(id) => self.write_object(id, ctx, depth),
            None => Ok(false),
        }
    }

    fn push_i32(&mut self, value: i32) {
        let mut buffer = [0u8; INT_DIGITS];
        let digits = int_digits(value, 10, &mut buffer);
        self.out.push_latin1(digits);
    }

    fn push_f64(&mut self, value: f64) {
        if !value.is_finite() {
            self.out.push_latin1(b"null");
        } else if value == 0.0 {
            self.out.push_byte(b'0');
        } else {
            let mut buffer = ryu_js::Buffer::new();
            self.out.push_latin1(buffer.format_finite(value).as_bytes());
        }
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn bigint_error<T>(&self) -> Result<T, FastError> {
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
    ) -> Result<bool, FastError> {
        let header = ctx.heap.header(id);
        if self.mode.is_direct() && self.direct_rejects(&header, ctx.heap) {
            return Err(FastError::Fallback);
        }
        if is_callable(&header) {
            return self.callable_value(ctx.heap, &header);
        }
        let is_array = header.kind == ObjectKind::Array || header.shape == ShapeId::DENSE_ARRAY;
        if is_array
            && self.mode.is_direct()
            && header.shape != ShapeId::DENSE_ARRAY
            && self.array_has_own_to_json(&header, ctx.heap)
        {
            return Err(FastError::Fallback);
        }
        self.push_stack(id)?;
        let result = if is_array {
            self.write_array(&header, ctx, depth)
        } else {
            self.write_plain_object(id, &header, ctx, depth)
        };
        self.stack.pop();
        result.map(|()| true)
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn direct_rejects(&mut self, header: &ObjHeader, heap: &Heap) -> bool {
        is_exotic(header)
            || is_raw_json_header(header)
            || is_boxed_wrapper_header(header)
            || needs_lookup(header)
            || !self.is_plain_proto(heap, header.proto)
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn array_has_own_to_json(&self, header: &ObjHeader, heap: &Heap) -> bool {
        has_own(heap, header, Atom::TO_JSON)
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn callable_value(&self, heap: &Heap, header: &ObjHeader) -> Result<bool, FastError> {
        if self.mode.is_direct() && has_own(heap, header, Atom::TO_JSON) {
            return Err(FastError::Fallback);
        }
        Ok(false)
    }

    fn push_stack(&mut self, id: ObjectId) -> Result<(), FastError> {
        if self.stack.contains(&id) {
            return Err(circular_error());
        }
        self.stack.push(id);
        Ok(())
    }

    pub(super) fn is_plain_proto(&mut self, heap: &Heap, proto: Option<ObjectId>) -> bool {
        let Some(id) = proto else {
            return true;
        };
        let Mode::Direct(direct) = &mut self.mode else {
            return true;
        };
        if Some(id) == direct.object_proto {
            return direct.object_proto_plain;
        }
        if Some(id) == direct.array_proto {
            return direct.array_proto_plain;
        }
        if direct.other_plain_protos.contains(&id) {
            return true;
        }
        self.walk_plain_proto(heap, id)
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn walk_plain_proto(&mut self, heap: &Heap, id: ObjectId) -> bool {
        let mut current = Some(id);
        while let Some(current_id) = current {
            let header = heap.header(current_id);
            if is_exotic(&header) || has_own(heap, &header, Atom::TO_JSON) {
                return false;
            }
            current = header.proto;
        }
        if let Mode::Direct(direct) = &mut self.mode
            && direct.other_plain_protos.len() < 8
        {
            direct.other_plain_protos.push(id);
        }
        true
    }

    fn write_array(
        &mut self,
        header: &ObjHeader,
        ctx: &Ctx<'_>,
        depth: usize,
    ) -> Result<(), FastError> {
        let Some(kind) = header.elements.and_then(|id| ctx.heap.elements.get(id)) else {
            self.out.push_latin1(b"[]");
            return Ok(());
        };
        if kind.is_empty() {
            self.out.push_latin1(b"[]");
            return Ok(());
        }
        match kind {
            ElementsKind::PackedI32(items) => self.write_i32_array(items, depth),
            ElementsKind::PackedF64(items) => self.write_f64_array(items, depth),
            ElementsKind::PackedValues(items) => return self.write_value_array(items, ctx, depth),
            ElementsKind::Sparse(_) => return self.write_sparse_array(kind, ctx, depth),
            ElementsKind::Empty => {}
        }
        Ok(())
    }

    fn write_i32_array(&mut self, items: &[i32], depth: usize) {
        self.out.push_byte(b'[');
        if self.gap.is_empty() {
            for (index, &item) in items.iter().enumerate() {
                if index != 0 {
                    self.out.push_byte(b',');
                }
                self.push_i32(item);
            }
        } else {
            self.write_i32_array_indented(items, depth);
        }
        self.out.push_byte(b']');
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn write_i32_array_indented(&mut self, items: &[i32], depth: usize) {
        for (index, &item) in items.iter().enumerate() {
            self.write_member_separator(index == 0, depth);
            self.push_i32(item);
        }
        self.push_newline_indent(depth);
    }

    fn write_f64_array(&mut self, items: &[f64], depth: usize) {
        self.out.push_byte(b'[');
        if self.gap.is_empty() {
            for (index, &item) in items.iter().enumerate() {
                if index != 0 {
                    self.out.push_byte(b',');
                }
                self.push_f64(item);
            }
        } else {
            self.write_f64_array_indented(items, depth);
        }
        self.out.push_byte(b']');
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn write_f64_array_indented(&mut self, items: &[f64], depth: usize) {
        for (index, &item) in items.iter().enumerate() {
            self.write_member_separator(index == 0, depth);
            self.push_f64(item);
        }
        self.push_newline_indent(depth);
    }

    fn write_value_array(
        &mut self,
        items: &[Value],
        ctx: &Ctx<'_>,
        depth: usize,
    ) -> Result<(), FastError> {
        self.out.push_byte(b'[');
        if self.gap.is_empty() {
            for (index, &value) in items.iter().enumerate() {
                if index != 0 {
                    self.out.push_byte(b',');
                }
                self.write_array_value(value, ctx, depth)?;
            }
        } else {
            self.write_value_array_indented(items, ctx, depth)?;
        }
        self.out.push_byte(b']');
        Ok(())
    }

    #[inline]
    fn write_array_value(
        &mut self,
        value: Value,
        ctx: &Ctx<'_>,
        depth: usize,
    ) -> Result<(), FastError> {
        if value.is_empty() && self.mode.is_direct() {
            return Err(FastError::Fallback);
        }
        if value.is_empty() || !self.write_value(value, ctx, depth + 1)? {
            self.out.push_latin1(b"null");
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn write_value_array_indented(
        &mut self,
        items: &[Value],
        ctx: &Ctx<'_>,
        depth: usize,
    ) -> Result<(), FastError> {
        for (index, &value) in items.iter().enumerate() {
            self.write_member_separator(index == 0, depth);
            self.write_array_value(value, ctx, depth)?;
        }
        self.push_newline_indent(depth);
        Ok(())
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn write_sparse_array(
        &mut self,
        kind: &ElementsKind,
        ctx: &Ctx<'_>,
        depth: usize,
    ) -> Result<(), FastError> {
        if self.mode.is_direct() {
            return Err(FastError::Fallback);
        }
        let length = kind.len();
        self.out.push_byte(b'[');
        for index in 0..length {
            self.write_member_separator(index == 0, depth);
            let value = kind.get(index);
            if let Some(value) = value
                && self.write_value(value, ctx, depth + 1)?
            {
                continue;
            }
            self.out.push_latin1(b"null");
        }
        self.newline_indent(depth);
        self.out.push_byte(b']');
        Ok(())
    }
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn circular_error() -> FastError {
    FastError::Error(super::type_error("Converting circular structure to JSON"))
}

fn write_string(out: &mut TextBuilder, id: StringId, heap: &Heap) {
    match heap.strings.text(id) {
        Some(Text::Latin1(bytes)) => write_latin1_json(out, bytes),
        Some(Text::Utf16(units)) => write_utf16_json(out, units),
        None => write_collected_string(out, id, heap),
    }
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn write_collected_string(out: &mut TextBuilder, id: StringId, heap: &Heap) {
    let units = heap.strings.code_units(id);
    write_utf16_json(out, &units);
}

#[optimize(size)]
fn push_utf8(out: &mut TextBuilder, text: &str) {
    if text.is_ascii() {
        out.push_latin1(text.as_bytes());
        return;
    }
    for character in text.chars() {
        let mut buffer = [0u16; 2];
        let units = character.encode_utf16(&mut buffer);
        out.push_text(Text::Utf16(units));
    }
}

fn write_latin1_json(out: &mut TextBuilder, bytes: &[u8]) {
    out.push_byte(b'"');
    let mut index = 0;
    while index < bytes.len() {
        let run = super::scan_ascii_stop::<false>(&bytes[index..]);
        if run > 0 {
            out.push_latin1(&bytes[index..index + run]);
            index += run;
        }
        let Some(&byte) = bytes.get(index) else {
            break;
        };
        match byte {
            b'"' | b'\\' => push_ascii_escape(out, byte),
            0..=0x1F => push_control_escape(out, byte),
            _ => out.push_byte(byte),
        }
        index += 1;
    }
    out.push_byte(b'"');
}

#[optimize(size)]
pub(super) fn write_utf16_json(out: &mut TextBuilder, units: &[u16]) {
    out.push_byte(b'"');
    let mut index = 0;
    while index < units.len() {
        let plain = super::scan_utf16_stop(&units[index..]);
        if plain > 0 {
            out.push_text(Text::Utf16(&units[index..index + plain]));
            index += plain;
        }
        let Some(&unit) = units.get(index) else {
            break;
        };
        if unit == 0x22 || unit == 0x5C || unit < 0x20 {
            push_ascii_escape(out, unit as u8);
            index += 1;
        } else if let Some(&low) = units.get(index + 1)
            && (0xD800..=0xDBFF).contains(&unit)
            && (0xDC00..=0xDFFF).contains(&low)
        {
            out.push_text(Text::Utf16(&units[index..index + 2]));
            index += 2;
        } else {
            push_unicode_escape(out, unit);
            index += 1;
        }
    }
    out.push_byte(b'"');
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn unicode_escape(unit: u16) -> [u8; 6] {
    let hex = |shift: u32| super::HEX[usize::from((unit >> shift) & 0x0F)];
    [b'\\', b'u', hex(12), hex(8), hex(4), hex(0)]
}

#[cold]
#[inline(never)]
#[optimize(size)]
pub(super) fn control_escape(byte: u8) -> ([u8; 6], usize) {
    match byte {
        0x08 => (*b"\\b\0\0\0\0", 2),
        0x09 => (*b"\\t\0\0\0\0", 2),
        0x0A => (*b"\\n\0\0\0\0", 2),
        0x0C => (*b"\\f\0\0\0\0", 2),
        0x0D => (*b"\\r\0\0\0\0", 2),
        _ => (unicode_escape(u16::from(byte)), 6),
    }
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn push_control_escape(out: &mut TextBuilder, byte: u8) {
    let (escape, len) = control_escape(byte);
    out.push_latin1(&escape[..len]);
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn push_ascii_escape(out: &mut TextBuilder, byte: u8) {
    match byte {
        b'"' => out.push_latin1(b"\\\""),
        b'\\' => out.push_latin1(b"\\\\"),
        0..=0x1F => push_control_escape(out, byte),
        _ => out.push_byte(byte),
    }
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn push_unicode_escape(out: &mut TextBuilder, unit: u16) {
    out.push_latin1(&unicode_escape(unit));
}

pub(super) fn write_json_key(out: &mut TextBuilder, key: &str) {
    if key.is_ascii() {
        write_latin1_json(out, key.as_bytes());
    } else {
        write_wide_json_key(out, key);
    }
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn write_wide_json_key(out: &mut TextBuilder, key: &str) {
    write_utf16_json(out, &crate::names::to_units(key));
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
