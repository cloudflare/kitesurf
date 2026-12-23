// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wind host bridge over Kitesurf's V8 page-isolate callbacks.
//! Host handles are V8 mirror slots; key ids intern atoms once, then
//! property reads and writes lease through `lease_table` without a V8 crossing.
#![allow(dead_code)]

use std::collections::HashMap;

use wind::atom::Atom;
use wind::builtins::promise::Job;
use wind::error::{ErrorKind, JsError};
use wind::host::{HostHandle, HostHooks, MethodCall, PropDesc, RejectionOp};
use wind::value::{ObjectId, StringId, Value};
use wind::vm::Vm;

#[path = "wind_bridge/strings.rs"]
pub mod strings;
#[path = "wind_bridge/dom_fast.rs"]
pub mod dom_fast;
#[cfg(test)]
#[path = "wind_bridge/tests.rs"]
mod tests;

use dom_fast::{DomFast, HasCache, IndexLease, IndexLeases, OwnDescCache, OwnKeysCache};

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
    pub kind: u8,
    pub values: Vec<f64>,
}

/// Own enumerable keys from a V8 host object, with a ran-JS flag.
pub struct HostOwnKeys {
    pub keys: Vec<Value>,
    pub ran_js: bool,
}

/// Own property descriptor from a V8 host object, with a ran-JS flag.
pub struct HostOwnDesc {
    pub desc: Option<PropDesc>,
    pub ran_js: bool,
}
/// V8 host callbacks mapped one-to-one to Kitesurf's `__ks_v8_*` imports.
/// Backends own V8 value conversion and host-object caching; the bridge owns
/// key interning, lease records, writeback, and HostHooks routing.
pub trait V8HostCallbacks {
    /// Interns a property key string and returns its stable bridge id.
    fn intern_key(&mut self, key: &str) -> u32;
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
        recv: Value,
        key_id: u32,
    ) -> Result<(Value, HostPropInfo), JsError>;
    /// Reads a V8 property with a runtime key value and no lease.
    fn get_prop_value(
        &mut self,
        vm: &mut Vm,
        slot: u32,
        recv: Value,
        key: Value,
    ) -> Result<Value, JsError>;
    /// Writes a named V8 property.
    fn set_prop(
        &mut self,
        vm: &mut Vm,
        slot: u32,
        key_id: u32,
        value: Value,
    ) -> Result<bool, JsError>;
    /// Writes a V8 property with a runtime key value.
    fn set_prop_value(
        &mut self,
        vm: &mut Vm,
        slot: u32,
        key: Value,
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
    /// Calls V8's own `class.prototype[key]` on a V8 object, so that a Wind built-in method
    /// works on it; `None` means V8 has no such method.
    fn call_builtin(
        &mut self,
        _vm: &mut Vm,
        _class: &str,
        _key: &str,
        _this: Value,
        _args: &[Value],
    ) -> Option<Result<Value, JsError>> {
        None
    }
    /// Constructs a V8 constructor slot.
    fn construct(
        &mut self,
        vm: &mut Vm,
        ctor_slot: u32,
        args: &[Value],
        new_target: Value,
    ) -> Result<Value, JsError>;
    /// Tests `key in v8_object` with a runtime key value.
    fn has_key(&mut self, vm: &mut Vm, slot: u32, key: Value) -> Result<bool, JsError>;
    /// Tells if a look-up of a key can run a trap of the page, in the object or in what it
    /// inherits.
    fn has_runs_traps(&mut self, _slot: u32) -> bool {
        false
    }
    /// Deletes a runtime key from a V8 object.
    fn delete_key(&mut self, vm: &mut Vm, slot: u32, key: Value) -> Result<bool, JsError>;
    /// Enumerates own enumerable string keys of a V8 object.
    fn own_keys(&mut self, vm: &mut Vm, slot: u32) -> Result<HostOwnKeys, JsError>;
    /// Reads an own property descriptor from a V8 object.
    fn get_own_desc(&mut self, vm: &mut Vm, slot: u32, key: Value) -> Result<HostOwnDesc, JsError>;
    /// Evaluates `lhs instanceof ctor_slot`; `None` uses the generic walk.
    fn instanceof(
        &mut self,
        _vm: &mut Vm,
        _lhs: Value,
        _ctor_slot: u32,
    ) -> Option<Result<bool, JsError>> {
        None
    }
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
    /// Reports whether a V8 host object is an Array.
    fn is_array(&mut self, _vm: &mut Vm, _slot: u32) -> Result<bool, JsError> {
        Ok(false)
    }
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
    /// Answers a branded DOM fast-path method call, or returns `None` for the slow path.
    fn dom_fast_call(
        &mut self,
        _v: &mut Vm,
        _key: u32,
        _rcv: Value,
        _args: &[Value],
    ) -> Option<Value> {
        None
    }
    fn host_buffer_len(&mut self, _v: &mut Vm, _h: HostHandle) -> Option<(u32, bool)> {
        None
    }
    fn host_view_len(&mut self, _v: &mut Vm, _h: HostHandle, _dv: bool) -> Option<(u32, u32)> {
        None
    }
    fn host_buffer_read(&mut self, _v: &mut Vm, _h: HostHandle, _o: u32, _out: &mut [u8]) -> bool {
        false
    }
    fn host_buffer_write(&mut self, _v: &mut Vm, _h: HostHandle, _o: u32, _s: &[u8]) -> bool {
        false
    }
    fn host_buffer_op(
        &mut self,
        _v: &mut Vm,
        _h: HostHandle,
        _view: Option<wind::host::BufferViewSpec>,
        _method: &str,
        _args: &[Value],
    ) -> Option<Result<Value, JsError>> {
        None
    }
    fn on_external_swept(&mut self, _h: HostHandle) {}
    fn buffer_entry(&mut self) {}
    fn buffer_exit(&mut self) {}
    /// Forwards a promise rejection state change to the V8 host.
    fn on_promise_rejection(&mut self, _vm: &mut Vm, _promise: ObjectId, _op: RejectionOp) {}
    /// Returns the current wall clock in milliseconds since the Unix epoch.
    fn now_ms(&self) -> f64 {
        0.0
    }
    /// Returns the local timezone offset in milliseconds for `utc_ms`.
    fn local_tz_offset_ms(&self, _utc_ms: f64) -> i32 {
        0
    }
    /// Returns a random `f64` in `[0, 1)`.
    fn random_f64(&mut self) -> f64 {
        0.0
    }
    /// Schedules one Wind microtask job on the backend's job queue.
    fn queue_microtask(&mut self, _vm: &mut Vm, _job: Job) -> bool {
        false
    }
    /// Resolves a module specifier against the page import map.
    fn resolve_module(
        &mut self,
        _spec: &str,
        _referrer: Option<&str>,
        _mod_type: Option<&str>,
    ) -> Result<String, String> {
        Err("module resolution is not available".to_owned())
    }
    /// Starts a dynamic `import()` through the V8 page realm.
    fn host_import_dynamic(
        &mut self,
        _vm: &mut Vm,
        _spec: Value,
        _referrer: Option<&str>,
        _opts: Value,
    ) -> Result<ObjectId, JsError> {
        Err(type_error("dynamic import is not available"))
    }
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
                if rem < 0.0 {
                    rem + 256.0
                } else {
                    rem
                }
            }
        }
        _ => num,
    }
}

