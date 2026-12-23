// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ES module runtime: source, JSON, and text evaluation with live namespace
//! objects, `import.meta`, and dynamic `import()` helpers.

use crate::atom::Atom;
use crate::builtins::json_codec::json_parse_into_heap;
use crate::builtins::promise::{Job, module_url_resolver};
use crate::builtins::sval;
use crate::error::{ErrorKind, JsError};
use crate::heap::{ObjHeader, ObjectKind, PromiseState, SlabClass};
use crate::host::{BufferViewSpec, HostHandle, HostHooks, RejectionOp};
pub use crate::module::graph::ModuleId;
use crate::module::graph::{
    BindingName, EvaluationError, ModuleGraph, ModuleHost, ModuleKey, ModuleLoader, ModuleRequest,
    ModuleStaticInfo, ModuleStatus,
};
use crate::module::host_namespace::{prepare_namespace, register_live_exports};
use crate::module::namespace::{
    build_deferred_namespace, build_namespace, collect_export_names, defer_helper_atom, dns_atom,
    mangle_atom, ns_atom, run_chunk,
};
use crate::module::rewrite::{
    ImmutableBinding, SourceChunks, compile_source, predeclare_source, rewrite_chunks,
};
use crate::parser::parse_script_with_proposals;
use crate::realm::{Intrinsics, Realm};
use crate::value::Value;
use crate::vm::{Vm, get_property, set_property};
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::atomic::{AtomicU32, Ordering};
type Res<T> = Result<T, JsError>;

const HOST_STRIDE: u32 = 1 << 16;
/// Keeps these handles apart from the ones of the embedder, which it counts up from zero.
const HOST_HANDLE_BIT: u32 = 1 << 31;
const SYNC_MICROTASK_STEPS: usize = 4096;
static NEXT_HOST_BASE: AtomicU32 = AtomicU32::new(1);
fn next_host_base() -> u32 {
    NEXT_HOST_BASE
        .fetch_add(1, Ordering::Relaxed)
        .wrapping_mul(HOST_STRIDE)
        | HOST_HANDLE_BIT
}

fn err(kind: ErrorKind, message: &str) -> JsError {
    JsError::new(kind, message)
}
fn internal(message: &str) -> JsError {
    err(ErrorKind::InternalError, message)
}

#[derive(Clone, Debug)]
pub enum ModuleSource {
    Source(String),
    Json(String),
    Text(String),
    Namespace(Value),
}

pub trait ModuleSourceLoader {
    fn resolve_specifier(
        &mut self,
        specifier: &str,
        referrer: Option<&str>,
        mod_type: Option<&str>,
    ) -> Res<String>;
    fn load_source(&mut self, url: &str, mod_type: Option<&str>) -> Res<ModuleSource>;
}

#[derive(Clone, Copy)]
enum ModuleKind {
    Source(SourceChunks),
    Json(Value),
    Text(Value),
    Namespace(Value),
}

#[derive(Clone)]
struct PreparedModule {
    kind: ModuleKind,
    immutable: Vec<ImmutableBinding>,
}

pub enum ImportProgress {
    Done(Value),
    Waiting(Vec<Value>),
}

pub struct ModuleRuntime {
    graph: ModuleGraph,
    prepared: Prepared,
    pre_prepared: PrePrepared,
    modules: Modules,
    namespaces: FxHashMap<ModuleId, Value>,
    deferred_namespaces: FxHashMap<ModuleId, Value>,
    deferred_helpers: Vec<ModuleId>,
    host_base: u32,
    seed: u32,
    pending_async: Vec<(ModuleId, Value)>,
}

impl Default for ModuleRuntime {
    fn default() -> Self {
        Self {
            graph: ModuleGraph::default(),
            prepared: Prepared::default(),
            pre_prepared: PrePrepared::default(),
            modules: Modules::default(),
            namespaces: FxHashMap::default(),
            deferred_namespaces: FxHashMap::default(),
            deferred_helpers: Vec::new(),
            host_base: next_host_base(),
            seed: 0,
            pending_async: Vec::new(),
        }
    }
}

