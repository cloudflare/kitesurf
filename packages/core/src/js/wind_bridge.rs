// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wind host bridge over Kitesurf's V8 page-isolate callbacks.
//! Host handles are V8 mirror slots; key ids intern atoms once, then
//! property reads and writes lease through `lease_table` without a V8 crossing.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use wind::atom::Atom;
use wind::error::{ErrorKind, JsError};
use wind::heap::{FLAG_CALLABLE, ObjectKind};
use wind::host::{HostHandle, HostHooks, PropDesc};
use wind::value::{ObjectId, StringId, Value};
use wind::vm::Vm;

use crate::js::lease_table::{
    LeaseVal, PROP_FLAG_CONFIGURABLE, PROP_FLAG_ENUMERABLE, PROP_FLAG_WRITABLE, PropLeaseTable,
    LV_FALSE, LV_NULL, LV_NUM, LV_OBJ, LV_TRUE, LV_UNDEF, LV_V8_FN,
};

/// Lease eligibility metadata returned by a V8 property read.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct HostPropInfo {
    /// Data property is writable.
    pub writable: bool,
    /// Property enumerable bit.
    pub enumerable: bool,
    /// Property configurable bit.
    pub configurable: bool,
    /// Own plain data property safe to lease in the bridge.
    pub leaseable: bool,
    /// Value is a V8 function; `fn_slot` carries its mirror slot.
    pub is_fn: bool,
    /// V8 mirror slot for a function value.
    pub fn_slot: u32,
    /// The read could have executed V8 code, so leases must be dropped.
    pub ran_js: bool,
}

/// Numeric element snapshot backing a host index lease.
#[derive(Clone, Debug)]
pub struct IndexSnapshot {
    /// Element kind: 1 generic/Array, 2 Float32, 3 Uint8.
    pub kind: u8,
    /// Snapshot element values.
    pub values: Vec<f64>,
}

/// V8 host callbacks mapped one-to-one to Kitesurf's `__ks_v8_*` imports.
/// Backends own V8 value conversion and host-object caching; the bridge owns
/// key interning, lease records, writeback, and HostHooks routing.
pub trait V8HostCallbacks {
    /// Registers a property key string under `key_id` in the V8 key table.
    fn key_set(&mut self, key_id: u32, key: &str);
    /// Interns V8 UTF-16 code units into a wind string value.
    fn intern_string(&mut self, vm: &mut Vm, units: &[u16]) -> Value;
    /// Returns a wind string's UTF-16 code units.
    fn string_units(&self, vm: &Vm, id: StringId) -> Vec<u16>;
    /// Returns the cached wind host callable for a V8 function slot.
    fn host_fn_value(&mut self, vm: &mut Vm, slot: u32) -> Value;
    /// Reads a named V8 property with lease metadata.
    fn get_prop(
        &mut self,
        vm: &mut Vm,
        slot: u32,
        key_id: u32,
    ) -> Result<(Value, HostPropInfo), JsError>;
    /// Reads a V8 property with a runtime key value and no lease.
    fn get_prop_value(&mut self, vm: &mut Vm, slot: u32, key: Value) -> Result<Value, JsError>;
    /// Writes a named V8 property.
    fn set_prop(
        &mut self,
        vm: &mut Vm,
        slot: u32,
        key_id: u32,
        value: Value,
    ) -> Result<bool, JsError>;
    /// Reads a V8 indexed element.
    fn get_elem(&mut self, vm: &mut Vm, slot: u32, idx: u32) -> Result<Value, JsError>;
    /// Writes a V8 indexed element.
    fn set_elem(&mut self, vm: &mut Vm, slot: u32, idx: u32, value: Value)
    -> Result<bool, JsError>;
    /// Calls a V8 function slot with `this` and arguments.
    fn call(
        &mut self,
        vm: &mut Vm,
        fn_slot: u32,
        this: Value,
        args: &[Value],
    ) -> Result<Value, JsError>;
    /// Constructs a V8 constructor slot.
    fn construct(&mut self, vm: &mut Vm, ctor_slot: u32, args: &[Value]) -> Result<Value, JsError>;
    /// Tests `key in v8_object` with a runtime key value.
    fn has_key(&mut self, vm: &mut Vm, slot: u32, key: Value) -> Result<bool, JsError>;
    /// Deletes a runtime key from a V8 object.
    fn delete_key(&mut self, vm: &mut Vm, slot: u32, key: Value) -> Result<bool, JsError>;
    /// Enumerates own enumerable string keys of a V8 object.
    fn own_keys(&mut self, vm: &mut Vm, slot: u32) -> Result<Vec<Value>, JsError>;
    /// Reads an own property descriptor from a V8 object.
    fn get_own_desc(
        &mut self,
        vm: &mut Vm,
        slot: u32,
        key: Value,
    ) -> Result<Option<PropDesc>, JsError>;
    /// Defines an own property on a V8 object.
    fn define_own(
        &mut self,
        vm: &mut Vm,
        slot: u32,
        key: Value,
        desc: PropDesc,
    ) -> Result<bool, JsError>;
    /// Reads the V8 object's prototype mirror slot.
    fn get_proto(&mut self, vm: &mut Vm, slot: u32) -> Result<Option<ObjectId>, JsError>;
    /// Sets the V8 object's prototype mirror slot.
    fn set_proto(
        &mut self,
        vm: &mut Vm,
        slot: u32,
        proto: Option<ObjectId>,
    ) -> Result<bool, JsError>;
    /// Reports whether the V8 object is extensible.
    fn is_extensible(&mut self, vm: &mut Vm, slot: u32) -> Result<bool, JsError>;
    /// Snapshots numeric V8 elements, or `None` when not leaseable.
    fn index_snapshot(&mut self, _vm: &mut Vm, _slot: u32) -> Option<IndexSnapshot> {
        None
    }
    /// Writes dirty element lease values back to V8.
    fn index_flush(
        &mut self,
        _vm: &mut Vm,
        _slot: u32,
        _kind: u8,
        _values: &[f64],
    ) -> Result<(), JsError> {
        Ok(())
    }
    /// Forgets a swept host mirror slot.
    fn on_swept(&mut self, _slot: u32) {}
    /// Optional branded DOM fast-path read wired by the core integration.
    fn dom_fast_get(&mut self, _vm: &mut Vm, _slot: u32, _key_id: u32) -> Option<Value> {
        None
    }
}

