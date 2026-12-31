// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! RAII GC rooting guards for Wind values and objects across re-entrant V8 crossings.

use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use super::handles::{SharedRef, with_active_vm};

/// A Wind `ObjectId` rooted inside an active `VmRootScope`.
#[derive(Clone, Copy)]
pub(crate) struct RootedObject(ObjectId);

impl RootedObject {
    #[inline]
    pub(crate) fn id(self) -> ObjectId {
        self.0
    }
}

/// RAII root frame that pops its temporary Wind roots on normal return and panic unwind.
pub(crate) struct VmRootScope<'a> {
    vm: &'a mut Vm,
    base: usize,
}

impl<'a> VmRootScope<'a> {
    #[inline]
    pub(crate) fn enter(vm: &'a mut Vm) -> Self {
        let base = vm.enter_roots();
        Self { vm, base }
    }

    #[inline]
    pub(crate) fn root(&mut self, value: Value) {
        self.vm.root_temp(value);
    }

    #[inline]
    pub(crate) fn root_object(&mut self, id: ObjectId) -> RootedObject {
        self.vm.root_temp(Value::from_object(id));
        RootedObject(id)
    }

    #[inline]
    pub(crate) fn vm(&mut self) -> &mut Vm {
        self.vm
    }
}

impl Drop for VmRootScope<'_> {
    fn drop(&mut self) {
        self.vm.exit_roots(self.base);
    }
}

/// Owns a `vm.host_roots` slot across async/turn boundaries and releases it on drop.
pub(crate) struct HostRoot {
    shared: SharedRef,
    value: Value,
    slot: Option<u32>,
}

impl HostRoot {
    pub(crate) fn new(vm: &mut Vm, shared: &SharedRef, value: Value) -> Self {
        let slot = vm.host_roots.add(value);
        Self {
            shared: shared.clone(),
            value,
            slot: Some(slot),
        }
    }

    /// Consumes the guard, removes its `host_roots` slot on `vm`, and returns the value.
    pub(crate) fn take_and_unroot(mut self, vm: &mut Vm) -> Value {
        if let Some(slot) = self.slot.take() {
            vm.host_roots.remove(slot);
        }
        self.value
    }
}

impl Drop for HostRoot {
    fn drop(&mut self) {
        let Some(slot) = self.slot.take() else {
            return;
        };
        let removed = with_active_vm(&self.shared, false, |vm| {
            vm.host_roots.remove(slot);
            true
        });
        if !removed {
            if let Ok(mut state) = self.shared.try_borrow_mut() {
                state.queue_pending_root_drop(slot);
            }
        }
    }
}
