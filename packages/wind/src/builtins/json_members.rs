// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Object members for the direct JSON serializer, in the order property enumeration uses:
//! integer keys ascending, then names in insertion order.

use std::sync::Arc;

use smallvec::SmallVec;

use super::buf::{
    inline_value_ok, is_plain_ordinary, write_i32_to_buf, write_quoted_words_cur, write_scalar_cur,
};
use super::stringify::{
    FastError, Mode, Serializer, control_escape, has_own, is_exotic, is_latin1_key, write_json_key,
    write_string, write_utf16_json,
};
use super::{Ctx, is_callable};
use crate::atom::{Atom, format_u32};
use crate::cold_sort::cold_sort_indices;
use crate::heap::{ElementsKind, Heap, ObjHeader, ObjectKind};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::name_lists::{JsonLayoutEntry, JsonPlainLayout, JsonShapePlan};
use crate::vm::name_lists::{NameLists, JSON_LAYOUTS};

pub(super) enum ShapeWalk {
    Inline(SmallVec<[(Atom, u16); 16]>),
    Indexed,
}

impl Serializer<'_> {
    pub(super) fn write_cached_plain_object(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        ctx: &Ctx<'_>,
        depth: usize,
        layouts: Option<&mut [JsonLayoutEntry; JSON_LAYOUTS]>,
    ) -> Result<(), FastError> {
        self.out.push_ascii_byte(b'{');
        let mut first = true;
        self.write_planned_object(id, header, ctx, depth, &mut first, layouts, false)?;
        if self.gap.is_empty() {
            self.out.push_ascii_byte(b'}');
        } else {
            self.finish_object(first, depth);
        }
        Ok(())
    }

    pub(super) fn write_plain_object(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        ctx: &Ctx<'_>,
        depth: usize,
        layouts: Option<&mut [JsonLayoutEntry; JSON_LAYOUTS]>,
    ) -> Result<(), FastError> {
        if header.shape == ShapeId::EMPTY && header.elements.is_none() {
            self.out.push_ascii(b"{}");
            return Ok(());
        }
        self.out.push_ascii_byte(b'{');
        let mut first = true;
        if header.elements.is_none() && header.shape != ShapeId::DICT {
            self.write_planned_object(id, header, ctx, depth, &mut first, layouts, true)?;
        } else {
            self.write_indexed_object(id, header, ctx, depth, &mut first, layouts)?;
        }
        self.finish_object(first, depth);
        Ok(())
    }

    // Defers `Arc::clone` and `push_stack` until a non-leaf child object is hit because
    // primitive properties and inline empty/`i32` arrays cannot recurse or form cycles.
    #[allow(clippy::too_many_arguments)]
    fn write_planned_object(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        ctx: &Ctx<'_>,
        depth: usize,
        first: &mut bool,
        mut layouts: Option<&mut [JsonLayoutEntry; JSON_LAYOUTS]>,
        already_stacked: bool,
    ) -> Result<(), FastError> {
        if layouts.is_none() {
            if !already_stacked {
                self.push_stack(id)?;
            }
            let result = match self.walk_shape_direct(header.shape, ctx) {
                Ok(ShapeWalk::Inline(slots)) => {
                    self.write_inline_slots(id, header, ctx, depth, first, &slots, None)
                }
                Ok(ShapeWalk::Indexed) => {
                    self.write_indexed_object(id, header, ctx, depth, first, None)
                }
                Err(err) => Err(err),
            };
            if !already_stacked {
                self.pop_stack();
            }
            return result;
        }
        let direct = self.mode.is_direct();
        let slot = NameLists::json_layout_slot(header.shape);
        let mut route = 0u8;
        {
            let Some(arr) = layouts.as_deref_mut() else {
                return Ok(());
            };
            if arr[slot].shape != header.shape {
                arr[slot].shape = header.shape;
                arr[slot].plan = build_shape_plan(header.shape, ctx, direct);
            }
            match &arr[slot].plan {
                JsonShapePlan::Plain(layout) if layout.ascii && self.gap.is_empty() => {}
                JsonShapePlan::Plain(_) => route = 1,
                JsonShapePlan::Fallback => return Err(FastError::Fallback),
                JsonShapePlan::Indexed | JsonShapePlan::Empty => route = 2,
            }
        }
        if route == 0 {
            let Some(arr) = layouts.as_deref_mut() else {
                return Ok(());
            };
            return self.write_planned_fast(
                id,
                header,
                ctx,
                depth,
                first,
                arr,
                slot,
                already_stacked,
            );
        }
        let owned = if route == 1 {
            layouts.as_deref().and_then(|arr| match &arr[slot].plan {
                JsonShapePlan::Plain(layout) => Some(Arc::clone(layout)),
                _ => None,
            })
        } else {
            None
        };
        if !already_stacked {
            self.push_stack(id)?;
        }
        let result = if route == 2 {
            self.write_indexed_object(id, header, ctx, depth, first, layouts)
        } else if let Some(owned) = owned {
            if self.gap.is_empty() {
                self.write_layout(id, header, ctx, depth, first, &owned, layouts)
            } else {
                self.write_layout_formatted(id, header, ctx, depth, first, &owned, layouts)
            }
        } else {
            Ok(())
        };
        if !already_stacked {
            self.pop_stack();
        }
        result
    }

    pub(super) fn array_needs_pause(
        &self,
        items: &[Value],
        ctx: &Ctx<'_>,
        ls: &[JsonLayoutEntry; JSON_LAYOUTS],
    ) -> bool {
        let Some(obj_id) = items.iter().find_map(|v| v.as_object()) else {
            return false;
        };
        let h = ctx.heap.header(obj_id);
        let (op, ap, opp, app) = self.direct_protos();
        if h.kind == ObjectKind::Array && h.shape == ShapeId::DENSE_ARRAY && h.proto == ap && app {
            return true;
        }
        if !is_plain_ordinary(&h, op, opp) {
            return false;
        }
        ls[NameLists::json_layout_slot(h.shape)].shape != h.shape
    }

    fn finish_object(&mut self, first: bool, depth: usize) {
        if !first && !self.gap.is_empty() {
            self.newline_indent(depth);
        }
        self.out.push_ascii_byte(b'}');
    }

    pub(super) fn walk_shape_direct(
        &self,
        shape: ShapeId,
        ctx: &Ctx<'_>,
    ) -> Result<ShapeWalk, FastError> {
        let slots = collect_shape_slots(ctx.heap, shape, self.mode.is_direct())?;
        for &(atom, _) in &slots {
            if let Some(key) = ctx.atoms.resolve(atom)
                && array_index(key).is_some()
            {
                return Ok(ShapeWalk::Indexed);
            }
        }
        Ok(ShapeWalk::Inline(slots))
    }

    #[allow(clippy::too_many_arguments)]
    fn write_inline_slots(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        ctx: &Ctx<'_>,
        depth: usize,
        first: &mut bool,
        slots: &[(Atom, u16)],
        mut layouts: Option<&mut [JsonLayoutEntry; JSON_LAYOUTS]>,
    ) -> Result<(), FastError> {
        for &(atom, offset) in slots {
            let value = read_plain_property(ctx.heap, id, header, offset);
            if self.is_omitted_property(value, ctx)? {
                continue;
            }
            let Some(key) = ctx.atoms.resolve(atom) else {
                continue;
            };
            self.write_member_separator(*first, depth);
            *first = false;
            write_json_key(&mut self.out, key);
            self.write_colon();
            self.write_value(value, ctx, depth + 1, layouts.as_deref_mut())?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub(super) fn write_ascii_entries(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        ctx: &Ctx<'_>,
        depth: usize,
        first: &mut bool,
        layout: &JsonPlainLayout,
        start: usize,
    ) -> Result<Option<(usize, ObjectId, ObjHeader)>, FastError> {
        let inline_cells = (usize::from(layout.max_offset) < usize::from(header.inline_cap))
            .then(|| {
                let base = id.raw() as usize + 2;
                let words = (usize::from(header.inline_cap) + 1) >> 1;
                ctx.heap.cells.get(base..base + words)
            })
            .flatten();
        let (array_proto, array_proto_plain) = match &self.mode {
            Mode::Direct {
                array_proto,
                array_proto_plain,
                ..
            } => (*array_proto, *array_proto_plain),
            Mode::Raw | Mode::Picked { .. } => (None, false),
        };
        for (idx, &(entry_start, entry_end, offset)) in layout.entries[start..].iter().enumerate() {
            let value = match inline_cells {
                Some(cells) => Value(cells[usize::from(offset >> 1)][usize::from(offset & 1)]),
                None => read_plain_property_fast(ctx.heap, id, header, offset),
            };
            if value.is_undefined() || value.is_symbol() {
                continue;
            }
            if let Some(obj_id) = value.as_object() {
                let obj_header = ctx.heap.header(obj_id);
                if is_callable(&obj_header) {
                    if self.mode.is_direct()
                        && (is_exotic(&obj_header)
                            || has_own(ctx.heap, &obj_header, Atom::TO_JSON)
                            || !self.is_plain_proto(ctx.heap, obj_header.proto))
                    {
                        return Err(FastError::Fallback);
                    }
                    continue;
                }
                let key =
                    &layout.bytes[entry_start as usize + usize::from(*first)..entry_end as usize];
                let inline_array = if obj_header.kind == ObjectKind::Array
                    && obj_header.shape == ShapeId::DENSE_ARRAY
                    && obj_header.proto == array_proto
                    && array_proto_plain
                {
                    match obj_header.elements.and_then(|id| ctx.heap.elements.get(id)) {
                        None | Some(ElementsKind::Empty) => Some(None),
                        Some(ElementsKind::InlineI32 { len, data }) => Some(Some((*len, *data))),
                        _ => None,
                    }
                } else {
                    None
                };
                if let Some(inline) = inline_array {
                    crate::builtins::check_json_depth(depth + 1).map_err(FastError::Error)?;
                    self.out.push_ascii(key);
                    *first = false;
                    if let Some((len, data)) = inline {
                        let items = ElementsKind::inline_i32_slice(len, &data);
                        self.write_i32_array(items, depth + 1);
                    } else {
                        self.out.push_ascii(b"[]");
                    }
                    continue;
                }
                self.out.push_ascii(key);
                *first = false;
                return Ok(Some((start + idx, obj_id, obj_header)));
            }
            let key = &layout.bytes[entry_start as usize + usize::from(*first)..entry_end as usize];
            self.out.push_ascii(key);
            *first = false;
            if value.is_i32() {
                self.push_i32(value.as_i32_unchecked());
            } else if let Some(text) = value.as_string() {
                write_string(&mut self.out, text, ctx.heap);
            } else if value.is_f64() {
                self.push_f64(value.as_f64_unchecked());
            } else if let Some(flag) = value.as_bool() {
                self.out.push_ascii(if flag { b"true" } else { b"false" });
            } else if value.is_null() {
                self.out.push_ascii(b"null");
            } else if value.is_bigint() {
                self.bigint_error::<()>()?;
            } else {
                self.write_value(value, ctx, depth + 1, None)?;
            }
        }
        Ok(None)
    }

    #[rustfmt::skip]
    #[cold] #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn write_layout(&mut self, id: ObjectId, header: &ObjHeader, ctx: &Ctx<'_>, depth: usize,
        first: &mut bool, layout: &JsonPlainLayout,
        mut layouts: Option<&mut [JsonLayoutEntry; JSON_LAYOUTS]>) -> Result<(), FastError> {
        if !self.gap.is_empty() {
            return self.write_layout_formatted(id, header, ctx, depth, first, layout, layouts);
        }
        for &(start, end, offset) in layout.entries.iter() {
            let value = read_plain_property_fast(ctx.heap, id, header, offset);
            if value.is_undefined() || value.is_symbol() { continue; }
            if let Some(obj_id) = value.as_object() {
                let oh = ctx.heap.header(obj_id);
                if is_callable(&oh) {
                    if self.mode.is_direct() && (is_exotic(&oh)
                        || has_own(ctx.heap, &oh, Atom::TO_JSON)
                        || !self.is_plain_proto(ctx.heap, oh.proto)) {
                        return Err(FastError::Fallback);
                    }
                    continue;
                }
                let key = &layout.bytes[start as usize + usize::from(*first)..end as usize];
                if layout.ascii { self.out.push_ascii(key); } else { self.out.push_latin1(key); }
                *first = false;
                self.write_object_with_header(obj_id, &oh, ctx, depth + 1, layouts.as_deref_mut())?;
                continue;
            }
            let key = &layout.bytes[start as usize + usize::from(*first)..end as usize];
            if layout.ascii { self.out.push_ascii(key); } else { self.out.push_latin1(key); }
            *first = false;
            if value.is_i32() { self.push_i32(value.as_i32_unchecked()); }
            else if let Some(text) = value.as_string() {
                write_string(&mut self.out, text, ctx.heap);
            }
            else if value.is_f64() { self.push_f64(value.as_f64_unchecked()); }
            else if let Some(flag) = value.as_bool() {
                self.out.push_ascii(if flag { b"true" } else { b"false" });
            } else if value.is_null() { self.out.push_ascii(b"null"); }
            else if value.is_bigint() { self.bigint_error::<()>()?; }
            else { self.write_value(value, ctx, depth + 1, None)?; }
        }
        Ok(())
    }

    #[rustfmt::skip]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn write_layout_formatted(&mut self, id: ObjectId, header: &ObjHeader, ctx: &Ctx<'_>,
        depth: usize, first: &mut bool, layout: &JsonPlainLayout,
        mut layouts: Option<&mut [JsonLayoutEntry; JSON_LAYOUTS]>) -> Result<(), FastError> {
        for &(start, end, offset) in layout.entries.iter() {
            let value = read_plain_property_fast(ctx.heap, id, header, offset);
            if value.is_undefined() || value.is_symbol() { continue; }
            if let Some(obj_id) = value.as_object() {
                let oh = ctx.heap.header(obj_id);
                if is_callable(&oh) {
                    if self.mode.is_direct() && (is_exotic(&oh)
                        || has_own(ctx.heap, &oh, Atom::TO_JSON)
                        || !self.is_plain_proto(ctx.heap, oh.proto)) {
                        return Err(FastError::Fallback);
                    }
                    continue;
                }
                self.write_member_separator(*first, depth); *first = false;
                let key = &layout.bytes[start as usize + 1..end as usize];
                if layout.ascii { self.out.push_ascii(key); } else { self.out.push_latin1(key); }
                self.out.push_byte(b' ');
                self.write_object_with_header(obj_id, &oh, ctx, depth + 1, layouts.as_deref_mut())?;
                continue;
            }
            self.write_member_separator(*first, depth); *first = false;
            let key = &layout.bytes[start as usize + 1..end as usize];
            if layout.ascii { self.out.push_ascii(key); } else { self.out.push_latin1(key); }
            self.out.push_byte(b' ');
            if value.is_i32() { self.push_i32(value.as_i32_unchecked()); }
            else if let Some(text) = value.as_string() {
                write_string(&mut self.out, text, ctx.heap);
            }
            else if value.is_f64() { self.push_f64(value.as_f64_unchecked()); }
            else if let Some(flag) = value.as_bool() {
                self.out.push_ascii(if flag { b"true" } else { b"false" });
            } else if value.is_null() { self.out.push_ascii(b"null"); }
            else if value.is_bigint() { self.bigint_error::<()>()?; }
            else { self.write_value(value, ctx, depth + 1, layouts.as_deref_mut())?; }
        }
        Ok(())
    }

    fn write_indexed_object(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        ctx: &Ctx<'_>,
        depth: usize,
        first: &mut bool,
        mut layouts: Option<&mut [JsonLayoutEntry; JSON_LAYOUTS]>,
    ) -> Result<(), FastError> {
        if header.kind == ObjectKind::BoxedString {
            self.write_characters(id, ctx, depth, first);
        }
        let named = self.named_members(id, header, ctx)?;
        let indexed = indexed_members(ctx, header, &named);
        for (index, value) in indexed {
            if self.is_omitted_property(value, ctx)? {
                continue;
            }
            self.write_member_separator(*first, depth);
            *first = false;
            self.push_index_key(index);
            self.write_colon();
            self.write_value(value, ctx, depth + 1, layouts.as_deref_mut())?;
        }
        for (atom, value) in named {
            let Some(key) = ctx.atoms.resolve(atom) else {
                continue;
            };
            if array_index(key).is_some() || self.is_omitted_property(value, ctx)? {
                continue;
            }
            self.write_member_separator(*first, depth);
            *first = false;
            write_json_key(&mut self.out, key);
            self.write_colon();
            self.write_value(value, ctx, depth + 1, layouts.as_deref_mut())?;
        }
        Ok(())
    }

    fn push_index_key(&mut self, index: u32) {
        let mut buffer = [0u8; 10];
        let digits = format_u32(index, &mut buffer);
        self.out.push_ascii_byte(b'"');
        self.out.push_ascii(digits.as_bytes());
        self.out.push_ascii_byte(b'"');
    }

    fn write_characters(&mut self, id: ObjectId, ctx: &Ctx<'_>, depth: usize, first: &mut bool) {
        let text = ctx.heap.get_inline(id, 0).and_then(Value::as_string);
        let units = text.map_or_else(Vec::new, |text| ctx.heap.strings.code_units(text));
        for (index, &unit) in units.iter().enumerate() {
            self.write_member_separator(*first, depth);
            *first = false;
            self.push_index_key(index as u32);
            self.write_colon();
            write_utf16_json(&mut self.out, &[unit]);
        }
    }

    fn named_members(
        &self,
        id: ObjectId,
        header: &ObjHeader,
        ctx: &Ctx<'_>,
    ) -> Result<Vec<(Atom, Value)>, FastError> {
        let direct = self.mode.is_direct();
        if header.shape == ShapeId::DICT {
            let dict = ctx
                .heap
                .dict_of(header)
                .and_then(|dict| ctx.heap.dicts.get_raw(dict.raw()));
            let Some(dict) = dict else {
                return Ok(Vec::new());
            };
            if direct && dict.contains_key(Atom::TO_JSON) {
                return Err(FastError::Fallback);
            }
            let mut members = Vec::new();
            for entry in dict.iter() {
                if entry.atom.is_symbol() || !entry.flags.contains(PropertyFlags::ENUMERABLE) {
                    continue;
                }
                if entry.flags.is_accessor() {
                    if direct {
                        return Err(FastError::Fallback);
                    }
                    continue;
                }
                members.push((entry.atom, entry.value));
            }
            return Ok(members);
        }
        let slots = collect_shape_slots(ctx.heap, header.shape, direct)?;
        Ok(slots
            .into_iter()
            .map(|(atom, offset)| (atom, read_plain_property(ctx.heap, id, header, offset)))
            .collect())
    }

    fn is_omitted_property(&mut self, value: Value, ctx: &Ctx<'_>) -> Result<bool, FastError> {
        if value.is_undefined() || value.is_symbol() {
            return Ok(true);
        }
        let Some(id) = value.as_object() else {
            return Ok(false);
        };
        let header = ctx.heap.header(id);
        if !is_callable(&header) {
            return Ok(false);
        }
        if self.mode.is_direct()
            && (is_exotic(&header)
                || has_own(ctx.heap, &header, Atom::TO_JSON)
                || !self.is_plain_proto(ctx.heap, header.proto))
        {
            return Err(FastError::Fallback);
        }
        Ok(true)
    }
}

