// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ES module runtime: source, JSON, and text evaluation with live namespace
//! objects, `import.meta`, and dynamic `import()` helpers.

use crate::atom::Atom;
use crate::builtins::json_codec::json_parse_into_heap;
use crate::builtins::sval;
use crate::error::{ErrorKind, JsError};
use crate::heap::{ObjHeader, ObjectKind, SlabClass};
use crate::host::{HostHandle, HostHooks};
use crate::module::graph::{
    BindingName, ModuleGraph, ModuleHost, ModuleId, ModuleLoader, ModuleRequest, ModuleStaticInfo,
    ModuleStatus,
};
use crate::module::host_namespace::{prepare_namespace, register_live_exports};
use crate::module::namespace::{
    build_deferred_namespace, build_namespace, collect_export_names, defer_helper_atom, dns_atom,
    mangle_atom, ns_atom, run_chunk,
};
use crate::module::options::module_options_type;
use crate::module::rewrite::{ImmutableBinding, compile_source, predeclare_source, rewrite_chunks};
use crate::parser::parse_script;
use crate::realm::{Intrinsics, Realm};
use crate::value::{ChunkId, Value};
use crate::vm::{Vm, get_property, set_property};
use rustc_hash::{FxHashMap, FxHashSet};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
type Res<T> = Result<T, JsError>;

const HOST_STRIDE: u32 = 1 << 16;
static NEXT_HOST_BASE: AtomicU32 = AtomicU32::new(1);
fn next_host_base() -> u32 {
    NEXT_HOST_BASE
        .fetch_add(1, Ordering::Relaxed)
        .wrapping_mul(HOST_STRIDE)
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
    Source(ChunkId),
    Json(Value),
    Text(Value),
    Namespace(Value),
}

#[derive(Clone)]
struct PreparedModule {
    kind: ModuleKind,
    immutable: Vec<ImmutableBinding>,
}

#[derive(Clone, Debug)]
enum HostEntry {
    ResolveUrl(String),
    Deferred(ModuleId),
}

type ErrorList = Rc<RefCell<Vec<(JsError, Value)>>>;

pub struct ModuleRuntime {
    graph: ModuleGraph,
    prepared: Prepared,
    modules: Modules,
    namespaces: FxHashMap<ModuleId, Value>,
    deferred_namespaces: FxHashMap<ModuleId, Value>,
    host_entries: Vec<HostEntry>,
    host_base: u32,
    errors: ErrorList,
    seed: u32,
}

impl Default for ModuleRuntime {
    fn default() -> Self {
        Self {
            graph: ModuleGraph::default(),
            prepared: Prepared::default(),
            modules: Modules::default(),
            namespaces: FxHashMap::default(),
            deferred_namespaces: FxHashMap::default(),
            host_entries: Vec::new(),
            host_base: next_host_base(),
            errors: ErrorList::default(),
            seed: 0,
        }
    }
}

