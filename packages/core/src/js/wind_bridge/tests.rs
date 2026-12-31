// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Bridge host lease and reflection tests.

use super::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use wind::atom::Atom;
use wind::value::StringId;
use wind::vm::set_property;

#[derive(Clone, Default)]
#[allow(clippy::type_complexity)]
struct FakeBackend {
    gets: Rc<Cell<u32>>,
    sets: Rc<Cell<u32>>,
    value: Rc<Cell<f64>>,
    leaseable: bool,
    read_only: bool,
    set_returns: Option<bool>,
    set_error: Rc<RefCell<Option<JsError>>>,
    last_set_recv: Rc<Cell<Value>>,
    intern_none: bool,
    ran_js: bool,
    runs_traps: bool,
    method_slot: Rc<Cell<u32>>,
    called: Rc<RefCell<Vec<u32>>>,
    snapshot: Rc<RefCell<Option<IndexSnapshot>>>,
    index_snaps: Rc<Cell<u32>>,
    key_reads: u32,
    desc_reads: u32,
    has_reads: Rc<Cell<u32>>,
    flushed: Rc<RefCell<Option<(u8, Vec<f64>)>>>,
    symbol_sets: Rc<RefCell<Vec<(Value, Value)>>>,
    /// Collects garbage in each write and records whether the written object was alive.
    collects: bool,
    written_alive: Rc<RefCell<Vec<bool>>>,
    /// Answers each property read with a new object.
    reads_objects: bool,
    /// Describes properties as plain data with the current backend value.
    data_desc: bool,
    /// Answers DOM fast-path reads and counts them.
    dom_fast: bool,
    dom_fast_calls: Rc<Cell<u32>>,
    /// Runs nested host work during `own_keys`; optionally collects garbage there.
    nested_host: Option<Rc<RefCell<WindBridgeHost<FakeBackend>>>>,
    nested_collect: bool,
}

#[test]
fn own_keys_reserve_converted_values_exactly() {
    let mut out = Vec::new();
    super::reserve_own_keys(&mut out, 100000).expect("reserve");
    assert_eq!(out.capacity(), 100000);
}

#[test]
fn values_stay_alive_until_every_write_reached_the_host() {
    let mut host = WindBridgeHost::new(FakeBackend {
        leaseable: true,
        collects: true,
        ..FakeBackend::default()
    });
    let mut vm = Vm::new();
    let atom = vm.intern("x");
    for raw in [5, 6] {
        let handle = HostHandle::new(raw);
        host.host_get_prop(&mut vm, handle, Value::UNDEFINED, atom)
            .unwrap();
    }
    for raw in [5, 6] {
        let object = vm.alloc_plain_object(wind::heap::SlabClass::Class0, wind::ShapeId::EMPTY);
        host.host_set_prop(
            &mut vm,
            HostHandle::new(raw),
            Value::UNDEFINED,
            atom,
            object,
        )
        .unwrap();
    }
    assert_eq!(host.backend().sets.get(), 2);
    assert_eq!(*host.backend().written_alive.borrow(), [true, true]);
}

