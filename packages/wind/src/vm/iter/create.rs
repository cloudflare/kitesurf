// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Creates generators. Recursive ones create an object for every few values, so finding the
//! prototype by name or reading the code of the function each time would show.

use super::gen_impl::*;
use super::*;
use crate::builtins::object::own_entry;
use crate::vm::upvalue::PAYLOAD_WORD;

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
    let shared = vm.intrinsics.generator.proto?;
    let proto = crate::vm::fast_prototype(vm, closure, vm.atom_prototype)??;
    if vm.heap.proto_of(proto) != Some(shared) {
        return None;
    }
    let size = GEN_META + chunk_max_regs(vm, chunk).max(args.len() + 1);
    let mut saved = Vec::with_capacity(size);
    push_meta(&mut saved, closure, argc, empty_meta(0));
    saved.push(this);
    saved.extend_from_slice(args);
    saved.resize(size, Value::UNDEFINED);
    let roots = vm.enter_roots();
    vm.root_temp(Value::from_object(closure));
    vm.root_temp(this);
    for &value in args {
        vm.root_temp(value);
    }
    let mut header = ObjHeader::new(ObjectKind::Generator);
    header.proto = Some(proto);
    let id = vm.rooted_alloc_object(SlabClass::Class0, header);
    vm.exit_roots(roots);
    let payload = vm.heap.generators.alloc_raw(GeneratorData {
        saved,
        ..GeneratorData::default()
    });
    vm.heap.set_word(id.raw(), PAYLOAD_WORD, u64::from(payload));
    Some(Value::from_object(id))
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
