// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Buffer, DOM fast-path, promise, and module callbacks of the V8 host.

use wind::builtins::promise::Job;
use wind::host::{BufferViewSpec, RejectionOp};

use super::*;

impl V8Host {
    pub(super) fn hook_call_date_locale(
        &mut self,
        vm: &mut Vm,
        key: &str,
        this: Value,
        args: &[Value],
    ) -> Option<Result<Value, JsError>> {
        let method: Function = super::super::locale::captured_date_locale_method(key)?
            .dyn_into()
            .ok()?;
        let wind_ms = this.as_object().and_then(|id| {
            (vm.heap.is_live(id) && vm.heap.kind_of(id) == wind::heap::ObjectKind::Date)
                .then(|| f64::from_bits(vm.heap.header(id).payload))
        });
        let this_js = match wind_ms {
            Some(ms) => match self.make_v8_date(vm, ms) {
                Ok(date) => date,
                Err(error) => return Some(Err(error)),
            },
            None => wind_to_v8(vm, &self.shared, this),
        };
        Some(self.apply(vm, &method, &this_js, args))
    }

    // Constructs a transient V8 Date from captured intrinsics so page replacements of
    // Date or Reflect.construct cannot interfere with locale formatting.
    fn make_v8_date(&self, vm: &mut Vm, ms: f64) -> Result<JsValue, JsError> {
        let (ctor, reflect_construct) = {
            let state = self.shared.borrow();
            let ctor = state.v8_classes.ctor("Date").cloned();
            let reflect_construct = state
                .binary
                .intrinsics
                .as_ref()
                .map(|intrinsics| intrinsics.reflect_construct.clone());
            (ctor, reflect_construct)
        };
        let _arm = ArmV8Ran;
        let _swap = enter_crossing(vm, &self.shared)?;
        let created = match (ctor, reflect_construct) {
            (Some(ctor), Some(reflect_construct)) => {
                let ctor_args = glue::args1(&JsValue::from_f64(ms));
                reflect_construct.call2(&JsValue::UNDEFINED, &ctor, &ctor_args)
            }
            _ => Ok(js_sys::Date::new(&JsValue::from_f64(ms)).into()),
        };
        match created {
            Ok(date) => Ok(date),
            Err(error) => {
                drop(_swap);
                Err(v8_error_to_wind(vm, &self.shared, &error))
            }
        }
    }

    pub(super) fn hook_host_buffer_len(
        &mut self,
        _vm: &mut Vm,
        h: HostHandle,
    ) -> Option<(u32, bool)> {
        super::super::buffers::host_buffer_len(&self.shared, h.raw())
    }

    pub(super) fn hook_host_view_len(
        &mut self,
        _vm: &mut Vm,
        h: HostHandle,
        is_data_view: bool,
    ) -> Option<(u32, u32)> {
        super::super::buffers::host_view_len(&self.shared, h, is_data_view)
    }

    pub(super) fn hook_host_buffer_read(
        &mut self,
        _vm: &mut Vm,
        h: HostHandle,
        offset: u32,
        out: &mut [u8],
    ) -> bool {
        super::super::buffers::host_buffer_read(&self.shared, h.raw(), offset, out)
    }

    pub(super) fn hook_host_buffer_write(
        &mut self,
        _vm: &mut Vm,
        h: HostHandle,
        offset: u32,
        src: &[u8],
    ) -> bool {
        super::super::buffers::host_buffer_write(&self.shared, h.raw(), offset, src)
    }

    pub(super) fn hook_host_buffer_op(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        view: Option<BufferViewSpec>,
        method: &str,
        args: &[Value],
    ) -> Option<Result<Value, JsError>> {
        let shared = self.shared.clone();
        super::super::buffer_calls::host_buffer_op(vm, &shared, h, view, method, args)
    }

    pub(super) fn hook_on_external_swept(&mut self, h: HostHandle) {
        let shared = self.shared.clone();
        shared.borrow_mut().release_v8_handle(h.raw());
        crate::js::wind_dom_fastpath::evict_handle(self.realm_id(), h.raw());
    }

    pub(super) fn hook_buffer_entry(&mut self) {
        let shared = self.shared.clone();
        super::super::buffers::after_v8_call(&shared);
    }

    pub(super) fn hook_buffer_exit(&mut self) {
        let shared = self.shared.clone();
        super::super::buffers::before_v8_entry(&shared);
    }