impl V8HostCallbacks for FakeBackend {
    fn intern_key(&mut self, _key: &str) -> u32 {
        if self.intern_none {
            0
        } else {
            1
        }
    }
    fn intern_string(&mut self, _vm: &mut Vm, _units: &[u16]) -> Value {
        Value::UNDEFINED
    }
    fn string_units(&self, _vm: &Vm, _id: StringId) -> Vec<u16> {
        Vec::new()
    }
    fn host_fn_value(&mut self, _vm: &mut Vm, _slot: u32) -> Value {
        Value::UNDEFINED
    }
    fn get_prop(
        &mut self,
        vm: &mut Vm,
        _slot: u32,
        _recv: Value,
        _key_id: u32,
    ) -> Result<(Value, HostPropInfo), JsError> {
        self.gets.set(self.gets.get() + 1);
        let info = HostPropInfo {
            writable: !self.read_only,
            enumerable: true,
            configurable: true,
            leaseable: self.leaseable,
            is_fn: self.method_slot.get() != 0,
            fn_slot: self.method_slot.get(),
            ran_js: self.ran_js,
        };
        if self.reads_objects {
            let object = vm.alloc_plain_object(wind::heap::SlabClass::Class0, wind::ShapeId::EMPTY);
            return Ok((object, info));
        }
        Ok((Value::from_number(self.value.get()), info))
    }
    fn get_prop_value(
        &mut self,
        _vm: &mut Vm,
        _slot: u32,
        _recv: Value,
        _key: Value,
    ) -> Result<Value, JsError> {
        Ok(Value::from_number(self.value.get()))
    }
    fn set_prop(
        &mut self,
        vm: &mut Vm,
        _slot: u32,
        recv: Value,
        _key_id: u32,
        value: Value,
    ) -> Result<bool, JsError> {
        self.sets.set(self.sets.get() + 1);
        self.last_set_recv.set(recv);
        if let Some(error) = self.set_error.borrow().clone() {
            return Err(error);
        }
        if self.collects {
            let alive = value.as_object().is_some_and(|id| vm.heap.is_live(id));
            self.written_alive.borrow_mut().push(alive);
            vm.collect_garbage(&mut wind::DefaultHost);
        }
        let accepted = self.set_returns.unwrap_or(true);
        if accepted {
            self.value.set(number_of(value).unwrap_or(0.0));
        }
        Ok(accepted)
    }
    fn set_prop_value(
        &mut self,
        _vm: &mut Vm,
        _slot: u32,
        recv: Value,
        key: Value,
        value: Value,
    ) -> Result<bool, JsError> {
        self.last_set_recv.set(recv);
        if let Some(error) = self.set_error.borrow().clone() {
            self.sets.set(self.sets.get() + 1);
            return Err(error);
        }
        self.symbol_sets.borrow_mut().push((key, value));
        Ok(self.set_returns.unwrap_or(true))
    }
    fn get_elem(&mut self, _vm: &mut Vm, _slot: u32, _idx: u32) -> Result<Value, JsError> {
        Ok(Value::from_number(self.value.get()))
    }
    fn set_elem(
        &mut self,
        _vm: &mut Vm,
        _slot: u32,
        _idx: u32,
        value: Value,
    ) -> Result<bool, JsError> {
        self.sets.set(self.sets.get() + 1);
        self.value.set(number_of(value).unwrap_or(0.0));
        Ok(true)
    }
    fn call(
        &mut self,
        _vm: &mut Vm,
        slot: u32,
        _this: Value,
        _args: &[Value],
    ) -> Result<Value, JsError> {
        self.called.borrow_mut().push(slot);
        Ok(Value::UNDEFINED)
    }
    fn construct(
        &mut self,
        _vm: &mut Vm,
        _slot: u32,
        _args: &[Value],
        _new_target: Value,
    ) -> Result<Value, JsError> {
        Ok(Value::UNDEFINED)
    }
    fn has_key(&mut self, _vm: &mut Vm, _slot: u32, _key: Value) -> Result<bool, JsError> {
        self.has_reads.set(self.has_reads.get() + 1);
        Ok(false)
    }
    fn has_runs_traps(&mut self, _slot: u32) -> bool {
        self.runs_traps
    }
    fn delete_key(&mut self, _vm: &mut Vm, _slot: u32, _key: Value) -> Result<bool, JsError> {
        Ok(false)
    }
    fn own_keys(&mut self, vm: &mut Vm, _slot: u32) -> Result<HostOwnKeys, JsError> {
        self.key_reads += 1;
        if let Some(nested) = self.nested_host.clone() {
            let mut nested = nested.borrow_mut();
            if self.nested_collect {
                vm.collect_garbage(&mut *nested);
            } else {
                let _ = nested.host_own_keys(vm, HostHandle::new(1));
            }
        }
        Ok(HostOwnKeys {
            keys: vec![Value::from_string(vm.heap.alloc_latin1(b"cached"))],
            ran_js: false,
        })
    }
    fn get_own_desc(
        &mut self,
        vm: &mut Vm,
        _slot: u32,
        _key: Value,
    ) -> Result<HostOwnDesc, JsError> {
        self.desc_reads += 1;
        if self.data_desc {
            let value = Value::from_number(self.value.get());
            return Ok(HostOwnDesc {
                desc: Some(PropDesc::data(value, true, true, true)),
                ran_js: false,
            });
        }
        let getter = vm.alloc_host_object(HostHandle::new(20), true);
        let setter = vm.alloc_host_object(HostHandle::new(21), true);
        Ok(HostOwnDesc {
            desc: Some(PropDesc::accessor(getter, setter, true, true)),
            ran_js: false,
        })
    }
    fn define_own(
        &mut self,
        _vm: &mut Vm,
        _slot: u32,
        _key: Value,
        _desc: PropDesc,
    ) -> Result<bool, JsError> {
        Ok(false)
    }
    fn get_proto(&mut self, _vm: &mut Vm, _slot: u32) -> Result<Option<ObjectId>, JsError> {
        Ok(None)
    }
    fn set_proto(
        &mut self,
        _vm: &mut Vm,
        _slot: u32,
        _proto: Option<ObjectId>,
    ) -> Result<bool, JsError> {
        Ok(false)
    }
    fn is_extensible(&mut self, _vm: &mut Vm, _slot: u32) -> Result<bool, JsError> {
        Ok(true)
    }
    fn index_snapshot(&mut self, _vm: &mut Vm, _slot: u32) -> Option<IndexSnapshot> {
        self.index_snaps.set(self.index_snaps.get() + 1);
        self.snapshot.borrow().clone()
    }
    fn index_flush(
        &mut self,
        _vm: &mut Vm,
        _slot: u32,
        kind: u8,
        values: &[f64],
    ) -> Result<(), JsError> {
        *self.flushed.borrow_mut() = Some((kind, values.to_vec()));
        Ok(())
    }
    fn dom_fast_get(&mut self, _vm: &mut Vm, _slot: u32, _key_id: u32) -> Option<Value> {
        if !self.dom_fast {
            return None;
        }
        self.dom_fast_calls.set(self.dom_fast_calls.get() + 1);
        Some(Value::from_i32(42))
    }
}

