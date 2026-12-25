// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::heap::ElementsKind;
use crate::value::{ObjectId, Value};
use crate::vm::Vm;

use super::super::IndexEqMode;
use super::DenseHit;

pub(super) fn i32_fwd(len: u8, data: &[i32; 3], target: Value, from: u32) -> DenseHit {
    super::search_i32_fwd(ElementsKind::inline_i32_slice(len, data), target, from)
}

pub(super) fn i32_rev(len: u8, data: &[i32; 3], target: Value, end: u32) -> DenseHit {
    super::search_i32_rev(ElementsKind::inline_i32_slice(len, data), target, end)
}

pub(super) fn fwd(
    vm: &mut Vm,
    v: Value,
    target: Value,
    from: u32,
    mode: IndexEqMode,
    proto: Option<ObjectId>,
) -> DenseHit {
    let clear = !v.is_empty() || crate::vm::inherits_no_index(vm, proto);
    super::search_values_fwd(
        &vm.heap,
        core::slice::from_ref(&v),
        target,
        from,
        mode,
        clear,
    )
}

pub(super) fn dense_fwd(
    vm: &mut Vm,
    v: Value,
    target: Value,
    from: u32,
    mode: IndexEqMode,
    proto: Option<ObjectId>,
) -> DenseHit {
    if from > 0 {
        return DenseHit::NOT_FOUND;
    }
    let clear = !v.is_empty() || crate::vm::inherits_no_index(vm, proto);
    super::search_values_fwd(
        &vm.heap,
        core::slice::from_ref(&v),
        target,
        from,
        mode,
        clear,
    )
}

pub(super) fn rev(
    vm: &mut Vm,
    v: Value,
    target: Value,
    end: u32,
    proto: Option<ObjectId>,
) -> DenseHit {
    let clear = !v.is_empty() || crate::vm::inherits_no_index(vm, proto);
    super::search_values_rev(&vm.heap, core::slice::from_ref(&v), target, end, clear)
}