    pub(super) fn hook_dom_fast_get(
        &mut self,
        vm: &mut Vm,
        slot: u32,
        key_id: u32,
    ) -> Option<Value> {
        let key = self.shared.borrow().fast_key(key_id)?;
        let target = self.value(slot)?;
        let shared = self.shared.clone();
        let realm = self.realm_id();
        super::super::dom::with_shared(shared.clone(), || {
            let handle = HostHandle::new(slot);
            let bit = crate::js::wind_dom_fastpath::prepare_fast_get(vm, handle, &key)?;
            if super::dom_key_shadowed(vm, &shared, realm, slot, key_id, bit, &target) {
                return None;
            }
            crate::js::wind_dom_fastpath::try_fast_get(vm, handle, &key)
        })
    }

    pub(super) fn hook_dom_fast_call(
        &mut self,
        vm: &mut Vm,
        key_id: u32,
        recv: Value,
        args: &[Value],
    ) -> Option<Value> {
        let key = self.shared.borrow().fast_key(key_id)?;
        let id = recv.as_object()?;
        if !vm.heap.is_live(id) {
            return None;
        }
        let header = vm.heap.header(id);
        if header.kind != wind::heap::ObjectKind::Host {
            return None;
        }
        let slot = header.host_handle().raw();
        let target = self.value(slot)?;
        let shared = self.shared.clone();
        let realm = self.realm_id();
        super::super::dom::with_shared(shared.clone(), || {
            let handle = HostHandle::new(slot);
            let bit = crate::js::wind_dom_fastpath::prepare_fast_call(vm, handle, &key)?;
            if super::dom_key_shadowed(vm, &shared, realm, slot, key_id, bit, &target) {
                return None;
            }
            crate::js::wind_dom_fastpath::try_fast_call(vm, handle, &key, args)
        })
    }

    pub(super) fn hook_on_promise_rejection(
        &mut self,
        vm: &mut Vm,
        promise: ObjectId,
        op: RejectionOp,
    ) {
        let unhandled = op == RejectionOp::Reject;
        let promise = Value::from_object(promise);
        let state = vm.promise_state(promise);
        let reason = state.map_or(Value::UNDEFINED, |(_, reason)| reason);
        let reason_v8 = wind_to_v8(vm, &self.shared, reason);
        let promise_v8 = wind_to_v8(vm, &self.shared, promise);
        if vm.pending_error.is_some() || vm.is_terminated() {
            return;
        }
        let kind = if unhandled { "unhandled" } else { "handled" };
        let shared = self.shared.clone();
        super::super::runtime::fire_rejection(vm, &shared, kind, promise_v8, reason_v8);
    }

    pub(super) fn hook_now_ms(&self) -> f64 {
        js_sys::Date::now()
    }

    pub(super) fn hook_local_tz_offset_ms(&self, utc_ms: f64) -> i32 {
        let date = js_sys::Date::new(&JsValue::from_f64(utc_ms));
        (-date.get_timezone_offset() * 60_000.0) as i32
    }

    pub(super) fn hook_random_f64(&mut self) -> f64 {
        self.shared.borrow_mut().prng.next_f64()
    }

    pub(super) fn hook_resolve_module(
        &mut self,
        spec: &str,
        referrer: Option<&str>,
        mod_type: Option<&str>,
    ) -> Result<String, String> {
        super::super::modules::resolve_module(spec, referrer, mod_type)
    }

    pub(super) fn hook_host_import_dynamic(
        &mut self,
        vm: &mut Vm,
        spec: Value,
        referrer: Option<&str>,
        opts: Value,
    ) -> Result<ObjectId, JsError> {
        let spec = wind_to_v8(vm, &self.shared, spec);
        let opts = wind_to_v8(vm, &self.shared, opts);
        check_crossing(vm)?;
        let referrer = referrer.map_or(JsValue::UNDEFINED, JsValue::from_str);
        let result =
            super::super::modules::call_v8_import(vm, &self.shared, &spec, &referrer, &opts)?;
        let value = v8_to_wind(vm, &self.shared, &result);
        value
            .as_object()
            .ok_or_else(|| super::type_error("import() did not return a promise"))
    }

    pub(super) fn hook_queue_microtask(&mut self, vm: &mut Vm, job: Job) -> bool {
        let (queue, callback) = {
            let shared = self.shared.borrow();
            (
                shared.v8_queue_microtask.clone(),
                shared.job_callback.clone(),
            )
        };
        let Ok(queue) = queue.dyn_into::<Function>() else {
            return false;
        };
        if callback.is_undefined() {
            return false;
        }
        vm.push_host_microtask(job);
        let _arm = super::ArmV8Ran;
        let result = {
            let Some(_swap) = VmSwap::enter(vm, self.shared.clone()) else {
                vm.drop_last_host_microtask(job);
                return false;
            };
            queue.call1(&JsValue::UNDEFINED, &callback)
        };
        if result.is_err() {
            vm.drop_last_host_microtask(job);
            return false;
        }
        true
    }
}