#[test]
fn reflection_cache_releases_its_handles_at_the_checkpoint() {
    let mut host = WindBridgeHost::new(FakeBackend::default());
    let mut vm = Vm::new();
    let handle = HostHandle::new(1);
    let key = host.host_own_keys(&mut vm, handle).unwrap()[0];
    let desc = host
        .host_get_own_prop_desc(&mut vm, handle, key)
        .unwrap()
        .unwrap();
    let getter = desc.get.unwrap().as_object().unwrap();
    let setter = desc.set.unwrap().as_object().unwrap();
    vm.collect_garbage(&mut host);
    assert!(vm.heap.is_live(getter));
    assert!(vm.heap.is_live(setter));
    host.host_own_keys(&mut vm, handle).unwrap();
    host.host_get_own_prop_desc(&mut vm, handle, key).unwrap();
    assert_eq!(
        (host.backend().key_reads, host.backend().desc_reads),
        (1, 1)
    );

    wind::finish_job(&mut vm, &mut host, Value::UNDEFINED, 64).unwrap();
    vm.collect_garbage(&mut host);
    assert!(!vm.heap.is_live(getter));
    assert!(!vm.heap.is_live(setter));
    let key = host.host_own_keys(&mut vm, handle).unwrap()[0];
    host.host_get_own_prop_desc(&mut vm, handle, key).unwrap();
    assert_eq!(
        (host.backend().key_reads, host.backend().desc_reads),
        (2, 2)
    );
}

#[test]
fn symbol_set_uses_dynamic_set_and_string_set_writes_through() {
    let mut host = WindBridgeHost::new(FakeBackend {
        leaseable: true,
        ..FakeBackend::default()
    });
    let mut vm = Vm::new();
    let handle = HostHandle::new(1);
    let symbol = vm.heap.alloc_symbol(None, false);
    let atom = Atom::from_symbol(symbol);
    let symbol_value = Value::from_symbol(symbol);
    let target = vm.alloc_host_object(handle, false);

    assert!(host
        .host_set_prop(&mut vm, handle, Value::UNDEFINED, atom, Value::from_i32(9))
        .unwrap());
    assert!(set_property(&mut vm, &mut host, target, atom, Value::from_i32(7), true,).unwrap());
    assert_eq!(
        *host.backend().symbol_sets.borrow(),
        vec![
            (symbol_value, Value::from_i32(9)),
            (symbol_value, Value::from_i32(7)),
        ]
    );
    assert_eq!(host.backend().sets.get(), 0);

    let string_atom = vm.intern("x");
    host.backend().value.set(1.0);
    host.host_get_prop(&mut vm, handle, Value::UNDEFINED, string_atom)
        .unwrap();
    assert!(host
        .host_set_prop(
            &mut vm,
            handle,
            Value::UNDEFINED,
            string_atom,
            Value::from_i32(5)
        )
        .unwrap());
    assert_eq!(host.backend().sets.get(), 1);
    assert_eq!(host.backend().value.get(), 5.0);
    let read = host
        .host_get_prop(&mut vm, handle, Value::UNDEFINED, string_atom)
        .unwrap();
    assert_eq!(read, Value::from_i32(5));
    assert_eq!(host.backend().gets.get(), 2);
    assert_eq!(host.backend().symbol_sets.borrow().len(), 2);
}

