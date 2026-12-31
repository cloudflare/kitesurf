// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ES module runtime: source, JSON, and text evaluation with live namespace
//! objects, `import.meta`, and dynamic `import()` helpers.
mod eval_host;
pub use eval_host::error_value;
use eval_host::{EvalHost, eval_hooks, rejection_failure, settle_import};

use crate::atom::Atom;
use crate::builtins::json_codec::json_parse_into_heap;
use crate::builtins::object::define_data;
use crate::builtins::promise::module_url_resolver;
use crate::builtins::sval;
use crate::error::{ErrorKind, JsError};
use crate::heap::{ObjHeader, ObjectKind, PromiseState, SlabClass};
use crate::host::{HostHandle, HostHooks};
use crate::shape::PropertyFlags;
pub use crate::module::graph::ModuleId;
use crate::module::graph::{
    BindingName, EvaluationError, ModuleGraph, ModuleKey, ModuleLoader, ModuleRequest,
    ModuleStaticInfo, ModuleStatus,
};
use crate::module::host_namespace::{prepare_namespace, register_live_exports};
use crate::module::namespace::{
    build_deferred_namespace, build_namespace, collect_export_names, dns_atom, mangle_atom,
    ns_atom, run_chunk,
};
use crate::compiler::{compile_linked_module, module_root_bindings};
use crate::parser::ast::Program;
use crate::parser::parse_module_with_proposals;
use crate::realm::{Intrinsics, Realm};
use crate::value::{ChunkId, Value};
use crate::SmallMap;
use crate::vm::Vm;
use crate::collections::{FxHashMap, FxHashSet};
use core::cell::RefCell;
use core::sync::atomic::{AtomicU32, Ordering};
use alloc::{format, vec};
use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;
type Res<T> = Result<T, JsError>;

pub(super) const HOST_STRIDE: u32 = 1 << 16;
/// Keeps these handles apart from the ones of the embedder, which it counts up from zero.
pub(super) const HOST_HANDLE_BIT: u32 = 1 << 31;
pub(super) const HOST_RANGES: u32 = HOST_HANDLE_BIT / HOST_STRIDE;
const SYNC_MICROTASK_STEPS: usize = 4096;
static NEXT_MODULE_SEED: AtomicU32 = AtomicU32::new(1);
fn next_module_seed() -> u32 {
    loop {
        let current = NEXT_MODULE_SEED.load(Ordering::Relaxed);
        let next = if current == u32::MAX { 1 } else { current + 1 };
        if NEXT_MODULE_SEED
            .compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            return current;
        }
    }
}

pub(super) struct HostPool {
    pub(super) free: Vec<u32>,
    pub(super) next: u32,
}
impl HostPool {
    pub(super) fn alloc(&mut self) -> Option<u32> {
        let slot = self.next;
        if slot < HOST_RANGES {
            self.next = slot + 1;
            return Some(slot);
        }
        self.free.pop()
    }
}
/// Tracks which handle ranges live runtimes own, so ranges never overlap and are reused.
pub(super) static HOST_POOL: crate::platform::SharedSlot<HostPool> =
    crate::platform::SharedSlot::new(HostPool {
        free: Vec::new(),
        next: 0,
    });

fn alloc_host_base() -> Res<u32> {
    let slot = HOST_POOL
        .with_mut(HostPool::alloc)
        .ok_or_else(|| internal("module host range pool exhausted"))?;
    Ok((slot * HOST_STRIDE) | HOST_HANDLE_BIT)
}

fn free_host_base(base: u32) {
    let slot = (base & !HOST_HANDLE_BIT) / HOST_STRIDE;
    HOST_POOL.with_mut(|pool| pool.free.push(slot));
}

pub(super) fn deferred_helper_id(helpers: &[ModuleId], base: u32, raw: u32) -> Option<ModuleId> {
    helpers.get(raw.checked_sub(base)? as usize).copied()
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
    Json,
    Text,
    Namespace(Value, Option<u32>),
}

#[derive(Clone, Copy)]
struct SourceChunks {
    link: ChunkId,
    body: ChunkId,
}

struct PreparedModule {
    kind: PreparedKind,
}

