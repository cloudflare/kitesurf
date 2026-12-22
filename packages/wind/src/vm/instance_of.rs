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
use super::call::{closure_flags, fast_prototype};
use super::call_cold::BOUND_CHUNK_FLAG;
use super::property::read_own_slot;

const HANDLER: Atom = Atom::from_symbol(SYMBOL_HAS_INSTANCE);
const REMEMBERED: usize = 16;

/// A shape without `Symbol.hasInstance`, and the slot where it has `prototype`. Shapes never
/// change and are never freed, so what is remembered here stays true.
#[derive(Clone, Copy)]
struct Known {
    shape: ShapeId,
    prototype: u16,
}

/// Functions with the same properties share a shape, so a few entries cover many functions.
/// A site that sees several of them needs no memory of its own.
#[derive(Clone)]
pub(crate) struct ConstructorShapes([Known; REMEMBERED]);

impl Default for ConstructorShapes {
    fn default() -> Self {
        Self(
            [Known {
                shape: ShapeId(u32::MAX),
                prototype: 0,
            }; REMEMBERED],
        )
    }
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
    let known = vm.constructor_shapes.0[header.shape.0 as usize % REMEMBERED];
    let slot = if known.shape == header.shape {
        known.prototype
    } else {
        remember(vm, header.shape)?
    };
    Some(read_own_slot(vm, id, header, slot))
}

/// Reads the prototype that `new` gives an instance, which is `Some(None)` when `prototype` is
/// not an object. `None` means that reading it could run code of the page.
#[inline]
pub(super) fn constructor_prototype(vm: &mut Vm, id: ObjectId) -> Option<Option<ObjectId>> {
    let header = vm.heap.header(id);
    let known = vm.constructor_shapes.0[header.shape.0 as usize % REMEMBERED];
    if known.shape == header.shape {
        return Some(read_own_slot(vm, id, header, known.prototype).as_object());
    }
    let found = fast_prototype(vm, id, Atom::PROTOTYPE)?;
    let _ = remember(vm, header.shape);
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
    vm.constructor_shapes.0[shape.0 as usize % REMEMBERED] = Known {
        shape,
        prototype: slot.offset,
    };
    Some(slot.offset)
}

#[cfg(test)]
#[path = "instance_of_tests.rs"]
mod tests;
