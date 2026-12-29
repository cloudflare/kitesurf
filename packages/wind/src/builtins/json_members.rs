

    JsonBuf, inline_value_ok, is_plain_ordinary, write_i32_to_buf, write_quoted_words_cur,
    write_scalar_cur,
use crate::string::ChunkCursor;
    FastError, Indent, JsonSink, Serializer, is_latin1_key, write_escaped, write_json_key,
    write_utf16_json,
use crate::atom::{Atom, AtomTable, format_u32};
use crate::cold_sort::cold_sort_indices;
    Inline(SmallVec<[(Atom, u16); 8]>),

        if self.indent.is_empty() {
                arr[slot].plan = build_shape_plan(header.shape, ctx);
                JsonShapePlan::Plain(layout) if layout.ascii && self.indent.is_empty() => {}
            self.write_layout(id, header, ctx, depth, first, &owned, layouts)
        let (op, ap, opp, app) = (
            self.object_proto,
            self.array_proto,
            self.object_proto_plain,
            self.array_proto_plain,
        );
        if !first {
        let slots = collect_shape_slots(ctx.heap, shape, true)?;
        if has_index_key(ctx.atoms, &slots) {
            return Ok(ShapeWalk::Indexed);
            let value = read_plain_property_fast(ctx.heap, id, header, offset);
            }
    }

        let (array_proto, array_proto_plain) = (self.array_proto, self.array_proto_plain);
                    self.check_callable_omitted(&obj_header, ctx)?;
            self.write_scalar_fast(value, ctx, depth)?;
    #[cold]
    #[inline(never)]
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
            if value.is_undefined() || value.is_symbol() {
                continue;
            }
                    self.check_callable_omitted(&oh, ctx)?;
                self.write_layout_key(layout, start, end, *first, formatted, depth);
            self.write_layout_key(layout, start, end, *first, formatted, depth);
            self.write_scalar_fast(value, ctx, depth)?;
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

    #[cold]
    #[inline(never)]
        &mut self,
        ctx: &Ctx<'_>,
        depth: usize,
        first: &mut bool,
            write_characters(&mut self.out, &self.indent, ctx.heap, id, depth, first);
        let named = named_members(ctx.heap, id, header, true)?;
        let indexed = indexed_members(ctx.heap, ctx.atoms, header, &named);
            push_index_key(&mut self.out, index);
        self.check_callable_omitted(&header, ctx)?;
pub(super) fn collect_shape_slots(
    strict: bool,
) -> Result<SmallVec<[(Atom, u16); 8]>, FastError> {
    let mut slots: SmallVec<[(Atom, u16); 8]> = SmallVec::new();
        if strict && atom == Atom::TO_JSON {
            if strict {
                return Err(FastError::Fallback);
            }
            continue;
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
pub(super) fn push_key_latin1(bytes: &mut Vec<u8>, key: &str) {
    bytes.extend_from_slice(b",\"");
        write_escaped::<Vec<u8>, false>(bytes, key.as_bytes());
            JsonSink::push_escaped(bytes, character as u8);
    bytes.extend_from_slice(b"\":");
}

    header.kind == ObjectKind::Arguments
        || header.kind == ObjectKind::TypedArray
pub(super) fn array_index(key: &str) -> Option<u32> {
pub(super) fn indexed_members(
    heap: &Heap,
    atoms: &AtomTable,
        .and_then(|elements| heap.elements.get(elements));
        Some(ElementsKind::Sparse(map)) => {
            map.iter().map(|(&index, &value)| (index, value)).collect()
        }
        let index = array_index(atoms.resolve(atom)?)?;
    // The original position breaks index ties, so an element stays ahead of a named duplicate.
    let mut order: Vec<usize> = (0..members.len()).collect();
    cold_sort_indices(&mut order, &mut |left, right| {
        (members[left].0, left).cmp(&(members[right].0, right))
    });
    members = order.iter().map(|&index| members[index]).collect();
pub(crate) fn read_plain_property_fast(
