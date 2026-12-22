// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Decides whether the direct JSON serializer can write a value, before it writes anything.

use std::rc::Rc;

use rustc_hash::{FxHashMap, FxHashSet};

use super::{is_boxed_wrapper, is_raw_json};
use crate::atom::Atom;
use crate::builtins::json_codec::{is_callable, needs_lookup, read_plain_property};
use crate::builtins::{R, check_json_depth, number};
use crate::heap::{ElementsKind, ObjHeader, ObjectKind};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::Vm;

/// Where the enumerable properties of a shape are, or `None` when one of them needs the slow path.
type Offsets = Option<Rc<[u16]>>;

struct Scan {
    to_json: Atom,
    visited: FxHashSet<ObjectId>,
    pending: Vec<(ObjectId, usize)>,
    shapes: FxHashMap<ShapeId, Offsets>,
    /// Prototypes whose whole chain has no `toJSON`.
    plain_protos: FxHashSet<ObjectId>,
}

/// Returns true when writing `value` can run a script or needs more than its stored properties.
/// Nothing here runs a script, so what is known about a shape or prototype holds for the scan.
pub(super) fn needs_full_serializer(vm: &mut Vm, value: Value) -> R<bool> {
    let mut scan = Scan {
        to_json: vm.atoms.intern("toJSON"),
        visited: FxHashSet::default(),
        pending: Vec::new(),
        shapes: FxHashMap::default(),
        plain_protos: FxHashSet::default(),
    };
    if !scan.add(value, 0) {
        return Ok(true);
    }
    while let Some((id, depth)) = scan.pending.pop() {
        check_json_depth(depth)?;
        if scan.visited.insert(id) && !scan.object(vm, id, depth + 1) {
            return Ok(true);
        }
    }
    Ok(false)
}

impl Scan {
    /// Adds a value to check later. Returns false when it already needs the slow path.
    fn add(&mut self, value: Value, depth: usize) -> bool {
        if let Some(id) = value.as_object() {
            self.pending.push((id, depth));
            return true;
        }
        !value.is_bigint()
    }

    fn object(&mut self, vm: &Vm, id: ObjectId, depth: usize) -> bool {
        let header = vm.heap.header(id);
        if is_exotic(&header)
            || is_raw_json(vm, id)
            || is_boxed_wrapper(vm, id)
            || number::boxed_tag_name(vm, id).is_some()
            || needs_lookup(&header)
            || !self.is_plain_chain(vm, header.proto)
        {
            return false;
        }
        if is_callable(&header) || header.kind == ObjectKind::Array {
            return !has_own(vm, &header, self.to_json)
                && (is_callable(&header) || self.elements(vm, &header, depth));
        }
        self.named(vm, id, &header, depth) && self.elements(vm, &header, depth)
    }

    fn is_plain_chain(&mut self, vm: &Vm, proto: Option<ObjectId>) -> bool {
        let Some(first) = proto else {
            return true;
        };
        if self.plain_protos.contains(&first) {
            return true;
        }
        let mut current = proto;
        while let Some(id) = current {
            let header = vm.heap.header(id);
            if is_exotic(&header) || has_own(vm, &header, self.to_json) {
                return false;
            }
            current = header.proto;
        }
        self.plain_protos.insert(first);
        true
    }

    fn elements(&mut self, vm: &Vm, header: &ObjHeader, depth: usize) -> bool {
        // A hole reads the prototype chain, which the direct serializer does not.
        let holes_allowed = header.kind != ObjectKind::Array;
        let elements = header.elements.and_then(|id| vm.heap.elements.get(id));
        match elements {
            Some(ElementsKind::PackedValues(values)) => values.iter().all(|&value| {
                if value.is_empty() {
                    holes_allowed
                } else {
                    self.add(value, depth)
                }
            }),
            Some(ElementsKind::Sparse(map)) => {
                holes_allowed && map.values().all(|&value| self.add(value, depth))
            }
            _ => true,
        }
    }

    fn named(&mut self, vm: &Vm, id: ObjectId, header: &ObjHeader, depth: usize) -> bool {
        if header.shape == ShapeId::DICT {
            let dict = vm.heap.dict_of(header);
            let Some(dict) = dict.and_then(|dict| vm.heap.dicts.get_raw(dict.raw())) else {
                return true;
            };
            return !dict.contains_key(self.to_json)
                && dict.iter().all(|entry| {
                    !entry.flags.contains(PropertyFlags::ENUMERABLE)
                        || (!entry.flags.is_accessor() && self.add(entry.value, depth))
                });
        }
        let to_json = self.to_json;
        let offsets = self
            .shapes
            .entry(header.shape)
            .or_insert_with(|| enumerable_offsets(vm, header.shape, to_json))
            .clone();
        offsets.is_some_and(|offsets| {
            offsets
                .iter()
                .all(|&offset| self.add(read_plain_property(&vm.heap, id, header, offset), depth))
        })
    }
}

fn is_exotic(header: &ObjHeader) -> bool {
    matches!(header.kind, ObjectKind::Proxy | ObjectKind::Host) || header.shape == ShapeId::PROXY
}

fn has_own(vm: &Vm, header: &ObjHeader, atom: Atom) -> bool {
    if header.shape == ShapeId::DICT {
        return vm
            .heap
            .dict_of(header)
            .and_then(|dict| vm.heap.dicts.get_raw(dict.raw()))
            .is_some_and(|dict| dict.contains_key(atom));
    }
    vm.heap.shapes.lookup(header.shape, atom).is_some()
}

fn enumerable_offsets(vm: &Vm, shape: ShapeId, to_json: Atom) -> Offsets {
    let mut offsets = Vec::new();
    let mut cursor = shape;
    while cursor.is_dynamic()
        && let Some(shape) = vm.heap.shapes.shape(cursor)
    {
        let slot = shape.last_slot();
        if shape.last_atom() == to_json {
            return None;
        }
        if slot.flags.contains(PropertyFlags::ENUMERABLE) {
            if slot.flags.is_accessor() {
                return None;
            }
            offsets.push(slot.offset);
        }
        cursor = shape.parent().unwrap_or(ShapeId::EMPTY);
    }
    Some(offsets.into())
}