fn type_error(message: &str) -> JsError {
    JsError::new(ErrorKind::TypeError, message)
}

fn receiver_is_target(vm: &Vm, handle: HostHandle, recv: Value) -> bool {
    let Some(id) = recv.as_object() else {
        return false;
    };
    if !vm.heap.is_live(id) {
        return false;
    }
    let header = vm.heap.header(id);
    header.kind == wind::heap::ObjectKind::Host && header.host_handle().raw() == handle.raw()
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

/// Bridge caches that outlive one host and move between hosts of a realm.
pub struct BridgeCaches {
    leases: PropLeaseTable,
    epoch: u32,
    key_ids: Vec<u32>,
    key_ids_reclaim_gen: u64,
    index_leases: IndexLeases,
    index_backoff: HashMap<u32, u32>,
    reflection_job: u64,
    own_keys: OwnKeysCache,
    own_desc: OwnDescCache,
    has_cache: HasCache,
    dom: DomFast,
    dirty_leases: bool,
    active_leases: bool,
}

impl BridgeCaches {
    /// Builds empty bridge caches.
    pub fn new() -> Self {
        Self {
            leases: PropLeaseTable::new(),
            epoch: 1,
            key_ids: Vec::new(),
            key_ids_reclaim_gen: 0,
            index_leases: IndexLeases::new(),
            index_backoff: HashMap::new(),
            reflection_job: 0,
            own_keys: OwnKeysCache::new(),
            own_desc: OwnDescCache::new(),
            has_cache: HasCache::new(),
            dom: DomFast::new(),
            dirty_leases: false,
            active_leases: false,
        }
    }

    /// Clears entry-scoped state while keeping the allocations, ready for a park.
    pub fn clear_parked(&mut self) {
        self.index_backoff.clear();
    }
}

/// Host bridge holding V8 key ids and the property lease table.
pub struct WindBridgeHost<B: V8HostCallbacks> {
    backend: B,
    caches: BridgeCaches,
}

impl<B: V8HostCallbacks> WindBridgeHost<B> {
    /// Builds a bridge over `backend` with fresh caches.
    pub fn new(backend: B) -> Self {
        Self::with_caches(backend, BridgeCaches::new())
    }
    /// Builds a bridge over `backend` using existing `caches`.
    pub fn with_caches(backend: B, caches: BridgeCaches) -> Self {
        Self { backend, caches }
    }
    /// Returns the caches for another host to reuse.
    pub fn into_caches(self) -> BridgeCaches {
        self.caches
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
        self.backend.buffer_entry();
        let pending = self.caches.dirty_leases
            || self.caches.active_leases
            || self.caches.index_leases.is_used();
        if !pending {
            return Ok(());
        }
        self.flush_dirty_leases(vm)?;
        self.invalidate_leases();
        Ok(())
    }
    /// Flushes dirty wind-to-V8 property writes before returning to V8.
    pub fn v8_exit(&mut self, vm: &mut Vm) -> Result<(), JsError> {
        self.backend.buffer_exit();
        self.flush_dirty_leases(vm)?;
        self.invalidate_leases();
        Ok(())
    }

    /// Returns the interned V8 key id for `atom`, registering it once.
    #[inline]
    fn key_id_for(&mut self, vm: &Vm, atom: Atom) -> Option<u32> {
        if atom.is_symbol() {
            return None;
        }
        let gen = vm.atoms.reclaims();
        if gen != self.caches.key_ids_reclaim_gen {
            self.caches.key_ids.clear();
            self.caches.key_ids_reclaim_gen = gen;
        }
        let raw = atom.as_u32() as usize;
        if let Some(&id) = self.caches.key_ids.get(raw) {
            if id != 0 {
                return Some(id);
            }
        }
        let text = vm.atoms.resolve(atom)?.to_owned();
        let id = self.backend.intern_key(&text);
        if self.caches.key_ids.len() <= raw {
            self.caches.key_ids.resize(raw + 1, 0);
        }
        self.caches.key_ids[raw] = id;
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
        if !self.caches.dirty_leases && !self.caches.index_leases.is_used() {
            return Ok(());
        }
        self.caches.dirty_leases = false;
        let dirty = self.caches.leases.take_dirty();
        // A write can run a setter of the page and collect the values that are still to write.
        let objects: Vec<Value> = dirty
            .iter()
            .filter(|(_, _, val)| val.tag == LV_OBJ)
            .map(|(_, _, val)| Value::from_bits(val.bits))
            .collect();
        vm.with_rooted(objects, |vm| self.write_dirty_props(vm, dirty))?;
        let mut dirty_slots = [0u32; 64];
        let count = self.caches.index_leases.drain_dirty(&mut dirty_slots);
        for &slot in &dirty_slots[..count] {
            if let Some(lease) = self.caches.index_leases.get(slot) {
                self.backend
                    .index_flush(vm, slot, lease.kind, &lease.values)?;
            }
        }
        Ok(())
    }

    fn write_dirty_props(
        &mut self,
        vm: &mut Vm,
        dirty: Vec<(u32, u32, LeaseVal)>,
    ) -> Result<(), JsError> {
        for (slot, key_id, val) in dirty {
            let Some(value) = self.lease_val_to_wind(vm, val) else {
                continue;
            };
            self.backend.set_prop(vm, slot, key_id, value)?;
        }
        Ok(())
    }

    fn invalidate_leases(&mut self) {
        self.caches.leases.clear_recorded();
        self.caches.index_leases.clear();
        self.caches.active_leases = false;
        self.advance_epoch();
    }

    fn advance_epoch(&mut self) {
        self.caches.epoch = self.caches.epoch.wrapping_add(1).max(1);
    }

    fn sync_reflection_job(&mut self, vm: &Vm) {
        if self.caches.reflection_job != vm.job_epoch() {
            self.caches.own_keys.clear();
            self.caches.own_desc.clear();
            self.caches.has_cache.clear();
            self.caches.reflection_job = vm.job_epoch();
        }
    }

    fn index_lease_value(&self, slot: u32, idx: u32) -> Option<f64> {
        let lease = self.caches.index_leases.get(slot)?;
        lease.values.get(idx as usize).copied()
    }

    fn store_index_lease(&mut self, slot: u32, idx: u32, val: Value) -> bool {
        let Some(num) = number_of(val) else {
            return false;
        };
        let Some(lease) = self.caches.index_leases.get_mut(slot) else {
            return false;
        };
        let index = idx as usize;
        if index >= lease.values.len() {
            return false;
        }
        lease.values[index] = normalize_element(lease.kind, num);
        lease.dirty = true;
        self.caches.dirty_leases = true;
        true
    }

    fn seed_index_lease(&mut self, vm: &mut Vm, slot: u32) -> Result<bool, JsError> {
        if let Some(skip) = self.caches.index_backoff.get_mut(&slot) {
            if *skip > 0 {
                *skip -= 1;
                return Ok(false);
            }
        }
        if let Some(snapshot) = self.backend.index_snapshot(vm, slot) {
            let values = snapshot.values;
            if values.is_empty() || values.len() > INDEX_LEASE_MAX {
                self.caches.index_backoff.insert(slot, 64);
                return Ok(false);
            }
            self.caches.index_backoff.remove(&slot);
            self.caches.index_leases.insert(
                slot,
                IndexLease {
                    kind: snapshot.kind,
                    values,
                    dirty: false,
                },
            );
            return Ok(true);
        }
        self.caches.index_backoff.insert(slot, 64);
        Ok(false)
    }

    fn finish_v8<T>(&mut self, _vm: &mut Vm, result: Result<T, JsError>) -> Result<T, JsError> {
        self.invalidate_leases();
        result
    }

    /// Reads a host property without leasing; used for runtime keys.
    fn dynamic_get(
        &mut self,
        vm: &mut Vm,
        handle: HostHandle,
        recv: Value,
        key: Value,
    ) -> Result<Value, JsError> {
        self.flush_dirty_leases(vm)?;
        let result = self.backend.get_prop_value(vm, handle.raw(), recv, key);
        self.finish_v8(vm, result)
    }
}

impl<B: V8HostCallbacks> HostHooks<Vm> for WindBridgeHost<B> {
    fn host_get_prop(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        recv: Value,
        key: Atom,
    ) -> Result<Value, JsError> {
        if let Some(sym) = key.symbol_id() {
            return self.dynamic_get(vm, h, recv, Value::from_symbol(sym));
        }
        let Some(key_id) = self.key_id_for(vm, key) else {
            return Ok(Value::UNDEFINED);
        };
        let slot = h.raw();
        self.flush_dirty_leases(vm)?;
        if receiver_is_target(vm, h, recv) {
            let fastpath_epoch = crate::js::wind_dom_fastpath::fastpath_epoch();
            let fast = self.backend.dom_fast_get(vm, slot, key_id);
            if crate::js::wind_dom_fastpath::fastpath_epoch() != fastpath_epoch {
                self.invalidate_leases();
            }
            if let Some(fast) = fast {
                return Ok(fast);
            }
        }
        let epoch = self.caches.epoch;
        if let Some(hit) = self.caches.leases.lookup(slot, key_id, epoch) {
            if let Some(value) = self.lease_val_to_wind(vm, hit.val) {
                return Ok(value);
            }
            self.caches.leases.remove(slot, key_id, epoch);
        }
        let result = self.backend.get_prop(vm, slot, recv, key_id);
        let (value, info) = match result {
            Ok(found) => found,
            Err(error) => {
                self.invalidate_leases();
                return Err(error);
            }
        };
        if info.ran_js {
            self.invalidate_leases();
        }
        if info.leaseable && !info.ran_js {
            if info.is_fn && info.fn_slot != 0 {
                self.caches
                    .dom
                    .record(slot, key_id, self.caches.epoch, info.fn_slot);
            } else if let Some(val) = self.lease_val_from(value, info) {
                let flags = lease_flags(info);
                self.caches.active_leases = true;
                self.caches
                    .leases
                    .record(slot, key_id, flags, val, self.caches.epoch, 0, 0, slot);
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
        if let Some(sym) = key.symbol_id() {
            self.flush_dirty_leases(vm)?;
            let result = self
                .backend
                .set_prop_value(vm, h.raw(), Value::from_symbol(sym), val);
            return self.finish_v8(vm, result);
        }
        let Some(key_id) = self.key_id_for(vm, key) else {
            return Ok(false);
        };
        let slot = h.raw();
        if key != Atom::LENGTH {
            if let Some(lease) = self.lease_val_from(val, HostPropInfo::default()) {
                let epoch = self.caches.epoch;
                match self
                    .caches
                    .leases
                    .try_set_scalar(slot, key_id, lease, epoch, || false)
                {
                    Some(0) => return Ok(false),
                    Some(1) => {
                        self.caches.dirty_leases = true;
                        self.caches.own_desc.clear();
                        return Ok(true);
                    }
                    _ => {}
                }
            }
        }
        self.flush_dirty_leases(vm)?;
        let result = self.backend.set_prop(vm, slot, key_id, val);
        self.finish_v8(vm, result)
    }

    fn host_get_elem(&mut self, vm: &mut Vm, h: HostHandle, idx: u32) -> Result<Value, JsError> {
        let slot = h.raw();
        if let Some(value) = self.index_lease_value(slot, idx) {
            return Ok(Value::from_number(value));
        }
        self.flush_dirty_leases(vm)?;
        if self.seed_index_lease(vm, slot)? {
            return Ok(self
                .index_lease_value(slot, idx)
                .map_or(Value::UNDEFINED, Value::from_number));
        }
        let result = self.backend.get_elem(vm, slot, idx);
        self.finish_v8(vm, result)
    }

    fn host_set_elem(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        idx: u32,
        val: Value,
    ) -> Result<bool, JsError> {
        let slot = h.raw();
        if self.store_index_lease(slot, idx, val) {
            return Ok(true);
        }
        self.caches.index_leases.remove(slot);
        self.flush_dirty_leases(vm)?;
        if self.seed_index_lease(vm, slot)? {
            if self.store_index_lease(slot, idx, val) {
                return Ok(true);
            }
            self.caches.index_leases.remove(slot);
        }
        let result = self.backend.set_elem(vm, slot, idx, val);
        self.finish_v8(vm, result)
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
        self.finish_v8(vm, result)
    }

    fn host_call_method(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        recv: Value,
        key: Atom,
        args: &[Value],
    ) -> Option<Result<MethodCall, JsError>> {
        let key_id = self.key_id_for(vm, key)?;
        if let Err(error) = self.flush_dirty_leases(vm) {
            return Some(Err(error));
        }
        let fastpath_epoch = crate::js::wind_dom_fastpath::fastpath_epoch();
        let fast = self.backend.dom_fast_call(vm, key_id, recv, args);
        if crate::js::wind_dom_fastpath::fastpath_epoch() != fastpath_epoch {
            self.invalidate_leases();
        }
        if let Some(fast) = fast {
            return Some(self.finish_v8(vm, Ok(MethodCall::Returned(fast))));
        }
        let result = match self.caches.dom.lookup(h.raw(), key_id, self.caches.epoch) {
            Some(fn_slot) => self.backend.call(vm, fn_slot, recv, args),
            None => match self.backend.get_prop(vm, h.raw(), recv, key_id) {
                Err(error) => return Some(self.finish_v8(vm, Err(error))),
                Ok((_, info)) if info.is_fn && info.fn_slot != 0 => {
                    self.backend.call(vm, info.fn_slot, recv, args)
                }
                Ok((callee, _)) if wind::vm::is_callable(vm, callee) => {
                    if let Err(error) = self.finish_v8(vm, Ok(())) {
                        return Some(Err(error));
                    }
                    let result = vm.call_value(callee, recv, args, self);
                    return Some(self.finish_v8(vm, result.map(MethodCall::Returned)));
                }
                Ok((value, _)) => {
                    return Some(self.finish_v8(vm, Ok(MethodCall::NotCallable(value))));
                }
            },
        };
        Some(self.finish_v8(vm, result.map(MethodCall::Returned)))
    }

    fn host_call_builtin(
        &mut self,
        vm: &mut Vm,
        class: &str,
        key: &str,
        this: Value,
        args: &[Value],
    ) -> Option<Result<Value, JsError>> {
        if let Err(error) = self.flush_dirty_leases(vm) {
            return Some(Err(error));
        }
        let result = self.backend.call_builtin(vm, class, key, this, args)?;
        Some(self.finish_v8(vm, result))
    }

    fn host_instanceof(
        &mut self,
        vm: &mut Vm,
        lhs: Value,
        h: HostHandle,
    ) -> Option<Result<bool, JsError>> {
        if let Err(error) = self.flush_dirty_leases(vm) {
            return Some(Err(error));
        }
        let result = self.backend.instanceof(vm, lhs, h.raw());
        result.map(|result| self.finish_v8(vm, result))
    }

    fn host_construct(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        new_target: Value,
        args: &[Value],
    ) -> Result<Value, JsError> {
        self.flush_dirty_leases(vm)?;
        let result = self.backend.construct(vm, h.raw(), args, new_target);
        self.finish_v8(vm, result)
    }

    fn host_get_prop_dynamic(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        recv: Value,
        key: Value,
    ) -> Result<Value, JsError> {
        self.dynamic_get(vm, h, recv, key)
    }

    fn host_has_prop(&mut self, vm: &mut Vm, h: HostHandle, key: Value) -> Result<bool, JsError> {
        let slot = h.raw();
        let key_bits = key.to_bits();
        let cacheable = key.is_string();
        if cacheable {
            self.sync_reflection_job(vm);
            if let Some(present) = self
                .caches
                .has_cache
                .lookup(slot, key_bits, self.caches.epoch)
            {
                return Ok(present);
            }
        }
        self.flush_dirty_leases(vm)?;
        let result = self.backend.has_key(vm, slot, key);
        let present = self.finish_v8(vm, result)?;
        if cacheable && !self.backend.has_runs_traps(slot) {
            self.caches
                .has_cache
                .insert(slot, key_bits, self.caches.epoch, present);
        }
        Ok(present)
    }

    fn host_delete_prop(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        key: Value,
    ) -> Result<bool, JsError> {
        self.flush_dirty_leases(vm)?;
        let result = self.backend.delete_key(vm, h.raw(), key);
        self.finish_v8(vm, result)
    }

    fn host_own_keys(&mut self, vm: &mut Vm, h: HostHandle) -> Result<Vec<Value>, JsError> {
        let slot = h.raw();
        self.sync_reflection_job(vm);
        if let Some(keys) = self.caches.own_keys.lookup(slot, self.caches.epoch) {
            return Ok(keys);
        }
        self.flush_dirty_leases(vm)?;
        let result = self.backend.own_keys(vm, slot);
        match result {
            Ok(keys) => {
                if keys.ran_js {
                    self.finish_v8(vm, Ok(()))?;
                } else {
                    for &key in &keys.keys {
                        vm.keep_for_job(key);
                    }
                    self.caches
                        .own_keys
                        .insert(slot, self.caches.epoch, keys.keys.clone());
                }
                Ok(keys.keys)
            }
            Err(error) => {
                self.invalidate_leases();
                Err(error)
            }
        }
    }

    fn host_get_own_prop_desc(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        key: Value,
    ) -> Result<Option<PropDesc>, JsError> {
        let slot = h.raw();
        let key_bits = key.to_bits();
        self.sync_reflection_job(vm);
        if let Some(desc) = self
            .caches
            .own_desc
            .lookup(slot, key_bits, self.caches.epoch)
        {
            return Ok(desc);
        }
        self.flush_dirty_leases(vm)?;
        let result = self.backend.get_own_desc(vm, slot, key);
        match result {
            Ok(desc) => {
                if desc.ran_js {
                    self.invalidate_leases();
                } else {
                    vm.keep_for_job(key);
                    if let Some(prop) = desc.desc {
                        for value in [prop.value, prop.get, prop.set].into_iter().flatten() {
                            vm.keep_for_job(value);
                        }
                    }
                    self.caches
                        .own_desc
                        .insert(slot, key_bits, self.caches.epoch, desc.desc);
                }
                Ok(desc.desc)
            }
            Err(error) => {
                self.invalidate_leases();
                Err(error)
            }
        }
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
        self.finish_v8(vm, result)
    }

    fn host_get_proto(&mut self, vm: &mut Vm, h: HostHandle) -> Result<Option<ObjectId>, JsError> {
        self.flush_dirty_leases(vm)?;
        let result = self.backend.get_proto(vm, h.raw());
        self.finish_v8(vm, result)
    }

    fn host_set_proto(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        proto: Option<ObjectId>,
    ) -> Result<bool, JsError> {
        self.flush_dirty_leases(vm)?;
        let result = self.backend.set_proto(vm, h.raw(), proto);
        self.finish_v8(vm, result)
    }

    fn host_is_extensible(&mut self, vm: &mut Vm, h: HostHandle) -> Result<bool, JsError> {
        self.flush_dirty_leases(vm)?;
        let result = self.backend.is_extensible(vm, h.raw());
        self.finish_v8(vm, result)
    }

    fn host_is_array(&mut self, vm: &mut Vm, h: HostHandle) -> Result<bool, JsError> {
        self.flush_dirty_leases(vm)?;
        let result = self.backend.is_array(vm, h.raw());
        self.finish_v8(vm, result)
    }

    fn before_gc(&mut self, vm: &mut Vm) {
        // A collection has no caller to give an error to, and the page's own write had returned.
        let _ = self.flush_dirty_leases(vm);
        // Cached values are no roots, so the collection can free the objects they name.
        self.caches.leases.forget_objects();
        self.caches.has_cache.clear();
    }

    fn on_host_object_swept(&mut self, h: HostHandle) {
        // The next object to cross can get this handle, and every cache is keyed by it.
        self.advance_epoch();
        self.caches.index_leases.remove(h.raw());
        self.caches.index_backoff.remove(&h.raw());
        self.backend.on_swept(h.raw());
    }
    fn host_buffer_len(&mut self, vm: &mut Vm, h: HostHandle) -> Option<(u32, bool)> {
        self.backend.host_buffer_len(vm, h)
    }
    fn host_view_len(&mut self, vm: &mut Vm, h: HostHandle, dv: bool) -> Option<(u32, u32)> {
        self.backend.host_view_len(vm, h, dv)
    }
    fn host_buffer_read(&mut self, vm: &mut Vm, h: HostHandle, o: u32, out: &mut [u8]) -> bool {
        self.backend.host_buffer_read(vm, h, o, out)
    }
    fn host_buffer_write(&mut self, vm: &mut Vm, h: HostHandle, o: u32, src: &[u8]) -> bool {
        self.backend.host_buffer_write(vm, h, o, src)
    }
    fn host_buffer_op(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        view: Option<wind::host::BufferViewSpec>,
        method: &str,
        args: &[Value],
    ) -> Option<Result<Value, JsError>> {
        if let Err(error) = self.flush_dirty_leases(vm) {
            return Some(Err(error));
        }
        let result = self.backend.host_buffer_op(vm, h, view, method, args)?;
        Some(self.finish_v8(vm, result))
    }
    fn on_external_object_swept(&mut self, h: HostHandle) {
        self.backend.on_external_swept(h);
    }
    fn on_promise_rejection(&mut self, vm: &mut Vm, promise: ObjectId, op: RejectionOp) {
        self.backend.on_promise_rejection(vm, promise, op);
    }

    fn now_ms(&self) -> f64 {
        self.backend.now_ms()
    }

    fn local_tz_offset_ms(&self, utc_ms: f64) -> i32 {
        self.backend.local_tz_offset_ms(utc_ms)
    }

    fn random_f64(&mut self) -> f64 {
        self.backend.random_f64()
    }

    fn queue_microtask(&mut self, vm: &mut Vm, job: Job) -> Option<()> {
        self.backend.queue_microtask(vm, job).then_some(())
    }

    fn resolve_module(
        &mut self,
        spec: &str,
        referrer: Option<&str>,
        mod_type: Option<&str>,
    ) -> Result<String, String> {
        self.backend.resolve_module(spec, referrer, mod_type)
    }

    fn host_import_dynamic(
        &mut self,
        vm: &mut Vm,
        spec: Value,
        referrer: Option<&str>,
        opts: Value,
    ) -> Result<ObjectId, JsError> {
        self.backend.host_import_dynamic(vm, spec, referrer, opts)
    }
}