fn default_module_info(vm: &mut Vm) -> ModuleStaticInfo {
    let atom = vm.atoms.intern("*default*");
    let mut info = ModuleStaticInfo::default();
    info.local_exports.push(("default".to_owned(), atom));
    info
}
fn set_prop(vm: &mut Vm, object: Value, atom: Atom, value: Value) -> Res<()> {
    set_property(vm, &mut crate::DefaultHost, object, atom, value, false).map(|_| ())
}

fn prepare_module(
    vm: &mut Vm,
    intrinsics: Intrinsics,
    mod_type: Option<&str>,
    source: ModuleSource,
    host: &mut dyn HostHooks<Vm>,
    url: Option<&str>,
) -> Res<(ModuleStaticInfo, PreparedModule)> {
    let value = match (source, mod_type) {
        (ModuleSource::Namespace(value), _) => {
            let info = prepare_namespace(vm, host, value)?;
            return Ok((
                info,
                PreparedModule {
                    kind: ModuleKind::Namespace(value),
                    immutable: Vec::new(),
                },
            ));
        }
        (ModuleSource::Json(text), _) => {
            let base = vm.enter_roots();
            let parsed = json_parse_into_heap(
                &crate::names::from_text(&text),
                &mut vm.heap,
                &mut vm.atoms,
                intrinsics.object_proto,
                intrinsics.array_proto,
            );
            vm.exit_roots(base);
            ModuleKind::Json(parsed?)
        }
        (ModuleSource::Text(text), _) => {
            ModuleKind::Text(Value::from_string(vm.heap.strings.intern_str(&text)))
        }
        (ModuleSource::Source(text), None) => {
            let first = vm.chunks.mark();
            let (info, chunks, immutable) = compile_source(vm, &text)?;
            if let Some(url) = url {
                vm.chunks.set_source_url(first, url);
            }
            return Ok((
                info,
                PreparedModule {
                    kind: ModuleKind::Source(chunks),
                    immutable,
                },
            ));
        }
        (ModuleSource::Source(_), Some(other)) => {
            return Err(err(
                ErrorKind::SyntaxError,
                &format!("Unsupported module type '{other}'"),
            ));
        }
    };
    if let ModuleKind::Json(v) | ModuleKind::Text(v) = value {
        vm.heap.keep_alive_until_job_end(v);
    }
    Ok((
        default_module_info(vm),
        PreparedModule {
            kind: value,
            immutable: Vec::new(),
        },
    ))
}

const IMMUTABLE_ASSIGN_HELPER: &str = "$ks_immutable_assign";

fn ensure_helpers(vm: &mut Vm) -> Res<()> {
    let atom = vm.atoms.intern(IMMUTABLE_ASSIGN_HELPER);
    if vm.global_binding(atom).is_some() {
        return Ok(());
    }
    let source = "(function(){throw new TypeError('Assignment to constant variable');})";
    let program = parse_script_with_proposals(source, &mut vm.atoms, true, vm.proposals)?;
    let chunk = {
        let heap = &mut vm.heap;
        let atoms = &mut vm.atoms;
        crate::compiler::compile_script(&program, heap, atoms, &mut vm.chunks, true)?
    };
    let value = vm.execute_chunk(chunk, Value::UNDEFINED, &[], &mut crate::DefaultHost)?;
    vm.heap.keep_alive_until_job_end(value);
    vm.declare_global(atom, value, true);
    Ok(())
}

type Prepared = FxHashMap<ModuleKey, PreparedModule>;
type PrePrepared = FxHashMap<ModuleKey, (ModuleStaticInfo, PreparedModule)>;
type Modules = FxHashMap<ModuleId, ModuleKind>;
type Loader<'a> = &'a mut dyn ModuleSourceLoader;

struct GraphLoader<'a, 'h> {
    loader: Loader<'a>,
    vm: &'a mut Vm,
    intrinsics: Intrinsics,
    prepared: &'a mut Prepared,
    pre_prepared: &'a mut PrePrepared,
    outer: Option<&'a mut (dyn HostHooks<Vm> + 'h)>,
}

