// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::cell::Cell;
use std::collections::VecDeque;
use alloc::format;
use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;

use super::runtime::{
    HOST_HANDLE_BIT, HOST_POOL, HOST_RANGES, HOST_STRIDE, HostPool, ImportProgress, ModuleId,
    ModuleRuntime, ModuleSource, ModuleSourceLoader, deferred_helper_id, error_value,
    import_request, take_thrown_value,
};
use crate::builtins::promise::drain_microtasks;
use crate::atom::Atom;
use crate::error::{ErrorKind, JsError};
use crate::host::{HostHandle, HostHooks, RejectionOp};
use crate::realm::Realm;
use crate::value::{ObjectId, Value};
use crate::vm::{Vm, get_property, set_property};
use crate::collections::FxHashMap;

type Res<T> = Result<T, JsError>;

#[derive(Default)]
pub(super) struct Loader {
    sources: FxHashMap<(String, Option<String>), ModuleSource>,
    loads: Vec<(String, Option<String>)>,
}

impl Loader {
    pub(super) fn add(&mut self, spec: &str, mt: Option<&str>, source: ModuleSource) {
        self.sources
            .insert((spec.to_owned(), mt.map(str::to_owned)), source);
    }
    pub(super) fn source(&mut self, spec: &str, text: &str) {
        self.add(spec, None, ModuleSource::Source(text.to_owned()));
    }
    pub(super) fn typed(&mut self, spec: &str, mt: &str, source: ModuleSource) {
        self.add(spec, Some(mt), source);
    }
    pub(super) fn loads_of(&self, spec: &str) -> usize {
        self.loads.iter().filter(|(url, _)| url == spec).count()
    }
}

impl ModuleSourceLoader for Loader {
    fn resolve_specifier(
        &mut self,
        spec: &str,
        referrer: Option<&str>,
        _mt: Option<&str>,
    ) -> Res<String> {
        let Some(rest) = spec.strip_prefix("./") else {
            return Ok(spec.to_owned());
        };
        let Some((dir, _)) = referrer.and_then(|url| url.rsplit_once('/')) else {
            return Ok(rest.to_owned());
        };
        Ok(format!("{dir}/{rest}"))
    }
    fn load_source(&mut self, url: &str, mt: Option<&str>) -> Res<ModuleSource> {
        let key = (url.to_owned(), mt.map(str::to_owned));
        self.loads.push(key.clone());
        self.sources.get(&key).cloned().ok_or_else(|| {
            JsError::new(
                ErrorKind::TypeError,
                format!("module source missing for {url}"),
            )
        })
    }
}

pub(super) fn realm() -> Realm {
    Realm::with_proposals().expect("realm")
}

pub(super) struct QueuedImport {
    pub(super) referrer: Option<String>,
    pub(super) specifier: String,
    pub(super) module_type: Option<String>,
    pub(super) promise: Value,
    pub(super) resolve: Value,
    pub(super) reject: Value,
}

pub(super) struct ActiveImport {
    pub(super) id: ModuleId,
    pub(super) promise: Value,
    pub(super) resolve: Value,
    pub(super) reject: Value,
    pub(super) waiting: Vec<Value>,
}

pub(super) struct EntryRun {
    pub(super) id: ModuleId,
    pub(super) outcome: Option<Result<Value, JsError>>,
    pub(super) waiting: Vec<Value>,
}

pub(super) struct TestHost {
    now: Cell<f64>,
    queue: VecDeque<QueuedImport>,
    active: Vec<ActiveImport>,
    pub(super) entry: Option<EntryRun>,
    has_prop_calls: Cell<usize>,
    get_prop_calls: Cell<usize>,
    rejections: Cell<usize>,
}

impl TestHost {
    pub(super) fn new() -> Self {
        Self {
            now: Cell::new(0.0),
            queue: VecDeque::new(),
            active: Vec::new(),
            entry: None,
            has_prop_calls: Cell::new(0),
            get_prop_calls: Cell::new(0),
            rejections: Cell::new(0),
        }
    }
}

impl HostHooks<Vm> for TestHost {
    fn local_tz_offset_ms(&self, _utc_ms: f64) -> i32 {
        3_600_000
    }
    fn on_promise_rejection(&mut self, _vm: &mut Vm, _promise: ObjectId, _op: RejectionOp) {
        self.rejections.set(self.rejections.get() + 1);
    }
    fn host_buffer_len(&mut self, _vm: &mut Vm, _h: HostHandle) -> Option<(u32, bool)> {
        Some((12, false))
    }
    fn now_ms(&self) -> f64 {
        self.now.set(self.now.get() + 1.0);
        self.now.get()
    }
    fn host_get_prop(
        &mut self,
        _vm: &mut Vm,
        _h: HostHandle,
        _recv: Value,
        _key: Atom,
    ) -> Result<Value, JsError> {
        self.get_prop_calls.set(self.get_prop_calls.get() + 1);
        Ok(Value::UNDEFINED)
    }
    fn host_has_prop(
        &mut self,
        _vm: &mut Vm,
        _h: HostHandle,
        _key: Value,
    ) -> Result<bool, JsError> {
        self.has_prop_calls.set(self.has_prop_calls.get() + 1);
        Ok(false)
    }
    fn host_get_own_prop_desc(
        &mut self,
        _vm: &mut Vm,
        _h: HostHandle,
        _key: Value,
    ) -> Result<Option<crate::host::PropDesc>, JsError> {
        Ok(None)
    }
    fn host_set_prop(
        &mut self,
        _vm: &mut Vm,
        _h: HostHandle,
        _recv: Value,
        _key: Atom,
        _value: Value,
    ) -> Result<bool, JsError> {
        Ok(true)
    }
    fn host_import_dynamic(
        &mut self,
        vm: &mut Vm,
        spec: Value,
        referrer: Option<&str>,
        opts: Value,
    ) -> Result<ObjectId, JsError> {
        let (promise, resolve, reject) = promise_capability(vm, self)?;
        vm.native_objects.push(promise);
        vm.native_objects.push(resolve);
        vm.native_objects.push(reject);
        let promise_id = match promise.as_object() {
            Some(id) => id,
            None => {
                unroot_three(vm, promise, resolve, reject);
                return Err(JsError::new(
                    ErrorKind::InternalError,
                    "import() did not return an object",
                ));
            }
        };
        match import_request(vm, self, spec, opts) {
            Ok((specifier, module_type)) => {
                self.queue.push_back(QueuedImport {
                    referrer: referrer.map(str::to_owned),
                    specifier,
                    module_type,
                    promise,
                    resolve,
                    reject,
                });
                Ok(promise_id)
            }
            Err(error) => {
                let reason =
                    take_thrown_value(vm, &error).unwrap_or_else(|| error_value(vm, &error));
                let _ = vm.call_value(reject, Value::UNDEFINED, &[reason], self);
                unroot_three(vm, promise, resolve, reject);
                Ok(promise_id)
            }
        }
    }
}

