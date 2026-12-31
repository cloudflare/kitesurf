// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Module evaluation host adapters: `EvalHooks` forwards non-module host hooks to the embedder
//! while resolving deferred modules, and `EvalHost` executes sync and async module bodies.

use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use crate::builtins::promise::{
    Job, new_rejected_promise_deferred, new_resolved_promise, report_deferred_rejection,
};
use crate::error::{ErrorKind, JsError};
use crate::host::{BufferViewSpec, HostHandle, HostHooks, RejectionOp};
use crate::module::graph::{EvaluationError, ModuleGraph, ModuleHost, ModuleId};
use crate::module::namespace::run_chunk;
use crate::realm::Intrinsics;
use crate::value::Value;
use crate::vm::{Vm, get_property};

use super::{ModuleKind, ModuleSourceLoader, Modules, Res, err, internal, raise};

pub(super) struct EvalHooks<'a, 'h> {
    loader: &'a mut dyn ModuleSourceLoader,
    deferred_helpers: &'a [ModuleId],
    host_base: u32,
    intrinsics: Intrinsics,
    referrer: String,
    graph: &'a ModuleGraph,
    modules: &'a Modules,
    error_roots: &'a RefCell<Vec<u32>>,
    outer: Option<&'a mut (dyn HostHooks<Vm> + 'h)>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn eval_hooks<'a, 'h>(
    loader: &'a mut dyn ModuleSourceLoader,
    deferred_helpers: &'a [ModuleId],
    host_base: u32,
    intrinsics: Intrinsics,
    graph: &'a ModuleGraph,
    modules: &'a Modules,
    error_roots: &'a RefCell<Vec<u32>>,
    outer: Option<&'a mut (dyn HostHooks<Vm> + 'h)>,
) -> EvalHooks<'a, 'h> {
    EvalHooks {
        loader,
        deferred_helpers,
        host_base,
        intrinsics,
        referrer: String::new(),
        graph,
        modules,
        error_roots,
        outer,
    }
}

impl EvalHooks<'_, '_> {
    fn deferred_module(&self, raw: u32) -> Option<ModuleId> {
        super::deferred_helper_id(self.deferred_helpers, self.host_base, raw)
    }
    fn ensure_deferred(&mut self, vm: &mut Vm, module: ModuleId) -> Res<()> {
        let modules = self.modules;
        let graph = self.graph;
        let mut no_pending = Vec::new();
        let hooks = EvalHooks {
            loader: &mut *self.loader,
            deferred_helpers: self.deferred_helpers,
            host_base: self.host_base,
            intrinsics: self.intrinsics,
            referrer: String::new(),
            graph,
            modules,
            error_roots: self.error_roots,
            outer: self.outer.as_deref_mut(),
        };
        let mut host = EvalHost(vm, hooks, modules, &mut no_pending);
        graph
            .ensure_deferred(module, &mut host)
            .map_err(|failure| raise(vm, failure))
    }
}

macro_rules! fwd_host {
    ($($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)*) => {
        $(fn $name(&mut self, $($arg: $ty),*) -> $ret {
            match self.outer.as_deref_mut() {
                Some(o) => o.$name($($arg),*),
                None => crate::DefaultHost.$name($($arg),*),
            }
        })*
    };
}