impl ModuleLoader for GraphLoader<'_, '_> {
    fn resolve(&mut self, g: &ModuleGraph, from: ModuleId, req: &ModuleRequest) -> Res<String> {
        let referrer = g.record(from).url.clone();
        let mt = req.mod_type.as_deref();
        self.loader
            .resolve_specifier(&req.specifier, Some(&referrer), mt)
    }
    fn load(&mut self, url: &str, mod_type: Option<&str>) -> Res<ModuleStaticInfo> {
        let key = (url.to_owned(), mod_type.map(str::to_owned));
        if let Some((info, prepared)) = self.pre_prepared.remove(&key) {
            self.prepared.insert(key, prepared);
            return Ok(info);
        }
        let source = self.loader.load_source(url, mod_type)?;
        let host: &mut dyn HostHooks<Vm> = match self.outer.as_deref_mut() {
            Some(host) => host,
            None => &mut crate::DefaultHost,
        };
        let (info, prepared) =
            prepare_module(self.vm, self.intrinsics, mod_type, source, host, Some(url))?;
        self.prepared.insert(key, prepared);
        Ok(info)
    }
}

struct EvalHooks<'a, 'h> {
    loader: &'a mut dyn ModuleSourceLoader,
    deferred_helpers: &'a [ModuleId],
    host_base: u32,
    intrinsics: Intrinsics,
    referrer: String,
    graph: &'a ModuleGraph,
    modules: &'a Modules,
    outer: Option<&'a mut (dyn HostHooks<Vm> + 'h)>,
}

#[allow(clippy::too_many_arguments)]
fn eval_hooks<'a, 'h>(
    loader: &'a mut dyn ModuleSourceLoader,
    deferred_helpers: &'a [ModuleId],
    host_base: u32,
    intrinsics: Intrinsics,
    graph: &'a ModuleGraph,
    modules: &'a Modules,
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
        outer,
    }
}

/// Hands the recorded value to the caller through the VM, which matches it by error.
/// A `JsError` cannot carry it, and two modules may throw errors that compare equal.
fn raise(vm: &mut Vm, failure: EvaluationError) -> JsError {
    if let Some(value) = failure.thrown {
        vm.record_thrown_value(failure.error.clone(), value);
    }
    failure.error
}

impl EvalHooks<'_, '_> {
    fn deferred_module(&self, raw: u32) -> Option<ModuleId> {
        let index = raw.checked_sub(self.host_base)? as usize;
        self.deferred_helpers.get(index).copied()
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
            .map_err(|error| error.message)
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
        let spec = match crate::vm::ops::to_string_value_with_host(vm, self, spec) {
            Ok(value) => value,
            Err(error) => {
                return settle_import(vm, Err(error))?
                    .as_object()
                    .ok_or_else(|| internal("dynamic import did not return a promise"));
            }
        };
        let referrer = referrer
            .map(str::to_owned)
            .or_else(|| (!self.referrer.is_empty()).then(|| self.referrer.clone()));
        let Some(outer) = self.outer.as_deref_mut() else {
            return Err(err(ErrorKind::TypeError, "dynamic import is unavailable"));
        };
        let base = vm.enter_roots();
        vm.root_temp(spec);
        let result = outer.host_import_dynamic(vm, spec, referrer.as_deref(), opts);
        vm.exit_roots(base);
        result
    }
}

pub fn take_thrown_value(vm: &mut Vm, error: &JsError) -> Option<Value> {
    vm.take_thrown_value(error)
}

pub fn error_value(vm: &mut Vm, error: &JsError) -> Value {
    let name = match error.kind {
        ErrorKind::SyntaxError => "SyntaxError",
        ErrorKind::TypeError => "TypeError",
        ErrorKind::ReferenceError => "ReferenceError",
        ErrorKind::RangeError => "RangeError",
        _ => "Error",
    };
    let atom = vm.atoms.intern(name);
    let message = sval(vm, &error.message);
    vm.heap.keep_alive_until_job_end(message);
    let Some(ctor) = vm.global_binding(atom).map(|binding| binding.value) else {
        return message;
    };
    let value = vm
        .call_value(ctor, Value::UNDEFINED, &[message], &mut crate::DefaultHost)
        .unwrap_or(message);
    vm.heap.keep_alive_until_job_end(value);
    value
}