struct IndexLease {
    kind: u8,
    values: Vec<f64>,
    dirty: bool,
}

const INDEX_LEASE_MAX: usize = 512;

fn number_of(value: Value) -> Option<f64> {
    if let Some(int) = value.as_i32() {
        return Some(f64::from(int));
    }
    if value.is_f64() {
        return Some(value.as_f64_unchecked());
    }
    None
}

fn normalize_element(kind: u8, num: f64) -> f64 {
    match kind {
        2 => f64::from(num as f32),
        3 => {
            if num.is_nan() {
                0.0
            } else {
                let rem = num.trunc() % 256.0;
                if rem < 0.0 { rem + 256.0 } else { rem }
            }
        }
        _ => num,
    }
}

fn type_error(message: &str) -> JsError {
    JsError::new(ErrorKind::TypeError, message)
}

fn lease_flags(info: HostPropInfo) -> u8 {
    let mut flags = 0u8;
    if info.writable {
        flags |= PROP_FLAG_WRITABLE;
    }
    if info.enumerable {
        flags |= PROP_FLAG_ENUMERABLE;
    }
    if info.configurable {
        flags |= PROP_FLAG_CONFIGURABLE;
    }
    flags
}

/// Host bridge holding V8 key ids and the property lease table.
pub struct WindBridgeHost<B: V8HostCallbacks> {
    backend: B,
    leases: PropLeaseTable,
    epoch: Cell<u32>,
    key_ids: RefCell<Vec<u32>>,
    next_key_id: Cell<u32>,
    index_leases: HashMap<u32, IndexLease>,
    index_backoff: HashMap<u32, u32>,
}