enum PreparedKind {
    Source(PreparedSource),
    Json(Value, Option<u32>),
    Text(Value, Option<u32>),
    Namespace(Value, Option<u32>),
}

struct PreparedSource {
    program: Option<Program>,
    source: String,
}

pub enum ImportProgress {
    Done(Value),
    Waiting(Vec<Value>),
}

#[derive(Default)]
pub struct ModuleRuntime {
    graph: ModuleGraph,
    prepared: Prepared,
    modules: Modules,
    namespaces: SmallMap<ModuleId, (Value, Option<u32>)>,
    deferred_namespaces: SmallMap<ModuleId, (Value, Option<u32>)>,
    pub(super) deferred_helpers: Vec<ModuleId>,
    // 0 until the first deferred helper, then a HOST_HANDLE_BIT base.
    pub(super) host_base: u32,
    seed: u32,
    pending_async: Vec<(ModuleId, Value, Option<u32>)>,
    error_roots: RefCell<Vec<u32>>,
}

impl Drop for ModuleRuntime {
    fn drop(&mut self) {
        if self.host_base != 0 {
            free_host_base(self.host_base);
        }
    }
}

/// Keeps the names that live bindings and export resolution hold as atoms.
fn record_module_atoms(vm: &mut Vm, info: &ModuleStaticInfo) {
    for &(_, _, atom) in &info.imports {
        vm.module_atoms.push(atom);
    }
    for &(_, atom) in &info.local_exports {
        vm.module_atoms.push(atom);
    }
}
fn default_module_info(vm: &mut Vm) -> ModuleStaticInfo {
    let atom = vm.atoms.intern("*default*");
    let mut info = ModuleStaticInfo::default();
    info.local_exports.push(("default".to_owned(), atom));
    info
}
fn import_meta_atom(vm: &mut Vm, seed: u32, id: ModuleId) -> Atom {
    let name = format!("\0ksi${seed}${}", id.0);
    crate::module::namespace::intern_module_slot_atom(vm, &name)
}

/// Resolves each root binding to its mangled global name and lists the slots to declare.
fn predeclare_source(
    vm: &mut Vm,
    seed: u32,
    graph: &ModuleGraph,
    id: ModuleId,
    program: &Program,
) -> Res<ModulePlan> {
    let bindings = module_root_bindings(program, &mut vm.atoms)?;
    let mut rename = FxHashMap::default();
    let mut globals = Vec::new();
    for (atom, is_var) in bindings {
        let (entry, module_target) = {
            let record = graph.record(id);
            let entry = record.live_bindings.get(&atom).copied();
            let target = entry.map(|resolved| resolved.module);
            (entry, target)
        };
        let binding = entry.map(|resolved| resolved.binding);
        let replacement = match (binding, module_target) {
            (Some(BindingName::Name(target)), Some(module)) => {
                mangle_atom(vm, seed, module, target)
            }
            _ => {
                let global = mangle_atom(vm, seed, id, atom);
                let defined = is_var && binding.is_none();
                globals.push((global, defined));
                global
            }
        };
        rename.insert(atom, replacement);
    }
    Ok((rename, globals))
}