fn promise_from_value(vm: &mut Vm, value: Value, fulfilled: bool) -> Res<Value> {
    let atom = vm.atoms.intern("Promise");
    let promise = vm
        .global_binding(atom)
        .ok_or_else(|| internal("Promise constructor is missing"))?
        .value;
    let name = if fulfilled { "resolve" } else { "reject" };
    let method_atom = vm.atoms.intern(name);
    let method = get_property(vm, &mut crate::DefaultHost, promise, method_atom)?;
    let result = vm.call_value(method, promise, &[value], &mut crate::DefaultHost)?;
    vm.heap.keep_alive_until_job_end(result);
    Ok(result)
}

fn settle_import(vm: &mut Vm, outcome: Res<Value>) -> Res<Value> {
    match outcome {
        Ok(namespace) => promise_from_value(vm, namespace, true),
        Err(error) => {
            let reason = vm
                .take_thrown_value(&error)
                .unwrap_or_else(|| error_value(vm, &error));
            promise_from_value(vm, reason, false)
        }
    }
}

struct EvalHost<'a, 'h>(
    &'a mut Vm,
    EvalHooks<'a, 'h>,
    &'a Modules,
    &'a mut Vec<(ModuleId, Value)>,
);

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
                        self.0.heap.keep_alive_until_job_end(value);
                    }
                    Err(EvaluationError { error, thrown })
                }
            },
            ModuleKind::Json(_) | ModuleKind::Text(_) | ModuleKind::Namespace(_) => Ok(()),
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
                promise_from_value(self.0, reason, false).unwrap_or(Value::UNDEFINED)
            }
        };
        self.0.native_objects.push(promise);
        self.3.push((module, promise));
    }
}

fn unroot_promise(vm: &mut Vm, promise: Value) {
    if let Some(index) = vm
        .native_objects
        .iter()
        .rposition(|v| v.to_bits() == promise.to_bits())
    {
        vm.native_objects.remove(index);
    }
}

pub fn import_request(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    specifier: Value,
    options: Value,
) -> Res<(String, Option<String>)> {
    crate::module::options::import_request(vm, host, specifier, options)
}

fn rejection_failure(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, reason: Value) -> EvaluationError {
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
}