#[test]
fn leased_read_hits_cache_and_write_calls_host_set() {
    let mut host = WindBridgeHost::new(FakeBackend {
        leaseable: true,
        ..FakeBackend::default()
    });
    let mut vm = Vm::new();
    let atom = vm.intern("x");
    let handle = HostHandle::new(1);
    host.backend().value.set(5.0);
    let first = host
        .host_get_prop(&mut vm, handle, Value::UNDEFINED, atom)
        .unwrap();
    let second = host
        .host_get_prop(&mut vm, handle, Value::UNDEFINED, atom)
        .unwrap();
    assert_eq!(first, second);
    assert_eq!(host.backend().gets.get(), 1);
    assert!(host
        .host_set_prop(&mut vm, handle, Value::UNDEFINED, atom, Value::from_i32(7))
        .unwrap());
    assert_eq!(host.backend().sets.get(), 1);
    assert_eq!(host.backend().value.get(), 7.0);
    let third = host
        .host_get_prop(&mut vm, handle, Value::UNDEFINED, atom)
        .unwrap();
    assert_eq!(third, Value::from_i32(7));
    assert_eq!(host.backend().gets.get(), 2);
}

#[test]
fn string_membership_answers_cache_until_v8_code_may_run() {
    let mut host = WindBridgeHost::new(FakeBackend::default());
    let mut vm = Vm::new();
    let key = Value::from_string(vm.heap.alloc_latin1(b"x"));
    let handle = HostHandle::new(4);
    assert!(!host.host_has_prop(&mut vm, handle, key).unwrap());
    assert!(!host.host_has_prop(&mut vm, handle, key).unwrap());
    assert_eq!(host.backend().has_reads.get(), 1);
    host.v8_exit(&mut vm).unwrap();
    assert!(!host.host_has_prop(&mut vm, handle, key).unwrap());
    assert_eq!(host.backend().has_reads.get(), 2);
    assert!(!host
        .host_has_prop(&mut vm, handle, Value::from_i32(7))
        .unwrap());
    assert!(!host
        .host_has_prop(&mut vm, handle, Value::from_i32(7))
        .unwrap());
    assert_eq!(host.backend().has_reads.get(), 4);
}

#[test]
fn string_membership_is_cached_only_when_no_page_trap_can_run() {
    let mut host = WindBridgeHost::new(FakeBackend::default());
    let mut vm = Vm::new();
    let key = Value::from_string(vm.heap.alloc_latin1(b"x"));
    let handle = HostHandle::new(4);
    assert!(!host.host_has_prop(&mut vm, handle, key).unwrap());
    assert!(!host.host_has_prop(&mut vm, handle, key).unwrap());
    assert_eq!(host.backend().has_reads.get(), 1);

    let mut host = WindBridgeHost::new(FakeBackend {
        runs_traps: true,
        ..FakeBackend::default()
    });
    let mut vm = Vm::new();
    let key = Value::from_string(vm.heap.alloc_latin1(b"x"));
    let handle = HostHandle::new(4);
    assert!(!host.host_has_prop(&mut vm, handle, key).unwrap());
    assert!(!host.host_has_prop(&mut vm, handle, key).unwrap());
    assert_eq!(host.backend().has_reads.get(), 2);
}

#[test]
fn negative_control_accessor_read_is_not_leased() {
    let mut host = WindBridgeHost::new(FakeBackend {
        leaseable: false,
        ran_js: true,
        ..FakeBackend::default()
    });
    let mut vm = Vm::new();
    let atom = vm.intern("next");
    let handle = HostHandle::new(2);
    host.backend().value.set(1.0);
    host.host_get_prop(&mut vm, handle, Value::UNDEFINED, atom)
        .unwrap();
    host.host_get_prop(&mut vm, handle, Value::UNDEFINED, atom)
        .unwrap();
    assert_eq!(host.backend().gets.get(), 2);
    host.host_set_prop(&mut vm, handle, Value::UNDEFINED, atom, Value::from_i32(4))
        .unwrap();
    assert_eq!(host.backend().sets.get(), 1);
}

