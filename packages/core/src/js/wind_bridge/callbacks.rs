// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Callbacks the bridge needs from a V8 host backend.

use wind::builtins::promise::Job;
use wind::error::JsError;
use wind::host::{HostHandle, PropDesc, RejectionOp};
use wind::value::{ObjectId, StringId, Value};
use wind::vm::Vm;

use super::{type_error, HostOwnDesc, HostOwnKeys, HostPropInfo, IndexSnapshot};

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
        recv: Value,
        key_id: u32,
        value: Value,
    ) -> Result<bool, JsError>;
    /// Writes a V8 property with a runtime key value.
    fn set_prop_value(
        &mut self,
        vm: &mut Vm,
        slot: u32,
        recv: Value,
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