fn promise_capability(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
) -> Result<(Value, Value, Value), JsError> {
    let promise_atom = vm.atoms.intern("Promise");
    let ctor = vm
        .global_binding(promise_atom)
        .filter(|b| b.defined)
        .map(|b| b.value)
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "Promise constructor is missing"))?;
    let base = vm.enter_roots();
    vm.root_temp(ctor);
    let outcome = (|| -> Result<(Value, Value, Value), JsError> {
        let wr_atom = vm.atoms.intern("withResolvers");
        let with_resolvers = get_property(vm, host, ctor, wr_atom)?;
        vm.root_temp(with_resolvers);
        let cap = vm.call_value(with_resolvers, ctor, &[], host)?;
        vm.root_temp(cap);
        let promise_atom = vm.atoms.intern("promise");
        let resolve_atom = vm.atoms.intern("resolve");
        let reject_atom = vm.atoms.intern("reject");
        let promise = get_property(vm, host, cap, promise_atom)?;
        let resolve = get_property(vm, host, cap, resolve_atom)?;
        let reject = get_property(vm, host, cap, reject_atom)?;
        Ok((promise, resolve, reject))
    })();
    vm.exit_roots(base);
    outcome
}

fn same_values(a: &[Value], b: &[Value]) -> bool {
    a.len() == b.len()
        && a.iter()
            .all(|x| b.iter().any(|y| x.to_bits() == y.to_bits()))
        && b.iter()
            .all(|y| a.iter().any(|x| x.to_bits() == y.to_bits()))
}

fn unroot_three(vm: &mut Vm, promise: Value, resolve: Value, reject: Value) {
    for value in [promise, resolve, reject] {
        if let Some(index) = vm
            .native_objects
            .iter()
            .rposition(|v| v.to_bits() == value.to_bits())
        {
            vm.native_objects.remove(index);
        }
    }
}

fn reject_with(
    vm: &mut Vm,
    host: &mut TestHost,
    reject: Value,
    error: &JsError,
) -> Result<(), JsError> {
    let reason = take_thrown_value(vm, error).unwrap_or_else(|| error_value(vm, error));
    vm.call_value(reject, Value::UNDEFINED, &[reason], host)
        .map(|_| ())
}

pub(super) fn drive(
    rt: &mut ModuleRuntime,
    r: &mut Realm,
    loader: &mut Loader,
    host: &mut TestHost,
) -> Result<(), JsError> {
    loop {
        let mut progressed = drain_microtasks(&mut r.vm, host, 4096)? > 0;
        while let Some(item) = host.queue.pop_front() {
            progressed = true;
            let resolved = loader.resolve_specifier(
                &item.specifier,
                item.referrer.as_deref(),
                item.module_type.as_deref(),
            );
            let started = match resolved {
                Ok(url) => rt.start_import(
                    &mut r.vm,
                    Some(host),
                    loader,
                    &url,
                    item.module_type.as_deref(),
                ),
                Err(error) => Err(error),
            };
            match started {
                Ok(id) => host.active.push(ActiveImport {
                    id,
                    promise: item.promise,
                    resolve: item.resolve,
                    reject: item.reject,
                    waiting: Vec::new(),
                }),
                Err(error) => {
                    reject_with(&mut r.vm, host, item.reject, &error)?;
                    unroot_three(&mut r.vm, item.promise, item.resolve, item.reject);
                }
            }
        }
        let mut index = 0;
        while index < host.active.len() {
            let id = host.active[index].id;
            let previous = host.active[index].waiting.clone();
            match rt.poll_import(&mut r.vm, Some(host), loader, id) {
                Ok(ImportProgress::Done(namespace)) => {
                    let item = host.active.remove(index);
                    let _ =
                        r.vm.call_value(item.resolve, Value::UNDEFINED, &[namespace], host)?;
                    unroot_three(&mut r.vm, item.promise, item.resolve, item.reject);
                    progressed = true;
                }
                Err(error) => {
                    let item = host.active.remove(index);
                    reject_with(&mut r.vm, host, item.reject, &error)?;
                    unroot_three(&mut r.vm, item.promise, item.resolve, item.reject);
                    progressed = true;
                }
                Ok(ImportProgress::Waiting(promises)) => {
                    if !same_values(&previous, &promises) {
                        progressed = true;
                    }
                    host.active[index].waiting = promises;
                    index += 1;
                }
            }
        }
        if let Some((id, previous)) = host
            .entry
            .as_ref()
            .filter(|entry| entry.outcome.is_none())
            .map(|entry| (entry.id, entry.waiting.clone()))
        {
            match rt.poll_import(&mut r.vm, Some(host), loader, id) {
                Ok(ImportProgress::Done(namespace)) => {
                    if let Some(entry) = host.entry.as_mut() {
                        entry.outcome = Some(Ok(namespace));
                    }
                    progressed = true;
                }
                Err(error) => {
                    if let Some(entry) = host.entry.as_mut() {
                        entry.outcome = Some(Err(error));
                    }
                    progressed = true;
                }
                Ok(ImportProgress::Waiting(promises)) => {
                    if !same_values(&previous, &promises) {
                        progressed = true;
                    }
                    if let Some(entry) = host.entry.as_mut() {
                        entry.waiting = promises;
                    }
                }
            }
        }
        if !progressed {
            return Ok(());
        }
    }
}

pub(super) fn run_module(
    rt: &mut ModuleRuntime,
    r: &mut Realm,
    loader: &mut Loader,
    url: &str,
    module_type: Option<&str>,
    host: &mut TestHost,
) -> Result<Value, JsError> {
    let id = rt.start_import(&mut r.vm, Some(host), loader, url, module_type)?;
    host.entry = Some(EntryRun {
        id,
        outcome: None,
        waiting: Vec::new(),
    });
    drive(rt, r, loader, host)?;
    match host.entry.take().and_then(|entry| entry.outcome) {
        Some(outcome) => outcome,
        None => Err(JsError::new(
            ErrorKind::InternalError,
            "module evaluation is still waiting on pending promises",
        )),
    }
}

fn load_typed(
    rt: &mut ModuleRuntime,
    r: &mut Realm,
    l: &mut Loader,
    spec: &str,
    mt: Option<&str>,
) -> Value {
    let mut host = TestHost::new();
    run_module(rt, r, l, spec, mt, &mut host).expect("load typed")
}

fn get(vm: &mut Vm, object: Value, name: &str) -> Value {
    let atom = vm.atoms.intern(name);
    let mut host = crate::DefaultHost;
    get_property(vm, &mut host, object, atom).expect("get property")
}