#[test]
fn index_lease_reads_locally_and_flushes_on_exit() {
    let snapshot = IndexSnapshot {
        kind: 2,
        values: vec![1.0, 2.0],
    };
    let mut host = WindBridgeHost::new(FakeBackend {
        leaseable: true,
        snapshot: Rc::new(RefCell::new(Some(snapshot))),
        ..FakeBackend::default()
    });
    let mut vm = Vm::new();
    let handle = HostHandle::new(3);
    assert_eq!(
        host.host_get_elem(&mut vm, handle, 1).unwrap(),
        Value::from_i32(2)
    );
    assert_eq!(
        host.host_get_elem(&mut vm, handle, 1).unwrap(),
        Value::from_i32(2)
    );
    assert_eq!(host.backend().index_snaps.get(), 1);
    assert!(host
        .host_set_elem(&mut vm, handle, 1, Value::from_f64(3.5))
        .unwrap());
    assert_eq!(
        host.host_get_elem(&mut vm, handle, 1).unwrap(),
        Value::from_f64(3.5)
    );
    assert_eq!(host.backend().sets.get(), 0);
    host.v8_exit(&mut vm).unwrap();
    let flushed = host.backend().flushed.borrow().clone().unwrap();
    assert_eq!(flushed, (2, vec![1.0, 3.5]));
}

#[test]
fn caches_forget_a_handle_when_its_object_is_freed() {
    let mut host = WindBridgeHost::new(FakeBackend {
        leaseable: true,
        ..FakeBackend::default()
    });
    let mut vm = Vm::new();
    let (method, field) = (vm.intern("method"), vm.intern("field"));
    let handle = HostHandle::new(4);
    vm.alloc_host_object(handle, false);

    host.backend().method_slot.set(8);
    host.host_get_prop(&mut vm, handle, Value::UNDEFINED, method)
        .unwrap();
    host.host_call_method(&mut vm, handle, Value::UNDEFINED, method, &[]);
    host.host_get_prop(&mut vm, handle, Value::UNDEFINED, method)
        .unwrap();
    host.host_own_keys(&mut vm, handle).unwrap();
    vm.collect_garbage(&mut host);

    // Another object now has the handle, with other methods and values.
    host.backend().method_slot.set(9);
    host.host_call_method(&mut vm, handle, Value::UNDEFINED, method, &[]);
    assert_eq!(*host.backend().called.borrow(), [8, 9]);
    host.host_own_keys(&mut vm, handle).unwrap();
    assert_eq!(host.backend().key_reads, 2);

    host.backend().method_slot.set(0);
    host.backend().value.set(1.0);
    host.host_get_prop(&mut vm, handle, Value::UNDEFINED, field)
        .unwrap();
    vm.alloc_host_object(handle, false);
    vm.collect_garbage(&mut host);
    host.backend().value.set(2.0);
    let read = host.host_get_prop(&mut vm, handle, Value::UNDEFINED, field);
    assert_eq!(read.unwrap(), Value::from_i32(2));
}

#[test]
fn a_cached_object_is_read_again_after_a_collection_freed_it() {
    let mut host = WindBridgeHost::new(FakeBackend {
        leaseable: true,
        reads_objects: true,
        ..FakeBackend::default()
    });
    let mut vm = Vm::new();
    let atom = vm.intern("data");
    let handle = HostHandle::new(6);
    let read = |vm: &mut Vm, host: &mut WindBridgeHost<FakeBackend>| {
        let value = host.host_get_prop(vm, handle, Value::UNDEFINED, atom);
        value.unwrap().as_object().unwrap()
    };
    let first = read(&mut vm, &mut host);
    assert_eq!(read(&mut vm, &mut host), first);
    assert_eq!(host.backend().gets.get(), 1);
    vm.collect_garbage(&mut host);
    assert!(!vm.heap.is_live(first));
    let second = read(&mut vm, &mut host);
    assert!(vm.heap.is_live(second));
    assert_eq!(host.backend().gets.get(), 2);
}

#[test]
fn a_write_reaches_the_host_before_its_object_is_freed() {
    let mut host = WindBridgeHost::new(FakeBackend {
        leaseable: true,
        snapshot: Rc::new(RefCell::new(Some(IndexSnapshot {
            kind: 2,
            values: vec![1.0, 2.0],
        }))),
        ..FakeBackend::default()
    });
    let mut vm = Vm::new();
    let atom = vm.intern("x");
    let handle = HostHandle::new(5);
    vm.alloc_host_object(handle, false);
    host.host_get_prop(&mut vm, handle, Value::UNDEFINED, atom)
        .unwrap();
    host.host_set_prop(&mut vm, handle, Value::UNDEFINED, atom, Value::from_i32(7))
        .unwrap();
    assert_eq!(host.backend().sets.get(), 1);
    assert_eq!(host.backend().value.get(), 7.0);

    vm.alloc_host_object(handle, false);
    host.host_get_elem(&mut vm, handle, 1).unwrap();
    host.host_set_elem(&mut vm, handle, 1, Value::from_f64(3.5))
        .unwrap();
    assert!(host.backend().flushed.borrow().is_none());
    vm.collect_garbage(&mut host);
    let flushed = host.backend().flushed.borrow().clone();
    assert_eq!(flushed, Some((2, vec![1.0, 3.5])));
}

