// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Result objects of iterators. Every call of `next` creates one, and it often lives only until
//! the caller has read its two properties.

use super::*;
use crate::shape::PropertyFlags;

/// Returns the shape of `{ value, done }`. The realm remembers it, because looking up a property
/// of the empty object takes a hash table with every name that any object started with.
pub(crate) fn iter_result_shape(vm: &mut Vm) -> ShapeId {
    let shapes = &mut vm.heap.shapes;
    let shape = shapes.transition(ShapeId::EMPTY, Atom::VALUE, PropertyFlags::DEFAULT);
    shapes.transition(shape, Atom::DONE, PropertyFlags::DEFAULT)
}

/// Creates the result object `{ value, done }`. It cannot fail, but most callers pass it on where
/// an error of the page could be as well.
pub(crate) fn make_iter_result(vm: &mut Vm, value: Value, done: bool) -> Result<Value, JsError> {
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = vm.intrinsics.object_proto;
    header.shape = match vm.intrinsics.iter_result_shape {
        Some(shape) => shape,
        None => iter_result_shape(vm),
    };
    let roots = vm.heap.roots.len();
    vm.root_temp(value);
    let id = vm.rooted_alloc_object(SlabClass::Class1, header);
    vm.heap.roots.truncate(roots);
    vm.heap.set_inline_value(id, 0, value);
    vm.heap.set_inline_value(id, 1, gen_impl::bool_value(done));
    Ok(Value::from_object(id))
}