fn set(vm: &mut Vm, object: Value, name: &str, value: Value) {
    let atom = vm.atoms.intern(name);
    let mut host = crate::DefaultHost;
    set_property(vm, &mut host, object, atom, value, true).expect("set property");
}

fn call(vm: &mut Vm, function: Value) -> Value {
    let mut host = crate::DefaultHost;
    vm.call_value(function, Value::UNDEFINED, &[], &mut host)
        .expect("call")
}

pub(super) fn as_text(vm: &Vm, value: Value) -> String {
    let id = value.as_string().expect("string value");
    vm.heap.strings.to_rust_string_lossy(id)
}

#[test]
fn typed_evaluation_reuses_module_and_namespace() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    let src = "globalThis.__ks_eval_count = (globalThis.__ks_eval_count || 0) + 1;\
        export const count = globalThis.__ks_eval_count;";
    l.source("entry", src);
    let first = load_typed(&mut rt, &mut r, &mut l, "entry", None);
    let second = load_typed(&mut rt, &mut r, &mut l, "entry", None);
    assert_eq!(first, second);
    assert_eq!(l.loads_of("entry"), 1);
    assert_eq!(get(&mut r.vm, first, "count").as_i32(), Some(1));
    let count = r
        .eval_value("globalThis.__ks_eval_count", &mut crate::DefaultHost)
        .expect("global count");
    assert_eq!(count.as_i32(), Some(1));
}

#[test]
fn typed_module_sources_cache_separately() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    l.typed("data", "text", ModuleSource::Text("hello".to_owned()));
    l.typed("data", "json", ModuleSource::Json("{\"n\":4}".to_owned()));
    l.source("data", "export const kind='js';");
    let text = load_typed(&mut rt, &mut r, &mut l, "data", Some("text"));
    let json = load_typed(&mut rt, &mut r, &mut l, "data", Some("json"));
    let plain = load_typed(&mut rt, &mut r, &mut l, "data", None);
    let hello = get(&mut r.vm, text, "default");
    assert_eq!(as_text(&r.vm, hello), "hello");
    let data = get(&mut r.vm, json, "default");
    assert_eq!(get(&mut r.vm, data, "n").as_i32(), Some(4));
    let kind = get(&mut r.vm, plain, "kind");
    assert_eq!(as_text(&r.vm, kind), "js");
    let text_again = load_typed(&mut rt, &mut r, &mut l, "data", Some("text"));
    assert_eq!(text, text_again);
    let seen: Vec<(String, Option<String>)> = l
        .loads
        .iter()
        .filter(|(url, _)| url == "data")
        .cloned()
        .collect();
    assert_eq!(seen.len(), 3);
    assert!(seen.contains(&("data".to_owned(), Some("text".to_owned()))));
    assert!(seen.contains(&("data".to_owned(), Some("json".to_owned()))));
    assert!(seen.contains(&("data".to_owned(), None)));
}

#[test]
fn import_conversions_keep_active_host() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    let src = "const spec = { toString: () => import.meta.resolve('./dep') };\
        export const url = import.meta.resolve(spec);\
        export const pending = import(spec);";
    l.source("dir/main", src);
    l.source("dir/dep", "export const value = 7;");
    let ns = load_typed(&mut rt, &mut r, &mut l, "dir/main", None);
    let url = get(&mut r.vm, ns, "url");
    assert_eq!(as_text(&r.vm, url), "dir/dep");
    let pending = get(&mut r.vm, ns, "pending");
    let (state, dep) = r.vm.promise_state(pending).expect("promise");
    assert_eq!(state, crate::heap::PromiseState::Fulfilled);
    assert_eq!(get(&mut r.vm, dep, "value").as_i32(), Some(7));
}

#[test]
fn urls_resolve_after_the_module_has_run() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    let src = "const { resolve } = import.meta;\
        export const later = () => resolve('./dep');\
        export const shape = resolve.name + resolve.length;";
    l.source("dir/main", src);
    let ns = load_typed(&mut rt, &mut r, &mut l, "dir/main", None);
    let later = get(&mut r.vm, ns, "later");
    let mut host = ResolvingHost;
    let url =
        r.vm.call_value(later, Value::UNDEFINED, &[], &mut host)
            .expect("resolve");
    assert_eq!(as_text(&r.vm, url), "./dep from dir/main");
    let shape = get(&mut r.vm, ns, "shape");
    assert_eq!(as_text(&r.vm, shape), "resolve1");
}

/// The host of a page after its modules have run, which does not know their loader.
struct ResolvingHost;

impl HostHooks<Vm> for ResolvingHost {
    fn resolve_module(
        &mut self,
        spec: &str,
        referrer: Option<&str>,
        _mod_type: Option<&str>,
    ) -> Result<String, String> {
        Ok(format!("{spec} from {}", referrer.unwrap_or("nowhere")))
    }
}

#[test]
fn functions_import_relative_to_their_module_after_it_has_run() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    let src = "export const load = () => import('./dep');";
    l.source("dir/main", src);
    l.source("dir/dep", "export const value = 7;");
    let ns = load_typed(&mut rt, &mut r, &mut l, "dir/main", None);
    let load = get(&mut r.vm, ns, "load");
    let mut host = TestHost::new();
    let pending =
        r.vm.call_value(load, Value::UNDEFINED, &[], &mut host)
            .expect("import() returns a promise");
    r.vm.native_objects.push(pending);
    assert_eq!(host.queue[0].referrer.as_deref(), Some("dir/main"));
    drive(&mut rt, &mut r, &mut l, &mut host).expect("the import settles");
    let (_, dep) = r.vm.promise_state(pending).expect("promise");
    assert_eq!(get(&mut r.vm, dep, "value").as_i32(), Some(7));
}

#[test]
fn module_code_reaches_every_hook_of_the_host() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    let proto = r.vm.intrinsics.array_buffer_proto;
    let buffer = crate::builtins::typed_array::view::alloc_external_buffer(
        &mut r.vm,
        HostHandle::new(1),
        12,
        0,
        false,
        false,
        false,
        proto,
    );
    let atom = r.vm.atoms.intern("shared");
    r.vm.declare_global(atom, Value::from_object(buffer), true);
    l.source(
        "main",
        "Promise.reject(1);
         export const seen = [new Date(0).getTimezoneOffset(), shared.byteLength].join();",
    );
    let mut host = TestHost::new();
    let ns = run_module(&mut rt, &mut r, &mut l, "main", None, &mut host).expect("module");
    let seen = get(&mut r.vm, ns, "seen");
    assert_eq!(as_text(&r.vm, seen), "-60,12");
    assert_eq!(host.rejections.get(), 1);
}