#[test]
fn reused_caches_see_a_property_changed_while_parked() {
    let mut host = WindBridgeHost::new(FakeBackend {
        leaseable: true,
        ..FakeBackend::default()
    });
    let mut vm = Vm::new();
    let atom = vm.intern("x");
    let handle = HostHandle::new(6);
    host.backend().value.set(1.0);
    assert_eq!(
        host.host_get_prop(&mut vm, handle, Value::UNDEFINED, atom)
            .unwrap(),
        Value::from_i32(1)
    );
    host.v8_exit(&mut vm).unwrap();
    let caches = host.into_boxed_caches();

    let mut host = WindBridgeHost::with_boxed_caches(
        FakeBackend {
            leaseable: true,
            ..FakeBackend::default()
        },
        caches,
        &vm,
    );
    host.backend().value.set(2.0);
    assert_eq!(
        host.host_get_prop(&mut vm, handle, Value::UNDEFINED, atom)
            .unwrap(),
        Value::from_i32(2)
    );
    assert_eq!(host.backend().gets.get(), 1);
}

#[test]
fn leased_write_invalidates_a_cached_own_descriptor() {
    let mut host = WindBridgeHost::new(FakeBackend {
        leaseable: true,
        data_desc: true,
        ..FakeBackend::default()
    });
    let mut vm = Vm::new();
    let atom = vm.intern("x");
    let handle = HostHandle::new(1);
    let key = Value::from_string(vm.heap.alloc_latin1(b"x"));
    host.backend().value.set(1.0);
    let before = host
        .host_get_own_prop_desc(&mut vm, handle, key)
        .unwrap()
        .unwrap();
    assert_eq!(before.value.unwrap().as_i32(), Some(1));
    host.host_get_prop(&mut vm, handle, Value::UNDEFINED, atom)
        .unwrap();
    assert!(host
        .host_set_prop(&mut vm, handle, Value::UNDEFINED, atom, Value::from_i32(2))
        .unwrap());
    assert_eq!(host.backend().sets.get(), 1);
    let after = host
        .host_get_own_prop_desc(&mut vm, handle, key)
        .unwrap()
        .unwrap();
    assert_eq!(after.value.unwrap().as_i32(), Some(2));
    assert_eq!(host.backend().desc_reads, 2);
}

#[test]
fn dom_fast_get_requires_the_target_receiver() {
    let mut host = WindBridgeHost::new(FakeBackend {
        dom_fast: true,
        ..FakeBackend::default()
    });
    let mut vm = Vm::new();
    let atom = vm.intern("id");
    let handle = HostHandle::new(1);
    let target = vm.alloc_host_object(handle, false);
    let other = vm.alloc_host_object(HostHandle::new(2), false);
    let calls = host.backend().dom_fast_calls.clone();
    assert_eq!(
        host.host_get_prop(&mut vm, handle, target, atom).unwrap(),
        Value::from_i32(42)
    );
    assert_eq!(calls.get(), 1);
    host.host_get_prop(&mut vm, handle, other, atom).unwrap();
    assert_eq!(calls.get(), 1);
    host.host_get_prop(&mut vm, handle, Value::from_i32(7), atom)
        .unwrap();
    assert_eq!(calls.get(), 1);
    assert_eq!(host.backend().gets.get(), 2);
}

#[test]
fn host_instanceof_flushes_dirty_leases_first() {
    let mut host = WindBridgeHost::new(FakeBackend {
        leaseable: true,
        snapshot: Rc::new(RefCell::new(Some(IndexSnapshot {
            kind: 2,
            values: vec![1.0, 2.0],
        }))),
        ..FakeBackend::default()
    });
    let mut vm = Vm::new();
    let handle = HostHandle::new(1);
    host.host_get_elem(&mut vm, handle, 1).unwrap();
    host.host_set_elem(&mut vm, handle, 1, Value::from_f64(9.0))
        .unwrap();
    assert!(host.backend().flushed.borrow().is_none());
    assert!(host
        .host_instanceof(&mut vm, Value::from_i32(1), handle)
        .is_none());
    let flushed = host.backend().flushed.borrow().clone();
    assert_eq!(flushed, Some((2, vec![1.0, 9.0])));
}