fn namespace_cache_atom(vm: &mut Vm, url: &str, mod_type: Option<&str>) -> Atom {
    let key = format!("$ksns${}${}${}", url.len(), url, mod_type.unwrap_or(""));
    vm.atoms.intern(&key)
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
                &text,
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
            let (info, chunk, immutable) = compile_source(vm, &text)?;
            return Ok((
                info,
                PreparedModule {
                    kind: ModuleKind::Source(chunk),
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

const DEFAULT_NAME_HELPER: &str = "$ks_default_name";
const IMMUTABLE_ASSIGN_HELPER: &str = "$ks_immutable_assign";

fn ensure_helpers(vm: &mut Vm) -> Res<()> {
    let helpers = [
        (
            DEFAULT_NAME_HELPER,
            "(function(o,n){if(typeof o==='function'&&Object.getOwnPropertyDescriptor(o,'name')===undefined){Object.defineProperty(o,'name',{value:n,configurable:true});}return o;})",
        ),
        (
            IMMUTABLE_ASSIGN_HELPER,
            "(function(){throw new TypeError('Assignment to constant variable');})",
        ),
    ];
    for (name, source) in helpers {
        let atom = vm.atoms.intern(name);
        if vm.global_binding(atom).is_some() {
            continue;
        }
        let program = parse_script(source, &mut vm.atoms, true)?;
        let chunk = {
            let heap = &mut vm.heap;
            let atoms = &mut vm.atoms;
            crate::compiler::compile_script(&program, heap, atoms, &mut vm.chunks, true)?
        };
        let value = vm.execute_chunk(chunk, Value::UNDEFINED, &[], &mut crate::DefaultHost)?;
        vm.heap.keep_alive_until_job_end(value);
        vm.declare_global(atom, value, true);
    }
    Ok(())
}

type Prepared = FxHashMap<(String, Option<String>), PreparedModule>;
type Modules = FxHashMap<ModuleId, ModuleKind>;
type Loader<'a> = &'a mut dyn ModuleSourceLoader;

struct GraphLoader<'a, 'h> {
    loader: Loader<'a>,
    vm: &'a mut Vm,
    intrinsics: Intrinsics,
    prepared: &'a mut Prepared,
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
        let source = self.loader.load_source(url, mod_type)?;
        let host: &mut dyn HostHooks<Vm> = match self.outer.as_deref_mut() {
            Some(host) => host,
            None => &mut crate::DefaultHost,
        };
        let (info, prepared) = prepare_module(self.vm, self.intrinsics, mod_type, source, host)?;
        self.prepared
            .insert((url.to_owned(), mod_type.map(str::to_owned)), prepared);
        Ok(info)
    }
}

struct EvalHooks<'a, 'h> {
    loader: &'a mut dyn ModuleSourceLoader,
    referrers: &'a [HostEntry],
    host_base: u32,
    intrinsics: Intrinsics,
    referrer: String,
    local: Option<Box<ModuleRuntime>>,
    graph: &'a ModuleGraph,
    modules: &'a Modules,
    errors: ErrorList,
    outer: Option<&'a mut (dyn HostHooks<Vm> + 'h)>,
}

#[allow(clippy::too_many_arguments)]
fn eval_hooks<'a, 'h>(
    loader: &'a mut dyn ModuleSourceLoader,
    referrers: &'a [HostEntry],
    host_base: u32,
    intrinsics: Intrinsics,
    graph: &'a ModuleGraph,
    modules: &'a Modules,
    errors: ErrorList,
    outer: Option<&'a mut (dyn HostHooks<Vm> + 'h)>,
) -> EvalHooks<'a, 'h> {
    EvalHooks {
        loader,
        referrers,
        host_base,
        intrinsics,
        referrer: String::new(),
        local: None,
        graph,
        modules,
        errors,
        outer,
    }
}

fn thrown_for(errors: &ErrorList, error: &JsError) -> Option<Value> {
    errors
        .borrow()
        .iter()
        .rev()
        .find(|(entry, _)| entry == error)
        .map(|(_, value)| *value)
}

impl EvalHooks<'_, '_> {
    fn entry_for(&self, raw: u32) -> Option<HostEntry> {
        let index = raw.checked_sub(self.host_base)? as usize;
        self.referrers.get(index).cloned()
    }
    fn ensure_deferred(&mut self, vm: &mut Vm, module: ModuleId) -> Res<()> {
        let modules = self.modules;
        let graph = self.graph;
        let errors = Rc::clone(&self.errors);
        let mut async_results = Vec::new();
        let hooks = EvalHooks {
            loader: &mut *self.loader,
            referrers: self.referrers,
            host_base: self.host_base,
            intrinsics: self.intrinsics,
            referrer: String::new(),
            local: None,
            graph,
            modules,
            errors,
            outer: self.outer.as_deref_mut(),
        };
        let mut host = EvalHost(vm, hooks, modules, &mut async_results);
        graph.ensure_deferred(module, &mut host)
    }
    fn resolve_url(&mut self, vm: &mut Vm, referrer: &str, args: &[Value]) -> Res<Value> {
        let spec = args.first().copied().unwrap_or(Value::UNDEFINED);
        let value = crate::vm::ops::to_string_value(vm, spec)?;
        let id = value
            .as_string()
            .ok_or_else(|| err(ErrorKind::TypeError, "bad spec"))?;
        let text = vm.heap.strings.to_rust_string_lossy(id);
        let resolved = self.loader.resolve_specifier(&text, Some(referrer), None)?;
        Ok(sval(vm, &resolved))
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
        random_f64() -> f64;
    }
    fn host_call_method(
        &mut self,
        vm: &mut Vm,
        h: HostHandle,
        recv: Value,
        p: crate::atom::Atom,
        args: &[Value],
    ) -> Option<Res<Value>> {
        self.outer
            .as_deref_mut()
            .and_then(|o| o.host_call_method(vm, h, recv, p, args))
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
        let raw = h.raw();
        if let Some(entry) = self.entry_for(raw) {
            return match entry {
                HostEntry::ResolveUrl(referrer) => self.resolve_url(vm, &referrer, args),
                HostEntry::Deferred(module) => match self.ensure_deferred(vm, module) {
                    Ok(()) => Ok(Value::UNDEFINED),
                    Err(error) => {
                        if let Some(value) = thrown_for(&self.errors, &error) {
                            vm.record_thrown_value(error.clone(), value);
                        }
                        Err(error)
                    }
                },
            };
        }
        let local_entry = self
            .local
            .as_ref()
            .and_then(|runtime| runtime.host_entry_for(raw));
        let Some(entry) = local_entry else {
            if let Some(outer) = self.outer.as_deref_mut() {
                return outer.host_call(vm, h, this, args);
            }
            return Err(err(ErrorKind::TypeError, "unknown module host hook"));
        };
        match entry {
            HostEntry::ResolveUrl(referrer) => self.resolve_url(vm, &referrer, args),
            HostEntry::Deferred(module) => {
                let local_errors = self
                    .local
                    .as_ref()
                    .map(|runtime| Rc::clone(&runtime.errors));
                let result = {
                    let loader = &mut *self.loader;
                    let intrinsics = self.intrinsics;
                    let Some(runtime) = self.local.as_ref() else {
                        return Err(err(ErrorKind::TypeError, "unknown module host hook"));
                    };
                    runtime.ensure_deferred_module(vm, intrinsics, loader, module)
                };
                match result {
                    Ok(()) => Ok(Value::UNDEFINED),
                    Err(error) => {
                        let thrown = local_errors
                            .as_ref()
                            .and_then(|errors| thrown_for(errors, &error))
                            .or_else(|| thrown_for(&self.errors, &error));
                        if let Some(value) = thrown {
                            vm.record_thrown_value(error.clone(), value);
                        }
                        Err(error)
                    }
                }
            }
        }
    }
    fn host_import_dynamic(
        &mut self,
        vm: &mut Vm,
        spec: Value,
        referrer: Option<&str>,
        opts: Value,
    ) -> Result<crate::value::ObjectId, JsError> {
        let referrer = referrer
            .map(str::to_owned)
            .or_else(|| (!self.referrer.is_empty()).then(|| self.referrer.clone()));
        let runtime = self
            .local
            .get_or_insert_with(|| Box::new(ModuleRuntime::new()));
        let outcome = runtime.import_module(
            vm,
            self.intrinsics,
            &mut *self.loader,
            referrer.as_deref(),
            spec,
            opts,
        );
        let runtime_errors = Rc::clone(&runtime.errors);
        let (value, fulfilled) = match outcome {
            Ok(namespace) => (namespace, true),
            Err(error) => {
                let thrown = vm
                    .take_thrown_value(&error)
                    .or_else(|| thrown_for(&runtime_errors, &error))
                    .or_else(|| thrown_for(&self.errors, &error));
                match thrown {
                    Some(value) => (value, false),
                    None => (error_value(vm, &error), false),
                }
            }
        };
        promise_from_value(vm, value, fulfilled)?
            .as_object()
            .ok_or_else(|| internal("dynamic import did not return a promise"))
    }
}

fn error_value(vm: &mut Vm, error: &JsError) -> Value {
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

type AsyncResult = (ModuleId, Option<JsError>);

struct EvalHost<'a, 'h>(
    &'a mut Vm,
    EvalHooks<'a, 'h>,
    &'a Modules,
    &'a mut Vec<AsyncResult>,
);

impl ModuleHost for EvalHost<'_, '_> {
    fn execute(&mut self, graph: &ModuleGraph, module: ModuleId) -> Res<()> {
        let kind = self
            .2
            .get(&module)
            .copied()
            .ok_or_else(|| internal("missing module"))?;
        self.1.referrer = graph.record(module).url.clone();
        match kind {
            ModuleKind::Source(chunk) => match run_chunk(self.0, chunk, &mut self.1) {
                Ok(_) => Ok(()),
                Err(error) => {
                    if let Some(value) = self.0.take_thrown_value(&error) {
                        self.0.heap.keep_alive_until_job_end(value);
                        self.1.errors.borrow_mut().push((error.clone(), value));
                        self.0.record_thrown_value(error.clone(), value);
                    }
                    Err(error)
                }
            },
            ModuleKind::Json(_) | ModuleKind::Text(_) | ModuleKind::Namespace(_) => Ok(()),
        }
    }
    fn execute_async(&mut self, graph: &ModuleGraph, module: ModuleId) {
        let result = self.execute(graph, module).err();
        self.3.push((module, result));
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
        let (_, namespace) = self.evaluate_vm(
            &mut realm.vm,
            realm.intrinsics,
            loader,
            None,
            entry_url,
            None,
        )?;
        Ok(namespace)
    }

    /// Loads and evaluates a module graph into `vm` without a `Realm` wrapper.
    pub fn load_and_evaluate_vm(
        &mut self,
        vm: &mut Vm,
        intrinsics: Intrinsics,
        loader: &mut dyn ModuleSourceLoader,
        entry_url: &str,
    ) -> Res<Value> {
        let (_, namespace) = self.evaluate_vm(vm, intrinsics, loader, None, entry_url, None)?;
        Ok(namespace)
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
        let intrinsics = vm.intrinsics;
        let (_, namespace) =
            self.evaluate_vm(vm, intrinsics, loader, host, specifier, module_type)?;
        Ok(namespace)
    }

    pub fn module_id(&self, url: &str, mod_type: Option<&str>) -> Option<ModuleId> {
        self.graph.lookup_module(url, mod_type)
    }

    pub fn namespace(&self, id: ModuleId) -> Option<Value> {
        self.namespaces.get(&id).copied()
    }

    fn host_entry_for(&self, raw: u32) -> Option<HostEntry> {
        let index = raw.checked_sub(self.host_base)? as usize;
        self.host_entries.get(index).cloned()
    }

    fn push_host_entry(&mut self, entry: HostEntry) -> Res<u32> {
        let index = self.host_entries.len();
        if index >= HOST_STRIDE as usize {
            return Err(internal("module host table overflow"));
        }
        let raw = self.host_base + index as u32;
        self.host_entries.push(entry);
        Ok(raw)
    }

    fn ensure_deferred_module(
        &self,
        vm: &mut Vm,
        intrinsics: Intrinsics,
        loader: &mut dyn ModuleSourceLoader,
        module: ModuleId,
    ) -> Res<()> {
        let errors = Rc::clone(&self.errors);
        let mut async_results = Vec::new();
        let hooks = eval_hooks(
            loader,
            &self.host_entries,
            self.host_base,
            intrinsics,
            &self.graph,
            &self.modules,
            errors,
            None,
        );
        let mut host = EvalHost(vm, hooks, &self.modules, &mut async_results);
        self.graph.ensure_deferred(module, &mut host)
    }

    pub fn dynamic_import(
        &mut self,
        realm: &mut Realm,
        loader: &mut dyn ModuleSourceLoader,
        referrer_url: Option<&str>,
        specifier: Value,
        options: Value,
    ) -> Res<Value> {
        let outcome = self.import_module(
            &mut realm.vm,
            realm.intrinsics,
            loader,
            referrer_url,
            specifier,
            options,
        );
        match outcome {
            Ok(namespace) => promise_from_value(&mut realm.vm, namespace, true),
            Err(error) => {
                let value = realm
                    .vm
                    .take_thrown_value(&error)
                    .unwrap_or_else(|| error_value(&mut realm.vm, &error));
                promise_from_value(&mut realm.vm, value, false)
            }
        }
    }

    fn import_module(
        &mut self,
        vm: &mut Vm,
        intrinsics: Intrinsics,
        loader: &mut dyn ModuleSourceLoader,
        referrer_url: Option<&str>,
        specifier: Value,
        options: Value,
    ) -> Res<Value> {
        let spec = crate::vm::ops::to_string_value(vm, specifier)?;
        let spec_id = spec
            .as_string()
            .ok_or_else(|| err(ErrorKind::TypeError, "bad spec"))?;
        let text = vm.heap.strings.to_rust_string_lossy(spec_id);
        let mod_type = module_options_type(vm, options)?;
        let url = loader.resolve_specifier(&text, referrer_url, mod_type.as_deref())?;
        if self
            .graph
            .lookup_module(&url, mod_type.as_deref())
            .is_none()
        {
            let atom = namespace_cache_atom(vm, &url, mod_type.as_deref());
            if let Some(binding) = vm.global_binding(atom)
                && binding.defined
                && !binding.value.is_undefined()
            {
                return Ok(binding.value);
            }
        }
        let (_, namespace) =
            self.evaluate_vm(vm, intrinsics, loader, None, &url, mod_type.as_deref())?;
        Ok(namespace)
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

    fn evaluate_vm<'a, 'h>(
        &mut self,
        vm: &mut Vm,
        intrinsics: Intrinsics,
        loader: &mut dyn ModuleSourceLoader,
        mut outer: Option<&'a mut (dyn HostHooks<Vm> + 'h)>,
        url: &str,
        mod_type: Option<&str>,
    ) -> Res<(ModuleId, Value)> {
        if let Some(id) = self.graph.lookup_module(url, mod_type) {
            let ready = {
                let record = self.graph.record(id);
                record.status == ModuleStatus::Evaluated && record.evaluation_error.is_none()
            };
            if ready && let Some(namespace) = self.namespaces.get(&id).copied() {
                return Ok((id, namespace));
            }
        }
        self.ensure_seed(vm);
        let seed = self.seed;
        let id = match self.graph.lookup_module(url, mod_type) {
            Some(id) => id,
            None => {
                let source = loader.load_source(url, mod_type)?;
                let (info, prepared) = {
                    let host: &mut dyn HostHooks<Vm> = match outer.as_deref_mut() {
                        Some(host) => host,
                        None => &mut crate::DefaultHost,
                    };
                    prepare_module(vm, intrinsics, mod_type, source, host)?
                };
                let id = self.graph.add_module(url, mod_type, info);
                self.prepared
                    .insert((url.to_owned(), mod_type.map(str::to_owned)), prepared);
                id
            }
        };
        {
            let mut gl = GraphLoader {
                loader: &mut *loader,
                vm,
                intrinsics,
                prepared: &mut self.prepared,
                outer: outer.as_deref_mut(),
            };
            self.graph.prefetch(id, &mut gl)?;
        }
        self.graph.link(id)?;
        self.process_reachable(vm, seed, id)?;
        ensure_helpers(vm)?;
        let errors = Rc::clone(&self.errors);
        let mut async_results: Vec<AsyncResult> = Vec::new();
        {
            let hooks = eval_hooks(
                &mut *loader,
                &self.host_entries,
                self.host_base,
                intrinsics,
                &self.graph,
                &self.modules,
                Rc::clone(&errors),
                outer.as_deref_mut(),
            );
            let mut host = EvalHost(vm, hooks, &self.modules, &mut async_results);
            self.graph.evaluate(id, &mut host)?;
        }
        while !async_results.is_empty() {
            for (module, error) in std::mem::take(&mut async_results) {
                if let Some(error) = error {
                    self.graph.async_module_rejected(module, error);
                    continue;
                }
                let hooks = eval_hooks(
                    &mut *loader,
                    &self.host_entries,
                    self.host_base,
                    intrinsics,
                    &self.graph,
                    &self.modules,
                    Rc::clone(&errors),
                    outer.as_deref_mut(),
                );
                let mut host = EvalHost(vm, hooks, &self.modules, &mut async_results);
                self.graph.async_module_fulfilled(module, &mut host);
            }
        }
        let hooks = eval_hooks(
            &mut *loader,
            &self.host_entries,
            self.host_base,
            intrinsics,
            &self.graph,
            &self.modules,
            Rc::clone(&errors),
            outer,
        );
        let mut host = EvalHost(vm, hooks, &self.modules, &mut async_results);
        self.graph.evaluate(id, &mut host)?;
        let namespace = self
            .namespaces
            .get(&id)
            .copied()
            .ok_or_else(|| internal("missing entry namespace"))?;
        Ok((id, namespace))
    }

    fn process_reachable(&mut self, vm: &mut Vm, seed: u32, entry: ModuleId) -> Res<()> {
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
                ModuleKind::Source(chunk) => {
                    let meta = self.build_import_meta(vm, seed, id, &key.0)?;
                    let rename = predeclare_source(vm, seed, &self.graph, id, chunk)?;
                    let throw_helper = vm.atoms.intern(IMMUTABLE_ASSIGN_HELPER);
                    rewrite_chunks(vm, chunk, &rename, meta, &prepared.immutable, throw_helper)?;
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
            if !matches!(kind, ModuleKind::Namespace(_)) {
                let helper_raw = self.push_host_entry(HostEntry::Deferred(id))?;
                let helper = vm.alloc_host_object(HostHandle::new(helper_raw), true);
                vm.heap.keep_alive_until_job_end(helper);
                let helper_atom = defer_helper_atom(vm, seed, id);
                vm.declare_global(helper_atom, helper, true);
            }
            self.modules.insert(id, kind);
        }
        self.build_namespaces(vm, seed, &new_ids)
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

    fn build_namespaces(&mut self, vm: &mut Vm, seed: u32, ids: &[ModuleId]) -> Res<()> {
        for &id in ids {
            let (value, deferred) = match self.modules[&id] {
                ModuleKind::Namespace(ns) => (ns, ns),
                _ => {
                    let names = collect_export_names(&self.graph, id)?;
                    let value = build_namespace(vm, seed, &self.graph, id, &names)?;
                    let deferred = build_deferred_namespace(vm, seed, &self.graph, id, &names)?;
                    (value, deferred)
                }
            };
            self.namespaces.insert(id, value);
            self.deferred_namespaces.insert(id, deferred);
        }
        for &id in ids {
            let value = self.namespaces[&id];
            let global = ns_atom(vm, seed, id);
            vm.declare_global(global, value, true);
            let deferred = self.deferred_namespaces[&id];
            let deferred_global = dns_atom(vm, seed, id);
            vm.declare_global(deferred_global, deferred, true);
            let record = self.graph.record(id);
            let cache = namespace_cache_atom(vm, &record.url, record.mod_type.as_deref());
            vm.declare_global(cache, value, true);
        }
        for &id in ids {
            let bindings = self.graph.record(id).live_bindings.clone();
            for (&local, resolved) in &bindings {
                let value = match resolved.binding {
                    BindingName::Namespace => self.namespaces[&resolved.module],
                    BindingName::DeferredNamespace => self.deferred_namespaces[&resolved.module],
                    BindingName::Name(_) => continue,
                };
                let global = mangle_atom(vm, seed, id, local);
                vm.declare_global(global, value, true);
            }
        }
        Ok(())
    }

    fn build_import_meta(&mut self, vm: &mut Vm, seed: u32, id: ModuleId, url: &str) -> Res<Atom> {
        let raw = self.push_host_entry(HostEntry::ResolveUrl(url.to_owned()))?;
        let mut header = ObjHeader::new(ObjectKind::Ordinary);
        header.proto = None;
        let object = vm.rooted_alloc_object(SlabClass::Class2, header);
        let object_value = Value::from_object(object);
        vm.heap.keep_alive_until_job_end(object_value);
        let url_value = sval(vm, url);
        vm.heap.keep_alive_until_job_end(url_value);
        let url_atom = vm.atoms.intern("url");
        set_prop(vm, object_value, url_atom, url_value)?;
        let resolve = vm.alloc_host_object(HostHandle::new(raw), true);
        vm.heap.keep_alive_until_job_end(resolve);
        let resolve_atom = vm.atoms.intern("resolve");
        set_prop(vm, object_value, resolve_atom, resolve)?;
        let global = vm.atoms.intern(&format!("$ksi${seed}${}", id.0));
        vm.declare_global(global, object_value, true);
        Ok(global)
    }
}