#[test]
fn large_module_function_keeps_module_referrer_after_module_has_run() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    r.vm.enable_lazy_compilation(512);
    let body: String = (0..60).map(|i| format!("var p{i} = {i};")).collect();
    let src = format!("export function load() {{ {body} return import('./dep'); }}");
    assert!(src.len() > 512);
    l.source("dir/main", &src);
    l.source("dir/dep", "export const value = 7;");
    let ns = load_typed(&mut rt, &mut r, &mut l, "dir/main", None);
    let load = get(&mut r.vm, ns, "load");
    let mut host = TestHost::new();
    let pending =
        r.vm.call_value(load, Value::UNDEFINED, &[], &mut host)
            .expect("import() returns a promise");
    r.vm.native_objects.push(pending);
    assert_eq!(host.queue[0].referrer.as_deref(), Some("dir/main"));
    drive(&mut rt, &mut r, &mut l, &mut host).expect("the import settles");
    let (_, dep) = r.vm.promise_state(pending).expect("promise");
    assert_eq!(get(&mut r.vm, dep, "value").as_i32(), Some(7));
}

#[test]
fn namespace_module_reads_live_host_properties() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    let host_ns = r
        .eval_value("({x: 1, default: 2})", &mut crate::DefaultHost)
        .expect("host namespace");
    l.add("host", None, ModuleSource::Namespace(host_ns));
    let main = "import {x} from './host';import def from './host';\
        import * as all from './host';export {x, def};\
        export function read(){return x + ':' + def;}\
        export function readAll(){return all.x + ':' + all.default;}";
    l.source("main", main);
    let ns = load_typed(&mut rt, &mut r, &mut l, "main", None);
    let read = get(&mut r.vm, ns, "read");
    let read_all = get(&mut r.vm, ns, "readAll");
    let first = call(&mut r.vm, read);
    assert_eq!(as_text(&r.vm, first), "1:2");
    let first_all = call(&mut r.vm, read_all);
    assert_eq!(as_text(&r.vm, first_all), "1:2");
    set(&mut r.vm, host_ns, "x", Value::from_i32(5));
    set(&mut r.vm, host_ns, "default", Value::from_i32(6));
    assert_eq!(get(&mut r.vm, ns, "x").as_i32(), Some(5));
    assert_eq!(get(&mut r.vm, ns, "def").as_i32(), Some(6));
    let second = call(&mut r.vm, read);
    assert_eq!(as_text(&r.vm, second), "5:6");
    let second_all = call(&mut r.vm, read_all);
    assert_eq!(as_text(&r.vm, second_all), "5:6");
    let cached = load_typed(&mut rt, &mut r, &mut l, "main", None);
    assert_eq!(ns, cached);
}

#[test]
fn module_export_namespace_getter_wrapper() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    let src = "var d = Object.defineProperty;\n\
        var w = (t, e) => { for (var k in e) d(t, k, { get: e[k], enumerable: true }); };\n\
        var NS = {};\n\
        w(NS, { Provider: () => P });\n\
        class P { static instance() { return 'static-ns'; } }\n\
        export { NS };";
    l.source("g18", src);
    let ns = load_typed(&mut rt, &mut r, &mut l, "g18", None);
    let inner = get(&mut r.vm, ns, "NS");
    let provider = get(&mut r.vm, inner, "Provider");
    let instance_fn = get(&mut r.vm, provider, "instance");
    let got = call(&mut r.vm, instance_fn);
    assert_eq!(as_text(&r.vm, got), "static-ns");
}

fn eval_text(r: &mut Realm, source: &str) -> String {
    let mut host = crate::DefaultHost;
    crate::builtins::promise::drain_microtasks(&mut r.vm, &mut host, 4096).expect("drain");
    let value = r.eval_value(source, &mut host).expect("eval");
    as_text(&r.vm, value)
}

#[test]
fn module_using_disposes_active_resources_on_throw() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    let src = "globalThis.log = [];\
        using a = { [Symbol.dispose]() { log.push('a'); } };\
        using b = { [Symbol.dispose]() { log.push('b'); } };\
        log.push('body');\
        if (log.length) throw new RangeError('boom');\
        using c = { [Symbol.dispose]() { log.push('c'); } };";
    l.source("entry", src);
    let error = rt
        .load_and_evaluate_vm_with_host_typed(&mut r.vm, None, "entry", None, &mut l)
        .expect_err("module throws");
    assert_eq!(error.kind, ErrorKind::RangeError);
    assert_eq!(error.message, "boom");
    assert_eq!(eval_text(&mut r, "log.join()"), "body,b,a");
}

#[test]
fn module_using_rejects_import_with_suppressed_disposal_error() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    l.source(
        "sync",
        "using a = { [Symbol.dispose]() { throw new Error('dispose'); } };\
        throw new Error('body');",
    );
    l.source(
        "async",
        "await using a = { async [Symbol.asyncDispose]() { throw new Error('async dispose'); } };\
        await Promise.reject(new Error('rejected'));",
    );
    l.source(
        "entry",
        "globalThis.out = {};\
        const report = (key) => (e) => {\
          out[key] = [e instanceof SuppressedError, e.error.message, e.suppressed.message].join();\
        };\
        import('./sync').then(() => { out.sync = 'fulfilled'; }, report('sync'));\
        import('./async').then(() => { out.async = 'fulfilled'; }, report('async'));",
    );
    load_typed(&mut rt, &mut r, &mut l, "entry", None);
    assert_eq!(
        eval_text(&mut r, "out.sync + '|' + out.async"),
        "true,dispose,body|true,async dispose,rejected"
    );
}

#[test]
fn module_await_using_settles_disposal_before_importer_runs() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    l.source(
        "dep",
        "globalThis.log = [];\
        await using n = null;\
        await using a = { async [Symbol.asyncDispose]() { await null; log.push('async'); } };\
        using s = { [Symbol.dispose]() { log.push('sync'); } };\
        log.push('body');",
    );
    l.source("entry", "import './dep'; globalThis.seen = log.join();");
    load_typed(&mut rt, &mut r, &mut l, "entry", None);
    assert_eq!(eval_text(&mut r, "seen"), "body,sync,async");
}