#[test]
fn leased_property_write_invokes_host_set_and_respects_rejection() {
    let mut host = WindBridgeHost::new(FakeBackend {
        leaseable: true,
        set_returns: Some(false),
        ..FakeBackend::default()
    });
    let mut vm = Vm::new();
    let atom = vm.intern("x");
    let handle = HostHandle::new(1);
    let target = vm.alloc_host_object(handle, false);
    host.backend().value.set(1.0);
    host.host_get_prop(&mut vm, handle, Value::UNDEFINED, atom)
        .unwrap();
    host.host_get_prop(&mut vm, handle, Value::UNDEFINED, atom)
        .unwrap();
    assert_eq!(host.backend().gets.get(), 1);
    let sloppy = set_property(&mut vm, &mut host, target, atom, Value::from_i32(9), false);
    assert!(!sloppy.unwrap());
    assert_eq!(host.backend().sets.get(), 1);
    let strict = set_property(&mut vm, &mut host, target, atom, Value::from_i32(9), true);
    assert_eq!(strict.unwrap_err().kind, ErrorKind::TypeError);
    assert_eq!(host.backend().sets.get(), 2);
    let read = host
        .host_get_prop(&mut vm, handle, Value::UNDEFINED, atom)
        .unwrap();
    assert_eq!(read, Value::from_i32(1));
    assert_eq!(host.backend().gets.get(), 2);
}

#[test]
fn leased_property_write_propagates_host_error_immediately() {
    let mut host = WindBridgeHost::new(FakeBackend {
        leaseable: true,
        ..FakeBackend::default()
    });
    let mut vm = Vm::new();
    let atom = vm.intern("x");
    let handle = HostHandle::new(1);
    let target = vm.alloc_host_object(handle, false);
    host.backend().value.set(1.0);
    host.host_get_prop(&mut vm, handle, Value::UNDEFINED, atom)
        .unwrap();
    assert_eq!(host.backend().gets.get(), 1);
    host.backend()
        .set_error
        .borrow_mut()
        .replace(JsError::new(ErrorKind::RangeError, "setter failed"));
    let sloppy = set_property(&mut vm, &mut host, target, atom, Value::from_i32(9), false);
    let error = sloppy.unwrap_err();
    assert_eq!(error.kind, ErrorKind::RangeError);
    assert_eq!(error.message.as_str(), "setter failed");
    assert_eq!(host.backend().sets.get(), 1);
    let strict = set_property(&mut vm, &mut host, target, atom, Value::from_i32(9), true);
    let error = strict.unwrap_err();
    assert_eq!(error.kind, ErrorKind::RangeError);
    assert_eq!(error.message.as_str(), "setter failed");
    assert_eq!(host.backend().sets.get(), 2);
    host.v8_exit(&mut vm).unwrap();
    let read = host
        .host_get_prop(&mut vm, handle, Value::UNDEFINED, atom)
        .unwrap();
    assert_eq!(read, Value::from_i32(1));
    assert_eq!(host.backend().gets.get(), 2);
}

#[test]
fn read_only_leased_property_still_invokes_host_set() {
    let mut host = WindBridgeHost::new(FakeBackend {
        leaseable: true,
        read_only: true,
        ..FakeBackend::default()
    });
    let mut vm = Vm::new();
    let atom = vm.intern("x");
    let handle = HostHandle::new(1);
    host.backend().value.set(1.0);
    host.host_get_prop(&mut vm, handle, Value::UNDEFINED, atom)
        .unwrap();
    assert_eq!(host.backend().gets.get(), 1);
    host.backend()
        .set_error
        .borrow_mut()
        .replace(JsError::new(ErrorKind::RangeError, "trap error"));
    let error = host
        .host_set_prop(&mut vm, handle, Value::UNDEFINED, atom, Value::from_i32(2))
        .unwrap_err();
    assert_eq!(host.backend().sets.get(), 1);
    assert_eq!(error.kind, ErrorKind::RangeError);
}