impl<B: V8HostCallbacks> WindBridgeHost<B> {
    /// Builds a bridge over `backend`.
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            leases: PropLeaseTable::new(),
            epoch: Cell::new(1),
            key_ids: RefCell::new(Vec::new()),
            next_key_id: Cell::new(1),
            index_leases: HashMap::new(),
            index_backoff: HashMap::new(),
        }
    }

    /// Returns the backend for host-side conversion or test inspection.
    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// Returns the backend mutably for host-side conversion.
    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    /// Invalidates leases and flushes dirty writes when V8 code may have run.
    pub fn v8_entry(&mut self, vm: &mut Vm) -> Result<(), JsError> {
        self.flush_dirty_leases(vm)?;
        self.invalidate_leases();
        Ok(())
    }

    /// Flushes dirty wind-to-V8 property writes before returning to V8.
    pub fn v8_exit(&mut self, vm: &mut Vm) -> Result<(), JsError> {
        self.flush_dirty_leases(vm)?;
        self.invalidate_leases();
        Ok(())
    }

    /// Returns the interned V8 key id for `atom`, registering it once.
    fn key_id_for(&mut self, vm: &Vm, atom: Atom) -> Option<u32> {
        if atom.is_symbol() {
            return None;
        }
        let raw = atom.as_u32() as usize;
        {
            let ids = self.key_ids.borrow();
            if let Some(&id) = ids.get(raw) {
                if id != 0 {
                    return Some(id);
                }
            }
        }
        let text = vm.atoms.resolve(atom)?.to_owned();
        let id = self.next_key_id.get();
        self.next_key_id.set(id.wrapping_add(1).max(1));
        self.backend.key_set(id, &text);
        let mut ids = self.key_ids.borrow_mut();
        if ids.len() <= raw {
            ids.resize(raw + 1, 0);
        }
        ids[raw] = id;
        Some(id)
    }

    fn lease_val_from(&mut self, value: Value, info: HostPropInfo) -> Option<LeaseVal> {
        if let Some(int) = value.as_i32() {
            return Some(LeaseVal {
                tag: LV_NUM,
                aux: 0,
                bits: f64::from(int).to_bits(),
            });
        }
        if value.is_f64() {
            return Some(LeaseVal {
                tag: LV_NUM,
                aux: 0,
                bits: value.as_f64_unchecked().to_bits(),
            });
        }
        if let Some(flag) = value.as_bool() {
            return Some(LeaseVal {
                tag: if flag { LV_TRUE } else { LV_FALSE },
                aux: 0,
                bits: 0,
            });
        }
        if value.is_undefined() {
            return Some(LeaseVal {
                tag: LV_UNDEF,
                aux: 0,
                bits: 0,
            });
        }
        if value.is_null() {
            return Some(LeaseVal {
                tag: LV_NULL,
                aux: 0,
                bits: 0,
            });
        }
        if info.is_fn && info.fn_slot != 0 {
            return Some(LeaseVal {
                tag: LV_V8_FN,
                aux: 0,
                bits: u64::from(info.fn_slot),
            });
        }
        if value.is_object() || value.as_string().is_some() {
            return Some(LeaseVal {
                tag: LV_OBJ,
                aux: 0,
                bits: value.to_bits(),
            });
        }
        None
    }

    fn lease_val_to_wind(&mut self, vm: &mut Vm, val: LeaseVal) -> Option<Value> {
        match val.tag {
            LV_UNDEF => Some(Value::UNDEFINED),
            LV_NULL => Some(Value::NULL),
            LV_TRUE => Some(Value::TRUE),
            LV_FALSE => Some(Value::FALSE),
            LV_NUM => Some(Value::from_number(f64::from_bits(val.bits))),
            LV_OBJ => Some(Value::from_bits(val.bits)),
            LV_V8_FN => Some(self.backend.host_fn_value(vm, val.bits as u32)),
            _ => None,
        }
    }

    fn flush_dirty_leases(&mut self, vm: &mut Vm) -> Result<(), JsError> {
        let dirty = self.leases.take_dirty();
        for (slot, key_id, val) in dirty {
            let Some(value) = self.lease_val_to_wind(vm, val) else {
                continue;
            };
            self.backend.set_prop(vm, slot, key_id, value)?;
        }
        let dirty_index: Vec<u32> = self
            .index_leases
            .iter()
            .filter(|(_, lease)| lease.dirty)
            .map(|(slot, _)| *slot)
            .collect();
        for slot in dirty_index {
            let Some(lease) = self.index_leases.get_mut(&slot) else {
                continue;
            };
            let kind = lease.kind;
            let values = lease.values.clone();
            lease.dirty = false;
            self.backend.index_flush(vm, slot, kind, &values)?;
        }
        Ok(())
    }

    fn invalidate_leases(&mut self) {
        self.leases.clear_recorded();
        self.index_leases.clear();
        let next = self.epoch.get().wrapping_add(1);
        self.epoch.set(if next == 0 { 1 } else { next });
    }

    fn seed_index_lease(&mut self, vm: &mut Vm, slot: u32) -> Result<bool, JsError> {
        if let Some(skip) = self.index_backoff.get_mut(&slot)
            && *skip > 0
        {
            *skip -= 1;
            return Ok(false);
        }
        if let Some(snapshot) = self.backend.index_snapshot(vm, slot) {
            let values = snapshot.values;
            if values.is_empty() || values.len() > INDEX_LEASE_MAX {
                self.index_backoff.insert(slot, 64);
                return Ok(false);
            }
            self.index_backoff.remove(&slot);
            self.index_leases.insert(
                slot,
                IndexLease {
                    kind: snapshot.kind,
                    values,
                    dirty: false,
                },
            );
            return Ok(true);
        }
        self.index_backoff.insert(slot, 64);
        Ok(false)
    }

    fn finish_v8<T>(&mut self, result: Result<T, JsError>) -> Result<T, JsError> {
        self.invalidate_leases();
        result
    }

    /// Reads a host property without leasing; used for runtime keys.
    fn dynamic_get(
        &mut self,
        vm: &mut Vm,
        handle: HostHandle,
        key: Value,
    ) -> Result<Value, JsError> {
        self.flush_dirty_leases(vm)?;
        let result = self.backend.get_prop_value(vm, handle.raw(), key);
        self.finish_v8(result)
    }
}