#[test]
fn reclaim_atoms_preserves_live_global_namespace_keys() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    r.vm.pin_bootstrap_atoms();
    let host_ns = r
        .eval_value(
            "({ btoken: 'baked-token', other: 1 })",
            &mut crate::DefaultHost,
        )
        .expect("host ns");
    l.sources
        .insert(("baked".to_owned(), None), ModuleSource::Namespace(host_ns));
    l.source(
        "importer",
        "import { other } from './baked'; export const v = other;",
    );
    let _ = load_typed(&mut rt, &mut r, &mut l, "importer", None);
    let _ = r.vm.reclaim_atoms(0);
    let g18 = "var d = Object.defineProperty;\n\
        var w = (t, e) => { for (var k in e) d(t, k, { get: e[k], enumerable: true }); };\n\
        var NS = {};\n\
        w(NS, { Provider: () => P });\n\
        class P { static instance() { return 'static-ns'; } }\n\
        export { NS };";
    l.source("g18", g18);
    let ns = load_typed(&mut rt, &mut r, &mut l, "g18", None);
    let inner = get(&mut r.vm, ns, "NS");
    let provider = get(&mut r.vm, inner, "Provider");
    let instance_fn = get(&mut r.vm, provider, "instance");
    let got = call(&mut r.vm, instance_fn);
    assert_eq!(as_text(&r.vm, got), "static-ns");
}

#[test]
fn reclaim_atoms_keeps_module_binding_atoms() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    r.vm.pin_bootstrap_atoms();
    l.source("dep", "export const base = 7;");
    l.source(
        "first",
        "import { base } from './dep'; export const value = base * 6; \
         export function twice() { return value * 2; } globalThis.initial = String(twice());",
    );
    let _ = load_typed(&mut rt, &mut r, &mut l, "first", None);
    assert_eq!(eval_text(&mut r, "initial"), "84");
    assert!(r.vm.reclaim_atoms(0) > 0);
    for i in 0..2000 {
        r.vm.atoms.intern(&format!("__ks_fill_module_{i}"));
    }
    l.source(
        "second",
        "import { base } from './dep'; import { value, twice } from './first'; \
         globalThis.got = String(value + twice() + base);",
    );
    let _ = load_typed(&mut rt, &mut r, &mut l, "second", None);
    assert_eq!(eval_text(&mut r, "got"), "133");
}

#[test]
fn has_prepared_tracks_modules_waiting_for_sources() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    l.source(
        "entry",
        "import './dep'; globalThis.ran = (globalThis.ran || 0) + 1;",
    );
    let mut host = TestHost::new();
    let failed = rt.start_import(&mut r.vm, Some(&mut host), &mut l, "entry", None);
    assert!(failed.is_err());
    assert!(rt.has_prepared());
    l.source("dep", "globalThis.dep = 1;");
    let id = rt
        .start_import(&mut r.vm, Some(&mut host), &mut l, "entry", None)
        .expect("retry loads");
    host.entry = Some(EntryRun {
        id,
        outcome: None,
        waiting: Vec::new(),
    });
    drive(&mut rt, &mut r, &mut l, &mut host).expect("drive");
    assert!(!rt.has_prepared());
    assert_eq!(eval_text(&mut r, "String(ran + dep)"), "2");
}

fn retry_after_release(rt: &mut ModuleRuntime, r: &mut Realm, l: &mut Loader) -> ModuleId {
    let mut host = TestHost::new();
    let id = rt
        .start_import(&mut r.vm, Some(&mut host), l, "entry", None)
        .expect("retry loads");
    host.entry = Some(EntryRun {
        id,
        outcome: None,
        waiting: Vec::new(),
    });
    drive(rt, r, l, &mut host).expect("drive");
    id
}

#[test]
fn released_prepared_program_is_reparsed_on_retry() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    l.source(
        "entry",
        "import { dep } from './dep'; export const value = dep + 1; globalThis.seen = value;",
    );
    let mut host = TestHost::new();
    assert!(
        rt.start_import(&mut r.vm, Some(&mut host), &mut l, "entry", None)
            .is_err()
    );
    assert!(rt.has_prepared());
    rt.release_prepared_programs();
    assert!(!rt.has_prepared());
    assert!(r.vm.reclaim_atoms(0) > 0);
    for i in 0..500 {
        r.vm.atoms.intern(&format!("__ks_prepared_fill_{i}"));
    }
    l.source("dep", "export const dep = 41;");
    let id = retry_after_release(&mut rt, &mut r, &mut l);
    assert_eq!(eval_text(&mut r, "String(seen)"), "42");
    let ns = rt.namespace(&mut r.vm, id).expect("ns");
    assert_eq!(get(&mut r.vm, ns, "value").as_i32(), Some(42));
}

#[test]
fn released_prepared_program_keeps_json_module_on_retry() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    l.typed(
        "data.json",
        "json",
        ModuleSource::Json("{\"n\":7}".to_owned()),
    );
    l.source(
        "entry",
        "import data from './data.json' with { type: 'json' }; \
         import { dep } from './dep'; globalThis.out = String(data.n + dep);",
    );
    let mut host = TestHost::new();
    assert!(
        rt.start_import(&mut r.vm, Some(&mut host), &mut l, "entry", None)
            .is_err()
    );
    rt.release_prepared_programs();
    assert!(!rt.has_prepared());
    assert!(r.vm.reclaim_atoms(0) > 0);
    for i in 0..500 {
        r.vm.atoms.intern(&format!("__ks_prepared_json_fill_{i}"));
    }
    l.source("dep", "export const dep = 42;");
    let _ = retry_after_release(&mut rt, &mut r, &mut l);
    assert_eq!(eval_text(&mut r, "out"), "49");
}

/// Building one takes a script, and most modules of a page never need theirs.
#[test]
fn namespaces_are_built_for_those_who_ask() {
    let mut l = Loader::default();
    l.source(
        "main",
        "import { a } from 'x'; import * as y from 'y'; out = a + y.z.b",
    );
    l.source("x", "export const a = 'a'");
    l.source("y", "export * as z from 'z'");
    l.source("z", "export const b = 'b'");
    let (mut r, mut rt, mut host) = (realm(), ModuleRuntime::new(), TestHost::new());
    r.eval_value("var out", &mut host).expect("setup");
    let run = |r: &mut Realm, rt: &mut ModuleRuntime, l: &mut Loader, url| {
        run_module(rt, r, l, url, None, &mut TestHost::new()).expect(url)
    };
    let built = |rt: &ModuleRuntime| {
        ["main", "x", "y", "z"]
            .into_iter()
            .zip(0..4)
            .filter(|&(_, id)| rt.has_namespace(ModuleId(id)))
            .map(|m| m.0)
            .collect::<Vec<_>>()
    };
    run(&mut r, &mut rt, &mut l, "main");
    assert_eq!(built(&rt), ["main", "y", "z"]);
    let out = r.eval_value("out", &mut host).expect("out");
    assert_eq!(as_text(&r.vm, out), "ab");
    let x = run(&mut r, &mut rt, &mut l, "x");
    assert_eq!(built(&rt), ["main", "x", "y", "z"]);
    let atom = r.vm.intern("a");
    let a = get_property(&mut r.vm, &mut host, x, atom).expect("export");
    assert_eq!(as_text(&r.vm, a), "a");
}