#[test]
fn host_set_prop_forwards_receiver_on_all_key_paths() {
    let mut host = WindBridgeHost::new(FakeBackend::default());
    let mut vm = Vm::new();
    let handle = HostHandle::new(1);
    let recv = vm.alloc_plain_object(wind::heap::SlabClass::Class0, wind::ShapeId::EMPTY);
    let last = host.backend().last_set_recv.clone();
    let key = vm.intern("a");
    last.set(Value::UNDEFINED);
    host.host_set_prop(&mut vm, handle, recv, key, Value::from_i32(1))
        .unwrap();
    assert_eq!(last.get(), recv);
    let symbol = vm.heap.alloc_symbol(None, false);
    let atom = Atom::from_symbol(symbol);
    last.set(Value::UNDEFINED);
    host.host_set_prop(&mut vm, handle, recv, atom, Value::from_i32(2))
        .unwrap();
    assert_eq!(last.get(), recv);
    host.backend_mut().intern_none = true;
    let uninternable = vm.intern("uninternable");
    last.set(Value::UNDEFINED);
    host.host_set_prop(&mut vm, handle, recv, uninternable, Value::from_i32(3))
        .unwrap();
    assert_eq!(last.get(), recv);
}

type TestHost = WindBridgeHost<FakeBackend>;

fn host_with_nested(collect: bool) -> TestHost {
    let nested = Rc::new(RefCell::new(WindBridgeHost::new(FakeBackend::default())));
    WindBridgeHost::new(FakeBackend {
        leaseable: true,
        nested_host: Some(nested),
        nested_collect: collect,
        ..FakeBackend::default()
    })
}

fn assert_read(h: &mut TestHost, v: &mut Vm, handle: HostHandle, atom: Atom, want: i32) {
    let value = h.host_get_prop(v, handle, Value::UNDEFINED, atom).unwrap();
    assert_eq!(value, Value::from_i32(want));
}

#[test]
fn external_sweep_advances_the_epoch_and_drops_index_leases() {
    let snapshot = IndexSnapshot {
        kind: 2,
        values: vec![1.0, 2.0],
    };
    let mut host = WindBridgeHost::new(FakeBackend {
        snapshot: Rc::new(RefCell::new(Some(snapshot))),
        ..FakeBackend::default()
    });
    let mut vm = Vm::new();
    let handle = HostHandle::new(3);
    let read = |h: &mut TestHost, vm: &mut Vm| h.host_get_elem(vm, handle, 1).unwrap();
    assert_eq!(read(&mut host, &mut vm), Value::from_i32(2));
    assert!(host.caches.index_leases.get(handle.raw()).is_some());
    let before = host.caches.epoch;
    host.on_external_object_swept(handle);
    assert_ne!(host.caches.epoch, before);
    assert!(host.caches.index_leases.get(handle.raw()).is_none());
    assert_eq!(read(&mut host, &mut vm), Value::from_i32(2));
    assert_eq!(host.backend().index_snaps.get(), 2);
}

#[test]
fn outer_host_drops_leases_after_a_nested_host_collects() {
    let mut host = host_with_nested(true);
    let mut vm = Vm::new();
    let atom = vm.intern("x");
    let handle = HostHandle::new(5);
    host.backend().value.set(1.0);
    assert_read(&mut host, &mut vm, handle, atom, 1);
    assert_eq!(host.backend().gets.get(), 1);
    host.backend().value.set(2.0);
    host.host_own_keys(&mut vm, handle).unwrap();
    assert_read(&mut host, &mut vm, handle, atom, 2);
    assert_eq!(host.backend().gets.get(), 2);
}

#[test]
fn outer_host_keeps_leases_after_nested_work_without_a_collection() {
    let mut host = host_with_nested(false);
    let mut vm = Vm::new();
    let atom = vm.intern("x");
    let handle = HostHandle::new(5);
    host.backend().value.set(1.0);
    assert_read(&mut host, &mut vm, handle, atom, 1);
    host.host_own_keys(&mut vm, handle).unwrap();
    assert_read(&mut host, &mut vm, handle, atom, 1);
    assert_eq!(host.backend().gets.get(), 1);
}

#[test]
fn spare_caches_drop_leases_after_a_collection() {
    let mut host = WindBridgeHost::new(FakeBackend {
        leaseable: true,
        ..FakeBackend::default()
    });
    let mut vm = Vm::new();
    let atom = vm.intern("x");
    let handle = HostHandle::new(6);
    host.backend().value.set(1.0);
    assert_read(&mut host, &mut vm, handle, atom, 1);
    let caches = host.into_boxed_caches();
    let mut other = WindBridgeHost::new(FakeBackend::default());
    vm.collect_garbage(&mut other);
    let mut host = WindBridgeHost::with_boxed_caches(FakeBackend::default(), caches, &vm);
    host.backend().value.set(2.0);
    assert_read(&mut host, &mut vm, handle, atom, 2);
    assert_eq!(host.backend().gets.get(), 1);
}