impl<B: V8HostCallbacks> HostHooks<Vm> for WindBridgeHost<B> {
    fn host_get_prop(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        _recv: Value,
        key: Atom,
    ) -> Result<Value, JsError> {
        let Some(key_id) = self.key_id_for(vm, key) else {
            return Ok(Value::UNDEFINED);
        };
        let slot = h.raw();
        if let Some(fast) = self.backend.dom_fast_get(vm, slot, key_id) {
            return Ok(fast);
        }
        let epoch = self.epoch.get();
        if let Some(hit) = self.leases.lookup(slot, key_id, epoch) {
            if let Some(value) = self.lease_val_to_wind(vm, hit.val) {
                return Ok(value);
            }
            self.leases.remove(slot, key_id, epoch);
        }
        self.flush_dirty_leases(vm)?;
        let result = self.backend.get_prop(vm, slot, key_id);
        let (value, info) = result?;
        if info.ran_js {
            self.invalidate_leases();
        }
        if info.leaseable && !info.ran_js {
            if let Some(val) = self.lease_val_from(value, info) {
                let flags = lease_flags(info);
                self.leases
                    .record(slot, key_id, flags, val, self.epoch.get(), 0, 0, slot);
            }
        }
        Ok(value)
    }

    fn host_set_prop(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        _recv: Value,
        key: Atom,
        val: Value,
    ) -> Result<bool, JsError> {
        let Some(key_id) = self.key_id_for(vm, key) else {
            return Ok(false);
        };
        let slot = h.raw();
        if let Some(lease) = self.lease_val_from(val, HostPropInfo::default()) {
            let epoch = self.epoch.get();
            match self
                .leases
                .try_set_scalar(slot, key_id, lease, epoch, || false)
            {
                Some(0) => return Ok(false),
                Some(1) => return Ok(true),
                _ => {}
            }
        }
        self.flush_dirty_leases(vm)?;
        let result = self.backend.set_prop(vm, slot, key_id, val);
        self.finish_v8(result)
    }

    fn host_get_elem(&mut self, vm: &mut Vm, h: HostHandle, idx: u32) -> Result<Value, JsError> {
        let slot = h.raw();
        if let Some(lease) = self.index_leases.get(&slot) {
            if let Some(&value) = lease.values.get(idx as usize) {
                return Ok(Value::from_number(value));
            }
        }
        self.flush_dirty_leases(vm)?;
        if self.seed_index_lease(vm, slot)? {
            if let Some(lease) = self.index_leases.get(&slot)
                && let Some(&value) = lease.values.get(idx as usize)
            {
                return Ok(Value::from_number(value));
            }
            return Ok(Value::UNDEFINED);
        }
        let result = self.backend.get_elem(vm, slot, idx);
        self.finish_v8(result)
    }