impl ModuleRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn load_and_evaluate(
        &mut self,
        realm: &mut Realm,
        loader: &mut dyn ModuleSourceLoader,
        entry_url: &str,
    ) -> Res<Value> {
        self.load_and_wait(&mut realm.vm, None, loader, entry_url, None)
    }

    /// Loads and evaluates a module graph into `vm` without a `Realm` wrapper.
    pub fn load_and_evaluate_vm(
        &mut self,
        vm: &mut Vm,
        intrinsics: Intrinsics,
        loader: &mut dyn ModuleSourceLoader,
        entry_url: &str,
    ) -> Res<Value> {
        let _ = intrinsics;
        self.load_and_wait(vm, None, loader, entry_url, None)
    }

    /// Loads and evaluates a module graph into `vm`, delegating non-module host hooks to `outer`.
    pub fn load_and_evaluate_vm_with_host(
        &mut self,
        vm: &mut Vm,
        intrinsics: Intrinsics,
        loader: &mut dyn ModuleSourceLoader,
        outer: &mut dyn HostHooks<Vm>,
        entry_url: &str,
    ) -> Res<Value> {
        let _ = intrinsics;
        self.load_and_evaluate_vm_with_host_typed(vm, Some(outer), entry_url, None, loader)
    }

    /// Loads and evaluates a module graph with a typed entry and optional host hooks.
    pub fn load_and_evaluate_vm_with_host_typed<'a, 'h>(
        &mut self,
        vm: &mut Vm,
        host: Option<&'a mut (dyn HostHooks<Vm> + 'h)>,
        specifier: &str,
        module_type: Option<&str>,
        loader: &mut dyn ModuleSourceLoader,
    ) -> Res<Value> {
        self.load_and_wait(vm, host, loader, specifier, module_type)
    }

    /// Parses and compiles a source module ahead of `start_import` and caches the result.
    /// Its compiled chunks stay in the VM arena, so the parse survives atom reclamation while
    /// the caller awaits fetches. Returns static info so the caller can prefetch its requests.
    pub fn prepare_source(
        &mut self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        url: &str,
        module_type: Option<&str>,
        source: &str,
    ) -> Res<ModuleStaticInfo> {
        let key = (url.to_owned(), module_type.map(str::to_owned));
        if let Some(id) = self.graph.lookup_module(url, module_type) {
            return Ok(self.graph.record(id).info.clone());
        }
        if let Some((info, _)) = self.pre_prepared.get(&key) {
            return Ok(info.clone());
        }
        let intrinsics = vm.intrinsics;
        let (info, prepared) = prepare_module(
            vm,
            intrinsics,
            module_type,
            ModuleSource::Source(source.to_owned()),
            host,
            Some(url),
        )?;
        self.pre_prepared.insert(key, (info.clone(), prepared));
        Ok(info)
    }

    pub fn start_import<'h>(
        &mut self,
        vm: &mut Vm,
        mut host: Option<&mut (dyn HostHooks<Vm> + 'h)>,
        loader: &mut dyn ModuleSourceLoader,
        url: &str,
        module_type: Option<&str>,
    ) -> Res<ModuleId> {
        let intrinsics = vm.intrinsics;
        if let Some(id) = self.graph.lookup_module(url, module_type) {
            match self.graph.settled_status(id) {
                Err(failure) => return Err(raise(vm, failure)),
                Ok(
                    ModuleStatus::Evaluated
                    | ModuleStatus::Evaluating
                    | ModuleStatus::EvaluatingAsync,
                ) => {
                    return Ok(id);
                }
                Ok(_) => {}
            }
        }
        self.ensure_seed(vm);
        let seed = self.seed;
        let id = match self.graph.lookup_module(url, module_type) {
            Some(id) => id,
            None => {
                let key = (url.to_owned(), module_type.map(str::to_owned));
                let (info, prepared) = match self.pre_prepared.remove(&key) {
                    Some(entry) => entry,
                    None => {
                        let source = loader.load_source(url, module_type)?;
                        let hooks: &mut dyn HostHooks<Vm> = match host.as_deref_mut() {
                            Some(host) => host,
                            None => &mut crate::DefaultHost,
                        };
                        prepare_module(vm, intrinsics, module_type, source, hooks, Some(url))?
                    }
                };
                let id = self.graph.add_module(url, module_type, info);
                self.prepared.insert(key, prepared);
                id
            }
        };
        {
            let mut graph_loader = GraphLoader {
                loader: &mut *loader,
                vm,
                intrinsics,
                prepared: &mut self.prepared,
                pre_prepared: &mut self.pre_prepared,
                outer: host.as_deref_mut(),
            };
            self.graph.prefetch(id, &mut graph_loader)?;
        }
        self.graph.link(id)?;
        self.process_reachable(vm, seed, id, host.as_deref_mut())?;
        ensure_helpers(vm)?;
        {
            let hooks = eval_hooks(
                &mut *loader,
                &self.deferred_helpers,
                self.host_base,
                intrinsics,
                &self.graph,
                &self.modules,
                host,
            );
            let mut eval_host = EvalHost(vm, hooks, &self.modules, &mut self.pending_async);
            // A synchronous evaluation failure is recorded in the graph by ModuleGraph::evaluate;
            // poll_import returns it with its thrown value preserved.
            let _ = self.graph.evaluate(id, &mut eval_host);
        }
        Ok(id)
    }

    pub fn poll_import<'h>(
        &mut self,
        vm: &mut Vm,
        mut host: Option<&mut (dyn HostHooks<Vm> + 'h)>,
        loader: &mut dyn ModuleSourceLoader,
        id: ModuleId,
    ) -> Res<ImportProgress> {
        loop {
            let mut settled: Vec<(ModuleId, Result<(), EvaluationError>)> = Vec::new();
            let mut index = 0;
            while index < self.pending_async.len() {
                let (module, promise) = self.pending_async[index];
                if !promise.is_object() {
                    self.pending_async.remove(index);
                    unroot_promise(vm, promise);
                    settled.push((
                        module,
                        Err(EvaluationError::from(JsError::new(
                            ErrorKind::InternalError,
                            "async module did not return a promise",
                        ))),
                    ));
                    continue;
                }
                match vm.promise_state(promise) {
                    Some((PromiseState::Fulfilled, _)) => {
                        self.pending_async.remove(index);
                        unroot_promise(vm, promise);
                        settled.push((module, Ok(())));
                    }
                    Some((PromiseState::Rejected, reason)) => {
                        let host_ref: &mut dyn HostHooks<Vm> = match host.as_deref_mut() {
                            Some(host) => host,
                            None => &mut crate::DefaultHost,
                        };
                        let failure = rejection_failure(vm, host_ref, reason);
                        self.pending_async.remove(index);
                        unroot_promise(vm, promise);
                        settled.push((module, Err(failure)));
                    }
                    _ => index += 1,
                }
            }
            if settled.is_empty() {
                break;
            }
            for (module, outcome) in settled {
                let intrinsics = vm.intrinsics;
                let hooks = eval_hooks(
                    &mut *loader,
                    &self.deferred_helpers,
                    self.host_base,
                    intrinsics,
                    &self.graph,
                    &self.modules,
                    host.as_deref_mut(),
                );
                let mut eval_host = EvalHost(vm, hooks, &self.modules, &mut self.pending_async);
                match outcome {
                    Ok(()) => self.graph.async_module_fulfilled(module, &mut eval_host),
                    Err(failure) => self.graph.async_module_rejected(module, failure),
                }
            }
        }
        match self.graph.settled_status(id) {
            Err(failure) => Err(raise(vm, failure)),
            Ok(ModuleStatus::Evaluated) => {
                self.namespace_of(vm, id, false).map(ImportProgress::Done)
            }
            Ok(_) => Ok(ImportProgress::Waiting(
                self.pending_async
                    .iter()
                    .map(|&(_, promise)| promise)
                    .collect(),
            )),
        }
    }

    fn load_and_wait<'h>(
        &mut self,
        vm: &mut Vm,
        mut host: Option<&mut (dyn HostHooks<Vm> + 'h)>,
        loader: &mut dyn ModuleSourceLoader,
        url: &str,
        module_type: Option<&str>,
    ) -> Res<Value> {
        let id = self.start_import(vm, host.as_deref_mut(), loader, url, module_type)?;
        loop {
            match self.poll_import(vm, host.as_deref_mut(), loader, id)? {
                ImportProgress::Done(namespace) => return Ok(namespace),
                ImportProgress::Waiting(_) => {
                    let host_ref: &mut dyn HostHooks<Vm> = match host.as_deref_mut() {
                        Some(host) => host,
                        None => &mut crate::DefaultHost,
                    };
                    let steps = crate::builtins::promise::drain_microtasks(
                        vm,
                        host_ref,
                        SYNC_MICROTASK_STEPS,
                    )?;
                    if steps == 0 {
                        return Err(JsError::new(
                            ErrorKind::InternalError,
                            "module evaluation is still waiting on pending promises",
                        ));
                    }
                }
            }
        }
    }

    pub fn module_id(&self, url: &str, mod_type: Option<&str>) -> Option<ModuleId> {
        self.graph.lookup_module(url, mod_type)
    }

    pub fn namespace(&mut self, vm: &mut Vm, id: ModuleId) -> Res<Value> {
        self.namespace_of(vm, id, false)
    }

    fn push_deferred_helper(&mut self, module: ModuleId) -> Res<u32> {
        let index = self.deferred_helpers.len();
        if index >= HOST_STRIDE as usize {
            return Err(internal("module host table overflow"));
        }
        let raw = self.host_base + index as u32;
        self.deferred_helpers.push(module);
        Ok(raw)
    }

    pub fn dynamic_import(
        &mut self,
        realm: &mut Realm,
        loader: &mut dyn ModuleSourceLoader,
        referrer_url: Option<&str>,
        specifier: Value,
        options: Value,
    ) -> Res<Value> {
        let vm = &mut realm.vm;
        let (text, mod_type) = import_request(vm, &mut crate::DefaultHost, specifier, options)?;
        let url = loader.resolve_specifier(&text, referrer_url, mod_type.as_deref())?;
        let outcome =
            self.load_and_evaluate_vm_with_host_typed(vm, None, &url, mod_type.as_deref(), loader);
        settle_import(vm, outcome)
    }

    fn ensure_seed(&mut self, vm: &mut Vm) {
        if self.seed != 0 {
            return;
        }
        let atom = vm.atoms.intern("$ks_mod_seed");
        let current = vm
            .global_binding(atom)
            .and_then(|binding| binding.value.as_i32())
            .unwrap_or(0);
        let next = current.wrapping_add(1).max(1);
        vm.declare_global(atom, Value::from_i32(next), true);
        self.seed = next as u32;
    }

    fn process_reachable(
        &mut self,
        vm: &mut Vm,
        seed: u32,
        entry: ModuleId,
        mut host: Option<&mut (dyn HostHooks<Vm> + '_)>,
    ) -> Res<()> {
        let new_ids = self.unprocessed(entry);
        if new_ids.is_empty() {
            return Ok(());
        }
        let default_atom = vm.atoms.intern("*default*");
        for &id in &new_ids {
            let key = {
                let record = self.graph.record(id);
                (record.url.clone(), record.mod_type.clone())
            };
            let prepared = self
                .prepared
                .remove(&key)
                .ok_or_else(|| internal("missing prepared module"))?;
            let kind = prepared.kind;
            match kind {
                ModuleKind::Source(chunks) => {
                    let meta = self.build_import_meta(vm, seed, id, &key.0)?;
                    let rename = predeclare_source(vm, seed, &self.graph, id, chunks.link)?;
                    let throw_helper = vm.atoms.intern(IMMUTABLE_ASSIGN_HELPER);
                    rewrite_chunks(vm, chunks, &rename, meta, &prepared.immutable, throw_helper)?;
                }
                ModuleKind::Json(value) | ModuleKind::Text(value) => {
                    let global = mangle_atom(vm, seed, id, default_atom);
                    vm.declare_global(global, value, true);
                }
                ModuleKind::Namespace(_) => {
                    let exports = self.graph.record(id).info.local_exports.clone();
                    register_live_exports(vm, seed, id, &exports);
                }
            }
            self.modules.insert(id, kind);
        }
        self.bind_namespaces(vm, seed, entry, &new_ids)?;
        // Functions exist before any body runs, because a cycle can call them first.
        for id in new_ids {
            if let ModuleKind::Source(chunks) = self.modules[&id] {
                let hooks: &mut dyn HostHooks<Vm> = match host.as_deref_mut() {
                    Some(host) => host,
                    None => &mut crate::DefaultHost,
                };
                run_chunk(vm, chunks.link, hooks)?;
            }
        }
        Ok(())
    }

    fn unprocessed(&self, entry: ModuleId) -> Vec<ModuleId> {
        let (mut ids, mut stack, mut seen) = (Vec::new(), vec![entry], FxHashSet::default());
        while let Some(id) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            if !self.modules.contains_key(&id) {
                ids.push(id);
            }
            let targets = self.graph.record(id).requested_modules.clone();
            for dep in targets.into_iter().flatten() {
                stack.push(dep);
            }
        }
        ids
    }

    /// Builds the namespaces that `import()` of the entry and the imports of `ids` need.
    fn bind_namespaces(
        &mut self,
        vm: &mut Vm,
        seed: u32,
        entry: ModuleId,
        ids: &[ModuleId],
    ) -> Res<()> {
        self.namespace_of(vm, entry, false)?;
        for &id in ids {
            if let ModuleKind::Namespace(_) = self.modules[&id] {
                self.namespace_of(vm, id, false)?;
            }
            let bindings = self.graph.record(id).live_bindings.clone();
            for (&local, resolved) in &bindings {
                let deferred = match resolved.binding {
                    BindingName::Namespace => false,
                    BindingName::DeferredNamespace => true,
                    BindingName::Name(_) => continue,
                };
                let value = self.namespace_of(vm, resolved.module, deferred)?;
                let global = mangle_atom(vm, seed, id, local);
                vm.declare_global(global, value, true);
            }
        }
        Ok(())
    }

    /// Returns a namespace object of a linked module. Building one compiles a script, and most
    /// modules need none, so it happens when something first asks.
    fn namespace_of(&mut self, vm: &mut Vm, id: ModuleId, deferred: bool) -> Res<Value> {
        let built = if deferred {
            &self.deferred_namespaces
        } else {
            &self.namespaces
        };
        if let Some(&value) = built.get(&id) {
            return Ok(value);
        }
        let seed = self.seed;
        let kind = self.modules.get(&id).copied();
        let mut names = Vec::new();
        let value = match kind.ok_or_else(|| internal("module is not linked"))? {
            ModuleKind::Namespace(value) => value,
            _ => {
                names = collect_export_names(&self.graph, id)?;
                if deferred {
                    self.declare_deferred_helper(vm, seed, id)?;
                    build_deferred_namespace(vm, seed, &self.graph, id, &names)?
                } else {
                    build_namespace(vm, seed, &self.graph, id, &names)?
                }
            }
        };
        let global = if deferred {
            self.deferred_namespaces.insert(id, value);
            dns_atom(vm, seed, id)
        } else {
            self.namespaces.insert(id, value);
            ns_atom(vm, seed, id)
        };
        vm.declare_global(global, value, true);
        // An export can be a namespace itself, which the object finds by its global name.
        for name in names {
            let resolved = self.graph.resolve_export(id, &name)?;
            match resolved.map(|resolved| (resolved.module, resolved.binding)) {
                Some((module, BindingName::Namespace)) => self.namespace_of(vm, module, false)?,
                Some((module, BindingName::DeferredNamespace)) => {
                    self.namespace_of(vm, module, true)?
                }
                _ => continue,
            };
        }
        Ok(value)
    }

    fn declare_deferred_helper(&mut self, vm: &mut Vm, seed: u32, id: ModuleId) -> Res<()> {
        let raw = self.push_deferred_helper(id)?;
        let helper = vm.alloc_host_object(HostHandle::new(raw), true);
        vm.heap.keep_alive_until_job_end(helper);
        let atom = defer_helper_atom(vm, seed, id);
        vm.declare_global(atom, helper, true);
        Ok(())
    }

    fn build_import_meta(&mut self, vm: &mut Vm, seed: u32, id: ModuleId, url: &str) -> Res<Atom> {
        let mut header = ObjHeader::new(ObjectKind::Ordinary);
        header.proto = None;
        let object = vm.rooted_alloc_object(SlabClass::Class2, header);
        let object_value = Value::from_object(object);
        vm.heap.keep_alive_until_job_end(object_value);
        let url_value = sval(vm, url);
        vm.heap.keep_alive_until_job_end(url_value);
        let url_atom = vm.atoms.intern("url");
        set_prop(vm, object_value, url_atom, url_value)?;
        let resolve = module_url_resolver(vm, url_value)?;
        vm.heap.keep_alive_until_job_end(resolve);
        let resolve_atom = vm.atoms.intern("resolve");
        set_prop(vm, object_value, resolve_atom, resolve)?;
        let global = vm.atoms.intern(&format!("$ksi${seed}${}", id.0));
        vm.declare_global(global, object_value, true);
        Ok(global)
    }
}