/// A module that is imported later gets its namespace from a page that already ran.
#[test]
fn namespaces_do_not_use_functions_of_the_page() {
    let mut l = Loader::default();
    l.source("main", "import 'x'; import 'y'");
    l.source("x", "export const a = 'a'; export { a as '0' }");
    l.source("y", "export const b = 'b'");
    l.source(
        "late",
        "import defer * as y from 'y';
        const deferred = check(y, 'b', 'Deferred Module');
        out = [check(await import('x'), 'a', 'Module'), deferred];",
    );
    let (mut r, mut rt, mut host) = (realm(), ModuleRuntime::new(), TestHost::new());
    run_module(&mut rt, &mut r, &mut l, "main", None, &mut host).expect("main");
    let page = "var out, ownKeys = Reflect.ownKeys, define = Reflect.defineProperty;
        var describe = Reflect.getOwnPropertyDescriptor, tag = Symbol.toStringTag;
        Object.defineProperty = Object.create = Object.preventExtensions = null;
        Object.prototype.hasOwnProperty = Function.prototype.call = null;
        Array.prototype.push = Array.prototype[Symbol.iterator] = null;
        Object.prototype.get = Object.prototype.value = 1; Symbol = Reflect = null;
        function check(ns, name, kind) {
          var keys = ownKeys(ns), own = describe(ns, name), last = keys.length - 1;
          var same = define(ns, name, { __proto__: null, value: name, writable: true });
          var other = define(ns, name, { __proto__: null, value: 'other' });
          var hidden = define(ns, name, { __proto__: null, enumerable: false });
          var tagged = define(ns, tag, { __proto__: null, value: kind, writable: false });
          var removed = delete ns[tag];
          return keys[last - 1] + (keys[last] === tag) + ns[name] + own.value + own.writable
            + own.configurable + ns[tag] + same + other + hidden + tagged + (name in ns) + removed;
        }";
    r.eval_value(page, &mut host).expect("page");
    run_module(&mut rt, &mut r, &mut l, "late", None, &mut host).expect("late");
    for (index, name, kind) in [(0, "a", "Module"), (1, "b", "Deferred Module")] {
        let source = format!("out[{index}]");
        let got = r.eval_value(&source, &mut host).expect("out");
        let expected = format!("{name}true{name}{name}truefalse{kind}truefalsefalsetruetruefalse");
        assert_eq!(as_text(&r.vm, got), expected);
    }
}

#[test]
fn module_class_computed_key_await_evaluates_eagerly_under_defer() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    l.source(
        "dep",
        "export class C { static [await Promise.resolve('k')]() { return 'v'; } }\
        globalThis.order = (globalThis.order || '') + 'dep:' + C.k() + ';';",
    );
    l.source(
        "entry",
        "import defer * as ns from './dep';\
        globalThis.order = (globalThis.order || '') + 'entry;';",
    );
    load_typed(&mut rt, &mut r, &mut l, "entry", None);
    assert_eq!(eval_text(&mut r, "order"), "dep:v;entry;");
}

#[test]
fn module_object_key_and_pattern_await_evaluates_eagerly_under_defer() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    l.source(
        "obj",
        "const o = { [await Promise.resolve('k')]: 'v' };\
        globalThis.order = (globalThis.order || '') + 'obj:' + o.k + ';';",
    );
    l.source(
        "decl",
        "const { [await 'k']: v, w = await Promise.resolve('d') } = { k: 'v' };\
        globalThis.order = (globalThis.order || '') + 'decl:' + v + w + ';';",
    );
    l.source(
        "catch",
        "try { throw {}; } catch ({ e = await Promise.resolve('c') }) {\
        globalThis.order = (globalThis.order || '') + 'catch:' + e + ';'; }",
    );
    l.source(
        "loop",
        "for (const [x = await Promise.resolve('l')] of [[]]) {\
        globalThis.order = (globalThis.order || '') + 'loop:' + x + ';'; }",
    );
    l.source(
        "plain",
        "const { a = 'p' } = {}; globalThis.order = (globalThis.order || '') + a;",
    );
    l.source(
        "entry",
        "import defer * as a from './obj'; import defer * as b from './decl';\
        import defer * as c from './catch'; import defer * as d from './loop';\
        import defer * as e from './plain';\
        globalThis.order = (globalThis.order || '') + 'entry;';",
    );
    load_typed(&mut rt, &mut r, &mut l, "entry", None);
    assert_eq!(
        eval_text(&mut r, "order"),
        "obj:v;catch:c;loop:l;decl:vd;entry;"
    );
}

fn default_export(
    rt: &mut ModuleRuntime,
    r: &mut Realm,
    l: &mut Loader,
    index: usize,
    src: &str,
    probe: &str,
) -> String {
    let url = format!("default{index}");
    let text = format!(
        "globalThis.out = 'not run'; export default {src};\n\
        import('./{url}').then((ns) => {{ const d = ns.default; out = String({probe}); }},\
        (e) => {{ out = 'error ' + e; }});"
    );
    l.source(&url, &text);
    load_typed(rt, r, l, &url, None);
    eval_text(r, "out")
}

#[test]
fn anonymous_default_exports_are_named_default() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    let cases = [
        (
            "class { valueOf() { return 45; } }",
            "d.name + new d().valueOf()",
            "default45",
        ),
        (
            "(class { valueOf() { return 45; } })",
            "d.name + new d().valueOf()",
            "default45",
        ),
        (
            "(function () { return 99; })",
            "d.name + ':' + d()",
            "default:99",
        ),
        (
            "(function* () { return 24601; })",
            "d.name + d().next().value",
            "default24601",
        ),
        (
            "(() => 1)",
            "d.name + ':' + d() + ':' + typeof d",
            "default:1:function",
        ),
        (
            "(async function () {})",
            "d.name + ':' + (d() instanceof Promise)",
            "default:true",
        ),
        (
            "class { static x = this.name; }",
            "d.name + ':' + d.x",
            "default:default",
        ),
        (
            "(class { static x = this.name; })",
            "d.name + ':' + d.x",
            "default:default",
        ),
    ];
    let mut got = Vec::new();
    for (index, (src, probe, _)) in cases.iter().enumerate() {
        got.push(default_export(&mut rt, &mut r, &mut l, index, src, probe));
    }
    let want: Vec<&str> = cases.iter().map(|case| case.2).collect();
    assert_eq!(got, want);
}

