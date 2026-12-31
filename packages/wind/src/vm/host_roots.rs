// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Slots for values that the host keeps alive, released without a search.

use alloc::vec::Vec;

use crate::value::Value;

/// Values that the host keeps alive. Each has a slot, so the host can release it without a search.
#[derive(Clone, Default)]
pub struct HostRoots {
    slots: Vec<Value>,
    free: Vec<u32>,
}

impl HostRoots {
    /// Roots `value` and returns its slot.
    pub fn add(&mut self, value: Value) -> u32 {
        debug_assert!(value.as_object().is_some(), "a host root must be an object");
        if let Some(slot) = self.free.pop() {
            self.slots[slot as usize] = value;
            return slot;
        }
        let slot = self.slots.len() as u32;
        self.slots.push(value);
        slot
    }

    /// Releases the root in `slot`. An unknown or free slot is ignored.
    pub fn remove(&mut self, slot: u32) {
        let Some(entry) = self.slots.get_mut(slot as usize) else {
            return;
        };
        if *entry == Value::UNDEFINED {
            return;
        }
        *entry = Value::UNDEFINED;
        self.free.push(slot);
    }

    /// Visits every slot. Free slots hold `undefined`, which is a harmless root.
    pub fn iter(&self) -> impl Iterator<Item = Value> + '_ {
        self.slots.iter().copied()
    }
}

/// Slot-based GC root table for arbitrary module-owned values, released in O(1).
/// Non-GC primitives skip allocation and return `None` from `add`.
#[derive(Clone, Default)]
pub(crate) struct ValueRoots {
    slots: Vec<Value>,
    free: Vec<u32>,
}

impl ValueRoots {
    /// Roots `value` if it is GC-managed and returns its slot index.
    /// Immediate primitives need no root and return `None`.
    pub(crate) fn add(&mut self, value: Value) -> Option<u32> {
        if !value.is_gc_managed() {
            return None;
        }
        if let Some(slot) = self.free.pop() {
            self.slots[slot as usize] = value;
            return Some(slot);
        }
        let slot = u32::try_from(self.slots.len()).expect("module root table overflow");
        self.slots.push(value);
        Some(slot)
    }

    /// Releases `slot` back to the free list, clearing it to `undefined`.
    /// Unknown or already-free slots are ignored safely.
    pub(crate) fn remove(&mut self, slot: u32) {
        let Some(entry) = self.slots.get_mut(slot as usize) else {
            return;
        };
        if *entry == Value::UNDEFINED {
            return;
        }
        *entry = Value::UNDEFINED;
        self.free.push(slot);
    }

    /// Visits every slot in the table; free slots hold `undefined`.
    /// Callers treat `undefined` as a no-op during root scanning.
    #[inline]
    pub(crate) fn iter(&self) -> impl Iterator<Item = Value> + '_ {
        self.slots.iter().copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::heap::SlabClass;
    use crate::value::ShapeId;
    use crate::vm::Vm;
    use crate::DefaultHost;

    fn object(vm: &mut Vm) -> Value {
        vm.alloc_plain_object(SlabClass::Class0, ShapeId::EMPTY)
    }

    #[test]
    fn add_remove_reuses_the_slot() {
        let mut vm = Vm::new();
        let first = object(&mut vm);
        let second = object(&mut vm);
        let slot = vm.host_roots.add(first);
        assert_eq!(slot, 0);
        vm.host_roots.remove(slot);
        assert_eq!(vm.host_roots.iter().collect::<Vec<_>>(), [Value::UNDEFINED]);
        assert_eq!(vm.host_roots.add(second), slot);
        assert_eq!(vm.host_roots.iter().collect::<Vec<_>>(), [second]);
    }

    #[test]
    fn removing_twice_or_out_of_range_frees_one_slot() {
        let mut vm = Vm::new();
        let first = object(&mut vm);
        let second = object(&mut vm);
        let slot = vm.host_roots.add(first);
        vm.host_roots.remove(slot);
        vm.host_roots.remove(slot);
        vm.host_roots.remove(42);
        assert_eq!(vm.host_roots.add(second), slot);
        assert_eq!(vm.host_roots.add(first), slot + 1);
    }

    #[test]
    fn a_value_with_two_roots_survives_one_release() {
        let mut vm = Vm::new();
        let value = object(&mut vm);
        let id = value.as_object().expect("object");
        let first = vm.host_roots.add(value);
        let second = vm.host_roots.add(value);
        assert_ne!(first, second);
        vm.host_roots.remove(first);
        vm.collect_garbage(&mut DefaultHost);
        assert!(vm.heap.is_live(id));
        vm.host_roots.remove(second);
        vm.collect_garbage(&mut DefaultHost);
        assert!(!vm.heap.is_live(id));
    }

    #[test]
    fn a_value_only_host_roots_holds_survives_full_and_young_collections() {
        let mut vm = Vm::new();
        let value = object(&mut vm);
        let id = value.as_object().expect("object");
        let slot = vm.host_roots.add(value);
        vm.collect_garbage(&mut DefaultHost);
        assert!(vm.heap.is_live(id));
        vm.collect_young(&mut DefaultHost);
        assert!(vm.heap.is_live(id));
        vm.host_roots.remove(slot);
        vm.collect_garbage(&mut DefaultHost);
        assert!(!vm.heap.is_live(id));
    }

    #[test]
    fn value_roots_add_remove_and_reuse_slots() {
        let mut vm = Vm::new();
        let mut roots = ValueRoots::default();
        for value in [
            Value::UNDEFINED,
            Value::NULL,
            Value::TRUE,
            Value::from_i32(7),
        ] {
            assert_eq!(roots.add(value), None);
        }
        let string = Value::from_string(vm.heap.alloc_latin1(b"rooted string"));
        let obj = object(&mut vm);
        assert_eq!(roots.add(string), Some(0));
        assert_eq!(roots.add(obj), Some(1));
        roots.remove(0);
        assert_eq!(roots.iter().collect::<Vec<_>>(), [Value::UNDEFINED, obj]);
        let symbol = Value::from_symbol(vm.heap.alloc_symbol(None, false));
        assert_eq!(roots.add(symbol), Some(0));
        roots.remove(0);
        let bigint = Value::from_bigint(vm.heap.alloc_bigint(crate::bigint::BigInt::from(7)));
        assert_eq!(roots.add(bigint), Some(0));
        roots.remove(0);
        roots.remove(0);
        roots.remove(42);
        assert_eq!(roots.iter().collect::<Vec<_>>(), [Value::UNDEFINED, obj]);
        assert_eq!(roots.add(symbol), Some(0));
    }
}