fn collect_shape_slots(
    heap: &Heap,
    shape: ShapeId,
    direct: bool,
) -> Result<SmallVec<[(Atom, u16); 16]>, FastError> {
    let mut slots: SmallVec<[(Atom, u16); 16]> = SmallVec::new();
    let mut cursor = shape;
    while cursor.is_dynamic()
        && let Some(data) = heap.shapes.shape(cursor)
    {
        let atom = data.last_atom();
        let slot = data.last_slot();
        cursor = data.parent().unwrap_or(ShapeId::EMPTY);
        if direct && atom == Atom::TO_JSON {
            return Err(FastError::Fallback);
        }
        if atom.is_symbol() || !slot.flags.contains(PropertyFlags::ENUMERABLE) {
            continue;
        }
        if slot.flags.is_accessor() {
            if direct {
                return Err(FastError::Fallback);
            }
            continue;
        }
        slots.push((atom, slot.offset));
    }
    slots.reverse();
    Ok(slots)
}

pub(super) fn build_shape_plan(shape: ShapeId, ctx: &Ctx<'_>, direct: bool) -> JsonShapePlan {
    let Ok(slots) = collect_shape_slots(ctx.heap, shape, direct) else {
        return JsonShapePlan::Fallback;
    };
    let mut bytes: Vec<u8> = Vec::new();
    let mut entries: Vec<(u32, u32, u16)> = Vec::with_capacity(slots.len());
    let mut ascii = true;
    for (atom, offset) in slots {
        let Some(key) = ctx.atoms.resolve(atom) else {
            continue;
        };
        if array_index(key).is_some() || !is_latin1_key(key) {
            return JsonShapePlan::Indexed;
        }
        if !key.is_ascii() {
            ascii = false;
        }
        let start = bytes.len() as u32;
        push_key_latin1(&mut bytes, key);
        let end = bytes.len() as u32;
        entries.push((start, end, offset));
    }
    let max_offset = entries.iter().map(|entry| entry.2).max().unwrap_or(0);
    let key_bytes_len = bytes.len() as u32;
    bytes.resize(bytes.len() + 16, 0);
    JsonShapePlan::Plain(Arc::new(JsonPlainLayout {
        bytes: bytes.into_boxed_slice(),
        entries: entries.into_boxed_slice(),
        key_bytes_len,
        ascii,
        max_offset,
    }))
}