impl HostHooks<Vm> for EvalHooks<'_, '_> {
    fwd_host! {
        host_get_prop(vm: &mut Vm, h: HostHandle, recv: Value, p: crate::atom::Atom) -> Res<Value>;
        host_set_prop(vm: &mut Vm, h: HostHandle, recv: Value, p: crate::atom::Atom, v: Value) -> Res<bool>;
        host_get_elem(vm: &mut Vm, h: HostHandle, idx: u32) -> Res<Value>;
        host_set_elem(vm: &mut Vm, h: HostHandle, idx: u32, v: Value) -> Res<bool>;
        host_construct(vm: &mut Vm, h: HostHandle, new_target: Value, args: &[Value]) -> Res<Value>;
        host_get_prop_dynamic(vm: &mut Vm, h: HostHandle, recv: Value, key: Value) -> Res<Value>;
        host_has_prop(vm: &mut Vm, h: HostHandle, key: Value) -> Res<bool>;
        host_delete_prop(vm: &mut Vm, h: HostHandle, key: Value) -> Res<bool>;
        host_own_keys(vm: &mut Vm, h: HostHandle) -> Res<Vec<Value>>;
        host_get_own_prop_desc(vm: &mut Vm, h: HostHandle, key: Value) -> Res<Option<crate::host::PropDesc>>;
        host_define_own_prop(vm: &mut Vm, h: HostHandle, key: Value, desc: crate::host::PropDesc) -> Res<bool>;
        host_get_proto(vm: &mut Vm, h: HostHandle) -> Res<Option<crate::value::ObjectId>>;
        host_set_proto(vm: &mut Vm, h: HostHandle, proto: Option<crate::value::ObjectId>) -> Res<bool>;
        host_is_extensible(vm: &mut Vm, h: HostHandle) -> Res<bool>;
        host_is_array(vm: &mut Vm, h: HostHandle) -> Res<bool>;
        host_is_array_constructor(vm: &mut Vm, h: HostHandle) -> bool;
        random_f64() -> f64;
        console_write(line: &str) -> ();
        queue_microtask(vm: &mut Vm, job: Job) -> Option<()>;
        host_buffer_len(vm: &mut Vm, h: HostHandle) -> Option<(u32, bool)>;
        host_view_len(vm: &mut Vm, h: HostHandle, is_data_view: bool) -> Option<(u32, u32)>;
        host_buffer_read(vm: &mut Vm, h: HostHandle, offset: u32, out: &mut [u8]) -> bool;
        host_buffer_write(vm: &mut Vm, h: HostHandle, offset: u32, src: &[u8]) -> bool;
        host_buffer_op(vm: &mut Vm, h: HostHandle, view: Option<BufferViewSpec>, method: &str, args: &[Value]) -> Option<Res<Value>>;
        before_gc(vm: &mut Vm) -> ();
        on_host_object_swept(h: HostHandle) -> ();
        on_external_object_swept(h: HostHandle) -> ();
        on_promise_rejection(vm: &mut Vm, promise: crate::value::ObjectId, op: RejectionOp) -> ();
    }
    fn resolve_module(
        &mut self,
        spec: &str,
        referrer: Option<&str>,
        mod_type: Option<&str>,
    ) -> Result<String, String> {
        self.loader
            .resolve_specifier(spec, referrer, mod_type)
            .map_err(JsError::into_message)
    }
    #[cfg(any(test, debug_assertions))]
    fn is_stand_in(&self) -> bool {
        self.outer.as_deref().is_none_or(HostHooks::is_stand_in)
    }
    fn local_tz_offset_ms(&self, utc_ms: f64) -> i32 {
        match self.outer.as_deref() {
            Some(o) => o.local_tz_offset_ms(utc_ms),
            None => crate::DefaultHost.local_tz_offset_ms(utc_ms),
        }
    }
    fn host_call_method(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        recv: Value,
        p: crate::atom::Atom,
        args: &[Value],
    ) -> Option<Res<crate::host::MethodCall>> {
        self.outer
            .as_deref_mut()
            .and_then(|o| o.host_call_method(vm, h, recv, p, args))
    }
    fn host_call_builtin(
        &mut self,
        vm: &mut Vm,
        class: &str,
        key: &str,
        this: Value,
        args: &[Value],
    ) -> Option<Res<Value>> {
        self.outer
            .as_deref_mut()
            .and_then(|o| o.host_call_builtin(vm, class, key, this, args))
    }
    fn host_instanceof(&mut self, vm: &mut Vm, lhs: Value, h: HostHandle) -> Option<Res<bool>> {
        self.outer
            .as_deref_mut()
            .and_then(|o| o.host_instanceof(vm, lhs, h))
    }
    fn now_ms(&self) -> f64 {
        match self.outer.as_deref() {
            Some(o) => o.now_ms(),
            None => crate::DefaultHost.now_ms(),
        }
    }
    fn host_call(&mut self, vm: &mut Vm, h: HostHandle, this: Value, args: &[Value]) -> Res<Value> {
        if let Some(module) = self.deferred_module(h.raw()) {
            return self.ensure_deferred(vm, module).map(|()| Value::UNDEFINED);
        }
        if let Some(outer) = self.outer.as_deref_mut() {
            return outer.host_call(vm, h, this, args);
        }
        Err(err(ErrorKind::TypeError, "unknown module host hook"))
    }
    fn host_import_dynamic(
        &mut self,
        vm: &mut Vm,
        spec: Value,
        referrer: Option<&str>,
        opts: Value,
    ) -> Result<crate::value::ObjectId, JsError> {
        // Specifier coercion may run page code that calls module host hooks, which only
        // this host owns; the outer host still creates the promise and coerces options.
        let base = vm.enter_roots();
        vm.root_temp(opts);
        let spec = match crate::vm::ops::to_string_value_with_host(vm, self, spec) {
            Ok(value) => value,
            Err(error) => {
                let result = settle_import(vm, self, Err(error))
                    .as_object()
                    .ok_or_else(|| internal("dynamic import did not return a promise"));
                vm.exit_roots(base);
                return result;
            }
        };
        vm.root_temp(spec);
        let referrer = referrer
            .map(str::to_owned)
            .or_else(|| (!self.referrer.is_empty()).then(|| self.referrer.clone()));
        let result = match self.outer.as_deref_mut() {
            Some(outer) => outer.host_import_dynamic(vm, spec, referrer.as_deref(), opts),
            None => Err(err(ErrorKind::TypeError, "dynamic import is unavailable")),
        };
        vm.exit_roots(base);
        result
    }
}