    fn host_set_elem(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        idx: u32,
        val: Value,
    ) -> Result<bool, JsError> {
        let slot = h.raw();
        let index = idx as usize;
        if let Some(lease) = self.index_leases.get_mut(&slot)
            && index < lease.values.len()
            && let Some(num) = number_of(val)
        {
            lease.values[index] = normalize_element(lease.kind, num);
            lease.dirty = true;
            return Ok(true);
        }
        self.index_leases.remove(&slot);
        self.flush_dirty_leases(vm)?;
        if self.seed_index_lease(vm, slot)? {
            if let Some(num) = number_of(val)
                && let Some(lease) = self.index_leases.get_mut(&slot)
                && index < lease.values.len()
            {
                lease.values[index] = normalize_element(lease.kind, num);
                lease.dirty = true;
                return Ok(true);
            }
            self.index_leases.remove(&slot);
        }
        let result = self.backend.set_elem(vm, slot, idx, val);
        self.finish_v8(result)
    }

    fn host_call(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        this: Value,
        args: &[Value],
    ) -> Result<Value, JsError> {
        self.flush_dirty_leases(vm)?;
        let result = self.backend.call(vm, h.raw(), this, args);
        self.finish_v8(result)
    }

    fn host_construct(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        _new_target: Value,
        args: &[Value],
    ) -> Result<Value, JsError> {
        self.flush_dirty_leases(vm)?;
        let result = self.backend.construct(vm, h.raw(), args);
        self.finish_v8(result)
    }

    fn host_get_prop_dynamic(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        _recv: Value,
        key: Value,
    ) -> Result<Value, JsError> {
        self.dynamic_get(vm, h, key)
    }

    fn host_has_prop(&mut self, vm: &mut Vm, h: HostHandle, key: Value) -> Result<bool, JsError> {
        self.flush_dirty_leases(vm)?;
        let result = self.backend.has_key(vm, h.raw(), key);
        self.finish_v8(result)
    }

    fn host_delete_prop(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        key: Value,
    ) -> Result<bool, JsError> {
        self.flush_dirty_leases(vm)?;
        let result = self.backend.delete_key(vm, h.raw(), key);
        self.finish_v8(result)
    }

    fn host_own_keys(&mut self, vm: &mut Vm, h: HostHandle) -> Result<Vec<Value>, JsError> {
        self.flush_dirty_leases(vm)?;
        let result = self.backend.own_keys(vm, h.raw());
        self.finish_v8(result)
    }

    fn host_get_own_prop_desc(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        key: Value,
    ) -> Result<Option<PropDesc>, JsError> {
        self.flush_dirty_leases(vm)?;
        let result = self.backend.get_own_desc(vm, h.raw(), key);
        self.finish_v8(result)
    }

    fn host_define_own_prop(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        key: Value,
        desc: PropDesc,
    ) -> Result<bool, JsError> {
        self.flush_dirty_leases(vm)?;
        let result = self.backend.define_own(vm, h.raw(), key, desc);
        self.finish_v8(result)
    }

    fn host_get_proto(&mut self, vm: &mut Vm, h: HostHandle) -> Result<Option<ObjectId>, JsError> {
        self.flush_dirty_leases(vm)?;
        let result = self.backend.get_proto(vm, h.raw());
        self.finish_v8(result)
    }

    fn host_set_proto(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        proto: Option<ObjectId>,
    ) -> Result<bool, JsError> {
        self.flush_dirty_leases(vm)?;
        let result = self.backend.set_proto(vm, h.raw(), proto);
        self.finish_v8(result)
    }

    fn host_is_extensible(&mut self, vm: &mut Vm, h: HostHandle) -> Result<bool, JsError> {
        self.flush_dirty_leases(vm)?;
        let result = self.backend.is_extensible(vm, h.raw());
        self.finish_v8(result)
    }

    fn on_host_object_swept(&mut self, h: HostHandle) {
        self.index_leases.remove(&h.raw());
        self.index_backoff.remove(&h.raw());
        self.backend.on_swept(h.raw());
    }
}

impl<B: V8HostCallbacks> WindBridgeHost<B> {
    /// Calls a V8 host function directly, matching Kitesurf's call_host_fn.
    pub fn call_host_fn(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        this: Value,
        args: &[Value],
    ) -> Result<Value, JsError> {
        self.host_call(vm, h, this, args)
    }