fn push_key_latin1(bytes: &mut Vec<u8>, key: &str) {
    bytes.push(b',');
    bytes.push(b'"');
    if key.is_ascii() {
        push_latin1_json_bytes(bytes, key.as_bytes());
    } else {
        for character in key.chars() {
            push_key_byte(bytes, character as u8);
        }
    }
    bytes.push(b'"');
    bytes.push(b':');
}

fn push_latin1_json_bytes(bytes: &mut Vec<u8>, raw: &[u8]) {
    let mut index = 0;
    while index < raw.len() {
        let run = super::scan_ascii_stop::<false>(&raw[index..]);
        if run > 0 {
            bytes.extend_from_slice(&raw[index..index + run]);
            index += run;
        }
        if index >= raw.len() {
            break;
        }
        push_key_byte(bytes, raw[index]);
        index += 1;
    }
}

fn push_key_byte(bytes: &mut Vec<u8>, byte: u8) {
    match byte {
        b'"' => bytes.extend_from_slice(b"\\\""),
        b'\\' => bytes.extend_from_slice(b"\\\\"),
        0..=0x1F => {
            let (escape, len) = control_escape(byte);
            bytes.extend_from_slice(&escape[..len]);
        }
        _ => bytes.push(byte),
    }
}

// A typed array keeps its elements outside the object, and dictionary arrays can hold elements
// with getters or custom flags, so neither can be written from element storage alone.
pub(crate) fn needs_lookup(header: &ObjHeader) -> bool {
    header.kind == ObjectKind::Arguments
        || header.kind == ObjectKind::TypedArray
        || (header.kind == ObjectKind::Array && header.shape == ShapeId::DICT)
}

