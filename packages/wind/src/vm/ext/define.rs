// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Instructions that define the properties of object literals and classes.

use super::*;

use crate::builtins::object::CLOSURE_META_FLAG;
use crate::compiler::bytecode::{DEFINE_OWN, DEFINE_SETTER};
use crate::heap::ObjHeader;
use crate::value::{ObjectId, ShapeId};
use crate::vm::string_key::string_to_atom;

#[path = "class_def.rs"]
mod class_def;
pub(super) use class_def::define_class;

fn object_target(target: Value) -> Step<ObjectId> {
    target
        .as_object()
        .ok_or_else(|| Flow::Error(property::type_error("not an object")))
}

pub(super) fn define_data_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
) -> Step {
    let chunk = chunk_or_unhandled(vm)?;
    let value = read_reg(vm, base, args.b1());
    let atom = chunk_atom(vm, chunk, args.atom_hi16())?;
    let id = object_target(read_reg(vm, base, args.b0()))?;
    let result = if args.arg0 == DEFINE_FUNCTION_NAME {
        upvalue::name_function(vm, id, atom, value)?
    } else {
        let flags = member_flags(vm, id);
        define_literal_data(vm, host, id, atom, value, flags)?
    };
    if args.arg0 == DEFINE_FUNCTION_NAME && !result {
        return Err(property::type_error("cannot define name").into());
    }
    Ok(ExtOutcome::Continue)
}

pub(super) fn define_accessor_prop(vm: &mut Vm, base: usize, args: ExtArgs, getter: bool) -> Step {
    let chunk = chunk_or_unhandled(vm)?;
    let target = read_reg(vm, base, args.b0());
    let accessor = read_reg(vm, base, args.b1());
    let atom = chunk_atom(vm, chunk, args.atom_hi16())?;
    let id = object_target(target)?;
    let (get, set) = if getter {
        (accessor, Value::UNDEFINED)
    } else {
        (Value::UNDEFINED, accessor)
    };
    property::define_accessor_property(vm, id, atom, get, set)?;
    Ok(ExtOutcome::Continue)
}

pub(super) fn define_computed_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
) -> Step {
    let target = read_reg(vm, base, args.b0());
    let key = read_reg(vm, base, args.b1());
    let value = read_reg(vm, base, args.b2());
    if args.b3() & DEFINE_OWN != 0 {
        if !define_closure_meta_member(vm, target, key, value, args.b3())
            && !define_class_accessor_fast(vm, target, key, value, args.b3())
        {
            crate::vm::reflect_api::define_member(vm, host, target, key, value, args.b3())?;
        }
        return Ok(ExtOutcome::Continue);
    }
    let id = object_target(target)?;
    let atom = ops::value_to_atom(vm, host, key)?;
    let result = match args.b3() {
        // A class already has a `prototype` that nothing may replace.
        0 if atom == vm.atom_prototype && vm.heap.kind_of(id) == ObjectKind::Closure => false,
        0 => {
            let flags = member_flags(vm, id);
            property::define_data_property(vm, host, id, atom, value, flags)?
        }
        1 => property::define_accessor_property(vm, id, atom, value, Value::UNDEFINED)?,
        2 => property::define_accessor_property(vm, id, atom, Value::UNDEFINED, value)?,
        3 => property::define_data_property(vm, host, id, atom, value, PropertyFlags::NONE)?,
        _ => {
            let error = JsError::new(ErrorKind::InternalError, "invalid computed property kind");
            return Err(error.into());
        }
    };
    if !result {
        return Err(property::type_error("cannot redefine property").into());
    }
    Ok(ExtOutcome::Continue)
}