pub(super) fn push_error_root(vm: &mut Vm, error_roots: &RefCell<Vec<u32>>, value: Value) {
    if let Some(slot) = vm.add_module_root(value) {
        error_roots.borrow_mut().push(slot);
    }
}
fn release_prepared_root(vm: &mut Vm, kind: PreparedKind) {
    match kind {
        PreparedKind::Source(_) => {}
        PreparedKind::Json(_, root)
        | PreparedKind::Text(_, root)
        | PreparedKind::Namespace(_, root) => vm.remove_module_root(root),
    }
}
fn insert_prepared(vm: &mut Vm, prepared: &mut Prepared, key: ModuleKey, entry: PreparedModule) {
    if let Some(previous) = prepared.insert(key, entry) {
        release_prepared_root(vm, previous.kind);
    }
}
fn prepare_module(
    vm: &mut Vm,
    intrinsics: Intrinsics,
    mod_type: Option<&str>,
    source: ModuleSource,
    host: &mut dyn HostHooks<Vm>,
) -> Res<(ModuleStaticInfo, PreparedModule)> {
    match (source, mod_type) {
        (ModuleSource::Namespace(value), _) => {
            let info = prepare_namespace(vm, host, value)?;
            let root = vm.add_module_root(value);
            Ok((
                info,
                PreparedModule {
                    kind: PreparedKind::Namespace(value, root),
                },
            ))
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
            let parsed = match parsed {
                Ok(value) => {
                    let root = vm.add_module_root(value);
                    vm.exit_roots(base);
                    Ok((value, root))
                }
                Err(error) => {
                    vm.exit_roots(base);
                    Err(error)
                }
            };
            let (value, root) = parsed?;
            Ok((
                default_module_info(vm),
                PreparedModule {
                    kind: PreparedKind::Json(value, root),
                },
            ))
        }
        (ModuleSource::Text(text), _) => {
            let value = Value::from_string(vm.heap.strings.intern_str(&text));
            let root = vm.add_module_root(value);
            Ok((
                default_module_info(vm),
                PreparedModule {
                    kind: PreparedKind::Text(value, root),
                },
            ))
        }
        (ModuleSource::Source(text), None) => {
            let program = parse_module_with_proposals(&text, &mut vm.atoms, vm.proposals)?;
            let info = crate::module::graph::extract_module_info(&program, &mut vm.atoms)?;
            Ok((
                info,
                PreparedModule {
                    kind: PreparedKind::Source(PreparedSource {
                        program: Some(program),
                        source: text,
                    }),
                },
            ))
        }
        (ModuleSource::Source(_), Some(other)) => Err(err(
            ErrorKind::SyntaxError,
            &format!("Unsupported module type '{other}'"),
        )),
    }
}

type Prepared = FxHashMap<ModuleKey, PreparedModule>;
type Modules = FxHashMap<ModuleId, ModuleKind>;
type Loader<'a> = &'a mut dyn ModuleSourceLoader;
type ModulePlan = (FxHashMap<Atom, Atom>, Vec<(Atom, bool)>);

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
        record_module_atoms(self.vm, &info);
        insert_prepared(
            self.vm,
            self.prepared,
            (url.to_owned(), mod_type.map(str::to_owned)),
            prepared,
        );
        Ok(info)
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

pub fn take_thrown_value(vm: &mut Vm, error: &JsError) -> Option<Value> {
    vm.take_thrown_value(error)
}

