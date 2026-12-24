// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Creates generators. Recursive ones create an object for every few values, so finding the
//! prototype by name or reading the code of the function each time would show.

use super::gen_impl::*;
use super::*;
use crate::builtins::object::own_entry;

pub(super) fn plain_proto(vm: &mut Vm, closure: ObjectId) -> Option<ObjectId> {
    let shared = vm.intrinsics.generator.proto?;
    let proto = crate::vm::instance_of::constructor_prototype(vm, closure)??;
    (vm.heap.proto_of(proto) == Some(shared)).then_some(proto)
}

/// Creates the generator of a function whose parameters need no code of their own. `None` is
/// for all others, and for functions whose `prototype` is not the one they started with.
pub(super) fn create_plain(
    vm: &mut Vm,
    closure: ObjectId,
    this: Value,
    args: &[Value],
    argc: u16,
) -> Option<Value> {
    let code = vm.heap.callee_words(closure).1;
    let chunk = vm.heap.closures.get_raw(code)?.chunk?;
    if chunk_is_async(vm, chunk) || iter_gen::prologue_of(vm, chunk)?.end != 0 {
        return None;
    }
    let proto = plain_proto(vm, closure)?;
    let size = chunk_max_regs(vm, chunk).max(args.len() + 1);
    let mut saved = Vec::with_capacity(size);
    saved.push(this);
    saved.extend_from_slice(args);
    saved.resize(size, Value::UNDEFINED);
    let mut header = ObjHeader::new(ObjectKind::Generator);
    header.proto = Some(proto);
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(closure));
    vm.root_temp(this);
    for &value in args {
        vm.root_temp(value);
    }
    let id = vm.rooted_alloc_object(SlabClass::Class0, header);
    let value = Value::from_object(id);
    vm.root_temp(value);
    let payload = vm.heap.generators.alloc_raw(GeneratorData {
        argc,
        closure: Some(closure),
        saved,
        ..GeneratorData::default()
    });
    vm.heap.set_payload(id, u64::from(payload));
    vm.exit_roots(base);
    Some(value)
}

/// Remembers the original methods that generators have or inherit, for the steps and loops
/// that would call them.
pub(crate) fn remember_generators(vm: &mut Vm, proto: Value, iterator_proto: Value) {
    if let Some(proto) = proto.as_object() {
        vm.intrinsics.generator = iterator_ids(vm, proto);
    }
    let method = iterator_proto
        .as_object()
        .and_then(|id| own_entry(vm, id, iterator_atom()));
    vm.intrinsics.iterator_self = method.and_then(|entry| entry.value.as_object());
}
