// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `instanceof` with a function that has nothing unusual about it, so that only the walk up the
//! prototype chain is left. Everything else goes to `ops::instance_of`.

use crate::atom::Atom;
use crate::builtins::symbol::SYMBOL_HAS_INSTANCE;
use crate::heap::{ObjHeader, ObjectKind};
use crate::value::{ObjectId, ShapeId, Value};

use super::Vm;
use super::call::{Target, closure_flags, fast_prototype};
use super::call_cold::BOUND_CHUNK_FLAG;
use super::property::read_own_slot;

const HANDLER: Atom = Atom::from_symbol(SYMBOL_HAS_INSTANCE);
const REMEMBERED: usize = 64;
const FIELD_INIT_TARGETS: usize = 64;

/// A shape and the slot of a fixed property on it. Shapes never change and are never
/// freed, so what is remembered here stays true for every object with that shape.
#[derive(Clone, Copy)]
struct Known {
    shape: ShapeId,
    slot: u16,
}

/// Pre-resolved field initializer target for one class constructor.
/// Stamped with `gc_count` and `code_epoch` so freed IDs and evicted chunks never hit.
#[derive(Clone, Copy)]
struct FieldInitEntry {
    constructor: u32,
    code_epoch: u32,
    gc_count: u64,
    target: Option<Target>,
}

impl FieldInitEntry {
    const EMPTY: Self = Self {
        constructor: 0,
        code_epoch: 0,
        gc_count: 0,
        target: None,
    };
}

/// Functions and class prototypes share a few shapes, so small fixed tables cover most
/// lookups without per-site memory or per-closure fields.
pub(crate) struct ConstructorShapes {
    prototypes: [Known; REMEMBERED],
    field_inits: [Known; REMEMBERED],
    field_init_targets: Option<Box<[FieldInitEntry; FIELD_INIT_TARGETS]>>,
}

impl Clone for ConstructorShapes {
    fn clone(&self) -> Self {
        Self {
            prototypes: self.prototypes,
            field_inits: self.field_inits,
            field_init_targets: None,
        }
    }
}

impl Default for ConstructorShapes {
    fn default() -> Self {
        let empty = [Known {
            shape: ShapeId(u32::MAX),
            slot: 0,
        }; REMEMBERED];
        Self {
            prototypes: empty,
            field_inits: empty,
            field_init_targets: None,
        }
    }
}

#[inline(always)]
fn field_init_slot(id: ObjectId) -> usize {
    (id.raw().wrapping_mul(0x9E37_79B1) >> 26) as usize
}

/// Returns the cached field initializer target when the constructor ID, GC count,
/// and chunk eviction epoch still match.
#[inline(always)]
pub(super) fn cached_field_init_target(vm: &Vm, constructor: ObjectId) -> Option<Target> {
    let table = vm.constructor_shapes.field_init_targets.as_deref()?;
    let entry = table[field_init_slot(constructor)];
    if entry.constructor == constructor.raw()
        && entry.gc_count == vm.heap.gc_count()
        && entry.code_epoch == vm.chunks.evictions()
    {
        return entry.target;
    }
    None
}

/// Records a resident plain field initializer target for `constructor` in the lazy
/// direct-mapped table, avoiding heap allocation on VMs without class fields.
#[cold]
#[inline(never)]
pub(super) fn cache_field_init_target(vm: &mut Vm, constructor: ObjectId, target: Target) {
    let gc_count = vm.heap.gc_count();
    let code_epoch = vm.chunks.evictions();
    let table = vm
        .constructor_shapes
        .field_init_targets
        .get_or_insert_with(|| Box::new([FieldInitEntry::EMPTY; FIELD_INIT_TARGETS]));
    table[field_init_slot(constructor)] = FieldInitEntry {
        constructor: constructor.raw(),
        code_epoch,
        gc_count,
        target: Some(target),
    };
}

/// Answers `value instanceof constructor`, or returns `None` when that could run code of the
/// page or throw. Nothing has been observable until then, so the full check can start over.
#[inline(never)]
pub(super) fn instance_of_function(vm: &mut Vm, value: Value, constructor: Value) -> Option<bool> {
    let id = constructor.as_object()?;
    let header = vm.heap.header(id);
    let prototype = own_prototype(vm, id, header)?;
    // A bound function stands for its target, even after a page gave it a `prototype` and so
    // the same shape as an ordinary function.
    if header.kind == ObjectKind::Closure && closure_flags(vm, header)?.has(BOUND_CHUNK_FLAG) {
        return None;
    }
    // Nothing can replace `Function.prototype[Symbol.hasInstance]`, but a parent class can
    // define its own at any time.
    let mut parent = header.proto;
    while parent != vm.intrinsics.function_proto {
        let id = parent?;
        let header = vm.heap.header(id);
        own_prototype(vm, id, header)?;
        parent = header.proto;
    }
    let Some(mut current) = value.as_object() else {
        return Some(false);
    };
    let prototype = prototype.as_object()?;
    loop {
        let (kind, _) = vm.heap.kind_payload_of(current);
        if matches!(kind, ObjectKind::Host | ObjectKind::Proxy) {
            return None;
        }
        let Some(next) = vm.heap.proto_of(current) else {
            return Some(false);
        };
        if next == prototype {
            return Some(true);
        }
        current = next;
    }
}

