// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Object members for the direct JSON serializer, in the order property enumeration uses:
//! integer keys ascending, then names in insertion order.

use alloc::sync::Arc;
use alloc::vec::Vec;

use smallvec::SmallVec;

use super::buf::{
    JsonBuf, inline_value_ok, is_plain_ordinary, write_i32_to_buf, write_quoted_words_cur,
    write_scalar_cur,
};
use crate::string::ChunkCursor;
use super::stringify::{
    FastError, Indent, JsonSink, Serializer, is_latin1_key, write_escaped, write_json_key,
    write_utf16_json,
};
use super::{Ctx, is_callable};
use crate::atom::{Atom, AtomTable, format_u32};
use crate::cold_sort::cold_sort_indices;
use crate::heap::{ElementsKind, Heap, ObjHeader, ObjectKind};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::name_lists::{JsonLayoutEntry, JsonPlainLayout, JsonShapePlan};
use crate::vm::name_lists::{NameLists, JSON_LAYOUTS};

pub(super) enum ShapeWalk {
    Inline(SmallVec<[(Atom, u16); 8]>),
    Indexed,
}

/// Extracts up to three inline `i32` elements from an array cell without allocating.
/// Keeps `write_planned_object` off the child-object slow path for short numeric arrays.
#[inline(always)]
fn inline_i32_triple(heap: &Heap, id: ObjectId, len: u32) -> Option<(u8, [i32; 3])> {
    if len > 3 {
        return None;
    }
    let mut data = [0i32; 3];
    for (index, dst) in data.iter_mut().take(len as usize).enumerate() {
        let value = heap.inline_value(id, index as u8);
        if !value.is_i32() {
            return None;
        }
        *dst = value.as_i32_unchecked();
    }
    Some((len as u8, data))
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
        if self.indent.is_empty() {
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
        let slot = NameLists::json_layout_slot(header.shape);
        let mut route = 0u8;
        {
            let Some(arr) = layouts.as_deref_mut() else {
                return Ok(());
            };
            if arr[slot].shape != header.shape {
                arr[slot].shape = header.shape;
                arr[slot].plan = build_shape_plan(header.shape, ctx);
            }
            match &arr[slot].plan {
                JsonShapePlan::Plain(layout) if layout.ascii && self.indent.is_empty() => {}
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
            self.write_layout(id, header, ctx, depth, first, &owned, layouts)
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
        let (op, ap, opp, app) = (
            self.object_proto,
            self.array_proto,
            self.object_proto_plain,
            self.array_proto_plain,
        );
        if h.kind == ObjectKind::Array && h.shape == ShapeId::DENSE_ARRAY && h.proto == ap && app {
            return true;
        }
        if !is_plain_ordinary(&h, op, opp) {
            return false;
        }
        ls[NameLists::json_layout_slot(h.shape)].shape != h.shape
    }

    fn finish_object(&mut self, first: bool, depth: usize) {
        if !first {
            self.newline_indent(depth);
        }
        self.out.push_ascii_byte(b'}');
    }

    pub(super) fn walk_shape_direct(
        &self,
        shape: ShapeId,
        ctx: &Ctx<'_>,
    ) -> Result<ShapeWalk, FastError> {
        let slots = collect_shape_slots(ctx.heap, shape, true)?;
        if has_index_key(ctx.atoms, &slots) {
            return Ok(ShapeWalk::Indexed);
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
            let value = read_plain_property_fast(ctx.heap, id, header, offset);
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
        let (array_proto, array_proto_plain) = (self.array_proto, self.array_proto_plain);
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
                    self.check_callable_omitted(&obj_header, ctx)?;
                    continue;
                }
                let key =
                    &layout.bytes[entry_start as usize + usize::from(*first)..entry_end as usize];
                let plain_array = obj_header.kind == ObjectKind::Array
                    && obj_header.shape == ShapeId::DENSE_ARRAY
                    && obj_header.proto == array_proto
                    && array_proto_plain;
                let inline_array = if !plain_array {
                    None
                } else if obj_header.elements.is_none()
                    && obj_header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0
                {
                    inline_i32_triple(ctx.heap, obj_id, obj_header.aux_u32).map(Some)
                } else {
                    match obj_header.elements.and_then(|id| ctx.heap.elements.get(id)) {
                        None | Some(ElementsKind::Empty) => Some(None),
                        Some(ElementsKind::InlineI32 { len, data }) => Some(Some((*len, *data))),
                        _ => None,
                    }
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
            self.write_scalar_fast(value, ctx, depth)?;
        }
        Ok(None)
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn write_layout(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        ctx: &Ctx<'_>,
        depth: usize,
        first: &mut bool,
        layout: &JsonPlainLayout,
        mut layouts: Option<&mut [JsonLayoutEntry; JSON_LAYOUTS]>,
    ) -> Result<(), FastError> {
        let formatted = !self.indent.is_empty();
        for &(start, end, offset) in layout.entries.iter() {
            let value = read_plain_property_fast(ctx.heap, id, header, offset);
            if value.is_undefined() || value.is_symbol() {
                continue;
            }
            if let Some(obj_id) = value.as_object() {
                let oh = ctx.heap.header(obj_id);
                if is_callable(&oh) {
                    self.check_callable_omitted(&oh, ctx)?;
                    continue;
                }
                self.write_layout_key(layout, start, end, *first, formatted, depth);
                *first = false;
                self.write_object_with_header(obj_id, &oh, ctx, depth + 1, layouts.as_deref_mut())?;
                continue;
            }
            self.write_layout_key(layout, start, end, *first, formatted, depth);
            *first = false;
            self.write_scalar_fast(value, ctx, depth)?;
        }
        Ok(())
    }

    fn write_layout_key(
        &mut self,
        layout: &JsonPlainLayout,
        start: u32,
        end: u32,
        first: bool,
        formatted: bool,
        depth: usize,
    ) {
        if formatted {
            self.write_member_separator(first, depth);
        }
        let skip = if formatted { 1 } else { usize::from(first) };
        let key = &layout.bytes[start as usize + skip..end as usize];
        if layout.ascii {
            self.out.push_ascii(key);
        } else {
            self.out.push_latin1(key);
        }
        if formatted {
            self.out.push_ascii_byte(b' ');
        }
    }

    #[cold]
    #[inline(never)]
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
            write_characters(&mut self.out, &self.indent, ctx.heap, id, depth, first);
        }
        let named = named_members(ctx.heap, id, header, true)?;
        let indexed = indexed_members(ctx.heap, ctx.atoms, id, header, &named);
        for (index, value) in indexed {
            if self.is_omitted_property(value, ctx)? {
                continue;
            }
            self.write_member_separator(*first, depth);
            *first = false;
            push_index_key(&mut self.out, index);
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
        self.check_callable_omitted(&header, ctx)?;
        Ok(true)
    }
}

pub(super) fn collect_shape_slots(
    heap: &Heap,
    shape: ShapeId,
    strict: bool,
) -> Result<SmallVec<[(Atom, u16); 8]>, FastError> {
    let mut slots: SmallVec<[(Atom, u16); 8]> = SmallVec::new();
    let mut cursor = shape;
    while cursor.is_dynamic()
        && let Some(data) = heap.shapes.shape(cursor)
    {
        let atom = data.last_atom();
        let slot = data.last_slot();
        cursor = data.parent().unwrap_or(ShapeId::EMPTY);
        if strict && atom == Atom::TO_JSON {
            return Err(FastError::Fallback);
        }
        if atom.is_symbol() || !slot.flags.contains(PropertyFlags::ENUMERABLE) {
            continue;
        }
        if slot.flags.is_accessor() {
            if strict {
                return Err(FastError::Fallback);
            }
            continue;
        }
        slots.push((atom, slot.offset));
    }
    slots.reverse();
    Ok(slots)
}

pub(super) fn named_members(
    heap: &Heap,
    id: ObjectId,
    header: &ObjHeader,
    strict: bool,
) -> Result<Vec<(Atom, Value)>, FastError> {
    if header.shape == ShapeId::DICT {
        let dict = heap
            .dict_of(header)
            .and_then(|dict| heap.dicts.get_raw(dict.raw()));
        let Some(dict) = dict else {
            return Ok(Vec::new());
        };
        if strict && dict.contains_key(Atom::TO_JSON) {
            return Err(FastError::Fallback);
        }
        let mut members = Vec::new();
        for entry in dict.iter() {
            if entry.atom.is_symbol() || !entry.flags.contains(PropertyFlags::ENUMERABLE) {
                continue;
            }
            if entry.flags.is_accessor() {
                if strict {
                    return Err(FastError::Fallback);
                }
                continue;
            }
            members.push((entry.atom, entry.value));
        }
        return Ok(members);
    }
    let slots = collect_shape_slots(heap, header.shape, strict)?;
    Ok(slots
        .into_iter()
        .map(|(atom, offset)| (atom, read_plain_property_fast(heap, id, header, offset)))
        .collect())
}

pub(super) fn has_index_key(atoms: &AtomTable, slots: &[(Atom, u16)]) -> bool {
    slots.iter().any(|&(atom, _)| {
        atoms
            .resolve(atom)
            .is_some_and(|key| array_index(key).is_some())
    })
}

pub(super) fn push_index_key(out: &mut JsonBuf, index: u32) {
    let mut buffer = [0u8; 10];
    let digits = format_u32(index, &mut buffer);
    out.push_ascii_byte(b'"');
    out.push_ascii(digits.as_bytes());
    out.push_ascii_byte(b'"');
}

pub(super) fn write_characters(
    out: &mut JsonBuf,
    indent: &Indent<'_>,
    heap: &Heap,
    id: ObjectId,
    depth: usize,
    first: &mut bool,
) {
    let Some(text) = heap.get_inline(id, 0).and_then(Value::as_string) else {
        return;
    };
    let len = heap.strings.len(text);
    let mut cursor = ChunkCursor::new(&heap.strings, text, 0, len);
    let mut index = 0usize;
    while let Some(unit) = cursor.next_unit() {
        indent.member_separator(out, *first, depth);
        *first = false;
        push_index_key(out, index as u32);
        indent.colon(out);
        write_utf16_json(out, &[unit]);
        index += 1;
    }
}

pub(super) fn build_shape_plan(shape: ShapeId, ctx: &Ctx<'_>) -> JsonShapePlan {
    let Ok(slots) = collect_shape_slots(ctx.heap, shape, true) else {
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

pub(super) fn push_key_latin1(bytes: &mut Vec<u8>, key: &str) {
    bytes.extend_from_slice(b",\"");
    if key.is_ascii() {
        write_escaped::<Vec<u8>, false>(bytes, key.as_bytes());
    } else {
        for character in key.chars() {
            JsonSink::push_escaped(bytes, character as u8);
        }
    }
    bytes.extend_from_slice(b"\":");
}

// A typed array keeps its elements outside the object, and dictionary arrays can hold elements
// with getters or custom flags, so neither can be written from element storage alone.
pub(crate) fn needs_lookup(header: &ObjHeader) -> bool {
    header.kind == ObjectKind::Arguments
        || header.kind == ObjectKind::TypedArray
        || (header.kind == ObjectKind::Array && header.shape == ShapeId::DICT)
}

pub(super) fn array_index(key: &str) -> Option<u32> {
    let digit = key.as_bytes().first()?.is_ascii_digit();
    if !digit || key.len() > 10 || (key.len() > 1 && key.starts_with('0')) {
        return None;
    }
    key.parse().ok().filter(|&index| index != u32::MAX)
}

// An object can hold integer keys both as elements and as names, depending on how they were
// added, so both sources are merged. An element wins because lookups read it first.
pub(super) fn indexed_members(
    heap: &Heap,
    atoms: &AtomTable,
    id: ObjectId,
    header: &ObjHeader,
    named: &[(Atom, Value)],
) -> Vec<(u32, Value)> {
    let mut members: Vec<(u32, Value)> = if header.kind == ObjectKind::Array
        && header.elements.is_none()
        && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0
    {
        (0..header.aux_u32)
            .map(|index| (index, heap.inline_value(id, index as u8)))
            .collect()
    } else {
        let elements = header
            .elements
            .and_then(|elements| heap.elements.get(elements));
        match elements {
            Some(ElementsKind::Sparse(map)) => {
                map.iter().map(|(&index, &value)| (index, value)).collect()
            }
            Some(kind) => (0..kind.len())
                .filter_map(|index| Some((index, kind.get(index)?)))
                .collect(),
            None => Vec::new(),
        }
    };
    members.retain(|(_, value)| !value.is_empty());
    members.extend(named.iter().filter_map(|&(atom, value)| {
        let index = array_index(atoms.resolve(atom)?)?;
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

#[inline]
pub(crate) fn read_plain_property_fast(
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

#[inline(never)]
fn try_inline_i32_cur(
    cur: &mut [u8],
    pos: usize,
    id: ObjectId,
    len: u32,
    ctx: &Ctx<'_>,
    depth: usize,
    rem_budget: usize,
) -> Result<Option<usize>, FastError> {
    if len <= 4 && cur.len().saturating_sub(pos) >= (len as usize) * 12 + 2 + rem_budget {
        crate::builtins::check_json_depth(depth + 1).map_err(FastError::Error)?;
        cur[pos] = b'[';
        let mut at = pos + 1;
        let mut all_i32 = true;
        for index in 0..len {
            let value = ctx.heap.inline_value(id, index as u8);
            if !value.is_i32() {
                all_i32 = false;
                break;
            }
            if index > 0 {
                cur[at] = b',';
                at += 1;
            }
            at = write_i32_to_buf(cur, at, value.as_i32_unchecked());
        }
        if all_i32 {
            cur[at] = b']';
            return Ok(Some(at + 1));
        }
    }
    try_inline_cell_cur(cur, pos, id, len, ctx, depth, rem_budget)
}

#[inline(never)]
fn try_inline_cell_cur(
    cur: &mut [u8],
    pos: usize,
    id: ObjectId,
    len: u32,
    ctx: &Ctx<'_>,
    depth: usize,
    rem_budget: usize,
) -> Result<Option<usize>, FastError> {
    let mut buf = [Value::EMPTY; 4];
    let items = ctx.heap.copy_inline_elements(id, len, &mut buf);
    if items.iter().any(|value| value.is_empty()) {
        return Ok(None);
    }
    try_inline_values_cur(cur, pos, items, ctx, depth, rem_budget)
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn try_inline_array_cur(
    cur: &mut [u8],
    pos: usize,
    id: ObjectId,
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
    if header.elements.is_none() && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0 {
        return try_inline_i32_cur(cur, pos, id, header.aux_u32, ctx, depth, rem_budget);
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