/// Defines a class accessor directly in a shape slot, merging into an existing configurable slot.
/// Other targets, attributes, or existing slots fall back to the general descriptor path.
fn define_class_accessor_fast(
    vm: &mut Vm,
    target: Value,
    key: Value,
    value: Value,
    attributes: u8,
) -> bool {
    if attributes & PropertyFlags::ACCESSOR.0 == 0 {
        return false;
    }
    let Some(id) = target.as_object() else {
        return false;
    };
    let Some(key_id) = key.as_string() else {
        return false;
    };
    let atom = string_to_atom(vm, key_id);
    let header = vm.heap.header(id);
    let closure_ok = header.kind == ObjectKind::Closure
        && header.flags & CLOSURE_META_FLAG != 0
        && atom != Atom::LENGTH
        && atom != Atom::NAME
        && atom != vm.atom_prototype;
    if (header.kind != ObjectKind::Ordinary && !closure_ok)
        || matches!(header.shape, ShapeId::DICT | ShapeId::PROXY)
        || crate::vm::property_cold::atom_index(vm, atom).is_some()
        || crate::vm::call_cold::is_private_atom(atom)
    {
        return false;
    }
    let setter = attributes & DEFINE_SETTER != 0;
    let (get, set) = if let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) {
        if !slot.flags.is_accessor() || !slot.flags.contains(PropertyFlags::CONFIGURABLE) {
            return false;
        }
        let raw = property::read_own_slot(vm, id, header, slot.offset);
        let (old_get, old_set) = property::read_shaped_accessor(vm, slot.flags, raw);
        if setter {
            (old_get, value)
        } else {
            (value, old_set)
        }
    } else if setter {
        (Value::UNDEFINED, value)
    } else {
        (value, Value::UNDEFINED)
    };
    let flags = PropertyFlags(attributes & !(DEFINE_OWN | DEFINE_SETTER));
    crate::builtins::object::store_accessor_in_shape(vm, id, atom, flags, get, set)
}

/// Adds a literal data property with one shape lookup and one transition lookup. Existing
/// properties, dictionaries, exotic objects and non-extensible objects keep the general path.
fn define_literal_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
    value: Value,
    flags: PropertyFlags,
) -> Result<bool, JsError> {
    let header = vm.heap.header(id);
    let plain = matches!(header.kind, ObjectKind::Ordinary | ObjectKind::Closure)
        && header.shape != ShapeId::DICT
        && !crate::vm::call_cold::is_user_private(vm, atom);
    if !plain {
        vm.heap.shapes.prepare_with(header.shape, atom, flags);
        return property::define_data_property(vm, host, id, atom, value, flags);
    }
    if vm.heap.shapes.lookup(header.shape, atom).is_some()
        || header.flags & crate::heap::FLAG_EXTENSIBLE == 0
    {
        return property::define_data_property(vm, host, id, atom, value, flags);
    }
    // Names in the source do not count against the limit for computed names of this shape. Without
    // this order, classes used it up and later objects of the same shape became dictionaries.
    vm.heap.shapes.prepare_with(header.shape, atom, flags);
    let next = vm.heap.shapes.transition_bounded(header.shape, atom, flags);
    if next == ShapeId::DICT {
        return property::define_data_property(vm, host, id, atom, value, flags);
    }
    let offset = vm
        .heap
        .shapes
        .shape(next)
        .map_or(0, |s| s.last_slot().offset);
    if header.kind == ObjectKind::Array && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0 {
        let _ = vm.heap.own_elements(id);
    }
    vm.heap.set_shape(id, next);
    property::write_own_slot(vm, id, offset, value)?;
    property::bump_proto_if_needed(vm, id);
    Ok(true)
}

/// Defines a closure's own metadata without building its lazy properties. A method name goes on
/// the shared chunk instead, and a class metadata value already present is updated in place.
fn define_closure_meta_member(
    vm: &mut Vm,
    target: Value,
    key: Value,
    value: Value,
    attributes: u8,
) -> bool {
    let Some(id) = target.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Closure {
        return false;
    }
    let Some(key_id) = key.as_string() else {
        return false;
    };
    let atom = string_to_atom(vm, key_id);
    let flags = PropertyFlags(attributes & !DEFINE_OWN);
    let meta_flags = flags == PropertyFlags::CONFIGURABLE;
    if !meta_flags && (flags != PropertyFlags::NONE || atom != Atom::PROTOTYPE) {
        return false;
    }
    if header.flags & CLOSURE_META_FLAG != 0 {
        return update_meta_data(vm, id, header, atom, value, flags);
    }
    if header.shape != ShapeId::EMPTY {
        return false;
    }
    if atom == Atom::NAME && meta_flags {
        let Some(name_id) = value.as_string() else {
            return false;
        };
        let name = string_to_atom(vm, name_id);
        return upvalue::record_closure_name(vm, id, name);
    }
    if atom == Atom::LENGTH && meta_flags {
        let Some(length) = value.as_i32() else {
            return false;
        };
        return upvalue::closure_chunk(header)
            .and_then(|chunk| vm.chunks.get(chunk))
            .is_some_and(|entry| i32::from(entry.length()) == length);
    }
    false
}