    /// Reads a key and calls a host method, matching Kitesurf's method helper.
    pub fn call_host_method(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        key: Atom,
        this: Value,
        args: &[Value],
    ) -> Result<Value, JsError> {
        let callee = self.host_get_prop(vm, h, this, key)?;
        let Some(id) = callee.as_object() else {
            return Err(type_error("host property is not callable"));
        };
        let header = vm.heap.header(id);
        if header.kind != ObjectKind::Host || header.flags & FLAG_CALLABLE == 0 {
            return Err(type_error("host property is not callable"));
        }
        self.host_call(vm, header.host_handle(), this, args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[derive(Clone, Default)]
    struct FakeBackend {
        gets: Rc<Cell<u32>>,
        sets: Rc<Cell<u32>>,
        value: Rc<Cell<f64>>,
        leaseable: bool,
        ran_js: bool,
        snapshot: Rc<RefCell<Option<IndexSnapshot>>>,
        index_snaps: Rc<Cell<u32>>,
        flushed: Rc<RefCell<Option<(u8, Vec<f64>)>>>,
    }

    impl V8HostCallbacks for FakeBackend {
        fn key_set(&mut self, _key_id: u32, _key: &str) {}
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
            _vm: &mut Vm,
            _slot: u32,
            _key_id: u32,
        ) -> Result<(Value, HostPropInfo), JsError> {
            self.gets.set(self.gets.get() + 1);
            let info = HostPropInfo {
                writable: true,
                enumerable: true,
                configurable: true,
                leaseable: self.leaseable,
                is_fn: false,
                fn_slot: 0,
                ran_js: self.ran_js,
            };
            Ok((Value::from_number(self.value.get()), info))
        }
        fn get_prop_value(
            &mut self,
            _vm: &mut Vm,
            _slot: u32,
            _key: Value,
        ) -> Result<Value, JsError> {
            Ok(Value::from_number(self.value.get()))
        }
        fn set_prop(
            &mut self,
            _vm: &mut Vm,
            _slot: u32,
            _key_id: u32,
            value: Value,
        ) -> Result<bool, JsError> {
            self.sets.set(self.sets.get() + 1);
            self.value.set(number_of(value).unwrap_or(0.0));
            Ok(true)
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
            _slot: u32,
            _this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            Ok(Value::UNDEFINED)
        }
        fn construct(
            &mut self,
            _vm: &mut Vm,
            _slot: u32,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            Ok(Value::UNDEFINED)
        }
        fn has_key(&mut self, _vm: &mut Vm, _slot: u32, _key: Value) -> Result<bool, JsError> {
            Ok(false)
        }
        fn delete_key(&mut self, _vm: &mut Vm, _slot: u32, _key: Value) -> Result<bool, JsError> {
            Ok(false)
        }
        fn own_keys(&mut self, _vm: &mut Vm, _slot: u32) -> Result<Vec<Value>, JsError> {
            Ok(Vec::new())
        }
        fn get_own_desc(
            &mut self,
            _vm: &mut Vm,
            _slot: u32,
            _key: Value,
        ) -> Result<Option<PropDesc>, JsError> {
            Ok(None)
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
    }

    #[test]
    fn leased_read_and_write_flush_once_at_v8_exit() {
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
        assert!(
            host.host_set_prop(&mut vm, handle, Value::UNDEFINED, atom, Value::from_i32(7))
                .unwrap()
        );
        assert_eq!(host.backend().sets.get(), 0);
        let third = host
            .host_get_prop(&mut vm, handle, Value::UNDEFINED, atom)
            .unwrap();
        assert_eq!(third, Value::from_i32(7));
        host.v8_exit(&mut vm).unwrap();
        assert_eq!(host.backend().sets.get(), 1);
        assert_eq!(host.backend().value.get(), 7.0);
        let fourth = host
            .host_get_prop(&mut vm, handle, Value::UNDEFINED, atom)
            .unwrap();
        assert_eq!(fourth, Value::from_i32(7));
        assert_eq!(host.backend().gets.get(), 2);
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
        assert!(
            host.host_set_elem(&mut vm, handle, 1, Value::from_f64(3.5))
                .unwrap()
        );
        assert_eq!(
            host.host_get_elem(&mut vm, handle, 1).unwrap(),
            Value::from_f64(3.5)
        );
        assert_eq!(host.backend().sets.get(), 0);
        host.v8_exit(&mut vm).unwrap();
        let flushed = host.backend().flushed.borrow().clone().unwrap();
        assert_eq!(flushed, (2, vec![1.0, 3.5]));
    }
}