fn array_index(key: &str) -> Option<u32> {
    let digit = key.as_bytes().first()?.is_ascii_digit();
    if !digit || key.len() > 10 || (key.len() > 1 && key.starts_with('0')) {
        return None;
    }
    key.parse().ok().filter(|&index| index != u32::MAX)
}

// An object can hold integer keys both as elements and as names, depending on how they were
// added, so both sources are merged. An element wins because lookups read it first.
fn indexed_members(
    ctx: &Ctx<'_>,
    header: &ObjHeader,
    named: &[(Atom, Value)],
) -> Vec<(u32, Value)> {
    let elements = header
        .elements
        .and_then(|elements| ctx.heap.elements.get(elements));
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
        let index = array_index(ctx.atoms.resolve(atom)?)?;
        Some((index, value))
    }));
    // The original position breaks index ties, so an element stays ahead of a named duplicate.
    let mut order: Vec<usize> = (0..members.len()).collect();
    cold_sort_indices(&mut order, &mut |left, right| {
        (members[left].0, left).cmp(&(members[right].0, right))
    });
    members = order.iter().map(|&index| members[index]).collect();
    members.dedup_by_key(|&mut (index, _)| index);
    members
}

pub(crate) fn read_plain_property(
    heap: &Heap,
    id: ObjectId,
    header: &ObjHeader,
    offset: u16,
) -> Value {
    if offset < u16::from(header.inline_cap) {
        let inline = heap.get_inline(id, offset as u8);
        return inline.unwrap_or(Value::UNDEFINED);
    }
    let index = u32::from(offset) - u32::from(header.inline_cap);
    heap.outside_value(id, index).unwrap_or(Value::UNDEFINED)
}