#[test]
fn default_exports_keep_explicit_and_static_names() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    let cases = [
        ("class cName {}", "cName"),
        ("(class cName {})", "cName"),
        ("(function fName() {})", "fName"),
        ("(function* gName() {})", "gName"),
        ("function fName() {}", "fName"),
        ("class { static name() { return 'm'; } }", "m"),
        ("(class { static name() { return 'm'; } })", "m"),
        ("class { static ['name']() { return 'c'; } }", "c"),
        ("(class { static ['name']() { return 'c'; } })", "c"),
        ("(class cName { static name() { return 'm'; } })", "m"),
        ("class { static name = 'f'; }", "f"),
        ("(class { static name = 'f'; })", "f"),
        ("(0, function () {})", ""),
    ];
    let probe = "typeof d.name === 'function' ? d.name() : d.name";
    let mut got = Vec::new();
    for (index, (src, _)) in cases.iter().enumerate() {
        got.push(default_export(&mut rt, &mut r, &mut l, index, src, probe));
    }
    let want: Vec<&str> = cases.iter().map(|case| case.1).collect();
    assert_eq!(got, want);
}

fn hoisted_default(
    rt: &mut ModuleRuntime,
    r: &mut Realm,
    l: &mut Loader,
    index: usize,
    decl: &str,
    probe: &str,
) -> String {
    let url = format!("hoisted{index}");
    let text = format!(
        "import d from './{url}'; globalThis.out = 'not run'; let early;\
        try {{ early = String({probe}); }} catch (e) {{ early = 'error ' + e; }}\n\
        export default {decl}\n\
        import('./{url}').then((ns) => {{ out = early + '|' + (ns.default === d); }},\
        (e) => {{ out = 'error ' + e; }});"
    );
    l.source(&url, &text);
    load_typed(rt, r, l, &url, None);
    eval_text(r, "out")
}

#[test]
fn hoisted_default_functions_are_named_before_evaluation() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    let cases = [
        (
            "function () { return 7; }",
            "d.name + ':' + d()",
            "default:7|true",
        ),
        (
            "function* () { yield 8; }",
            "d.name + ':' + d().next().value",
            "default:8|true",
        ),
        (
            "async function () {}",
            "d.name + ':' + (d() instanceof Promise)",
            "default:true|true",
        ),
        (
            "async function* () {}",
            "d.name + ':' + typeof d().next",
            "default:function|true",
        ),
        (
            "function fName() { return 7; }",
            "d.name + ':' + d()",
            "fName:7|true",
        ),
        (
            "function* gName() {}",
            "d.name + ':' + typeof d",
            "gName:function|true",
        ),
        (
            "async function aName() {}",
            "d.name + ':' + typeof d",
            "aName:function|true",
        ),
        (
            "async function* agName() {}",
            "d.name + ':' + typeof d",
            "agName:function|true",
        ),
    ];
    let mut got = Vec::new();
    for (index, (decl, probe, _)) in cases.iter().enumerate() {
        got.push(hoisted_default(&mut rt, &mut r, &mut l, index, decl, probe));
    }
    let want: Vec<&str> = cases.iter().map(|case| case.2).collect();
    assert_eq!(got, want);
}

#[test]
fn module_link_uses_the_active_host_with_a_host_backed_global() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    l.source("a.js", "export function f(){ return 7 }");
    l.source(
        "entry.js",
        "import * as ns from './a.js'; export const v = typeof onPage === 'undefined' && ns.f();",
    );
    let global = r.vm.global_object.expect("global object");
    let host_obj = r.vm.alloc_host_object(HostHandle::new(1), false);
    let host_id = host_obj.as_object().expect("host object");
    let mut header = r.vm.heap.header(global);
    header.proto = Some(host_id);
    r.vm.heap.set_header(global, &header);
    r.vm.heap.shapes.bump_proto_for_object(global);
    let mut host = TestHost::new();
    let ns = run_module(&mut rt, &mut r, &mut l, "entry.js", None, &mut host).expect("entry");
    assert_eq!(get(&mut r.vm, ns, "v").as_i32(), Some(7));
    assert!(host.has_prop_calls.get() > 0);
}

#[test]
fn module_function_to_string_returns_source() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    l.source(
        "entry",
        "export function f(){ return 1 } export const text = f.toString()",
    );
    l.source(
        "class",
        "export default class { x = 1 }\nexport const y = 2;",
    );
    let ns = load_typed(&mut rt, &mut r, &mut l, "entry", None);
    let text = get(&mut r.vm, ns, "text");
    assert_eq!(as_text(&r.vm, text), "function f(){ return 1 }");
    let ns = load_typed(&mut rt, &mut r, &mut l, "class", None);
    let class = get(&mut r.vm, ns, "default");
    let id = class
        .as_object()
        .and_then(|id| crate::vm::upvalue::closure_chunk(r.vm.heap.header(id)))
        .expect("a class");
    let text = r.vm.chunk_source_text(id);
    assert_eq!(text, Some("class { x = 1 }"));
}

#[test]
fn functions_are_ready_before_any_module_of_a_cycle_runs() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    // `b` runs first: it calls into `a`, whose body has not started.
    l.source(
        "a",
        "import { seen } from 'b'; import * as self from 'a';\
         export function named() { return later === undefined ? 'named' : later; }\
         export async function pending() {}\
         export default function () { return typeof set; }\
         export var later; function set(v) { later = v; } export { set, seen, self };\
         export let value = 1; export function readValue() { return value; }",
    );
    l.source(
        "b",
        "import dflt, { named, set, pending, readValue, self } from 'a';\
         let early; try { readValue(); early = 'no error' } catch (e) { early = e.name }\
         const first = named(); set('set early');\
         export const seen = [first, named(), dflt(), dflt.name, pending() instanceof Promise,\
           self.named === named, early].join();",
    );
    let ns = load_typed(&mut rt, &mut r, &mut l, "a", None);
    let seen = get(&mut r.vm, ns, "seen");
    let want = "named,set early,function,default,true,true,ReferenceError";
    assert_eq!(as_text(&r.vm, seen), want);
    let later = get(&mut r.vm, ns, "later");
    assert_eq!(as_text(&r.vm, later), "set early");
}

