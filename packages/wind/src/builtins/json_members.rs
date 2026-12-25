// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Object members for the direct JSON serializer, in the order property enumeration uses:
//! integer keys ascending, then names in insertion order.

use std::sync::Arc;

use smallvec::SmallVec;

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

enum ShapeWalk {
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
        if route != 0 {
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
            return result;
        }
        let mut start = 0usize;
        let mut owned: Option<Arc<JsonPlainLayout>> = None;
        let mut stacked = already_stacked;
        let mut result = Ok(());
        loop {
            let paused = if let Some(layout) = owned.as_deref() {
                self.write_ascii_entries(id, header, ctx, depth, first, layout, start)
            } else {
                let Some(arr) = layouts.as_deref() else {
                    break;
                };
                let JsonShapePlan::Plain(layout) = &arr[slot].plan else {
                    break;
                };
                match self.write_ascii_entries(id, header, ctx, depth, first, layout, start) {
                    Ok(None) => break,
                    Ok(Some((idx, obj_id, obj_header))) => {
                        if idx + 1 < layout.entries.len() {
                            owned = Some(Arc::clone(layout));
                        }
                        Ok(Some((idx, obj_id, obj_header)))
                    }
                    Err(err) => Err(err),
                }
            };
            let (idx, obj_id, obj_header) = match paused {
                Ok(Some(hit)) => hit,
                Ok(None) => break,
                Err(err) => {
                    result = Err(err);
                    break;
                }
            };
            if !stacked {
                if let Err(err) = self.push_stack(id) {
                    result = Err(err);
                    break;
                }
                stacked = true;
            }
            if let Err(err) = self.write_object_with_header(
                obj_id,
                &obj_header,
                ctx,
                depth + 1,
                layouts.as_deref_mut(),
            ) {
                result = Err(err);
                break;
            }
            start = idx + 1;
            if owned.is_none() {
                break;
            }
        }
        if stacked && !already_stacked {
            self.pop_stack();
        }
        result
    }

    fn finish_object(&mut self, first: bool, depth: usize) {
        if !first && !self.gap.is_empty() {
            self.newline_indent(depth);
        }
        self.out.push_ascii_byte(b'}');
    }

    fn walk_shape_direct(&self, shape: ShapeId, ctx: &Ctx<'_>) -> Result<ShapeWalk, FastError> {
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
    fn write_ascii_entries(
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
            Mode::Raw => (None, false),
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
        if !self.gap.is_empty() {
            return self.write_layout_formatted(id, header, ctx, depth, first, layout, layouts);
        }
        for &(start, end, offset) in layout.entries.iter() {
            let value = if offset < u16::from(header.inline_cap) {
                ctx.heap.inline_value(id, offset as u8)
            } else {
                let slot = u32::from(offset) - u32::from(header.inline_cap);
                ctx.heap.outside_value(id, slot).unwrap_or(Value::UNDEFINED)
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
                let key = &layout.bytes[start as usize + usize::from(*first)..end as usize];
                if layout.ascii {
                    self.out.push_ascii(key);
                } else {
                    self.out.push_latin1(key);
                }
                *first = false;
                self.write_object_with_header(
                    obj_id,
                    &obj_header,
                    ctx,
                    depth + 1,
                    layouts.as_deref_mut(),
                )?;
                continue;
            }
            let key = &layout.bytes[start as usize + usize::from(*first)..end as usize];
            if layout.ascii {
                self.out.push_ascii(key);
            } else {
                self.out.push_latin1(key);
            }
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
        Ok(())
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn write_layout_formatted(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        ctx: &Ctx<'_>,
        depth: usize,
        first: &mut bool,
        layout: &JsonPlainLayout,
        mut layouts: Option<&mut [JsonLayoutEntry; JSON_LAYOUTS]>,
    ) -> Result<(), FastError> {
        for &(start, end, offset) in layout.entries.iter() {
            let value = read_plain_property(ctx.heap, id, header, offset);
            if self.is_omitted_property(value, ctx)? {
                continue;
            }
            self.write_member_separator(*first, depth);
            *first = false;
            let key = &layout.bytes[start as usize + 1..end as usize];
            if layout.ascii {
                self.out.push_ascii(key);
            } else {
                self.out.push_latin1(key);
            }
            self.out.push_byte(b' ');
            self.write_value(value, ctx, depth + 1, layouts.as_deref_mut())?;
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

fn build_shape_plan(shape: ShapeId, ctx: &Ctx<'_>, direct: bool) -> JsonShapePlan {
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
    JsonShapePlan::Plain(Arc::new(JsonPlainLayout {
        bytes: bytes.into_boxed_slice(),
        entries: entries.into_boxed_slice(),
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
fn read_plain_property_fast(heap: &Heap, id: ObjectId, header: &ObjHeader, offset: u16) -> Value {
    if offset < u16::from(header.inline_cap) {
        return heap.inline_value(id, offset as u8);
    }
    let slot = u32::from(offset) - u32::from(header.inline_cap);
    heap.outside_value(id, slot).unwrap_or(Value::UNDEFINED)
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    #[track_caller]
    fn check(cases: &[(&str, &str)]) {
        let mut failures = Vec::new();
        for &(source, expected) in cases {
            let actual = crate::eval_fresh(source).map_err(|error| error.to_string());
            if actual.as_deref() != Ok(expected) {
                failures.push(format!("{source}\n    got {actual:?}\n    expected {expected:?}"));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn stringify_writes_integer_keys_first_and_keeps_every_member() {
        check(&[
            ("var o = {k: 2}; o[1] = 9; JSON.stringify(o)", r#"{"1":9,"k":2}"#),
            ("JSON.stringify({k: 2, 1: 9})", r#"{"1":9,"k":2}"#),
            ("JSON.stringify({b: 1, 10: 2, 2: 3, a: 4, 0: 5})", r#"{"0":5,"2":3,"10":2,"b":1,"a":4}"#),
            ("var o = {b: 1}; o[70000] = 2; o[3] = 3; JSON.stringify(o)", r#"{"3":3,"70000":2,"b":1}"#),
            ("var o = {'01': 1, '-1': 2, '1.5': 3, '4294967295': 4, 7: 5}; JSON.stringify(o)", r#"{"7":5,"01":1,"-1":2,"1.5":3,"4294967295":4}"#),
            ("var o = {}; for (var i = 0; i < 80; i++) o['k' + i] = i; o[5] = 1; JSON.stringify(o).slice(0, 18)", r#"{"5":1,"k0":0,"k1""#),
            ("var o = {a: 1, 2: 2}; delete o.a; o[1] = 3; JSON.stringify(o)", r#"{"1":3,"2":2}"#),
            ("var o = {1: 'a', b: 0}; o[1] = 'c'; JSON.stringify(o)", r#"{"1":"c","b":0}"#),
            ("JSON.stringify({b: {y: 1, 1: 2}, 3: [1]}, null, 1)", "{\n \"3\": [\n  1\n ],\n \"b\": {\n  \"1\": 2,\n  \"y\": 1\n }\n}"),
            ("var o = {a: 1}; o[2] = undefined; o[1] = function () {}; JSON.stringify(o)", r#"{"a":1}"#),
            ("var o = JSON.parse('{\"b\":1,\"2\":3,\"1\":4}'); o[1] = 7; [JSON.stringify(o), Object.keys(o).join()].join('|')", r#"{"1":7,"2":3,"b":1}|1,2,b"#),
            ("(function () { return JSON.stringify(arguments); })(4, 5)", r#"{"0":4,"1":5}"#),
            ("JSON.stringify(new Uint8Array([3, 4]))", r#"{"0":3,"1":4}"#),
        ]);
    }

    #[test]
    fn stringify_uses_the_current_length_of_arrays() {
        check(&[
            ("var a = [1, 2, 3]; a.x = 1; JSON.stringify(a)", "[1,2,3]"),
            ("var a = [1, 2, 3]; a.x = 1; a.y = 2; delete a.x; JSON.stringify(a)", "[1,2,3]"),
            ("var a = JSON.parse('[1]'); a.push(2); JSON.stringify(a)", "[1,2]"),
            ("var a = JSON.parse('[1,2,3]'); a.pop(); JSON.stringify(a)", "[1,2]"),
            ("var a = JSON.parse('[1,2,3]'); a.length = 0; JSON.stringify(a)", "[]"),
            ("JSON.stringify([1, , 3])", "[1,null,3]"),
            ("var a = [1, 2]; Object.defineProperty(a, 0, {value: 5}); JSON.stringify(a)", "[5,2]"),
            ("var a = [1, 2]; Object.defineProperty(a, 1, {get() { return 6; }}); JSON.stringify(a)", "[1,6]"),
        ]);
    }

    #[test]
    fn parsed_arrays_own_the_properties_added_to_them() {
        check(&[
            ("var a = JSON.parse('[1,2,3]'); a.total = 5; [a.total, a.length, a.join()].join('|')", "5|3|1,2,3"),
            (
                "var others = []; for (var i = 0; i < 40; i++) { var o = {}; \
                 for (var j = 0; j < 14; j++) o['p' + j] = i * 100 + j; others.push(o); } \
                 for (var n = 1; n < 40; n++) { \
                   var a = JSON.parse('[' + '7,'.repeat(n - 1) + '7]'); \
                   for (var j = 0; j < 14; j++) a['q' + j] = 'x'; delete a.q3; } \
                 var bad = 0; others.forEach((o, i) => { \
                   for (var j = 0; j < 14; j++) if (o['p' + j] !== i * 100 + j) bad++; }); bad",
                "0",
            ),
        ]);
    }

    #[test]
    fn direct_stringify_falls_back_for_to_json_on_objects_functions_prototypes_and_bigint() {
        check(&[
            (
                "var o = {a: 1}; Object.defineProperty(o, 'toJSON', {value() { return 2; }}); JSON.stringify(o)",
                "2",
            ),
            ("var a = [1]; a.toJSON = () => 3; JSON.stringify(a)", "3"),
            ("var f = () => {}; f.toJSON = () => 4; JSON.stringify({f})", r#"{"f":4}"#),
            (
                "Function.prototype.toJSON = () => 5; var r = JSON.stringify({f: () => {}}); delete Function.prototype.toJSON; r",
                r#"{"f":5}"#,
            ),
            (
                "Object.prototype.toJSON = () => 6; var r1 = JSON.stringify({a: 1}); delete Object.prototype.toJSON; var r2 = JSON.stringify({a: 1}); r1 + '|' + r2",
                r#"6|{"a":1}"#,
            ),
            (
                "Object.defineProperty(Array.prototype, 'toJSON', {get() { return () => 7; }, configurable: true}); var r = JSON.stringify([1, 2]); delete Array.prototype.toJSON; r",
                "7",
            ),
            (
                "BigInt.prototype.toJSON = function() { return this.toString(); }; var r = JSON.stringify({a: 1n}); delete BigInt.prototype.toJSON; r",
                r#"{"a":"1"}"#,
            ),
        ]);
    }

    #[test]
    fn direct_stringify_falls_back_for_getters_proxies_wrappers_and_array_holes() {
        check(&[
            (
                "var o = {a: 1, get b() { this.c = 2; return 3; }}; JSON.stringify(o) + '|' + o.c",
                r#"{"a":1,"b":3}|2"#,
            ),
            (
                "var s = Symbol('s'); var o = {a: 1}; Object.defineProperty(o, 'h', {get() { throw 1; }, enumerable: false}); Object.defineProperty(o, s, {get() { throw 2; }, enumerable: true}); JSON.stringify(o)",
                r#"{"a":1}"#,
            ),
            (
                "JSON.stringify(new Proxy({a: 1}, {get() { return 9; }}))",
                r#"{"a":9}"#,
            ),
            (
                "var p = new Proxy({}, {get(t, k) { return k === 'toJSON' ? () => 8 : t[k]; }}); JSON.stringify(Object.create(p))",
                "8",
            ),
            (
                "Array.prototype[1] = 7; var r = JSON.stringify([1, , 3]); delete Array.prototype[1]; r",
                "[1,7,3]",
            ),
            (
                "JSON.stringify({n: new Number(2), s: new String('hi'), b: new Boolean(false)})",
                r#"{"n":2,"s":"hi","b":false}"#,
            ),
            ("JSON.stringify({f: new Proxy(() => {}, {})})", "{}"),
        ]);
    }

    #[test]
    fn direct_stringify_handles_cycles_latin1_surrogates_and_repeated_shapes() {
        check(&[
            (
                "var o = {}; o.self = o; o.toJSON = () => 'ok'; JSON.stringify(o)",
                r#""ok""#,
            ),
            (
                "var a = []; for (var i = 0; i < 10; i++) a.push({k: 'caf\\u00e9', u: '\\u2603', p: '\\ud83d\\ude00', l: '\\ud800'}); JSON.stringify(a[9])",
                "{\"k\":\"caf\u{e9}\",\"u\":\"\u{2603}\",\"p\":\"\u{1f600}\",\"l\":\"\\ud800\"}",
            ),
            (
                "JSON.stringify([-2147483648, -0, NaN, Infinity, -Infinity])",
                "[-2147483648,0,null,null,null]",
            ),
            (
                "JSON.stringify({a: 1}, null, '\\u00e9')",
                "{\n\u{e9}\"a\": 1\n}",
            ),
            (
                r#"var a = []; for (var i = 0; i < 8; i++) a.push(JSON.parse('{"__proto__":{"x":1},"b":2}')); JSON.stringify(a[7])"#,
                r#"{"__proto__":{"x":1},"b":2}"#,
            ),
            (
                "var a = []; for (var i = 0; i < 8; i++) a.push({b: i, 2: i, 0: i}); JSON.stringify(a[7])",
                r#"{"0":7,"2":7,"b":7}"#,
            ),
        ]);
    }

    #[test]
    fn stringify_whole_array_past_shape_plan_threshold() {
        let latin1_expected = format!(
            "[{}]",
            (0..6)
                .map(|i| format!(
                    "{{\"caf\u{e9}\":{i},\"a\\\"b\\n\u{ff}\":\"x\u{1f600}\\ud800\"}}"
                ))
                .collect::<Vec<_>>()
                .join(",")
        );
        let surrogate_expected = format!(
            "[{}]",
            (0..6)
                .map(|i| format!(
                    "{{\"\u{1f600}\":{i},\"\\ud800\":{}}}",
                    i + 1
                ))
                .collect::<Vec<_>>()
                .join(",")
        );
        let proto_expected = format!(
            "[{}]",
            (0..6)
                .map(|i| format!(
                    "{{\"__proto__\":{{\"x\":{i}}},\"caf\u{e9}\":\"\\ud800\"}}"
                ))
                .collect::<Vec<_>>()
                .join(",")
        );
        check(&[
            (
                r#"var a = []; for (var i = 0; i < 6; i++) a.push({'caf\u00e9': i, 'a"b\n\u00ff': 'x\ud83d\ude00\ud800'}); JSON.stringify(a)"#,
                latin1_expected.as_str(),
            ),
            (
                r#"var a = []; for (var i = 0; i < 6; i++) { var o = {}; o['\ud83d\ude00'] = i; o['\ud800'] = i + 1; a.push(o); } JSON.stringify(a)"#,
                surrogate_expected.as_str(),
            ),
            (
                r#"var a = []; for (var i = 0; i < 6; i++) a.push(JSON.parse('{"__proto__":{"x":' + i + '},"caf\\u00e9":"\\ud800"}')); JSON.stringify(a)"#,
                proto_expected.as_str(),
            ),
        ]);
    }
    #[test]
    fn stringify_depth_guard_proto_invalidation_layout_omissions_and_chunking() {
        let error = crate::eval_fresh(
            "var o = {}; for (var i = 0; i < 600; i++) o = { a: o }; JSON.stringify(o)",
        )
        .expect_err("depth");
        assert_eq!(error.kind, crate::error::ErrorKind::RangeError);
        check(&[
            (
                "var r0 = JSON.stringify({a: 1}); Object.prototype.toJSON = () => 7; var r1 = JSON.stringify({a: 1}); delete Object.prototype.toJSON; var r2 = JSON.stringify({a: 1}); [r0, r1, r2].join('|')",
                r#"{"a":1}|7|{"a":1}"#,
            ),
            (
                "var r0 = JSON.stringify([1, 2]); Array.prototype.toJSON = () => 9; var r1 = JSON.stringify([1, 2]); delete Array.prototype.toJSON; var r2 = JSON.stringify([1, 2]); [r0, r1, r2].join('|')",
                "[1,2]|9|[1,2]",
            ),
            (
                "JSON.stringify({ a: undefined, b: 1, c: () => {}, d: 2 })",
                r#"{"b":1,"d":2}"#,
            ),
            (
                "JSON.stringify({ a: undefined, b: 1, c: () => {}, d: 2 }, null, 2)",
                "{\n  \"b\": 1,\n  \"d\": 2\n}",
            ),
            (
                "JSON.stringify({ a: undefined, b: () => {} })",
                "{}",
            ),
            (
                "JSON.stringify([-2147483648, -100, -10, -1, 0, 1, 9, 10, 11, 99, 100, 2147483647])",
                "[-2147483648,-100,-10,-1,0,1,9,10,11,99,100,2147483647]",
            ),
            (
                "var o = { a: 1 }; JSON.stringify(o) + '|' + JSON.stringify({ a: undefined, b: 2 })",
                r#"{"a":1}|{"b":2}"#,
            ),
        ]);
        let mut engine = crate::Engine::new().expect("engine");
        let value = engine
            .eval_value(
                "var o = { 'caf\\u00e9': 1 }; JSON.stringify(o); JSON.stringify(o)",
            )
            .expect("latin1 key");
        let id = value.as_string().expect("string id");
        let vm = &engine.realm().vm;
        assert!(!vm.heap.strings.is_ascii(id));
        assert_eq!(vm.heap.strings.to_rust_string_lossy(id), "{\"caf\u{e9}\":1}");
        let mut engine = crate::Engine::new().expect("engine");
        let value = engine
            .eval_value("var s = 'a'.repeat(600000); var r = JSON.stringify({ x: s }); r")
            .expect("ascii chunk");
        let id = value.as_string().expect("string id");
        let vm = &engine.realm().vm;
        assert_eq!(vm.heap.strings.len(id), 600008);
        assert!(vm.heap.strings.is_ascii(id));
        let text = vm.heap.strings.to_rust_string_lossy(id);
        assert!(text.starts_with("{\"x\":\"aaa"));
        assert!(text.ends_with("aaa\"}"));
        let mut engine = crate::Engine::new().expect("engine");
        let value = engine
            .eval_value(
                "var s = 'a'.repeat(600000); var r = JSON.stringify({ x: s, y: '\\u2603\\ud800' }); r",
            )
            .expect("wide chunk");
        let id = value.as_string().expect("string id");
        let vm = &engine.realm().vm;
        assert_eq!(vm.heap.strings.len(id), 600022);
        let text = vm.heap.strings.to_rust_string_lossy(id);
        assert!(text.ends_with(",\"y\":\"\u{2603}\\ud800\"}"));
    }

}
