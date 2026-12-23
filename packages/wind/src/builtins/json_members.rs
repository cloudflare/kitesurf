// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Object members for the direct JSON serializer, in the order property enumeration uses:
//! integer keys ascending, then names in insertion order.

use std::rc::Rc;

use rustc_hash::{FxHashMap, FxHashSet};

use super::{
    Ctx, FastError, Serializer, is_callable, member_separator, newline_indent, write_json_key,
    write_utf16_json,
};
use crate::atom::Atom;
use crate::heap::{ElementsKind, Heap, ObjHeader, ObjectKind};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};

/// The quoted keys and slots of the objects with one shape, or `None` when a key is an integer.
type Layout = Option<Rc<[(Box<str>, u16)]>>;
pub(super) type Layouts = FxHashMap<ShapeId, Layout>;

impl Serializer<'_> {
    pub(super) fn write_plain_object(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        ctx: &Ctx<'_>,
        depth: usize,
    ) -> Result<(), FastError> {
        self.out.push('{');
        let mut first = true;
        if header.elements.is_none()
            && header.shape != ShapeId::DICT
            && let Some(layout) = self.layout(header.shape, ctx)
        {
            for (key, offset) in layout.iter() {
                let value = read_plain_property(ctx.heap, id, header, *offset);
                self.write_quoted_entry(key, value, ctx, depth, &mut first)?;
            }
        } else {
            if header.kind == ObjectKind::BoxedString {
                self.write_characters(id, ctx, depth, &mut first);
            }
            let named = named_members(ctx.heap, id, header);
            for (index, value) in indexed_members(ctx, header, &named) {
                let key = quoted_key(&index.to_string());
                self.write_quoted_entry(&key, value, ctx, depth, &mut first)?;
            }
            for (atom, value) in named {
                if let Some(key) = ctx.atoms.resolve(atom)
                    && array_index(key).is_none()
                {
                    let key = quoted_key(key);
                    self.write_quoted_entry(&key, value, ctx, depth, &mut first)?;
                }
            }
        }
        if !first {
            newline_indent(&mut self.out, self.gap, depth);
        }
        self.out.push('}');
        Ok(())
    }

    fn layout(&mut self, shape: ShapeId, ctx: &Ctx<'_>) -> Layout {
        let build = || {
            let mut layout = Vec::new();
            for (atom, offset) in named_slots(ctx.heap, shape) {
                let Some(key) = ctx.atoms.resolve(atom) else {
                    continue;
                };
                if array_index(key).is_some() {
                    return None;
                }
                layout.push((quoted_key(key), offset));
            }
            Some(layout.into())
        };
        self.layouts.entry(shape).or_insert_with(build).clone()
    }

    fn write_quoted_entry(
        &mut self,
        key: &str,
        value: Value,
        ctx: &Ctx<'_>,
        depth: usize,
        first: &mut bool,
    ) -> Result<(), FastError> {
        if value.is_undefined() || value.is_symbol() {
            return Ok(());
        }
        if let Some(header) = value.as_object().map(|id| ctx.heap.header(id))
            && is_callable(&header)
        {
            if self.fast {
                crate::builtins::check_json_depth(depth + 1)?;
                self.check_object(&header, ctx)?;
            }
            return Ok(());
        }
        self.write_quoted_key(key, depth, first);
        self.write_value(value, ctx, depth + 1)?;
        Ok(())
    }

    fn write_quoted_key(&mut self, key: &str, depth: usize, first: &mut bool) {
        member_separator(&mut self.out, self.gap, *first, depth);
        *first = false;
        self.out.push_str(key);
        if !self.gap.is_empty() {
            self.out.push(' ');
        }
    }

    /// The characters of a boxed string become properties when something lists them. Nothing
    /// can be stored here, because this only reads the heap.
    fn write_characters(&mut self, id: ObjectId, ctx: &Ctx<'_>, depth: usize, first: &mut bool) {
        let text = ctx.heap.get_inline(id, 0).and_then(Value::as_string);
        let units = text.map_or_else(Vec::new, |text| ctx.heap.strings.code_units(text));
        for (index, &unit) in units.iter().enumerate() {
            self.write_quoted_key(&quoted_key(&index.to_string()), depth, first);
            write_utf16_json(&mut self.out, &[unit]);
        }
    }
}

// A typed array keeps its elements outside the object, and dictionary arrays can hold elements
// with getters or custom flags, so neither can be written from element storage alone.
pub(crate) fn needs_lookup(header: &ObjHeader) -> bool {
    header.kind == ObjectKind::Arguments
        || header.kind == ObjectKind::TypedArray
        || (header.kind == ObjectKind::Array && header.shape == ShapeId::DICT)
}

pub(super) fn plain_members(
    heap: &Heap,
    header: &ObjHeader,
    shapes: &mut FxHashSet<ShapeId>,
) -> bool {
    if header.shape == ShapeId::DICT {
        let Some(dict) = heap.dicts.get_raw(header.aux) else {
            return true;
        };
        return !dict.contains_key(Atom::TO_JSON)
            && dict.iter().all(|entry| {
                !entry.flags.contains(PropertyFlags::ENUMERABLE) || !entry.flags.is_accessor()
            });
    }
    if shapes.contains(&header.shape) {
        return true;
    }
    let mut cursor = header.shape;
    while cursor.is_dynamic()
        && let Some(shape) = heap.shapes.shape(cursor)
    {
        let slot = shape.last_slot();
        let accessor = slot.flags.is_accessor() && slot.flags.contains(PropertyFlags::ENUMERABLE);
        if shape.last_atom() == Atom::TO_JSON || accessor {
            return false;
        }
        cursor = shape.parent().unwrap_or(ShapeId::EMPTY);
    }
    shapes.insert(header.shape);
    true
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
    members.sort_by_key(|&(index, _)| index);
    members.dedup_by_key(|&mut (index, _)| index);
    members
}

fn is_written(flags: PropertyFlags) -> bool {
    flags.contains(PropertyFlags::ENUMERABLE) && !flags.is_accessor()
}

fn quoted_key(key: &str) -> Box<str> {
    let mut quoted = String::with_capacity(key.len() + 3);
    write_json_key(&mut quoted, key);
    quoted.push(':');
    quoted.into()
}

fn named_members(heap: &Heap, id: ObjectId, header: &ObjHeader) -> Vec<(Atom, Value)> {
    if header.shape == ShapeId::DICT {
        let dict = heap.dicts.get_raw(header.aux);
        return dict.map_or_else(Vec::new, |dict| {
            let entries = dict.iter().filter(|entry| is_written(entry.flags));
            entries.map(|entry| (entry.atom, entry.value)).collect()
        });
    }
    named_slots(heap, header.shape)
        .into_iter()
        .map(|(atom, offset)| (atom, read_plain_property(heap, id, header, offset)))
        .collect()
}

fn named_slots(heap: &Heap, shape: ShapeId) -> Vec<(Atom, u16)> {
    let mut slots = Vec::new();
    let mut cursor = shape;
    while cursor.is_dynamic()
        && let Some(shape) = heap.shapes.shape(cursor)
    {
        let slot = shape.last_slot();
        if is_written(slot.flags) {
            slots.push((shape.last_atom(), slot.offset));
        }
        cursor = shape.parent().unwrap_or(ShapeId::EMPTY);
    }
    slots.reverse();
    slots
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
}