/// Rewrites or keeps an existing closure metadata property when its flags already match.
fn update_meta_data(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    atom: Atom,
    value: Value,
    flags: PropertyFlags,
) -> bool {
    if header.shape == ShapeId::DICT {
        return false;
    }
    let Some(slot) = vm.heap.shapes.lookup(header.shape, atom) else {
        return false;
    };
    if slot.flags != flags {
        return false;
    }
    if property::read_own_slot(vm, id, header, slot.offset).to_bits() == value.to_bits() {
        return true;
    }
    if !flags.contains(PropertyFlags::CONFIGURABLE)
        || property::write_own_slot(vm, id, slot.offset, value).is_err()
    {
        return false;
    }
    property::bump_proto_if_needed(vm, id);
    true
}

fn member_flags(vm: &Vm, id: crate::value::ObjectId) -> PropertyFlags {
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Closure || header.flags & FLAG_IS_PROTO != 0 {
        PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE)
    } else {
        PropertyFlags::DEFAULT
    }
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::string::{String, ToString};

    fn check(source: &str, expected: &str) {
        let result = crate::eval_fresh(source).unwrap_or_else(|error| error.to_string());
        assert_eq!(result, expected, "{source}");
    }
    #[test]
    fn class_metadata_is_lazy_and_keeps_descriptors() {
        check(
            r#"(() => {
          const make = (k) => class { [k]() { return k; } };
          const A = make('x'), B = make('y');
          class C { constructor(a) { this.a = a; } one() {} }
          const d = (o, k) => Object.getOwnPropertyDescriptor(o, k);
          const p = d(C, 'prototype'), l = d(C.prototype.one, 'length'), n = d(C.prototype.one, 'name');
          return [C.name, C.length, [p.writable, p.enumerable, p.configurable].join('/'),
            [l.value, l.writable, l.enumerable, l.configurable].join('/'),
            [n.value, n.writable, n.enumerable, n.configurable].join('/'),
            Object.getOwnPropertyNames(C.prototype.one).join(','),
            Object.getOwnPropertyNames(C).join(','),
            A.prototype.x.name, B.prototype.y.name, A.prototype.x()].join('|');
        })()"#,
            "C|1|false/false/false|0/false/false/true|one/false/false/true|length,name|length,name,prototype|x|y|x",
        );
    }
    #[test]
    fn class_members_do_not_use_up_the_limit_for_computed_names() {
        let mut engine = crate::Engine::new().expect("engine");
        let before = engine.realm().vm.heap.shapes.computed_branches_in_use();
        let classes: String = (0..140)
            .map(|i| format!("class C{i} {{ m{i}() {{}} static s{i}() {{}} }}\n"))
            .collect();
        engine.eval_script(&classes).expect("classes");
        let after = engine.realm().vm.heap.shapes.computed_branches_in_use();
        assert_eq!(after, before);
    }

    #[test]
    fn class_member_definitions_update_duplicates_and_keep_order() {
        check(
            r#"(() => {
          class D { a() { return 1; } a() { return 2; } }
          const d = Object.getOwnPropertyDescriptor(D.prototype, 'a');
          class E { a() {} b() {} }
          const C = class { static name = 'S'; m() {} };
          return [new D().a(), d.writable, d.enumerable, d.configurable,
            Object.getOwnPropertyNames(E.prototype).join(','),
            C.name, Object.getOwnPropertyNames(C).join(',')].join('|');
        })()"#,
            "2|true|false|true|constructor,a,b|S|length,name,prototype",
        );
    }
}