pub(super) struct EvalHost<'a, 'h>(
    pub(super) &'a mut Vm,
    pub(super) EvalHooks<'a, 'h>,
    pub(super) &'a Modules,
    pub(super) &'a mut Vec<(ModuleId, Value, Option<u32>)>,
);

pub fn error_value(vm: &mut Vm, error: &JsError) -> Value {
    let value = crate::vm::caught_value(vm, error);
    vm.heap.keep_alive_until_job_end(value);
    value
}

pub(super) fn promise_from_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    fulfilled: bool,
) -> Value {
    let base = vm.enter_roots();
    vm.root_temp(value);
    let id = if fulfilled {
        new_resolved_promise(vm, host, value)
    } else {
        let id = new_rejected_promise_deferred(vm, value);
        vm.root_temp(Value::from_object(id));
        report_deferred_rejection(vm, host, id);
        id
    };
    let result = Value::from_object(id);
    vm.heap.keep_alive_until_job_end(result);
    vm.exit_roots(base);
    result
}

pub(super) fn settle_import(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    outcome: Res<Value>,
) -> Value {
    match outcome {
        Ok(namespace) => promise_from_value(vm, host, namespace, true),
        Err(error) => {
            let reason = error_value(vm, &error);
            promise_from_value(vm, host, reason, false)
        }
    }
}

pub(super) fn rejection_failure(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    reason: Value,
) -> EvaluationError {
    vm.with_root(reason, |vm| {
        let error = if reason.as_object().is_some() {
            let name_atom = vm.atoms.intern("name");
            let message_atom = vm.atoms.intern("message");
            let name = get_property(vm, host, reason, name_atom)
                .ok()
                .and_then(Value::as_string)
                .map(|id| vm.heap.strings.to_rust_string_lossy(id))
                .unwrap_or_default();
            let message = get_property(vm, host, reason, message_atom)
                .ok()
                .and_then(Value::as_string)
                .map(|id| vm.heap.strings.to_rust_string_lossy(id))
                .unwrap_or_default();
            let kind = match name.as_str() {
                "TypeError" => ErrorKind::TypeError,
                "RangeError" => ErrorKind::RangeError,
                "ReferenceError" => ErrorKind::ReferenceError,
                "SyntaxError" => ErrorKind::SyntaxError,
                "URIError" | "UriError" => ErrorKind::UriError,
                "EvalError" => ErrorKind::EvalError,
                "AggregateError" => ErrorKind::AggregateError,
                _ => ErrorKind::Error,
            };
            JsError::new(kind, message)
        } else if let Some(id) = reason.as_string() {
            JsError::new(ErrorKind::Error, vm.heap.strings.to_rust_string_lossy(id))
        } else {
            JsError::new(ErrorKind::Error, "uncaught exception")
        };
        EvaluationError {
            error,
            thrown: Some(reason),
        }
    })
}

impl ModuleHost for EvalHost<'_, '_> {
    fn execute(&mut self, graph: &ModuleGraph, module: ModuleId) -> Result<(), EvaluationError> {
        let kind = self
            .2
            .get(&module)
            .copied()
            .ok_or_else(|| internal("missing module"))?;
        self.1.referrer = graph.record(module).url.clone();
        match kind {
            ModuleKind::Source(chunks) => match run_chunk(self.0, chunks.body, &mut self.1) {
                Ok(_) => Ok(()),
                Err(error) => {
                    let thrown = self.0.take_thrown_value(&error);
                    if let Some(value) = thrown {
                        super::push_error_root(self.0, self.1.error_roots, value);
                    }
                    Err(EvaluationError { error, thrown })
                }
            },
            ModuleKind::Json | ModuleKind::Text | ModuleKind::Namespace(_, _) => Ok(()),
        }
    }
    fn execute_async(&mut self, graph: &ModuleGraph, module: ModuleId) {
        let kind = self.2.get(&module).copied();
        self.1.referrer = graph.record(module).url.clone();
        let Some(ModuleKind::Source(chunks)) = kind else {
            return;
        };
        let promise = match run_chunk(self.0, chunks.body, &mut self.1) {
            Ok(value) => value,
            Err(error) => {
                let reason = error_value(self.0, &error);
                promise_from_value(self.0, &mut self.1, reason, false)
            }
        };
        let root = self.0.add_module_root(promise);
        self.3.push((module, promise, root));
    }
}