/// Reads `prototype` from a function without a `Symbol.hasInstance` of its own. Classes and
/// built-in constructors are dictionaries, which can change without a sign, so those are asked.
#[inline]
fn own_prototype(vm: &mut Vm, id: ObjectId, header: ObjHeader) -> Option<Value> {
    if !matches!(header.kind, ObjectKind::Closure | ObjectKind::NativeFn) {
        return None;
    }
    if header.shape == ShapeId::DICT {
        let dict = vm.heap.dicts.get_raw(header.aux)?;
        let entry = dict.get(Atom::PROTOTYPE)?;
        let ordinary = !entry.flags.is_accessor() && !dict.contains_key(HANDLER);
        return ordinary.then_some(entry.value);
    }
    let known = vm.constructor_shapes.prototypes[header.shape.0 as usize & (REMEMBERED - 1)];
    let slot = if known.shape == header.shape {
        known.slot
    } else {
        remember(vm, header.shape)?
    };
    Some(read_own_slot(vm, id, header, slot))
}

/// Reads the prototype that `new` gives an instance, which is `Some(None)` when `prototype` is
/// not an object. `None` means that reading it could run code of the page.
#[inline(always)]
pub(crate) fn constructor_prototype(vm: &mut Vm, id: ObjectId) -> Option<Option<ObjectId>> {
    let raw = id.raw() as usize;
    let &[g0, g1] = vm.heap.cells.get(raw..raw + 2)? else {
        return None;
    };
    let shape = ShapeId(g0[0] as u32);
    let known = vm.constructor_shapes.prototypes[shape.0 as usize & (REMEMBERED - 1)];
    if known.shape == shape {
        let inline_cap = ((g1[1] >> 24) & 0xFF) as u16;
        let value = if known.slot < inline_cap {
            vm.heap.inline_value(id, known.slot as u8)
        } else {
            let index = u32::from(known.slot - inline_cap);
            vm.heap.outside_value(id, index).unwrap_or(Value::UNDEFINED)
        };
        return Some(value.as_object());
    }
    constructor_prototype_slow(vm, id, shape)
}

#[cold]
#[inline(never)]
fn constructor_prototype_slow(
    vm: &mut Vm,
    id: ObjectId,
    shape: ShapeId,
) -> Option<Option<ObjectId>> {
    let found = fast_prototype(vm, id, Atom::PROTOTYPE)?;
    let _ = remember(vm, shape);
    Some(found)
}

#[cold]
fn remember(vm: &mut Vm, shape: ShapeId) -> Option<u16> {
    if !shape.is_dynamic() {
        return None;
    }
    let slot = vm.heap.shapes.lookup(shape, Atom::PROTOTYPE)?;
    if slot.flags.is_accessor() || vm.heap.shapes.lookup(shape, HANDLER).is_some() {
        return None;
    }
    vm.constructor_shapes.prototypes[shape.0 as usize & (REMEMBERED - 1)] = Known {
        shape,
        slot: slot.offset,
    };
    Some(slot.offset)
}

/// Reads the hidden field initializer of a class prototype, caching its slot by shape.
/// Prototypes with accessors are dictionaries and fall back to the dictionary lookup.
#[inline]
pub(super) fn prototype_field_init(vm: &mut Vm, home: ObjectId) -> Option<Value> {
    let header = vm.heap.header(home);
    if header.shape.is_dynamic() {
        let known = vm.constructor_shapes.field_inits[header.shape.0 as usize & (REMEMBERED - 1)];
        if known.shape == header.shape {
            return Some(read_own_slot(vm, home, header, known.slot));
        }
    }
    find_field_init(vm, home, header)
}

#[cold]
fn find_field_init(vm: &mut Vm, home: ObjectId, header: ObjHeader) -> Option<Value> {
    let name = crate::compiler::private_atom(Atom::FIELD_INIT);
    if header.shape.is_dynamic() {
        let slot = vm.heap.shapes.lookup(header.shape, name)?;
        vm.constructor_shapes.field_inits[header.shape.0 as usize & (REMEMBERED - 1)] = Known {
            shape: header.shape,
            slot: slot.offset,
        };
        return Some(read_own_slot(vm, home, header, slot.offset));
    }
    super::property::own_private(vm, home, name).map(|(_, value, _)| value)
}

#[cfg(test)]
#[path = "instance_of_tests.rs"]
mod tests;