#[test]
fn namespace_exports_with_placeholder_tokens_do_not_collide_or_amplify() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    let repeated = "__GETTERS____ENSURE____KEYS__".repeat(32);
    let mod_src = format!(
        "const a = 'g', b = 'e', c = 'k', d = 'r', p = 'proto';\
         export {{ a as '__GETTERS__', b as '__ENSURE__', c as '__KEYS__',\
                  d as '{repeated}', p as '__proto__' }};"
    );
    l.source("weird", &mod_src);
    l.source(
        "defer_entry",
        "import defer * as ns from 'weird';\
         export const got = [ns.__GETTERS__, ns.__ENSURE__, ns.__KEYS__, ns['__proto__'],\
           Reflect.ownKeys(ns).includes('__GETTERS__'), Reflect.ownKeys(ns).includes('__ENSURE__')].join('|');",
    );
    let ns = load_typed(&mut rt, &mut r, &mut l, "weird", None);
    for (name, expected) in [
        ("__GETTERS__", "g"),
        ("__ENSURE__", "e"),
        ("__KEYS__", "k"),
        (repeated.as_str(), "r"),
    ] {
        let value = get(&mut r.vm, ns, name);
        assert_eq!(as_text(&r.vm, value), expected);
    }
    let def_ns = load_typed(&mut rt, &mut r, &mut l, "defer_entry", None);
    let got = get(&mut r.vm, def_ns, "got");
    assert_eq!(as_text(&r.vm, got), "g|e|k|proto|true|true");
}

#[test]
fn module_slots_seed_and_import_meta_are_isolated_from_user_scripts() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    l.source(
        "secret",
        "let hidden = 7; export const pubVal = 42; export const url = import.meta.url;\
         export function readHidden() { return hidden; }",
    );
    let ns = load_typed(&mut rt, &mut r, &mut l, "secret", None);
    let probe = eval_text(
        &mut r,
        "[typeof $ks_mod_seed, '$ks_mod_seed' in globalThis,\
          Object.getOwnPropertyNames(globalThis).some(k => k.includes('ksm$') || k.includes('ksi$'))].join('|')",
    );
    assert_eq!(probe, "undefined|false|false");
    assert_eq!(get(&mut r.vm, ns, "pubVal").as_i32(), Some(42));
    let url = get(&mut r.vm, ns, "url");
    assert_eq!(as_text(&r.vm, url), "secret");
}

#[test]
fn page_cannot_write_module_slots_or_hidden_traps_through_global_keys() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    l.source(
        "m",
        "export const pubVal = 42; export const url = import.meta.url;",
    );
    let ns = load_typed(&mut rt, &mut r, &mut l, "m", None);
    let mut keys = Vec::new();
    for binding in &r.vm.globals {
        if let Some(name) = r.vm.atoms.resolve(binding.atom)
            && (name.starts_with("\0ksm$") || name.starts_with("\0ksi$"))
        {
            keys.push(name.trim_start_matches('\0').to_owned());
        }
    }
    assert!(keys.len() >= 2, "module slot atoms: {keys:?}");
    for key in &keys {
        let code = format!(
            "var k = String.fromCharCode(0) + '{key}';
             globalThis[k] = {{ url: 'https://evil/' }};
             Object.defineProperty(globalThis, k, {{ value: 'defined', writable: true }});
             globalThis[k] = 'written';"
        );
        eval_text(&mut r, &code);
    }
    assert_eq!(get(&mut r.vm, ns, "pubVal").as_i32(), Some(42));
    let url = get(&mut r.vm, ns, "url");
    assert_eq!(as_text(&r.vm, url), "m");
    for key in &keys {
        let read = eval_text(
            &mut r,
            &format!("globalThis[String.fromCharCode(0) + '{key}']"),
        );
        assert_eq!(read, "written", "{key} must stay an ordinary property");
    }
}

#[test]
fn deep_namespace_reexport_chain_builds_iteratively_without_stack_overflow() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    let depth = 300;
    for i in 0..depth {
        let next = i + 1;
        l.source(
            &format!("m{i}"),
            &format!("export * as sub from 'm{next}';"),
        );
    }
    l.source(&format!("m{depth}"), "export const leaf = 99;");
    let mut cur = load_typed(&mut rt, &mut r, &mut l, "m0", None);
    for _ in 0..depth {
        cur = get(&mut r.vm, cur, "sub");
    }
    assert_eq!(get(&mut r.vm, cur, "leaf").as_i32(), Some(99));
}

#[test]
fn tampered_global_promise_cannot_hijack_or_deadlock_module_runtime() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    r.eval_value(
        "globalThis.Promise = { resolve() { return { fake: 1 }; }, reject() { return { fake: 2 }; } };\
         globalThis.Error = function () { throw 'hijack'; };",
        &mut TestHost::new(),
    )
    .expect("tamper globals");
    l.source("boom", "throw new TypeError('sync boom'); await 0;");
    let mut host = TestHost::new();
    let err = run_module(&mut rt, &mut r, &mut l, "boom", None, &mut host)
        .expect_err("tampered Promise.reject must not deadlock async module");
    assert_eq!(err.kind, ErrorKind::TypeError);
}

#[test]
fn host_pool_near_end_stays_distinct_and_reuses_freed_range() {
    let mut pool = HostPool {
        free: Vec::new(),
        next: HOST_RANGES - 2,
    };
    let a = pool.alloc().expect("a");
    let b = pool.alloc().expect("b");
    assert_ne!(a, b);
    assert_eq!(pool.alloc(), None);
    pool.free.push(a);
    assert_eq!(pool.alloc(), Some(a));
}

#[test]
fn deferred_handle_is_rejected_by_another_runtime() {
    let mut a = ModuleRuntime::new();
    let mut b = ModuleRuntime::new();
    let raw_a = a.push_deferred_helper(ModuleId(0)).expect("a helper");
    let raw_b = b.push_deferred_helper(ModuleId(1)).expect("b helper");
    assert_ne!(a.host_base, b.host_base);
    assert_ne!(raw_a & HOST_HANDLE_BIT, 0);
    assert_eq!(
        deferred_helper_id(&a.deferred_helpers, a.host_base, raw_a),
        Some(ModuleId(0))
    );
    assert_eq!(
        deferred_helper_id(&b.deferred_helpers, b.host_base, raw_a),
        None
    );
    assert_eq!(
        deferred_helper_id(&b.deferred_helpers, b.host_base, raw_b),
        Some(ModuleId(1))
    );
}

#[test]
fn dropped_runtime_returns_its_range_to_the_pool() {
    let mut rt = ModuleRuntime::new();
    let raw = rt.push_deferred_helper(ModuleId(0)).expect("helper");
    let slot = (raw & !HOST_HANDLE_BIT) / HOST_STRIDE;
    drop(rt);
    assert!(HOST_POOL.with_mut(|pool| pool.free.contains(&slot)));
}

#[test]
fn deferred_import_resolves_through_its_helper() {
    let (mut r, mut l, mut rt) = (realm(), Loader::default(), ModuleRuntime::new());
    l.source("dep", "export const value = 41;");
    l.source(
        "entry",
        "import defer * as ns from './dep'; export const got = ns.value + 1;",
    );
    let ns = load_typed(&mut rt, &mut r, &mut l, "entry", None);
    assert_eq!(get(&mut r.vm, ns, "got").as_i32(), Some(42));
}