#[inline]
pub(super) fn read_plain_property_fast(
    heap: &Heap,
    id: ObjectId,
    header: &ObjHeader,
    offset: u16,
) -> Value {
    if offset < u16::from(header.inline_cap) {
        return heap.inline_value(id, offset as u8);
    }
    let slot = u32::from(offset) - u32::from(header.inline_cap);
    heap.outside_value(id, slot).unwrap_or(Value::UNDEFINED)
}

pub(super) fn try_inline_values_cur(
    cur: &mut [u8],
    pos: usize,
    items: &[Value],
    ctx: &Ctx<'_>,
    depth: usize,
    rem_budget: usize,
) -> Result<Option<usize>, FastError> {
    if items.len() > 4 || !items.iter().all(|&v| inline_value_ok(v, ctx)) {
        return Ok(None);
    }
    if cur.len() - pos < items.len() * 16 + 2 + rem_budget {
        return Ok(None);
    }
    crate::builtins::check_json_depth(depth + 1).map_err(FastError::Error)?;
    cur[pos] = b'[';
    let mut at = pos + 1;
    for (index, &value) in items.iter().enumerate() {
        if index > 0 {
            cur[at] = b',';
            at += 1;
        }
        if let Some(next) = write_scalar_cur(cur, at, value, ctx) {
            at = next;
            continue;
        }
        if value.is_null() || value.is_undefined() || value.is_symbol() {
            cur[at..at + 4].copy_from_slice(b"null");
            at += 4;
            continue;
        }
        let Some(sid) = value.as_string() else {
            return Ok(None);
        };
        let Some((w0, w1, len)) = ctx.heap.strings.get(sid).and_then(|d| d.short_words()) else {
            return Ok(None);
        };
        at = write_quoted_words_cur(cur, at, w0, w1, usize::from(len));
    }
    cur[at] = b']';
    Ok(Some(at + 1))
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn try_inline_array_cur(
    cur: &mut [u8],
    pos: usize,
    header: &ObjHeader,
    ctx: &Ctx<'_>,
    depth: usize,
    ap: Option<ObjectId>,
    app: bool,
    rem_budget: usize,
) -> Result<Option<usize>, FastError> {
    if header.kind != ObjectKind::Array
        || header.shape != ShapeId::DENSE_ARRAY
        || header.proto != ap
        || !app
    {
        return Ok(None);
    }
    let kind = header.elements.and_then(|eid| ctx.heap.elements.get(eid));
    match kind {
        None | Some(ElementsKind::Empty) => {
            crate::builtins::check_json_depth(depth + 1).map_err(FastError::Error)?;
            cur[pos] = b'[';
            cur[pos + 1] = b']';
            Ok(Some(pos + 2))
        }
        Some(ElementsKind::InlineI32 { len, data }) => {
            crate::builtins::check_json_depth(depth + 1).map_err(FastError::Error)?;
            let items = ElementsKind::inline_i32_slice(*len, data);
            if cur.len() - pos < usize::from(*len) * 12 + 2 + rem_budget {
                return Ok(None);
            }
            cur[pos] = b'[';
            let mut at = pos + 1;
            for (index, &item) in items.iter().enumerate() {
                if index > 0 {
                    cur[at] = b',';
                    at += 1;
                }
                at = write_i32_to_buf(cur, at, item);
            }
            cur[at] = b']';
            Ok(Some(at + 1))
        }
        Some(ElementsKind::PackedValues(items)) => {
            try_inline_values_cur(cur, pos, items, ctx, depth, rem_budget)
        }
        Some(ElementsKind::InlineValue(v)) => {
            try_inline_values_cur(cur, pos, core::slice::from_ref(v), ctx, depth, rem_budget)
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
#[path = "json_members_tests.rs"]
mod tests;