pub fn import_request(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    specifier: Value,
    options: Value,
) -> Res<(String, Option<String>)> {
    crate::module::options::import_request(vm, host, specifier, options)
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
        self.ensure_seed();
        let seed = self.seed;
        let id = match self.graph.lookup_module(url, module_type) {
            Some(id) => id,
            None => {
                let source = loader.load_source(url, module_type)?;
                let (info, prepared) = {
                    let hooks: &mut dyn HostHooks<Vm> = match host.as_deref_mut() {
                        Some(host) => host,
                        None => &mut crate::DefaultHost,
                    };
                    prepare_module(vm, intrinsics, module_type, source, hooks)?
                };
                record_module_atoms(vm, &info);
                let id = match self.graph.add_module(url, module_type, info) {
                    Ok(id) => id,
                    Err(error) => {
                        release_prepared_root(vm, prepared.kind);
                        return Err(error);
                    }
                };
                insert_prepared(
                    vm,
                    &mut self.prepared,
                    (url.to_owned(), module_type.map(str::to_owned)),
                    prepared,
                );
                id
            }
        };
        {
            let mut graph_loader = GraphLoader {
                loader: &mut *loader,
                vm,
                intrinsics,
                prepared: &mut self.prepared,
                outer: host.as_deref_mut(),
            };
            self.graph.prefetch(id, &mut graph_loader)?;
        }
        self.graph.link(id)?;
        self.process_reachable(vm, seed, id, host.as_deref_mut())?;
        {
            let hooks = eval_hooks(
                &mut *loader,
                &self.deferred_helpers,
                self.host_base,
                intrinsics,
                &self.graph,
                &self.modules,
                &self.error_roots,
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
                let (module, promise, root) = self.pending_async[index];
                if !promise.is_object() {
                    self.pending_async.remove(index);
                    vm.remove_module_root(root);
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
                        vm.remove_module_root(root);
                        settled.push((module, Ok(())));
                    }
                    Some((PromiseState::Rejected, reason)) => {
                        let host_ref: &mut dyn HostHooks<Vm> = match host.as_deref_mut() {
                            Some(host) => host,
                            None => &mut crate::DefaultHost,
                        };
                        let failure = rejection_failure(vm, host_ref, reason);
                        push_error_root(vm, &self.error_roots, reason);
                        self.pending_async.remove(index);
                        vm.remove_module_root(root);
                        settled.push((module, Err(failure)));
                    }
                    Some((PromiseState::Pending, _)) => index += 1,
                    None => {
                        self.pending_async.remove(index);
                        vm.remove_module_root(root);
                        settled.push((
                            module,
                            Err(EvaluationError::from(JsError::new(
                                ErrorKind::InternalError,
                                "async module did not return a promise",
                            ))),
                        ));
                    }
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
                    &self.error_roots,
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
            Ok(ModuleStatus::Evaluated) => self
                .namespace_of(vm, host, id, false)
                .map(ImportProgress::Done),
            Ok(_) => Ok(ImportProgress::Waiting(
                self.pending_async
                    .iter()
                    .map(|&(_, promise, _)| promise)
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

    /// Whether any loaded module still holds a parsed AST waiting to be compiled.
    pub fn has_prepared(&self) -> bool {
        self.prepared.values().any(|prepared| {
            matches!(&prepared.kind, PreparedKind::Source(source) if source.program.is_some())
        })
    }

    /// Drops the parsed ASTs of prepared modules, keeping the text to parse them again.
    pub fn release_prepared_programs(&mut self) {
        for prepared in self.prepared.values_mut() {
            if let PreparedKind::Source(source) = &mut prepared.kind {
                source.program = None;
            }
        }
    }

    pub fn namespace(&mut self, vm: &mut Vm, id: ModuleId) -> Res<Value> {
        self.namespace_of(vm, None, id, false)
    }

    pub(super) fn push_deferred_helper(&mut self, module: ModuleId) -> Res<u32> {
        let index = self.deferred_helpers.len();
        if index >= HOST_STRIDE as usize {
            return Err(internal("module host table overflow"));
        }
        if self.host_base == 0 {
            self.host_base = alloc_host_base()?;
        }
        let raw = self
            .host_base
            .checked_add(index as u32)
            .ok_or_else(|| internal("module host table overflow"))?;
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
        Ok(settle_import(vm, &mut crate::DefaultHost, outcome))
    }

    #[cfg(test)]
    pub(crate) fn has_namespace(&self, id: ModuleId) -> bool {
        self.namespaces.contains_key(&id)
    }

    fn ensure_seed(&mut self) {
        if self.seed == 0 {
            self.seed = next_module_seed();
        }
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
            let kind = match prepared.kind {
                PreparedKind::Source(source) => {
                    let program = match source.program {
                        Some(program) => program,
                        None => parse_module_with_proposals(
                            &source.source,
                            &mut vm.atoms,
                            vm.proposals,
                        )?,
                    };
                    let meta = import_meta_atom(vm, seed, id);
                    let (rename, globals) = predeclare_source(vm, seed, &self.graph, id, &program)?;
                    let first = vm.chunks.mark();
                    let (link, body) = compile_linked_module(
                        &program,
                        &mut vm.heap,
                        &mut vm.atoms,
                        &mut vm.chunks,
                        &rename,
                        meta,
                    )?;
                    vm.attach_source(first, &source.source);
                    vm.set_source_url(first, key.0.as_str());
                    vm.chunks.hold(link);
                    vm.chunks.hold(body);
                    for (global, defined) in globals {
                        vm.declare_global(global, Value::UNDEFINED, defined);
                    }
                    self.build_import_meta(vm, seed, id, &key.0)?;
                    ModuleKind::Source(SourceChunks { link, body })
                }
                PreparedKind::Json(value, root) => {
                    let global = mangle_atom(vm, seed, id, default_atom);
                    vm.declare_global(global, value, true);
                    vm.remove_module_root(root);
                    ModuleKind::Json
                }
                PreparedKind::Text(value, root) => {
                    let global = mangle_atom(vm, seed, id, default_atom);
                    vm.declare_global(global, value, true);
                    vm.remove_module_root(root);
                    ModuleKind::Text
                }
                PreparedKind::Namespace(value, root) => {
                    let exports = self.graph.record(id).info.local_exports.clone();
                    register_live_exports(vm, seed, id, &exports);
                    ModuleKind::Namespace(value, root)
                }
            };
            self.modules.insert(id, kind);
        }
        self.bind_namespaces(vm, host.as_deref_mut(), seed, entry, &new_ids)?;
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
        mut host: Option<&mut (dyn HostHooks<Vm> + '_)>,
        seed: u32,
        entry: ModuleId,
        ids: &[ModuleId],
    ) -> Res<()> {
        self.namespace_of(vm, host.as_deref_mut(), entry, false)?;
        for &id in ids {
            if let ModuleKind::Namespace(_, _) = self.modules[&id] {
                self.namespace_of(vm, host.as_deref_mut(), id, false)?;
            }
            let bindings = self.graph.record(id).live_bindings.clone();
            for (&local, resolved) in &bindings {
                let deferred = match resolved.binding {
                    BindingName::Namespace => false,
                    BindingName::DeferredNamespace => true,
                    BindingName::Name(_) => continue,
                };
                let value =
                    self.namespace_of(vm, host.as_deref_mut(), resolved.module, deferred)?;
                let global = mangle_atom(vm, seed, id, local);
                vm.declare_global(global, value, true);
            }
        }
        Ok(())
    }

    /// Returns a namespace object of a linked module, building re-exported namespaces iteratively.
    fn namespace_of(
        &mut self,
        vm: &mut Vm,
        host: Option<&mut (dyn HostHooks<Vm> + '_)>,
        id: ModuleId,
        deferred: bool,
    ) -> Res<Value> {
        let base = vm.enter_roots();
        let result = self.build_namespaces(vm, host, id, deferred);
        vm.exit_roots(base);
        result
    }
    fn build_namespaces(
        &mut self,
        vm: &mut Vm,
        mut host: Option<&mut (dyn HostHooks<Vm> + '_)>,
        id: ModuleId,
        deferred: bool,
    ) -> Res<Value> {
        let mut work = vec![(id, deferred)];
        let mut built: FxHashMap<(ModuleId, bool), Value> = FxHashMap::default();
        let mut entry_value = None;
        while let Some((cur_id, cur_deferred)) = work.pop() {
            let existing = if cur_deferred {
                self.deferred_namespaces
                    .get(&cur_id)
                    .map(|&(v, _)| v)
                    .or_else(|| built.get(&(cur_id, true)).copied())
            } else {
                self.namespaces
                    .get(&cur_id)
                    .map(|&(v, _)| v)
                    .or_else(|| built.get(&(cur_id, false)).copied())
            };
            if let Some(value) = existing {
                if cur_id == id && cur_deferred == deferred && entry_value.is_none() {
                    entry_value = Some(value);
                }
                continue;
            }
            let seed = self.seed;
            let kind = self
                .modules
                .get(&cur_id)
                .copied()
                .ok_or_else(|| internal("module is not linked"))?;
            let mut names = Vec::new();
            let value = match kind {
                ModuleKind::Namespace(value, _) => value,
                _ => {
                    names = collect_export_names(&self.graph, cur_id)?;
                    let mut fallback = crate::DefaultHost;
                    let hooks: &mut dyn HostHooks<Vm> = match host.as_deref_mut() {
                        Some(host) => host,
                        None => &mut fallback,
                    };
                    if cur_deferred {
                        let helper = self.create_deferred_helper(vm, cur_id)?;
                        vm.root_temp(helper);
                        build_deferred_namespace(
                            vm,
                            hooks,
                            seed,
                            &self.graph,
                            cur_id,
                            &names,
                            helper,
                        )?
                    } else {
                        build_namespace(vm, hooks, seed, &self.graph, cur_id, &names)?
                    }
                }
            };
            vm.root_temp(value);
            built.insert((cur_id, cur_deferred), value);
            if cur_id == id && cur_deferred == deferred && entry_value.is_none() {
                entry_value = Some(value);
            }
            // An export can be a namespace itself, which the object finds by its hidden slot.
            for name in names {
                let resolved = self.graph.resolve_export(cur_id, &name)?;
                match resolved.map(|resolved| (resolved.module, resolved.binding)) {
                    Some((module, BindingName::Namespace))
                        if !self.namespaces.contains_key(&module)
                            && !built.contains_key(&(module, false)) =>
                    {
                        work.push((module, false));
                    }
                    Some((module, BindingName::DeferredNamespace))
                        if !self.deferred_namespaces.contains_key(&module)
                            && !built.contains_key(&(module, true)) =>
                    {
                        work.push((module, true));
                    }
                    _ => {}
                }
            }
        }
        for ((module, deferred), value) in built {
            let root = vm.add_module_root(value);
            let global = if deferred {
                if let Some((_, old)) = self.deferred_namespaces.insert(module, (value, root)) {
                    vm.remove_module_root(old);
                }
                dns_atom(vm, self.seed, module)
            } else {
                if let Some((_, old)) = self.namespaces.insert(module, (value, root)) {
                    vm.remove_module_root(old);
                }
                ns_atom(vm, self.seed, module)
            };
            vm.declare_global(global, value, true);
        }
        entry_value.ok_or_else(|| internal("module namespace missing"))
    }
    fn create_deferred_helper(&mut self, vm: &mut Vm, id: ModuleId) -> Res<Value> {
        let raw = self.push_deferred_helper(id)?;
        let helper = vm.alloc_host_object(HostHandle::new(raw), true);
        Ok(helper)
    }
    fn build_import_meta(&mut self, vm: &mut Vm, seed: u32, id: ModuleId, url: &str) -> Res<Atom> {
        let base = vm.enter_roots();
        let result = (|| -> Res<Atom> {
            let mut header = ObjHeader::new(ObjectKind::Ordinary);
            header.proto = None;
            let object = vm.rooted_alloc_object(SlabClass::Class2, header);
            let object_value = Value::from_object(object);
            vm.root_temp(object_value);
            let url_value = sval(vm, url);
            vm.root_temp(url_value);
            let url_atom = vm.atoms.intern("url");
            let _ = define_data(vm, object, url_atom, url_value, PropertyFlags::DEFAULT)?;
            let resolve = module_url_resolver(vm, url_value)?;
            vm.root_temp(resolve);
            let resolve_atom = vm.atoms.intern("resolve");
            let _ = define_data(vm, object, resolve_atom, resolve, PropertyFlags::DEFAULT)?;
            let global = import_meta_atom(vm, seed, id);
            vm.declare_global(global, object_value, true);
            Ok(global)
        })();
        vm.exit_roots(base);
        result
    }
    /// Releases all VM GC root slots held by this runtime and resets its module graph.
    /// Call before dropping a runtime whose `Vm` keeps running to avoid retaining roots.
    pub fn clear(&mut self, vm: &mut Vm) {
        for slot in self.error_roots.borrow_mut().drain(..) {
            vm.remove_module_root(Some(slot));
        }
        for (_, prepared) in self.prepared.drain() {
            release_prepared_root(vm, prepared.kind);
        }
        for (_, kind) in self.modules.drain() {
            if let ModuleKind::Namespace(_, root) = kind {
                vm.remove_module_root(root);
            }
        }
        for (_, (_, root)) in core::mem::take(&mut self.namespaces) {
            vm.remove_module_root(root);
        }
        for (_, (_, root)) in core::mem::take(&mut self.deferred_namespaces) {
            vm.remove_module_root(root);
        }
        for (_, _, root) in self.pending_async.drain(..) {
            vm.remove_module_root(root);
        }
        self.graph = ModuleGraph::default();
        self.deferred_helpers.clear();
        if self.host_base != 0 {
            free_host_base(self.host_base);
            self.host_base = 0;
        }
        self.seed = 0;
    }
}
